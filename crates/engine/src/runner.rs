//! Worker-thread runner that owns the keyboard hook, mixer, and audio backend.
//!
//! [`Engine`] keeps all Windows calls on one worker thread. The host (and the
//! upcoming UI) communicates with it through a reload/stop command channel and
//! receives [`StateSnapshot`] values on a separate channel.

use std::any::Any;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use mixer_audio::ComGuard;
use mixer_core::{Config, Group, GroupId, KeyBindings, Mixer};
use mixer_input::{
    current_tick, last_input_tick, reinstall_reason, send_probe, ActivityGate, Bindings,
    HookHealth, HookState, KeyCombo, KeyDiagnostic, KeyEvent, KeyboardHook, ReinstallReason,
};
use thiserror::Error;

use crate::backend::WindowsAudio;
use crate::capture::CaptureState;
use crate::diagnostics::{self, LagReporter, RateLimiter};
use crate::engine::{EngineCore, SnapshotCause, StateSnapshot};

/// How long the worker waits for a key event before running the revert timer.
const POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Errors returned while starting or stopping the engine.
#[derive(Debug, Error)]
pub enum EngineError {
    /// COM could not be initialized on the worker thread.
    #[error("failed to initialize COM for the engine: {0}")]
    Com(#[from] mixer_audio::AudioError),

    /// The keyboard hook could not be installed.
    #[error("failed to start the keyboard hook: {0}")]
    Hook(#[from] mixer_input::InputError),

    /// The worker thread could not be spawned.
    #[error("failed to spawn the engine worker thread: {0}")]
    Spawn(#[from] std::io::Error),

    /// The worker thread panicked.
    #[error("the engine worker thread panicked")]
    ThreadPanic,
}

/// A volume action that did not come from the keyboard hook.
///
/// Used by the host when Windows delivers a hardware knob as a window message
/// instead of a low-level key event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Raise the controlled group's volume by one step.
    Raise,
    /// Lower the controlled group's volume by one step.
    Lower,
    /// Toggle the controlled group's mute state.
    Mute,
}

impl Action {
    /// The equivalent hook event, so both paths share the same engine logic.
    fn key_event(self) -> KeyEvent {
        match self {
            Self::Raise => KeyEvent::Raise,
            Self::Lower => KeyEvent::Lower,
            Self::Mute => KeyEvent::Mute,
        }
    }
}

/// Commands sent from [`Engine`] to its worker thread.
enum Command {
    Reload(Config),
    SetGroupLevel(GroupId, f32),
    SetGroupMuted(GroupId, bool),
    SelectGroup(GroupId),
    /// Apply a knob action that arrived outside the keyboard hook.
    InjectAction(Action),
    /// Start capturing the next key press and reply on the given channel.
    BeginCapture(Sender<Option<KeyCombo>>),
    /// End a pending capture with `None`.
    CancelCapture,
    Stop,
}

/// Optional behaviour for a running [`Engine`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EngineOptions {
    /// Forward one diagnostic line per key-down and key-up seen by the hook.
    pub trace_keys: bool,
}

/// A cloneable command handle for a running engine.
///
/// Unlike [`Engine`], this can be captured by callbacks that must be `Send` and
/// `Sync` without owning the worker thread.
#[derive(Clone)]
pub struct EngineHandle {
    commands: Sender<Command>,
}

impl EngineHandle {
    /// Applies one knob action on the engine worker without blocking the caller.
    pub fn inject_action(&self, action: Action) {
        if self.commands.send(Command::InjectAction(action)).is_err() {
            eprintln!("mixer-engine: cannot send command because the worker thread has stopped");
        }
    }
}

/// A running mixer engine worker.
pub struct Engine {
    commands: Sender<Command>,
    snapshots: Option<Receiver<StateSnapshot>>,
    event_log: Option<Receiver<String>>,
    worker: Option<JoinHandle<()>>,
}

impl Engine {
    /// Returns a cloneable command handle for this engine.
    pub fn handle(&self) -> EngineHandle {
        EngineHandle {
            commands: self.commands.clone(),
        }
    }

