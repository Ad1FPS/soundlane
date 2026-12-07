//! Live level meters for the group cards and the app rows.
//!
//! While the main window is visible, a background thread polls WASAPI peaks
//! and a UI timer decays and distributes the readings into the `group-meters`
//! and `app-meters` models bound by the UI. While the window is hidden or
//! minimized no audio is polled at all; the timer then only watches the
//! visibility flag at a slow interval.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mixer_audio::{ComGuard, PeakMeter, PeakReading};
use mixer_core::Group;
use slint::{ComponentHandle, Model, ModelRc, Timer, TimerMode, VecModel};

use crate::log_warn;
use crate::state::AppState;
use crate::MainWindow;

/// Peak amplitude -> bar fill `0..=1` on a -60..0 dB scale.
pub fn peak_to_display(peak: f32) -> f32 {
    if peak.is_nan() || peak <= 0.001 {
        return 0.0;
    }
    ((20.0 * peak.log10() + 60.0) / 60.0).clamp(0.0, 1.0)
}

/// Maximum fill change per tick when a bar falls.
const FALL_PER_TICK: f32 = 0.06;

/// Rises instantly, falls by at most [`FALL_PER_TICK`] per tick.
pub fn decay(previous: f32, target: f32) -> f32 {
    if target >= previous {
        target
    } else {
        (previous - FALL_PER_TICK).max(target)
    }
}

/// Raw peak of a group: the maximum over its processes and its devices.
///
/// Processes are looked up by lowercase trimmed name, devices by exact id.
/// Returns `0.0` when no member matches.
pub fn group_peak(group: &Group, reading: &PeakReading) -> f32 {
    let mut peak: f32 = 0.0;
    for process in &group.processes {
        if let Some(value) = reading.apps.get(&process.trim().to_lowercase()) {
            peak = peak.max(*value);
        }
    }
    for device in &group.devices {
        if let Some(value) = reading.devices.get(device) {
            peak = peak.max(*value);
        }
    }
    peak
}

/// Raw peak per member of `group`, processes first then devices (the order
/// `viewmodel::build_rows` uses for the app rows). Missing members are `0.0`.
pub fn member_peaks(group: &Group, reading: &PeakReading) -> Vec<f32> {
    group
        .processes
        .iter()
        .map(|process| {
            reading
                .apps
                .get(&process.trim().to_lowercase())
                .copied()
                .unwrap_or(0.0)
        })
        .chain(
            group
                .devices
                .iter()
                .map(|device| reading.devices.get(device).copied().unwrap_or(0.0)),
        )
        .collect()
}

/// Poll interval of the meter worker thread.
const POLL_INTERVAL: Duration = Duration::from_millis(50);
/// UI timer interval while the window is visible and playing.
const TICK_FAST: Duration = Duration::from_millis(50);
/// UI timer interval while the window is hidden or minimized.
const TICK_IDLE: Duration = Duration::from_millis(500);

/// Background thread that polls WASAPI peaks into `latest`.
struct MeterWorker {
    stop: Arc<AtomicBool>,
    latest: Arc<Mutex<Option<PeakReading>>>,
}

impl MeterWorker {
    /// Spawns the worker thread. Returns `None` when the thread cannot be
    /// created; polling then simply never produces readings.
    fn start() -> Option<MeterWorker> {
        let stop = Arc::new(AtomicBool::new(false));
        let latest = Arc::new(Mutex::new(None));
        let worker_stop = Arc::clone(&stop);
        let worker_latest = Arc::clone(&latest);
        let spawned = std::thread::Builder::new()
            .name("soundlane-meters".into())
            .spawn(move || {
                let Ok(_com) = ComGuard::new() else {
                    return;
                };
                let mut meter = PeakMeter::new();
                let mut warned = false;
                while !worker_stop.load(Ordering::Relaxed) {
                    match meter.read() {
                        Ok(reading) => {
                            *worker_latest
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(reading);
                        }
                        Err(error) => {
                            // A broken audio stack would otherwise log every
                            // 50 ms; warn once and keep trying.
                            if !warned {
                                warned = true;
                                log_warn!("meter poll failed: {error}");
                            }
                        }
                    }
                    std::thread::sleep(POLL_INTERVAL);
                }
            });
        match spawned {
            Ok(_) => Some(MeterWorker { stop, latest }),
            Err(error) => {
                log_warn!("failed to start the meter worker: {error}");
                None
            }
        }
    }

