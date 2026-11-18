//! Low-level Windows keyboard hook.
//!
//! A [`KeyboardHook`] installs a `WH_KEYBOARD_LL` hook on a dedicated thread
//! with a message pump. The hook callback only reads atomics and shared state;
//! it never blocks and never unwinds across the FFI boundary.

use std::any::Any;
use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::{self, JoinHandle};

use thiserror::Error;
use windows::core::Error as WindowsError;
use windows::Win32::Foundation::{GetLastError, HINSTANCE, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetLastInputInfo, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
    KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, LASTINPUTINFO, VIRTUAL_KEY, VK_CONTROL, VK_ESCAPE, VK_LWIN,
    VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetMessageW, PeekMessageW, PostThreadMessageW, SetWindowsHookExW,
    UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT, LLKHF_EXTENDED, LLKHF_INJECTED, MSG, PM_NOREMOVE,
    WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

use crate::key::KeyCombo;

/// An event produced by the keyboard hook.
#[derive(Debug, Clone, PartialEq)]
pub enum KeyEvent {
    /// The configured "raise volume" key was pressed.
    Raise,
    /// The configured "lower volume" key was pressed.
    Lower,
    /// The configured "mute" key was pressed.
    Mute,
    /// The group bound to this id should be selected.
    SelectGroup(u32),
    /// The UI captured a key combination for rebinding.
    Captured(KeyCombo),
}

/// What the hook did with one interesting key event, for diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyAction {
    /// The hook swallowed the key.
    Swallowed,
    /// The key reached the foreground application.
    Passed,
    /// The key was passed because the bindings lock was busy.
    PassedLockBusy,
    /// The key was passed because injected input is currently ignored.
    Ignored,
}

/// Modifier keys held when the hook saw a key event.
///
/// This is a plain snapshot: the hook reads it with `GetAsyncKeyState`, which
/// can report stale modifiers after a game or Alt+Tab, so it is diagnostic
/// information rather than proof of what the player is holding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HeldModifiers {
    /// Whether Ctrl was reported as down.
    pub ctrl: bool,
    /// Whether Alt was reported as down.
    pub alt: bool,
    /// Whether Shift was reported as down.
    pub shift: bool,
    /// Whether either Windows key was reported as down.
    pub win: bool,
}

impl HeldModifiers {
    /// Formats the held modifiers as `c`, `a`, `s`, and `w` letters.
    ///
    /// Returns `-` when no modifier was reported as down.
    pub fn letters(self) -> String {
        let mut letters = String::with_capacity(4);
        if self.ctrl {
            letters.push('c');
        }
        if self.alt {
            letters.push('a');
        }
        if self.shift {
            letters.push('s');
        }
        if self.win {
            letters.push('w');
        }
        if letters.is_empty() {
            letters.push('-');
        }
        letters
    }
}

impl From<Mods> for HeldModifiers {
    fn from(mods: Mods) -> Self {
        Self {
            ctrl: mods.ctrl,
            alt: mods.alt,
            shift: mods.shift,
            win: mods.win,
        }
    }
}

/// One rich key event produced for the engine-thread diagnostics log.
///
/// The hook callback never reads the foreground window; it only captures these
/// cheap facts and the engine enriches and rate-limits them later.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyDiagnostic {
    /// Virtual-key code.
    pub vk: u32,
    /// Whether this is a key-down (as opposed to a key-up).
    pub down: bool,
    /// Whether Windows marked the event as injected.
    pub injected: bool,
    /// Modifier keys reported as held when the hook saw the event.
    pub mods: HeldModifiers,
    /// What the hook decided to do with it.
    pub action: KeyAction,
}

/// Maximum hook lag and number of volume/media events accumulated by a hook.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LagSample {
    /// Largest callback lag observed since the sample was last reset.
    pub max_ms: u32,
    /// Number of volume/media events measured since the sample was last reset.
    pub events: u64,
}

/// Computes a keyboard-event lag in milliseconds.
///
/// Both values are `GetTickCount`-style 32-bit millisecond counters that wrap
/// about every 49.7 days, so the subtraction wraps too. A "negative" difference
/// (an event timestamp in the future) is treated as zero lag rather than a
/// huge delay.
pub fn lag_ms(now: u32, event_time: u32) -> u32 {
    let elapsed = now.wrapping_sub(event_time);
    if elapsed > i32::MAX as u32 {
        0
    } else {
        elapsed
    }
}

/// Keys and key combinations the hook should react to.
#[derive(Debug, Clone, Default)]
pub struct Bindings {
    /// Key that raises the controlled group's volume.
    pub raise: Option<KeyCombo>,
    /// Key that lowers the controlled group's volume.
    pub lower: Option<KeyCombo>,
    /// Key that toggles the controlled group's mute state.
    pub mute: Option<KeyCombo>,
    /// Group-selection keys, as `(group id, combination)`.
    pub group_keys: Vec<(u32, KeyCombo)>,
}