    /// Starts the worker thread with default options.
    pub fn start(config: Config) -> Result<Self, EngineError> {
        Self::start_with(config, EngineOptions::default())
    }

    /// Starts the worker thread and waits until the keyboard hook is installed.
    pub fn start_with(config: Config, options: EngineOptions) -> Result<Self, EngineError> {
        let (command_sender, command_receiver) = mpsc::channel();
        let (snapshot_sender, snapshot_receiver) = mpsc::channel();
        let (event_log_sender, event_log_receiver) = mpsc::channel();
        let (ready_sender, ready_receiver) = mpsc::sync_channel(1);

        let worker = thread::Builder::new()
            .name("mixer-engine-worker".to_owned())
            .spawn(move || {
                run_worker(
                    config,
                    options,
                    command_receiver,
                    snapshot_sender,
                    event_log_sender,
                    ready_sender,
                );
            })?;

        match ready_receiver.recv() {
            Ok(Ok(())) => Ok(Self {
                commands: command_sender,
                snapshots: Some(snapshot_receiver),
                event_log: Some(event_log_receiver),
                worker: Some(worker),
            }),
            Ok(Err(error)) => {
                let _ = worker.join();
                Err(error)
            }
            Err(_) => {
                let _ = worker.join();
                Err(EngineError::ThreadPanic)
            }
        }
    }

    /// Returns the channel on which state snapshots are delivered.
    pub fn snapshot_receiver(&self) -> &Receiver<StateSnapshot> {
        self.snapshots
            .as_ref()
            .expect("snapshot receiver has already been taken")
    }

    /// Takes the snapshot channel out of the engine so another thread can drain it.
    ///
    /// Returns `None` when the receiver was already taken. The engine keeps
    /// running; only snapshot delivery moves to the caller.
    pub fn take_snapshot_receiver(&mut self) -> Option<Receiver<StateSnapshot>> {
        self.snapshots.take()
    }

    /// Returns the channel on which one-line key-event diagnostics are delivered.
    pub fn event_log_receiver(&self) -> &Receiver<String> {
        self.event_log
            .as_ref()
            .expect("event log receiver has already been taken")
    }

    /// Takes the diagnostic channel out of the engine so a host can forward the
    /// lines into its own log. Returns `None` when the receiver was already taken.
    pub fn take_event_log_receiver(&mut self) -> Option<Receiver<String>> {
        self.event_log.take()
    }

    /// Sets the absolute level of a group without blocking the caller.
    pub fn set_group_level(&self, id: GroupId, level: f32) {
        self.send(Command::SetGroupLevel(id, level));
    }

    /// Sets the mute state of a group without blocking the caller.
    pub fn set_group_muted(&self, id: GroupId, muted: bool) {
        self.send(Command::SetGroupMuted(id, muted));
    }

    /// Selects the controlled group without blocking the caller.
    pub fn select_group(&self, id: GroupId) {
        self.send(Command::SelectGroup(id));
    }

    /// Rebuilds the mixer and key bindings without replacing the keyboard hook.
    pub fn reload(&self, config: Config) {
        self.send(Command::Reload(config));
    }

    /// Starts capturing the next key press.
    ///
    /// The returned receiver yields exactly one value: `Some(combo)` when a key
    /// was captured, or `None` when the capture was cancelled, timed out after
    /// 10 seconds, was replaced by a newer request, or the worker stopped.
    pub fn capture_key(&self) -> Receiver<Option<KeyCombo>> {
        let (sender, receiver) = mpsc::channel();
        let Err(error) = self.commands.send(Command::BeginCapture(sender)) else {
            return receiver;
        };
        eprintln!("mixer-engine: cannot send command because the worker thread has stopped");
        // The worker is already gone, so answer immediately instead of leaving
        // the caller waiting for a reply that can never arrive.
        if let Command::BeginCapture(sender) = error.0 {
            let _ = sender.send(None);
        }
        receiver
    }

    /// Cancels a pending [`Engine::capture_key`] request with `None`.
    pub fn cancel_capture(&self) {
        self.send(Command::CancelCapture);
    }