    /// Flags the thread to stop. It is never joined, so the UI thread never
    /// blocks here.
    fn stop(self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    /// Clones the most recent reading, if any.
    fn latest(&self) -> Option<PeakReading> {
        self.latest
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

/// UI-thread state of the live meters.
struct MeterRuntime {
    ui: slint::Weak<MainWindow>,
    state: Rc<AppState>,
    worker: Option<MeterWorker>,
    /// Last displayed fill per group card (decayed, `0..=1`).
    group_values: Vec<f32>,
    /// Last displayed fill per row of the selected group (decayed, `0..=1`).
    app_values: Vec<f32>,
    group_model: Rc<VecModel<f32>>,
    app_model: Rc<VecModel<f32>>,
    /// Selected group index of the previous tick; `-1` means "none".
    last_selected: i32,
    /// Whether the timer currently runs at [`TICK_FAST`].
    fast: bool,
}

thread_local! {
    static METER_TIMER: Timer = Timer::default();
    static METER_RUNTIME: RefCell<Option<MeterRuntime>> = const { RefCell::new(None) };
}

/// Creates the meter runtime on the UI thread and attaches the two models to
/// the window. Nothing is polled until [`start`] is called.
pub fn install(ui: &MainWindow, state: Rc<AppState>) {
    let group_model = Rc::new(VecModel::from(Vec::<f32>::new()));
    let app_model = Rc::new(VecModel::from(Vec::<f32>::new()));
    ui.set_group_meters(ModelRc::from(group_model.clone()));
    ui.set_app_meters(ModelRc::from(app_model.clone()));
    METER_RUNTIME.with(|slot| {
        *slot.borrow_mut() = Some(MeterRuntime {
            ui: ui.as_weak(),
            state,
            worker: None,
            group_values: Vec::new(),
            app_values: Vec::new(),
            group_model,
            app_model,
            last_selected: -1,
            fast: false,
        });
    });
}

/// Starts meter polling while the window is shown.
///
/// No-op until [`install`] has run, and no-op while the timer already runs;
/// the tick itself moves the timer between the fast and idle intervals.
pub fn start() {
    METER_RUNTIME.with(|slot| {
        let mut guard = slot.borrow_mut();
        let Some(runtime) = guard.as_mut() else {
            return;
        };
        if METER_TIMER.with(Timer::running) {
            return;
        }
        if runtime.worker.is_none() {
            runtime.worker = MeterWorker::start();
        }
        runtime.fast = true;
    });
    METER_TIMER.with(|timer| {
        timer.start(TimerMode::Repeated, TICK_FAST, tick);
    });
}

/// Stops the timer and the worker and zeroes both models, so no stale bar
/// flashes on the next show. The worker is not joined.
pub fn stop() {
    METER_TIMER.with(Timer::stop);
    METER_RUNTIME.with(|slot| {
        let mut guard = slot.borrow_mut();
        let Some(runtime) = guard.as_mut() else {
            return;
        };
        if let Some(worker) = runtime.worker.take() {
            worker.stop();
        }
        runtime
            .group_model
            .set_vec(vec![0.0; runtime.group_values.len()]);
        runtime
            .app_model
            .set_vec(vec![0.0; runtime.app_values.len()]);
        runtime.group_values.clear();
        runtime.app_values.clear();
        runtime.fast = false;
    });
}

/// One UI timer tick: picks the fast or idle interval and pushes the meter
/// values into the two models.
fn tick() {
    // Upgrade the weak window reference outside the RefCell borrow.
    let ui = METER_RUNTIME.with(|slot| {
        slot.borrow()
            .as_ref()
            .and_then(|runtime| runtime.ui.upgrade())
    });
    let Some(ui) = ui else {
        // No runtime, or the window is gone for good: shut everything down.
        stop();
        return;
    };

    if !ui.window().is_visible() || ui.window().is_minimized() {
        // Hidden or minimized: stop the audio work and keep a slow
        // visibility watcher only when the timer still runs fast.
        let was_fast = METER_RUNTIME.with(|slot| {
            let mut guard = slot.borrow_mut();
            let Some(runtime) = guard.as_mut() else {
                return false;
            };
            if let Some(worker) = runtime.worker.take() {
                worker.stop();
            }
            runtime
                .group_model
                .set_vec(vec![0.0; runtime.group_values.len()]);
            runtime
                .app_model
                .set_vec(vec![0.0; runtime.app_values.len()]);
            runtime.group_values.clear();
            runtime.app_values.clear();
            let was_fast = runtime.fast;
            runtime.fast = false;
            was_fast
        });
        if was_fast {
            METER_TIMER.with(|timer| {
                timer.start(TimerMode::Repeated, TICK_IDLE, tick);
            });
        }
        return;
    }

    // Visible: make sure the worker exists and the timer runs fast again.
    let restart_fast = METER_RUNTIME.with(|slot| {
        let mut guard = slot.borrow_mut();
        let Some(runtime) = guard.as_mut() else {
            return false;
        };
        if runtime.worker.is_none() {
            runtime.worker = MeterWorker::start();
        }
        let restart_fast = !runtime.fast;
        runtime.fast = true;
        restart_fast
    });
    if restart_fast {
        METER_TIMER.with(|timer| {
            timer.start(TimerMode::Repeated, TICK_FAST, tick);
        });
    }

    // Clone the latest reading out of the worker; no reading means all zero.
    let reading = METER_RUNTIME
        .with(|slot| {
            slot.borrow()
                .as_ref()
                .and_then(|runtime| runtime.worker.as_ref())
                .and_then(MeterWorker::latest)
        })
        .unwrap_or_default();

    let selected = ui.get_selected_index();
    METER_RUNTIME.with(|slot| {
        let mut guard = slot.borrow_mut();
        let Some(runtime) = guard.as_mut() else {
            return;
        };

        let group_count = runtime.state.with_config(|config| config.groups.len());
        let selected_index = if group_count == 0 {
            None
        } else {
            Some(selected.clamp(0, group_count as i32 - 1))
        };

        let (group_targets, app_targets) = runtime.state.with_config(|config| {
            let group_targets: Vec<f32> = config
                .groups
                .iter()
                .map(|group| peak_to_display(group_peak(group, &reading)))
                .collect();
            let app_targets: Vec<f32> = selected_index
                .and_then(|index| config.groups.get(index as usize))
                .map(|group| {
                    member_peaks(group, &reading)
                        .into_iter()
                        .map(peak_to_display)
                        .collect()
                })
                .unwrap_or_default();
            (group_targets, app_targets)
        });

        // A group switch must not decay the app bars across two groups.
        let selected_value = selected_index.unwrap_or(-1);
        if runtime.last_selected != selected_value {
            runtime.app_values.clear();
        }
        runtime.last_selected = selected_value;

        runtime.group_values.resize(group_targets.len(), 0.0);
        runtime.app_values.resize(app_targets.len(), 0.0);
        for (value, target) in runtime.group_values.iter_mut().zip(group_targets.iter()) {
            *value = decay(*value, *target);
        }
        for (value, target) in runtime.app_values.iter_mut().zip(app_targets.iter()) {
            *value = decay(*value, *target);
        }

        push_values(&runtime.group_model, &runtime.group_values);
        push_values(&runtime.app_model, &runtime.app_values);
    });
}

/// Writes `values` into `model`, rebuilding it when the length changed and
/// otherwise updating only the entries that moved by more than 0.002, so
/// silent rows cause no redraws.
fn push_values(model: &Rc<VecModel<f32>>, values: &[f32]) {
    if model.row_count() != values.len() {
        model.set_vec(values.to_vec());
        return;
    }
    for (index, value) in values.iter().enumerate() {
        // The length check above guarantees the row exists; `unwrap_or` is
        // only a fallback for a concurrent structural change.
        let current = model.row_data(index).unwrap_or(0.0);
        if (current - value).abs() > 0.002 {
            model.set_row_data(index, *value);
        }
    }
}

#[cfg(test)]
mod tests {
    use mixer_core::Group;

    use super::*;

    fn group(id: u32, name: &str, processes: &[&str], devices: &[&str]) -> Group {
        let mut group = Group::new(id, name);
        for process in processes {
            assert!(group.add_process(process));
        }
        for device in devices {
            assert!(group.add_device(device));
        }
        group
    }

    fn reading() -> PeakReading {
        let mut reading = PeakReading::default();
        reading.apps.insert("brave.exe".to_string(), 0.5);
        reading.devices.insert("{dev-1}".to_string(), 0.25);
        reading
    }

    #[test]
    fn peak_to_display_maps_the_db_scale() {
        assert_eq!(peak_to_display(0.0), 0.0);
        assert_eq!(peak_to_display(0.001), 0.0);
        assert_eq!(peak_to_display(1.0), 1.0);
        assert!((peak_to_display(0.1) - 2.0 / 3.0).abs() < 1e-4);
        assert_eq!(peak_to_display(f32::NAN), 0.0);
        assert_eq!(peak_to_display(2.0), 1.0);
    }

    #[test]
    fn decay_rises_instantly_and_falls_by_one_step() {
        assert_eq!(decay(0.2, 0.7), 0.7);
        assert!((decay(0.5, 0.1) - 0.44).abs() < 1e-6);
        assert!((decay(0.5, 0.0) - 0.44).abs() < 1e-6);
        // Never below the target.
        assert_eq!(decay(0.5, 0.46), 0.46);
        assert_eq!(decay(0.0, 0.0), 0.0);
    }

    #[test]
    fn group_peak_takes_the_maximum_over_members() {
        let group = group(1, "Main", &["Brave.exe", "missing.exe"], &["{dev-1}"]);
        let reading = reading();
        assert!((group_peak(&group, &reading) - 0.5).abs() < 1e-6);
    }

    #[test]
    fn group_peak_is_zero_when_no_member_matches() {
        let reading = reading();
        assert_eq!(group_peak(&group(1, "Empty", &[], &[]), &reading), 0.0);
        assert_eq!(
            group_peak(&group(2, "Other", &["notepad.exe"], &["{dev-2}"]), &reading),
            0.0
        );
    }

    #[test]
    fn member_peaks_follow_build_rows_order_and_fall_back_to_zero() {
        let group = group(1, "Main", &["Brave.exe", "missing.exe"], &["{dev-1}"]);
        let reading = reading();
        let peaks = member_peaks(&group, &reading);
        assert_eq!(peaks.len(), 3);
        assert!((peaks[0] - 0.5).abs() < 1e-6);
        assert_eq!(peaks[1], 0.0);
        assert!((peaks[2] - 0.25).abs() < 1e-6);
    }
}