/// Errors returned by the input crate.
#[derive(Debug, Error)]
pub enum InputError {
    /// A Windows API call failed.
    #[error(transparent)]
    Windows(#[from] WindowsError),

    /// A hook is already running in this process.
    #[error("a keyboard hook is already running")]
    AlreadyRunning,

    /// The hook thread could not be started.
    #[error("failed to spawn the keyboard hook thread: {0}")]
    Thread(#[from] std::io::Error),

    /// The hook thread exited before reporting whether installation succeeded.
    #[error("the keyboard hook thread exited during installation")]
    InstallChannelClosed,
}

/// Convenience alias for results produced by the input crate.
pub type Result<T> = std::result::Result<T, InputError>;

/// Unassigned virtual key used only for the hook health probe (VK_F24).
pub(crate) const PROBE_VK: u32 = 0x87;

/// Private `dwExtraInfo` value marking a probe injected by this process.
///
/// A real F24 press carries `dwExtraInfo == 0`, so binding decisions never
/// confuse the two. The value is deliberately ASCII ("RSMH") for debugging.
pub(crate) const PROBE_EXTRA_INFO: usize = 0x5253_4D48;

/// Number of real key-down events logged for diagnostics after startup.
const FIRST_KEY_EVENTS_LOGGED: u32 = 5;

/// Returns the tick of the most recent real user input, if Windows reports it.
///
/// This is the system idle timer (`GetLastInputInfo`). Injected input updates
/// it too, so callers must compare it against the tick recorded right after
/// their own injection; [`crate::health::ActivityGate`] does exactly that.
pub fn last_input_tick() -> Option<u32> {
    let mut info = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    // SAFETY: `info` is a valid, writable LASTINPUTINFO whose `cbSize` is set
    // as the API requires. On failure the structure is simply left unchanged.
    let ok = unsafe { GetLastInputInfo(&mut info) };
    ok.as_bool().then_some(info.dwTime)
}

/// Returns the current 32-bit `GetTickCount` millisecond tick.
///
/// The value wraps roughly every 49.7 days. Pair it with
/// [`crate::health::ActivityGate`], whose comparisons wrap the same way.
pub fn current_tick() -> u32 {
    // SAFETY: GetTickCount has no pointer arguments or other preconditions.
    unsafe { GetTickCount() }
}

/// Injects the harmless hook health probe: F24 down and up marked as ours.
///
/// Returns `false` when Windows refused the injection (for example because the
/// process is sandboxed); the caller must then leave the hook state `Unknown`.
pub fn send_probe() -> bool {
    let inputs = [probe_input(false), probe_input(true)];
    // SAFETY: `inputs` is a fully initialized array of keyboard INPUT values
    // and the size passed is that of one INPUT, as SendInput requires.
    let inserted = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
    inserted == inputs.len() as u32
}

/// Builds one probe key INPUT carrying the private marker.
fn probe_input(key_up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(PROBE_VK as u16),
                wScan: 0,
                dwFlags: if key_up {
                    KEYEVENTF_KEYUP
                } else {
                    KEYBD_EVENT_FLAGS(0)
                },
                time: 0,
                dwExtraInfo: PROBE_EXTRA_INFO,
            },
        },
    }
}

/// Modifier keys held at the time of a key press.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Mods {
    ctrl: bool,
    alt: bool,
    shift: bool,
    win: bool,
}

impl Mods {
    /// Reads the currently held modifiers.
    fn current() -> Self {
        Self {
            ctrl: key_is_down(VK_CONTROL.0),
            alt: key_is_down(VK_MENU.0),
            shift: key_is_down(VK_SHIFT.0),
            win: key_is_down(VK_LWIN.0) || key_is_down(VK_RWIN.0),
        }
    }
}

/// What the hook should do with one key-down event.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Decision {
    /// Event to report, if any.
    pub event: Option<KeyEvent>,
    /// Whether the key-down (and its matching key-up) must be swallowed.
    pub swallow: bool,
}

impl Decision {
    /// Nothing is reported and the key passes through.
    const PASS: Self = Self {
        event: None,
        swallow: false,
    };

    /// The key is swallowed and an event is reported.
    fn swallowed(event: KeyEvent) -> Self {
        Self {
            event: Some(event),
            swallow: true,
        }
    }

    /// The key is swallowed without an event (Escape cancelling capture).
    const SWALLOW_SILENTLY: Self = Self {
        event: None,
        swallow: true,
    };
}

fn key_is_down(vk: u16) -> bool {
    // SAFETY: GetAsyncKeyState has no pointer arguments or other preconditions.
    let state = unsafe { GetAsyncKeyState(i32::from(vk)) };
    (state as u16 & 0x8000) != 0
}

fn is_modifier_vk(vk: u32) -> bool {
    matches!(vk, 0x10 | 0x11 | 0x12 | 0x5B | 0x5C | 0xA0..=0xA5)
}

fn matches_binding(binding: Option<&KeyCombo>, vk: u32, mods: Mods) -> bool {
    binding.is_some_and(|combo| combo.matches(vk, mods.ctrl, mods.alt, mods.shift, mods.win))
}

/// Whether `binding` is a modifier-less volume binding for `vk`.
fn matches_volume_fallback(binding: Option<&KeyCombo>, vk: u32) -> bool {
    is_media_key(vk) && binding.is_some_and(|combo| combo.matches_without_modifiers(vk))
}

/// Returns the exact-modifier volume event for this key, if any.
fn exact_volume_event(bindings: &Bindings, vk: u32, mods: Mods) -> Option<KeyEvent> {
    if matches_binding(bindings.raise.as_ref(), vk, mods) {
        Some(KeyEvent::Raise)
    } else if matches_binding(bindings.lower.as_ref(), vk, mods) {
        Some(KeyEvent::Lower)
    } else if matches_binding(bindings.mute.as_ref(), vk, mods) {
        Some(KeyEvent::Mute)
    } else {
        None
    }
}

/// Returns the modifier-less volume event for this key, if any.
fn fallback_volume_event(bindings: &Bindings, vk: u32) -> Option<KeyEvent> {
    if matches_volume_fallback(bindings.raise.as_ref(), vk) {
        Some(KeyEvent::Raise)
    } else if matches_volume_fallback(bindings.lower.as_ref(), vk) {
        Some(KeyEvent::Lower)
    } else if matches_volume_fallback(bindings.mute.as_ref(), vk) {
        Some(KeyEvent::Mute)
    } else {
        None
    }
}