    /// Sends one command, reporting a stopped worker on stderr.
    fn send(&self, command: Command) {
        if self.commands.send(command).is_err() {
            eprintln!("mixer-engine: cannot send command because the worker thread has stopped");
        }
    }

    /// Stops the worker thread and waits for it to finish.
    pub fn stop(mut self) -> Result<(), EngineError> {
        self.shutdown()
    }

    fn shutdown(&mut self) -> Result<(), EngineError> {
        let _ = self.commands.send(Command::Stop);
        match self.worker.take() {
            Some(worker) => worker.join().map_err(|_| EngineError::ThreadPanic),
            None => Ok(()),
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        if let Err(error) = self.shutdown() {
            eprintln!("mixer-engine: {error}");
        }
    }
}

/// Runs on the engine worker thread until a stop command arrives.
fn run_worker(
    config: Config,
    options: EngineOptions,
    commands: Receiver<Command>,
    snapshots: Sender<StateSnapshot>,
    event_log: Sender<String>,
    ready: SyncSender<Result<(), EngineError>>,
) {
    let reason = match catch_unwind(AssertUnwindSafe(|| {
        run_worker_inner(config, options, commands, snapshots, &event_log, ready)
    })) {
        Ok(reason) => reason,
        Err(payload) => format!(
            "panicked outside the event loop: {}",
            panic_message(payload.as_ref())
        ),
    };

    // This is the last line the worker ever emits, so it must always explain
    // why the thread is going away.
    report_diagnostic(
        &event_log,
        &format!("mixer-engine: worker thread exiting: {reason}"),
    );
}

/// Owns the live hook and its event channel so it can be replaced in place.
///
/// A reinstall stops the old hook object (thread and hook handle) and starts a
/// fresh one with the same callback and bindings. The receiver is swapped with
/// it, so the event loop always reads the current hook.
struct HookRuntime {
    hook: Option<KeyboardHook>,
    events: Receiver<KeyEvent>,
    /// Keeps the event channel connected while no hook is installed.
    _dead_sender: Option<Sender<KeyEvent>>,
    started_at: Instant,
}

impl HookRuntime {
    fn new(hook: Option<KeyboardHook>, events: Option<Receiver<KeyEvent>>) -> Self {
        let (dead_sender, dead_events) = mpsc::channel();
        Self {
            hook,
            events: events.unwrap_or(dead_events),
            _dead_sender: Some(dead_sender),
            started_at: Instant::now(),
        }
    }