/// Decides what to do with a key-down event.
///
/// This is the whole hook policy in pure form: no Windows calls, no locks and
/// no channel sends, so it can be unit tested without real keyboard input.
///
/// Exact modifier matches always win, including group keys bound to
/// `Ctrl+VolumeUp`. Only after no exact binding matched does the volume
/// fallback apply: a modifier-less raise/lower/mute binding matches even when
/// `GetAsyncKeyState` reports Ctrl/Alt/Shift/Win as down. A fullscreen game or
/// Alt+Tab can leave those bits stuck, and without the fallback the knob's
/// volume key would pass to Windows and change the master volume instead of
/// the controlled group. The fallback deliberately excludes group keys,
/// non-media keys, and volume bindings that declare their own modifiers, so
/// their exact-match policy is unchanged.
fn decide(
    bindings: &Bindings,
    vk: u32,
    mods: Mods,
    flags_injected: bool,
    ignore_injected: bool,
    swallow_volume_keys: bool,
    capture: bool,
) -> Decision {
    if ignore_injected && flags_injected {
        return Decision::PASS;
    }

    if capture {
        // Capture wins over every binding: the pressed key is swallowed,
        // including a volume key. Rebinding Volume Up therefore never changes
        // the system volume while the UI is waiting for a key.
        //
        // Modifier presses are not candidates for capture and are not events.
        if is_modifier_vk(vk) {
            return Decision::PASS;
        }
        if vk == u32::from(VK_ESCAPE.0) {
            return Decision::SWALLOW_SILENTLY;
        }
        return Decision::swallowed(KeyEvent::Captured(KeyCombo {
            vk,
            ctrl: mods.ctrl,
            alt: mods.alt,
            shift: mods.shift,
            win: mods.win,
        }));
    }

    // Exact matches first, across every binding kind. This keeps a group key
    // such as `Ctrl+VolumeUp` above the plain VolumeUp fallback.
    if swallow_volume_keys {
        if let Some(event) = exact_volume_event(bindings, vk, mods) {
            return Decision::swallowed(event);
        }
    }

    for (group_id, combo) in &bindings.group_keys {
        if combo.matches(vk, mods.ctrl, mods.alt, mods.shift, mods.win) {
            return Decision::swallowed(KeyEvent::SelectGroup(*group_id));
        }
    }

    // Nothing matched exactly. The knob's injected volume keys may arrive while
    // stale modifiers are reported down, so let a modifier-less media binding
    // match anyway. See the doc comment above for the full reasoning.
    if swallow_volume_keys {
        if let Some(event) = fallback_volume_event(bindings, vk) {
            return Decision::swallowed(event);
        }
    }

    Decision::PASS
}

/// State shared between the public handle and the hook callback.
struct Shared {
    bindings: RwLock<Bindings>,
    sender: Sender<KeyEvent>,
    swallow_volume_keys: AtomicBool,
    ignore_injected: AtomicBool,
    capturing: AtomicBool,
    /// Whether [`Shared::trace`] currently holds a sink. This is checked on
    /// every key so tracing costs one relaxed load when it is off.
    trace_enabled: AtomicBool,
    trace: Mutex<Option<Sender<String>>>,
    /// Bit set of virtual-key codes whose key-down has been swallowed. The
    /// matching key-up must also be swallowed.
    swallowed: [AtomicU64; 4],
    /// Number of probes acknowledged by this hook.
    probes_seen: AtomicU64,
    /// Whether the first real key events have already been reported.
    first_key_events: AtomicU32,
    /// Sink for the first few real key events, used only for diagnostics.
    key_log: Mutex<Option<Sender<String>>>,
    /// Rich events for media/volume and bound keys, drained by the engine.
    diagnostics_enabled: AtomicBool,
    diagnostics: Mutex<Option<Sender<KeyDiagnostic>>>,
    /// Largest callback lag since the engine last reported it.
    lag_max_ms: AtomicU32,
    /// Volume/media events measured since the engine last reported the lag.
    lag_events: AtomicU64,
    thread_id: AtomicU32,
    hook: AtomicPtr<c_void>,
}

impl Shared {
    fn new(bindings: Bindings, sender: Sender<KeyEvent>) -> Self {
        Self {
            bindings: RwLock::new(bindings),
            sender,
            swallow_volume_keys: AtomicBool::new(false),
            ignore_injected: AtomicBool::new(false),
            capturing: AtomicBool::new(false),
            trace_enabled: AtomicBool::new(false),
            trace: Mutex::new(None),
            swallowed: [
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
            ],
            probes_seen: AtomicU64::new(0),
            first_key_events: AtomicU32::new(0),
            key_log: Mutex::new(None),
            diagnostics_enabled: AtomicBool::new(false),
            diagnostics: Mutex::new(None),
            lag_max_ms: AtomicU32::new(0),
            lag_events: AtomicU64::new(0),
            thread_id: AtomicU32::new(0),
            hook: AtomicPtr::new(ptr::null_mut()),
        }
    }

    fn mark_swallowed(&self, vk: u32) {
        if let Some(slot) = swallowed_slot(vk) {
            let bit = swallowed_bit(vk);
            self.swallowed[slot].fetch_or(bit, Ordering::AcqRel);
        }
    }

    fn take_swallowed(&self, vk: u32) -> bool {
        let Some(slot) = swallowed_slot(vk) else {
            return false;
        };
        let bit = swallowed_bit(vk);
        self.swallowed[slot].fetch_and(!bit, Ordering::AcqRel) & bit != 0
    }
}

fn swallowed_slot(vk: u32) -> Option<usize> {
    let slot = (vk / 64) as usize;
    (slot < 4).then_some(slot)
}

fn swallowed_bit(vk: u32) -> u64 {
    1u64 << (vk % 64)
}

/// The hook callback looks the shared state up through this pointer.
///
/// It is set before the hook is installed and cleared only after the hook
/// thread has been joined, so the callback can never observe a dangling
/// pointer for a live hook.
static STATE: AtomicPtr<Shared> = AtomicPtr::new(ptr::null_mut());

/// Enforces the one-live-hook-per-process rule.
static INSTANCE: AtomicBool = AtomicBool::new(false);

/// Set after the first panic in the hook callback, so a persistent fault does
/// not flood the console on every subsequent key press.
static PANIC_REPORTED: AtomicBool = AtomicBool::new(false);

/// Largest lag observed by any hook in this process, never reset.
///
/// `--diagnose` reads this after running the engine for a moment, so the
/// process-lifetime worst case stays observable even though the engine resets
/// its per-hook sample whenever it reports one.
static MAX_LAG_MS: AtomicU32 = AtomicU32::new(0);

/// Returns the largest hook lag observed since the process started.
pub fn max_lag_ms() -> u32 {
    MAX_LAG_MS.load(Ordering::Relaxed)
}

/// A running low-level keyboard hook.
pub struct KeyboardHook {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl KeyboardHook {
    /// Starts the hook thread and returns a receiver for its events.
    ///
    /// Installation is acknowledged by the hook thread, so an installation
    /// failure is returned here instead of leaving the caller waiting forever.
    pub fn start(bindings: Bindings) -> Result<(Self, Receiver<KeyEvent>)> {
        if INSTANCE
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(InputError::AlreadyRunning);
        }

        let (sender, receiver) = mpsc::channel();
        let shared = Arc::new(Shared::new(bindings, sender));
        let (install_sender, install_receiver) = mpsc::sync_channel(0);
        let thread_shared = Arc::clone(&shared);

        let thread = match thread::Builder::new()
            .name("mixer-input-hook".to_owned())
            .spawn(move || hook_thread(thread_shared, install_sender))
        {
            Ok(thread) => thread,
            Err(error) => {
                INSTANCE.store(false, Ordering::Release);
                return Err(error.into());
            }
        };

        match install_receiver.recv() {
            Ok(Ok(())) => Ok((
                Self {
                    shared,
                    thread: Some(thread),
                },
                receiver,
            )),
            Ok(Err(error)) => {
                let _ = thread.join();
                STATE.store(ptr::null_mut(), Ordering::Release);
                INSTANCE.store(false, Ordering::Release);
                Err(error.into())
            }
            Err(_) => {
                let _ = thread.join();
                STATE.store(ptr::null_mut(), Ordering::Release);
                INSTANCE.store(false, Ordering::Release);
                Err(InputError::InstallChannelClosed)
            }
        }
    }

    /// Replaces the bindings used for future key presses.
    pub fn set_bindings(&self, bindings: Bindings) {
        *self
            .shared
            .bindings
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = bindings;
    }

    /// Enables or disables swallowing of the raise/lower/mute keys.
    ///
    /// When enabled, matching key presses are both swallowed and reported.
    /// When disabled, they pass through to the system and are not reported.
    pub fn set_swallow_volume_keys(&self, on: bool) {
        self.shared.swallow_volume_keys.store(on, Ordering::Release);
    }

    /// Makes the next non-modifier key press get swallowed and reported as
    /// [`KeyEvent::Captured`]. Escape cancels capture without an event.
    pub fn begin_capture(&self) {
        self.shared.capturing.store(true, Ordering::Release);
    }

    /// Stops capturing without reporting an event.
    ///
    /// The capture state is otherwise only cleared by the key press that ends
    /// it. A cancelled or timed-out capture must clear it here as well,
    /// otherwise the next unrelated key would still be swallowed.
    pub fn cancel_capture(&self) {
        self.shared.capturing.store(false, Ordering::Release);
    }

    /// Selects whether injected keyboard events are ignored.
    ///
    /// Defaults to `false`: some keyboard drivers deliver knob presses as
    /// injected events, so ignoring them would hide real hardware. The health
    /// probe is recognised by its private `dwExtraInfo` marker instead, so it
    /// is never affected by this setting.
    pub fn set_ignore_injected(&self, on: bool) {
        self.shared.ignore_injected.store(on, Ordering::Release);
    }

    /// Sets or clears the diagnostic trace sink.
    ///
    /// When set, the hook sends one line for every key-down and key-up it sees:
    /// `vk=0x.. scan=0x.. flags=0x.. injected=.. extended=.. down=.. mods=..
    /// action=..`. The callback never blocks on the trace sink: if the slot is
    /// busy, that line is skipped. Tracing is off by default.
    pub fn set_trace(&self, sender: Option<Sender<String>>) {
        let enabled = sender.is_some();
        *self
            .shared
            .trace
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = sender;
        self.shared.trace_enabled.store(enabled, Ordering::Release);
    }

    /// Sets or clears the sink for the first five real key-down events.
    ///
    /// The lines contain only the virtual-key code, never translated text. The
    /// hook stops sending after five events, so this stays cheap for the whole
    /// session.
    pub fn set_key_event_log(&self, sender: Option<Sender<String>>) {
        *self
            .shared
            .key_log
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = sender;
    }

    /// Sets or clears the sink for rich media/bound-key diagnostics.
    ///
    /// The hook only sends an event when its virtual key is one of the volume
    /// keys or appears in the current bindings. Rate limiting happens on the
    /// engine thread, which also adds the foreground process name.
    pub fn set_key_diagnostics(&self, sender: Option<Sender<KeyDiagnostic>>) {
        let enabled = sender.is_some();
        *self
            .shared
            .diagnostics
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = sender;
        self.shared
            .diagnostics_enabled
            .store(enabled, Ordering::Release);
    }

    /// Uninstalls this hook and starts a fresh one with the same callback,
    /// bindings, and input policy.
    ///
    /// The new hook gets a new thread and hook handle. On failure the old hook
    /// is already gone, so the caller must keep running without one.
    pub fn restart(self) -> Result<(Self, Receiver<KeyEvent>)> {
        let bindings = self
            .shared
            .bindings
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let swallow = self.shared.swallow_volume_keys.load(Ordering::Acquire);
        let ignore_injected = self.shared.ignore_injected.load(Ordering::Acquire);
        let capturing = self.shared.capturing.load(Ordering::Acquire);

        drop(self);

        let (hook, receiver) = Self::start(bindings)?;
        hook.set_swallow_volume_keys(swallow);
        hook.set_ignore_injected(ignore_injected);
        if capturing {
            hook.begin_capture();
        }
        Ok((hook, receiver))
    }

    /// Number of health probes acknowledged by the hook callback so far.
    pub fn probe_seen_count(&self) -> u64 {
        self.shared.probes_seen.load(Ordering::Acquire)
    }

    /// Returns the callback lag accumulated since the last [`Self::reset_lag`].
    pub fn lag_sample(&self) -> LagSample {
        LagSample {
            max_ms: self.shared.lag_max_ms.load(Ordering::Acquire),
            events: self.shared.lag_events.load(Ordering::Acquire),
        }
    }

    /// Clears the lag sample after the engine has reported it.
    pub fn reset_lag(&self) {
        self.shared.lag_max_ms.store(0, Ordering::Release);
        self.shared.lag_events.store(0, Ordering::Release);
    }
}