    /// Reinstalls the hook, logging either the success line or the failure.
    ///
    /// On failure the engine keeps running with an uninstalled hook instead of
    /// ending the worker, mirroring the startup failure policy.
    fn reinstall(
        &mut self,
        reason: ReinstallReason,
        key_log: &Sender<String>,
        diag_sender: &Sender<KeyDiagnostic>,
        event_log: &Sender<String>,
    ) {
        let Some(old) = self.hook.take() else {
            return;
        };

        match old.restart() {
            Ok((hook, events)) => {
                // `restart` preserves the input policy; these sinks are not
                // part of that policy, so reattach them explicitly.
                hook.set_key_event_log(Some(key_log.clone()));
                hook.set_key_diagnostics(Some(diag_sender.clone()));
                self.hook = Some(hook);
                self.events = events;
                self._dead_sender = None;
                let _ = event_log.send(format!("hook reinstalled ({})", reason.label()));
            }
            Err(error) => {
                report_diagnostic(event_log, &format!("hook reinstall failed: {error}"));
                let (sender, receiver) = mpsc::channel();
                self.events = receiver;
                self._dead_sender = Some(sender);
            }
        }
        self.started_at = Instant::now();
    }
}

/// The fallible worker setup plus event loop. Returns a human-readable reason
/// for the thread ending.
fn run_worker_inner(
    config: Config,
    options: EngineOptions,
    commands: Receiver<Command>,
    snapshots: Sender<StateSnapshot>,
    event_log: &Sender<String>,
    ready: SyncSender<Result<(), EngineError>>,
) -> String {
    let com = match ComGuard::new() {
        Ok(com) => com,
        Err(error) => {
            let message = format!("COM initialization failed: {error}");
            let _ = ready.send(Err(EngineError::Com(error)));
            return message;
        }
    };

    let bindings = build_bindings(&config.keys, &config.groups);
    let (hook, events) = match KeyboardHook::start(bindings) {
        Ok((hook, events)) => (Some(hook), Some(events)),
        Err(error) => {
            // Keep the engine alive without a hook so the host can show a
            // clear warning instead of a generic startup failure.
            report_diagnostic(
                event_log,
                &format!("keyboard hook installation failed: {error}"),
            );
            (None, None)
        }
    };

    let mut health = if hook.is_some() {
        HookHealth::installed()
    } else {
        HookHealth::install_failed()
    };

    // With no hook there are no key events, but the loop must keep running and
    // polling its timers. The runtime keeps a live sender so its receiver never
    // enters the disconnected state.
    let mut runtime = HookRuntime::new(hook, events);

    if let Some(hook) = runtime.hook.as_ref() {
        // Hardware knobs are often delivered by vendor software as injected
        // keys, so accepting injected input is required to see them at all.
        hook.set_ignore_injected(false);
    }

    let trace = if options.trace_keys {
        runtime.hook.as_ref().map(|hook| {
            let (trace_sender, trace_receiver) = mpsc::channel();
            hook.set_trace(Some(trace_sender));
            trace_receiver
        })
    } else {
        None
    };

    // Always collect the first real key events for the application log.
    let (key_log_sender, key_log_receiver) = mpsc::channel();
    if let Some(hook) = runtime.hook.as_ref() {
        hook.set_key_event_log(Some(key_log_sender.clone()));
    }

    // Rich media/bound-key diagnostics are always collected; the engine thread
    // adds the foreground process name and applies the rate limit.
    let (diagnostic_sender, diagnostic_receiver) = mpsc::channel();
    if let Some(hook) = runtime.hook.as_ref() {
        hook.set_key_diagnostics(Some(diagnostic_sender.clone()));
    }

    let mut core = EngineCore::new(
        Mixer::new(config.groups, config.settings),
        WindowsAudio::new(),
    );

    // The volume keys are only ours while a non-empty group is controlled.
    if let Some(hook) = runtime.hook.as_ref() {
        hook.set_swallow_volume_keys(core.should_swallow_volume_keys());
    }
    core.set_hook_state(health.state());
    let _ = snapshots.send(core.snapshot_with(SnapshotCause::Startup));

    if ready.send(Ok(())).is_err() {
        return "the engine host disconnected during startup".to_string();
    }

    let reason = run_loop(
        &mut runtime,
        trace.as_ref(),
        &key_log_receiver,
        &key_log_sender,
        &diagnostic_receiver,
        &diagnostic_sender,
        &commands,
        &snapshots,
        event_log,
        &mut core,
        &mut health,
    );
    drain_trace(trace.as_ref(), event_log);

    // Keep the COM guard alive for the whole loop; dropping it first would
    // uninitialize COM while the hook and backend still exist.
    drop(com);
    reason
}

/// Why the worker event loop stopped.
enum RunStep {
    Continue,
    Stop(&'static str),
}

/// The worker's event loop.
#[allow(clippy::too_many_arguments)]
fn run_loop(
    runtime: &mut HookRuntime,
    trace: Option<&Receiver<String>>,
    key_log: &Receiver<String>,
    key_log_sender: &Sender<String>,
    diagnostics: &Receiver<KeyDiagnostic>,
    diagnostic_sender: &Sender<KeyDiagnostic>,
    commands: &Receiver<Command>,
    snapshots: &Sender<StateSnapshot>,
    event_log: &Sender<String>,
    core: &mut EngineCore<WindowsAudio>,
    health: &mut HookHealth,
) -> String {
    let started = Instant::now();
    // One gate for the whole loop: a self-heal reinstall replaces `health`
    // (re-arming its first probe) but must not re-arm probing the idle PC.
    let mut activity_gate = ActivityGate::default();
    let mut capture = CaptureState::default();
    let mut last_probe_seen = runtime
        .hook
        .as_ref()
        .map_or(0, KeyboardHook::probe_seen_count);
    let mut last_hook_state = health.state();
    let mut rate_limiter = RateLimiter::default();
    let mut lag_reporter = LagReporter::default();

    loop {
        let now_ms = elapsed_ms(started);

        // One caught iteration covers both event handling and the timer tick.
        // A panic is reported and the loop keeps running: the engine must not
        // die because one event or one backend call went wrong.
        let step = catch_panic(|| -> RunStep {
            // Probe the hook continuously: one probe right after startup, then
            // once per interval while the app runs.
            if let Some(hook) = runtime.hook.as_ref() {
                let seen = hook.probe_seen_count();
                if seen > last_probe_seen {
                    last_probe_seen = seen;
                    health.probe_seen();
                } else {
                    health.check_timeout(now_ms);
                    // The callback may have run between the counter read and
                    // the timeout check. Re-check once before trusting a
                    // "not receiving" verdict.
                    if health.state() == HookState::NotReceiving {
                        let late = hook.probe_seen_count();
                        if late > last_probe_seen {
                            last_probe_seen = late;
                            health.probe_seen();
                        }
                    }
                }

                if health.probe_due(now_ms) {
                    // GetLastInputInfo is read only when a probe is otherwise
                    // due. The injected probe itself is not real activity, so
                    // its own tick is recorded right after SendInput and never
                    // counts as the user returning.
                    let allowed = activity_gate.allows_probe(last_input_tick());
                    if let Some(transition) = activity_gate.take_transition() {
                        let _ = event_log.send(transition.message().to_string());
                    }
                    if allowed {
                        if send_probe() {
                            activity_gate.note_probe_sent(current_tick());
                            health.begin_probe(now_ms);
                        } else {
                            // Injection itself was refused. That says nothing
                            // about the hook, so stay Unknown instead of
                            // warning.
                            health.probe_send_failed(now_ms);
                        }
                    }
                }
            }

            core.set_hook_state(health.state());
            if health.state() != last_hook_state {
                last_hook_state = health.state();
                report_hook_state(event_log, last_hook_state);
                send_snapshot(core, health, snapshots, SnapshotCause::Health, now_ms);
            }

            // The capture deadline is measured on this loop, so it is checked
            // once per poll even when no key is ever pressed.
            if capture.expire(now_ms) {
                if let Some(hook) = runtime.hook.as_ref() {
                    hook.cancel_capture();
                }
                let _ = event_log.send("capture: timed out".to_string());
            }

            let received = runtime.events.recv_timeout(POLL_INTERVAL);
            match received {
                Ok(event) => {
                    health.on_real_key(now_ms);
                    let event_text = format!("{event:?}");
                    if capture.is_pending() {
                        // While a capture is pending the engine must not act
                        // on any other key event. Stale events that were
                        // queued before the capture started are dropped too.
                        if let KeyEvent::Captured(combo) = event {
                            capture.complete(combo);
                            // The hook already stopped capturing when it sent
                            // the event; cancel again so its state is explicit.
                            if let Some(hook) = runtime.hook.as_ref() {
                                hook.cancel_capture();
                            }
                        }
                        let _ = event_log.send(format!("event={event_text} capture=pending"));
                    } else if let KeyEvent::Captured(_) = event {
                        // A stray capture event can arrive just after a cancel
                        // or timeout. The hook swallowed the key already, so
                        // just ignore it instead of treating it as a binding.
                        let _ = event_log.send(format!("event={event_text} capture=stale"));
                    } else {
                        let outcome = core.handle_event(event, now_ms);
                        set_swallow(runtime.hook.as_ref(), outcome.swallow_volume_keys);
                        let snapshot = snapshot_for(core, health, SnapshotCause::Key, now_ms);
                        let controlled = snapshot.group_name.as_deref().unwrap_or("<none>");
                        let _ = event_log.send(format!(
                            "event={event_text} controlled={controlled} swallow={}",
                            outcome.swallow_volume_keys
                        ));
                        let _ = snapshots.send(snapshot);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {
                    let outcome = core.tick(now_ms);
                    set_swallow(runtime.hook.as_ref(), outcome.swallow_volume_keys);
                    if outcome.changed {
                        send_snapshot(core, health, snapshots, SnapshotCause::Tick, now_ms);
                    }
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return RunStep::Stop("key event channel disconnected");
                }
            }

            // A real key event is itself proof that the hook is alive, so it
            // can move the state to Active even when no snapshot was sent from
            // the event branch (for example during a pending capture).
            if health.state() != last_hook_state {
                last_hook_state = health.state();
                report_hook_state(event_log, last_hook_state);
                send_snapshot(core, health, snapshots, SnapshotCause::Health, now_ms);
            }

            // Hook self-heal: a probe that timed out means the callback is not
            // receiving, and a very old hook is replaced even while it looks
            // healthy. Reinstall after the event branch so a real key that just
            // arrived can still prove a NotReceiving hook alive.
            if let Some(reason) = reinstall_reason(health.state(), elapsed_ms(runtime.started_at)) {
                runtime.reinstall(reason, key_log_sender, diagnostic_sender, event_log);
                *health = if runtime.hook.is_some() {
                    HookHealth::installed()
                } else {
                    HookHealth::install_failed()
                };
                last_hook_state = health.state();
                last_probe_seen = runtime
                    .hook
                    .as_ref()
                    .map_or(0, KeyboardHook::probe_seen_count);
                core.set_hook_state(health.state());
                report_hook_state(event_log, last_hook_state);
                send_snapshot(core, health, snapshots, SnapshotCause::Health, now_ms);
            }

            // Trace lines are produced by the hook callback, so drain them as
            // soon as the loop wakes instead of letting them go stale.
            drain_trace(trace, event_log);
            drain_key_log(key_log, event_log);
            diagnostics::drain(diagnostics, event_log, &mut rate_limiter, now_ms);

            // The hook callback accumulates the worst lag since the last
            // report. Read it here (never in the callback), rate-limit the
            // line, and clear the sample only after it has actually been
            // reported so a suppressed spike is not lost.
            if let Some(hook) = runtime.hook.as_ref() {
                let sample = hook.lag_sample();
                if let Some(line) = lag_reporter.report(sample.max_ms, sample.events, now_ms) {
                    hook.reset_lag();
                    let _ = event_log.send(line);
                }
            }

            loop {
                match commands.try_recv() {
                    Ok(Command::Reload(config)) => {
                        let bindings = build_bindings(&config.keys, &config.groups);
                        *core = EngineCore::new(
                            Mixer::new(config.groups, config.settings),
                            WindowsAudio::new(),
                        );
                        core.set_hook_state(health.state());
                        if let Some(hook) = runtime.hook.as_ref() {
                            hook.set_bindings(bindings);
                            hook.set_swallow_volume_keys(core.should_swallow_volume_keys());
                        }
                        send_snapshot(core, health, snapshots, SnapshotCause::Reload, now_ms);
                    }
                    Ok(Command::SetGroupLevel(id, level)) => {
                        let outcome = core.set_group_level(id, level);
                        set_swallow(runtime.hook.as_ref(), outcome.swallow_volume_keys);
                        send_snapshot(core, health, snapshots, SnapshotCause::Command, now_ms);
                    }
                    Ok(Command::SetGroupMuted(id, muted)) => {
                        let outcome = core.set_group_muted(id, muted);
                        set_swallow(runtime.hook.as_ref(), outcome.swallow_volume_keys);
                        send_snapshot(core, health, snapshots, SnapshotCause::Command, now_ms);
                    }
                    Ok(Command::SelectGroup(id)) => {
                        let outcome = core.select_group(id, now_ms);
                        set_swallow(runtime.hook.as_ref(), outcome.swallow_volume_keys);
                        send_snapshot(core, health, snapshots, SnapshotCause::Command, now_ms);
                    }
                    Ok(Command::InjectAction(action)) => {
                        // Deliberately identical to a hook-sourced Raise, Lower
                        // or Mute: same core logic, same snapshot cause.
                        let outcome = core.handle_event(action.key_event(), now_ms);
                        set_swallow(runtime.hook.as_ref(), outcome.swallow_volume_keys);
                        send_snapshot(core, health, snapshots, SnapshotCause::Key, now_ms);
                    }
                    Ok(Command::BeginCapture(sender)) => {
                        capture.begin(sender, now_ms);
                        if let Some(hook) = runtime.hook.as_ref() {
                            hook.begin_capture();
                        }
                        let _ = event_log.send("capture: started".to_string());
                    }
                    Ok(Command::CancelCapture) => {
                        let was_pending = capture.cancel();
                        if let Some(hook) = runtime.hook.as_ref() {
                            hook.cancel_capture();
                        }
                        if was_pending {
                            let _ = event_log.send("capture: cancelled".to_string());
                        }
                    }
                    Ok(Command::Stop) => return RunStep::Stop("stop requested"),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        return RunStep::Stop("command channel disconnected");
                    }
                }
            }

            RunStep::Continue
        });

        match step {
            Ok(RunStep::Continue) => {}
            Ok(RunStep::Stop(reason)) => return reason.to_string(),
            Err(message) => {
                // Report and CONTINUE. The loop must survive a bad event.
                report_diagnostic(
                    event_log,
                    &format!("mixer-engine: panic while handling event: {message}"),
                );
            }
        }
    }
}

/// Applies the swallow policy only while a hook actually exists.
fn set_swallow(hook: Option<&KeyboardHook>, on: bool) {
    if let Some(hook) = hook {
        hook.set_swallow_volume_keys(on);
    }
}

/// Builds a snapshot carrying the current hook health.
fn snapshot_for(
    core: &mut EngineCore<WindowsAudio>,
    health: &mut HookHealth,
    cause: SnapshotCause,
    now_ms: u64,
) -> StateSnapshot {
    // A snapshot request after a long quiet period is another cheap reason to
    // re-check the hook between the regular interval probes.
    health.note_snapshot_request(now_ms);
    core.set_hook_state(health.state());
    core.snapshot_with(cause)
}

/// Sends a snapshot carrying the current hook health.
fn send_snapshot(
    core: &mut EngineCore<WindowsAudio>,
    health: &mut HookHealth,
    snapshots: &Sender<StateSnapshot>,
    cause: SnapshotCause,
    now_ms: u64,
) {
    let _ = snapshots.send(snapshot_for(core, health, cause, now_ms));
}

/// Reports a hook-health transition to stderr and the engine log.
fn report_hook_state(event_log: &Sender<String>, state: HookState) {
    let message = format!("hook state: {}", state.label());
    match state {
        HookState::NotReceiving | HookState::InstallFailed => {
            report_diagnostic(event_log, &message);
        }
        HookState::Unknown | HookState::Active => {
            let _ = event_log.send(message);
        }
    }
}

/// Catches a panic and turns its payload into a readable message.
fn catch_panic<T>(f: impl FnOnce() -> T) -> Result<T, String> {
    catch_unwind(AssertUnwindSafe(f)).map_err(|payload| panic_message(payload.as_ref()))
}

/// Extracts a human-readable panic message from a caught payload.
fn panic_message(payload: &(dyn Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "<non-string panic payload>".to_string()
    }
}

/// Reports pending hook trace lines to stderr and the engine log channel.
fn drain_trace(trace: Option<&Receiver<String>>, event_log: &Sender<String>) {
    let Some(trace) = trace else {
        return;
    };
    while let Ok(line) = trace.try_recv() {
        eprintln!("key: {line}");
        let _ = event_log.send(format!("key: {line}"));
    }
}

/// Forwards the first real key events seen by the hook into the engine log.
fn drain_key_log(key_log: &Receiver<String>, event_log: &Sender<String>) {
    while let Ok(line) = key_log.try_recv() {
        let _ = event_log.send(line);
    }
}

/// Writes a diagnostic to stderr and to the engine's diagnostic channel so a
/// host that tees its output can persist it too.
fn report_diagnostic(event_log: &Sender<String>, message: &str) {
    eprintln!("{message}");
    let _ = event_log.send(message.to_string());
}

/// Converts an elapsed duration to the milliseconds expected by the mixer.
fn elapsed_ms(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// Builds hook bindings from the configured keys and each group's select key.
///
/// Invalid key strings are logged and skipped rather than failing the engine.
fn build_bindings(keys: &KeyBindings, groups: &[Group]) -> Bindings {
    let mut group_keys = Vec::new();
    for group in groups {
        let Some(text) = group.select_key.as_deref() else {
            continue;
        };
        match KeyCombo::parse(text) {
            Some(combo) => group_keys.push((group.id, combo)),
            None => {
                eprintln!(
                    "mixer-engine: ignoring invalid select key {text:?} for group {} ({})",
                    group.name, group.id
                );
            }
        }
    }

    Bindings {
        raise: parse_binding("raise", &keys.raise),
        lower: parse_binding("lower", &keys.lower),
        mute: parse_binding("mute", &keys.mute),
        group_keys,
    }
}

fn parse_binding(name: &str, text: &str) -> Option<KeyCombo> {
    match KeyCombo::parse(text) {
        Some(combo) => Some(combo),
        None => {
            eprintln!("mixer-engine: ignoring invalid {name} key {text:?}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(id: u32, name: &str, select_key: Option<&str>) -> Group {
        let mut group = Group::new(id, name);
        group.select_key = select_key.map(str::to_owned);
        group
    }

    fn keys() -> KeyBindings {
        KeyBindings {
            raise: "VolumeUp".to_string(),
            lower: "VolumeDown".to_string(),
            mute: "VolumeMute".to_string(),
        }
    }

    #[test]
    fn bindings_parse_volume_keys_and_group_select_keys() {
        let groups = vec![group(1, "Main", None), group(2, "Games", Some("Ctrl+F13"))];
        let bindings = build_bindings(&keys(), &groups);

        assert_eq!(bindings.raise, KeyCombo::parse("VolumeUp"));
        assert_eq!(bindings.lower, KeyCombo::parse("VolumeDown"));
        assert_eq!(bindings.mute, KeyCombo::parse("VolumeMute"));
        assert_eq!(
            bindings.group_keys,
            vec![(2, KeyCombo::parse("Ctrl+F13").expect("Ctrl+F13 parses"))]
        );
    }

    #[test]
    fn invalid_key_strings_are_ignored() {
        let invalid_keys = KeyBindings {
            raise: "NotAKey".to_string(),
            lower: "VolumeDown".to_string(),
            mute: "VolumeMute".to_string(),
        };
        let groups = vec![group(2, "Games", Some("Hyper+F13"))];

        let bindings = build_bindings(&invalid_keys, &groups);

        assert!(bindings.raise.is_none());
        assert_eq!(bindings.lower, KeyCombo::parse("VolumeDown"));
        assert!(bindings.group_keys.is_empty());
    }

    #[test]
    fn catch_panic_survives_a_panicking_closure() {
        let result: Result<(), String> = catch_panic(|| panic!("expected test panic"));

        assert_eq!(result.unwrap_err(), "expected test panic");
    }

    #[test]
    fn catch_panic_returns_normal_values() {
        assert_eq!(catch_panic(|| 42), Ok(42));
    }

    #[test]
    fn capture_key_returns_none_when_the_worker_is_gone() {
        // A stopped worker makes every command send fail. The capture API must
        // still deliver its one reply instead of leaving the caller hanging.
        let (commands, command_receiver) = mpsc::channel();
        drop(command_receiver);
        let (_snapshot_sender, snapshot_receiver) = mpsc::channel();
        let (_event_sender, event_receiver) = mpsc::channel();
        let engine = Engine {
            commands,
            snapshots: Some(snapshot_receiver),
            event_log: Some(event_receiver),
            worker: None,
        };

        assert_eq!(engine.capture_key().recv(), Ok(None));
    }
}