impl Drop for KeyboardHook {
    fn drop(&mut self) {
        let thread_id = self.shared.thread_id.load(Ordering::Acquire);
        if thread_id != 0 {
            // SAFETY: PostThreadMessageW has no pointer arguments; a failure
            // only means the thread has already ended, which join handles.
            let _ = unsafe { PostThreadMessageW(thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
        }

        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }

        let hook = self.shared.hook.swap(ptr::null_mut(), Ordering::AcqRel);
        if !hook.is_null() {
            // SAFETY: `hook` is the handle returned by SetWindowsHookExW and
            // has not been used to unhook yet.
            let _ = unsafe { UnhookWindowsHookEx(HHOOK(hook)) };
        }

        if std::ptr::eq(STATE.load(Ordering::Acquire), Arc::as_ptr(&self.shared)) {
            STATE.store(ptr::null_mut(), Ordering::Release);
        }
        INSTANCE.store(false, Ordering::Release);
    }
}

/// Raises this hook thread above normal scheduling for the hook timeout.
///
/// The input crate deliberately does not depend on `mixer-platform`, so this is
/// the same three-line `SetThreadPriority` call the platform helper makes.
fn boost_hook_thread() {
    // SAFETY: GetCurrentThread returns a valid pseudo-handle for this thread
    // and SetThreadPriority accepts it. The call is best effort: failure keeps
    // the previous priority.
    let boosted =
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL).is_ok() };
    if !boosted {
        // SAFETY: GetLastError has no preconditions; it reads this thread's
        // last-error value.
        let code = unsafe { GetLastError() }.0;
        eprintln!("mixer-input: hook thread priority boost failed (code {code})");
    }
}

/// Installs the hook and runs its message loop. Runs on the dedicated thread.
fn hook_thread(
    shared: Arc<Shared>,
    install_sender: SyncSender<std::result::Result<(), WindowsError>>,
) {
    boost_hook_thread();

    STATE.store(Arc::as_ptr(&shared) as *mut Shared, Ordering::Release);

    // SAFETY: GetCurrentThreadId has no preconditions and cannot fail.
    let thread_id = unsafe { GetCurrentThreadId() };
    shared.thread_id.store(thread_id, Ordering::Release);

    // SAFETY: The hook procedure is a valid `extern "system"` function in this
    // process. The module handle belongs to this executable, which keeps the
    // procedure mapped for the lifetime of the hook.
    let module = unsafe { GetModuleHandleW(None) }
        .ok()
        .map(|module| HINSTANCE(module.0));
    let hook = match unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), module, 0) } {
        Ok(hook) => hook,
        Err(error) => {
            STATE.store(ptr::null_mut(), Ordering::Release);
            let _ = install_sender.send(Err(error));
            return;
        }
    };

    shared.hook.store(hook.0, Ordering::Release);

    // Force creation of this thread's message queue before reporting success,
    // so a caller that drops the handle immediately can post WM_QUIT.
    let mut message = MSG::default();
    // SAFETY: `message` is a valid MSG and the remaining arguments are valid
    // filter values for PeekMessageW.
    let _ = unsafe { PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE) };

    if install_sender.send(Ok(())).is_err() {
        // The caller disappeared before receiving the handle. Tear down what
        // we installed and stop instead of pumping messages forever.
        shared.hook.store(ptr::null_mut(), Ordering::Release);
        // SAFETY: `hook` was installed above and has not been unhooked yet.
        let _ = unsafe { UnhookWindowsHookEx(hook) };
        STATE.store(ptr::null_mut(), Ordering::Release);
        INSTANCE.store(false, Ordering::Release);
        return;
    }

    loop {
        // SAFETY: `message` is a valid, writable MSG structure.
        let result = unsafe { GetMessageW(&mut message, None, 0, 0) };
        if result.0 == 0 {
            // WM_QUIT: an explicit request to end the hook thread.
            break;
        }
        if result.0 == -1 {
            // A recoverable message-loop error must not kill the hook. Report
            // it and keep pumping; a short sleep avoids a tight spin if the
            // error persists.
            eprintln!(
                "mixer-input: keyboard hook message loop error: {}; continuing",
                std::io::Error::last_os_error()
            );
            thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}

/// Extracts a human-readable panic message from a caught payload.
fn panic_message(payload: &(dyn Any + Send)) -> &str {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("<non-string panic payload>")
}

/// Reports the first hook-callback panic without ever unwinding into Windows.
fn report_hook_panic(payload: &(dyn Any + Send)) {
    if PANIC_REPORTED.swap(true, Ordering::AcqRel) {
        return;
    }
    eprintln!(
        "mixer-input: panic in keyboard hook callback: {}",
        panic_message(payload)
    );
}

/// The low-level keyboard hook procedure.
///
/// This function is called on the hook thread. It must never unwind: the whole
/// body is wrapped in [`catch_unwind`], and any panic falls through to the next
/// hook instead of swallowing the key.
unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        if code < 0 {
            // SAFETY: The arguments are the ones Windows passed to this hook.
            return unsafe { CallNextHookEx(None, code, wparam, lparam) };
        }

        match handle_hook(wparam.0 as u32, lparam) {
            Some(result) => result,
            // SAFETY: The arguments are the ones Windows passed to this hook.
            None => unsafe { CallNextHookEx(None, code, wparam, lparam) },
        }
    }));

    match outcome {
        Ok(result) => result,
        Err(payload) => {
            report_hook_panic(payload.as_ref());
            // SAFETY: The arguments are the ones Windows passed to this hook.
            unsafe { CallNextHookEx(None, code, wparam, lparam) }
        }
    }
}

/// Formats held modifiers as their `c`, `a`, `s`, and `w` letters.
fn mods_letters(mods: Mods) -> String {
    HeldModifiers::from(mods).letters()
}

/// Describes what the hook did with a key-down.
fn decision_action(decision: &Decision) -> String {
    if !decision.swallow {
        "passed".to_string()
    } else if let Some(event) = &decision.event {
        format!("swallowed+{event:?}")
    } else {
        "swallowed".to_string()
    }
}

/// Sends one trace line if a sink is installed, skipping when the slot is busy.
///
/// The caller checks [`Shared::trace_enabled`] first, so tracing costs one
/// relaxed load per key while it is off.
fn send_trace(shared: &Shared, keyboard: &KBDLLHOOKSTRUCT, down: bool, mods: Mods, action: &str) {
    let line = format!(
        "vk=0x{:02X} scan=0x{:02X} flags=0x{:X} injected={} extended={} down={} mods={} action={action}",
        keyboard.vkCode,
        keyboard.scanCode,
        keyboard.flags.0,
        keyboard.flags.contains(LLKHF_INJECTED),
        keyboard.flags.contains(LLKHF_EXTENDED),
        down,
        mods_letters(mods),
    );

    let Ok(trace) = shared.trace.try_lock() else {
        return;
    };
    let Some(sender) = trace.as_ref() else {
        return;
    };
    let _ = sender.send(line);
}

/// Reports the first few real key-down events, without any translated text.
///
/// This makes a future "the hook saw nothing" report diagnosable: the log shows
/// whether the callback ran at all. The counter is checked without locking, and
/// only the first [`FIRST_KEY_EVENTS_LOGGED`] events take the mutex.
fn log_first_key_event(shared: &Shared, vk: u32) {
    if shared.first_key_events.load(Ordering::Relaxed) >= FIRST_KEY_EVENTS_LOGGED {
        return;
    }
    let seen = shared.first_key_events.fetch_add(1, Ordering::AcqRel);
    if seen >= FIRST_KEY_EVENTS_LOGGED {
        return;
    }
    let Ok(log) = shared.key_log.try_lock() else {
        return;
    };
    if let Some(sender) = log.as_ref() {
        let _ = sender.send(format!("key event vk=0x{vk:02X}"));
    }
}

/// Whether this virtual key is one of the media/volume keys.
fn is_media_key(vk: u32) -> bool {
    matches!(vk, 0xAD..=0xAF)
}

/// Records the callback lag of one volume/media key event.
///
/// Runs entirely on atomics so the hook callback never logs, locks, or blocks.
fn record_lag(shared: &Shared, keyboard: &KBDLLHOOKSTRUCT) {
    // SAFETY: GetTickCount has no pointer arguments or other preconditions.
    let now = unsafe { GetTickCount() };
    let lag = lag_ms(now, keyboard.time);
    shared.lag_max_ms.fetch_max(lag, Ordering::Relaxed);
    shared.lag_events.fetch_add(1, Ordering::Relaxed);
    MAX_LAG_MS.fetch_max(lag, Ordering::Relaxed);
}

/// Whether `vk` is a media key or one of the configured bindings.
fn is_diagnostic_key(bindings: &Bindings, vk: u32) -> bool {
    is_media_key(vk)
        || bindings.raise.as_ref().is_some_and(|combo| combo.vk == vk)
        || bindings.lower.as_ref().is_some_and(|combo| combo.vk == vk)
        || bindings.mute.as_ref().is_some_and(|combo| combo.vk == vk)
        || bindings.group_keys.iter().any(|(_, combo)| combo.vk == vk)
}

/// Sends one rich diagnostic event if the engine installed a sink.
fn send_diagnostic(shared: &Shared, diagnostic: KeyDiagnostic) {
    if !shared.diagnostics_enabled.load(Ordering::Relaxed) {
        return;
    }
    let Ok(diagnostics) = shared.diagnostics.try_lock() else {
        return;
    };
    if let Some(sender) = diagnostics.as_ref() {
        let _ = sender.send(diagnostic);
    }
}

/// Returns `Some(LRESULT(1))` to swallow the event, or `None` to pass it on.
fn handle_hook(message: u32, lparam: LPARAM) -> Option<LRESULT> {
    let is_key_down = message == WM_KEYDOWN || message == WM_SYSKEYDOWN;
    let is_key_up = message == WM_KEYUP || message == WM_SYSKEYUP;
    if !is_key_down && !is_key_up {
        return None;
    }

    let state = STATE.load(Ordering::Acquire);
    if state.is_null() {
        return None;
    }

    // SAFETY: STATE points to the Shared owned by the running KeyboardHook and
    // is only cleared after the hook thread has been joined.
    let shared = unsafe { &*state };

    // SAFETY: For WH_KEYBOARD_LL, lparam is a pointer to a KBDLLHOOKSTRUCT.
    let keyboard = unsafe { (lparam.0 as *const KBDLLHOOKSTRUCT).as_ref() }?;

    let vk = keyboard.vkCode;

    // Our own health probe: acknowledge it without producing any event and
    // swallow both halves so the unassigned F24 never reaches another app.
    if keyboard.dwExtraInfo == PROBE_EXTRA_INFO && vk == PROBE_VK {
        if is_key_down {
            shared.probes_seen.fetch_add(1, Ordering::Release);
        }
        return Some(LRESULT(1));
    }

    // The knob injects volume keys; measuring their callback lag shows whether
    // Windows is scheduling this thread late.
    if is_media_key(vk) {
        record_lag(shared, keyboard);
    }

    if is_key_down {
        log_first_key_event(shared, vk);
    }

    let mods = Mods::current();

    if is_key_up {
        // A swallowed key-down always consumes its matching key-up, even if
        // the injected-event policy changed in between, so the app never sees
        // a stray key-up.
        let swallowed = shared.take_swallowed(vk);
        if shared.trace_enabled.load(Ordering::Relaxed) {
            let action = if swallowed { "swallowed+Up" } else { "passed" };
            send_trace(shared, keyboard, false, mods, action);
        }
        if shared.diagnostics_enabled.load(Ordering::Relaxed) {
            if let Ok(bindings) = shared.bindings.try_read() {
                if is_diagnostic_key(&bindings, vk) {
                    send_diagnostic(
                        shared,
                        KeyDiagnostic {
                            vk,
                            down: false,
                            injected: keyboard.flags.contains(LLKHF_INJECTED),
                            mods: mods.into(),
                            action: if swallowed {
                                KeyAction::Swallowed
                            } else {
                                KeyAction::Passed
                            },
                        },
                    );
                }
            }
        }
        return swallowed.then_some(LRESULT(1));
    }

    // Never block the hook thread: if a writer is changing bindings, let the
    // key pass through untouched.
    let bindings = match shared.bindings.try_read() {
        Ok(bindings) => bindings,
        Err(_) => {
            if shared.trace_enabled.load(Ordering::Relaxed) {
                send_trace(shared, keyboard, true, mods, "passed");
            }
            if shared.diagnostics_enabled.load(Ordering::Relaxed) && is_media_key(vk) {
                send_diagnostic(
                    shared,
                    KeyDiagnostic {
                        vk,
                        down: true,
                        injected: keyboard.flags.contains(LLKHF_INJECTED),
                        mods: mods.into(),
                        action: KeyAction::PassedLockBusy,
                    },
                );
            }
            return None;
        }
    };
    let capturing = shared.capturing.load(Ordering::Acquire);
    let injected = keyboard.flags.contains(LLKHF_INJECTED);
    let ignore_injected = shared.ignore_injected.load(Ordering::Relaxed);

    let decision = decide(
        &bindings,
        vk,
        mods,
        injected,
        ignore_injected,
        shared.swallow_volume_keys.load(Ordering::Relaxed),
        capturing,
    );

    if capturing && decision.swallow {
        // The first non-modifier key press ends capture (Escape included).
        shared.capturing.store(false, Ordering::Release);
    }

    if shared.trace_enabled.load(Ordering::Relaxed) {
        let action = decision_action(&decision);
        send_trace(shared, keyboard, true, mods, &action);
    }

    if shared.diagnostics_enabled.load(Ordering::Relaxed) && is_diagnostic_key(&bindings, vk) {
        let action = if ignore_injected && injected {
            KeyAction::Ignored
        } else if decision.swallow {
            KeyAction::Swallowed
        } else {
            KeyAction::Passed
        };
        send_diagnostic(
            shared,
            KeyDiagnostic {
                vk,
                down: true,
                injected,
                mods: mods.into(),
                action,
            },
        );
    }

    if let Some(event) = decision.event {
        let _ = shared.sender.send(event);
    }

    if decision.swallow {
        shared.mark_swallowed(vk);
        Some(LRESULT(1))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::VK_F24;

    const NO_MODS: Mods = Mods {
        ctrl: false,
        alt: false,
        shift: false,
        win: false,
    };

    const CTRL: Mods = Mods {
        ctrl: true,
        alt: false,
        shift: false,
        win: false,
    };

    const ALT: Mods = Mods {
        ctrl: false,
        alt: true,
        shift: false,
        win: false,
    };

    const SHIFT: Mods = Mods {
        ctrl: false,
        alt: false,
        shift: true,
        win: false,
    };

    const WIN: Mods = Mods {
        ctrl: false,
        alt: false,
        shift: false,
        win: true,
    };

    const ALL_MODS: Mods = Mods {
        ctrl: true,
        alt: true,
        shift: true,
        win: true,
    };

    fn combo(text: &str) -> KeyCombo {
        KeyCombo::parse(text).unwrap_or_else(|| panic!("{text} should parse"))
    }

    fn bindings() -> Bindings {
        Bindings {
            raise: Some(combo("VolumeUp")),
            lower: Some(combo("VolumeDown")),
            mute: Some(combo("VolumeMute")),
            group_keys: vec![(7, combo("Ctrl+F16"))],
        }
    }

    #[test]
    fn volume_key_is_swallowed_and_emitted_only_when_enabled() {
        let on = decide(&bindings(), 0xAF, NO_MODS, false, true, true, false);
        assert_eq!(on, Decision::swallowed(KeyEvent::Raise));

        let lower = decide(&bindings(), 0xAE, NO_MODS, false, true, true, false);
        assert_eq!(lower, Decision::swallowed(KeyEvent::Lower));

        let mute = decide(&bindings(), 0xAD, NO_MODS, false, true, true, false);
        assert_eq!(mute, Decision::swallowed(KeyEvent::Mute));
    }

    #[test]
    fn volume_key_passes_through_silently_when_disabled() {
        for vk in [0xAF, 0xAE, 0xAD] {
            let decision = decide(&bindings(), vk, NO_MODS, false, true, false, false);
            assert_eq!(decision, Decision::PASS);
        }
    }

    #[test]
    fn group_key_is_always_swallowed_and_emitted() {
        for swallow_volume_keys in [false, true] {
            let decision = decide(
                &bindings(),
                0x7F, // F16
                CTRL,
                false,
                true,
                swallow_volume_keys,
                false,
            );
            assert_eq!(decision, Decision::swallowed(KeyEvent::SelectGroup(7)));
        }
    }

    #[test]
    fn injected_events_are_accepted_by_default() {
        let (sender, _receiver) = mpsc::channel();
        let shared = Shared::new(Bindings::default(), sender);
        assert!(!shared.ignore_injected.load(Ordering::Relaxed));
    }

    #[test]
    fn injected_events_are_ignored_when_flag_is_on() {
        let ignored = decide(&bindings(), 0xAF, NO_MODS, true, true, true, false);
        assert_eq!(ignored, Decision::PASS);

        let accepted = decide(&bindings(), 0xAF, NO_MODS, true, false, true, false);
        assert_eq!(accepted, Decision::swallowed(KeyEvent::Raise));
    }

    #[test]
    fn modifiers_must_match_exactly() {
        // Ctrl+F16 needs exactly Ctrl.
        assert_eq!(
            decide(&bindings(), 0x7F, CTRL, false, true, true, false),
            Decision::swallowed(KeyEvent::SelectGroup(7))
        );
        assert_eq!(
            decide(&bindings(), 0x7F, NO_MODS, false, true, true, false),
            Decision::PASS
        );
        let ctrl_alt = Mods {
            ctrl: true,
            alt: true,
            ..NO_MODS
        };
        assert_eq!(
            decide(&bindings(), 0x7F, ctrl_alt, false, true, true, false),
            Decision::PASS
        );
        let ctrl_win = Mods {
            ctrl: true,
            win: true,
            ..NO_MODS
        };
        assert_eq!(
            decide(&bindings(), 0x7F, ctrl_win, false, true, true, false),
            Decision::PASS
        );

        // F13 has no required modifiers, so holding Ctrl must not match it.
        let raise = Bindings {
            raise: Some(combo("F13")),
            ..Bindings::default()
        };
        assert_eq!(
            decide(&raise, 0x7C, CTRL, false, true, true, false),
            Decision::PASS
        );
    }

    #[test]
    fn volume_keys_fall_back_when_modifiers_look_held() {
        let cases = [
            (0xAF, KeyEvent::Raise),
            (0xAE, KeyEvent::Lower),
            (0xAD, KeyEvent::Mute),
        ];
        for mods in [CTRL, ALT, SHIFT, WIN, ALL_MODS] {
            for (vk, event) in &cases {
                assert_eq!(
                    decide(&bindings(), *vk, mods, false, true, true, false),
                    Decision::swallowed(event.clone()),
                    "vk 0x{vk:02X} with {mods:?}"
                );
            }
        }
    }

    #[test]
    fn exact_group_key_wins_over_the_volume_fallback() {
        let bindings = Bindings {
            raise: Some(combo("VolumeUp")),
            group_keys: vec![(7, combo("Ctrl+VolumeUp"))],
            ..Bindings::default()
        };
        assert_eq!(
            decide(&bindings, 0xAF, CTRL, false, true, true, false),
            Decision::swallowed(KeyEvent::SelectGroup(7))
        );
    }

    #[test]
    fn modified_volume_binding_never_uses_the_fallback() {
        let bindings = Bindings {
            raise: Some(combo("Ctrl+VolumeUp")),
            ..Bindings::default()
        };
        assert_eq!(
            decide(&bindings, 0xAF, NO_MODS, false, true, true, false),
            Decision::PASS,
            "a modifier-less VolumeUp must not trigger a Ctrl+VolumeUp binding"
        );
        assert_eq!(
            decide(&bindings, 0xAF, CTRL, false, true, true, false),
            Decision::swallowed(KeyEvent::Raise),
            "the exact modifier match still wins"
        );
    }

    #[test]
    fn volume_fallback_is_disabled_when_swallowing_is_off() {
        for vk in [0xAF, 0xAE, 0xAD] {
            assert_eq!(
                decide(&bindings(), vk, ALL_MODS, false, true, false, false),
                Decision::PASS,
                "vk 0x{vk:02X} must not be swallowed while swallowing is off"
            );
        }
    }

    #[test]
    fn held_modifiers_format_as_letters() {
        assert_eq!(HeldModifiers::default().letters(), "-");
        assert_eq!(HeldModifiers::from(SHIFT).letters(), "s");
        assert_eq!(HeldModifiers::from(ALL_MODS).letters(), "casw");
    }

    #[test]
    fn capture_takes_the_first_non_modifier_key() {
        let decision = decide(&bindings(), 0x83, NO_MODS, false, true, true, true);
        assert_eq!(
            decision,
            Decision::swallowed(KeyEvent::Captured(combo("F20")))
        );
    }

    #[test]
    fn capture_records_held_modifiers() {
        let all_mods = Mods {
            ctrl: true,
            alt: true,
            shift: true,
            win: true,
        };
        let decision = decide(&bindings(), 0x83, all_mods, false, true, true, true);
        assert_eq!(
            decision,
            Decision::swallowed(KeyEvent::Captured(combo("Ctrl+Alt+Shift+Win+F20")))
        );
    }

    #[test]
    fn capture_escape_cancels_without_an_event() {
        let decision = decide(&bindings(), 0x1B, NO_MODS, false, true, true, true);
        assert_eq!(decision, Decision::SWALLOW_SILENTLY);
    }

    #[test]
    fn capture_lets_modifier_keys_through() {
        for vk in [0x10, 0x11, 0x12, 0x5B, 0x5C, 0xA0, 0xA2, 0xA4] {
            let decision = decide(&bindings(), vk, NO_MODS, false, true, true, true);
            assert_eq!(decision, Decision::PASS, "vk 0x{vk:02X} is a modifier");
        }
    }

    #[test]
    fn capture_ignores_bound_keys_while_active() {
        // F13 is bound to raise but capture reports the raw combination.
        let raise = Bindings {
            raise: Some(combo("F13")),
            ..Bindings::default()
        };
        let decision = decide(&raise, 0x7C, NO_MODS, false, true, true, true);
        assert_eq!(
            decision,
            Decision::swallowed(KeyEvent::Captured(combo("F13")))
        );
    }

    #[test]
    fn injected_events_do_not_cancel_capture_when_ignored() {
        let decision = decide(&bindings(), 0x83, NO_MODS, true, true, true, true);
        assert_eq!(decision, Decision::PASS);
    }

    #[test]
    fn unbound_key_passes_through() {
        let decision = decide(&bindings(), 0x83, NO_MODS, false, true, true, false);
        assert_eq!(decision, Decision::PASS);

        let empty = Bindings::default();
        assert_eq!(
            decide(&empty, 0xAF, NO_MODS, false, true, true, false),
            Decision::PASS
        );
    }

    #[test]
    fn probe_pair_is_private_f24_down_and_up() {
        for key_up in [false, true] {
            let input = probe_input(key_up);
            assert_eq!(
                input.r#type, INPUT_KEYBOARD,
                "the probe must be a keyboard event"
            );
            // SAFETY: The union tag was just checked to be INPUT_KEYBOARD.
            let keyboard = unsafe { input.Anonymous.ki };
            assert_eq!(keyboard.wVk.0, PROBE_VK as u16);
            assert_eq!(keyboard.dwExtraInfo, PROBE_EXTRA_INFO);
            assert_eq!(
                keyboard.dwFlags.contains(KEYEVENTF_KEYUP),
                key_up,
                "the key-up half must carry KEYEVENTF_KEYUP"
            );
        }
    }

    #[test]
    fn probe_marker_cannot_be_mistaken_for_a_real_key() {
        assert_ne!(PROBE_EXTRA_INFO, 0);
        assert_eq!(PROBE_VK, u32::from(VK_F24.0));
    }

    #[test]
    fn lag_ms_is_zero_for_the_same_tick() {
        assert_eq!(lag_ms(0, 0), 0);
        assert_eq!(lag_ms(1_234_567, 1_234_567), 0);
    }

    #[test]
    fn lag_ms_measures_a_normal_delay() {
        assert_eq!(lag_ms(1_000, 900), 100);
        assert_eq!(lag_ms(60_000, 0), 60_000);
    }

    #[test]
    fn lag_ms_handles_the_32_bit_tick_wraparound() {
        let event_time = u32::MAX - 5;
        assert_eq!(lag_ms(10, event_time), 16);
        assert_eq!(lag_ms(0, u32::MAX), 1);
    }

    #[test]
    fn lag_ms_saturates_a_future_timestamp_to_zero() {
        assert_eq!(lag_ms(900, 1_000), 0);
        assert_eq!(lag_ms(0, u32::MAX / 2), 0);
    }

    #[test]
    fn only_the_first_five_real_key_events_are_logged() {
        let (sender, _events) = mpsc::channel();
        let shared = Shared::new(Bindings::default(), sender);
        let (log_sender, log_receiver) = mpsc::channel();
        *shared
            .key_log
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(log_sender);

        for vk in 0..8 {
            log_first_key_event(&shared, vk);
        }

        let lines: Vec<String> = log_receiver.try_iter().collect();
        assert_eq!(lines.len(), FIRST_KEY_EVENTS_LOGGED as usize);
        assert_eq!(lines[0], "key event vk=0x00");
        assert_eq!(lines[4], "key event vk=0x04");
    }
}
