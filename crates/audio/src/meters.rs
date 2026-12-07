//! Peak levels of everything currently playing.
//!
//! [`PeakMeter`] polls every active render endpoint for its own peak and the
//! peak of each audio session, so the UI can draw live level bars without
//! re-opening every process on every poll. The endpoint enumeration mirrors
//! [`crate::sessions`]; no COM notification callbacks are installed.

use std::collections::{HashMap, HashSet};

use windows::core::Interface;
use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::{
    eRender, IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator, MMDeviceEnumerator,
    DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};

use crate::error::Result;
use crate::sessions::{device_id_for, exe_name_for_pid};

/// Peak levels of everything currently playing, one poll.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PeakReading {
    /// Lowercase executable name -> highest session peak (0.0..=1.0) of that exe.
    pub apps: HashMap<String, f32>,
    /// Endpoint id -> endpoint peak (0.0..=1.0).
    pub devices: HashMap<String, f32>,
}

/// Reads session and endpoint peaks. Keeps a pid -> exe-name cache so polling
/// does not open every process on every call.
#[derive(Default)]
pub struct PeakMeter {
    /// Executable name per pid seen by the previous poll.
    exe_by_pid: HashMap<u32, String>,
}

impl PeakMeter {
    /// Creates an empty meter; the first [`PeakMeter::read`] fills the cache.
    pub fn new() -> Self {
        Self {
            exe_by_pid: HashMap::new(),
        }
    }

    /// One poll of all active render endpoints. COM must be initialised on the
    /// calling thread. Per-device / per-session failures are skipped.
    pub fn read(&mut self) -> Result<PeakReading> {
        let mut reading = PeakReading::default();
        let mut seen_pids: HashSet<u32> = HashSet::new();

        // SAFETY: COM is initialized by the caller, and the CLSID/IID pair
        // comes from the windows crate bindings.
        let device_enumerator: IMMDeviceEnumerator = unsafe {
            CoCreateInstance(
                &MMDeviceEnumerator,
                None::<&windows::core::IUnknown>,
                CLSCTX_ALL,
            )?
        };

        // SAFETY: `device_enumerator` is a valid COM interface. Only active
        // render endpoints are requested.
        let devices =
            unsafe { device_enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)? };

        // SAFETY: `devices` is a valid COM interface.
        let device_count = unsafe { devices.GetCount()? };

        for device_index in 0..device_count {
            // SAFETY: `device_index` is in `0..device_count`, as reported by
            // the device collection.
            let device = match unsafe { devices.Item(device_index) } {
                Ok(device) => device,
                Err(_) => continue,
            };

            let device_id = match device_id_for(&device) {
                Ok(device_id) => device_id,
                Err(_) => continue,
            };

            // The endpoint's own peak is optional: a device without meter
            // information still contributes its sessions below.
            // SAFETY: `device` is a valid COM interface; `Activate` returns
            // the meter interface for this endpoint.
            if let Ok(meter) =
                unsafe { device.Activate::<IAudioMeterInformation>(CLSCTX_ALL, None) }
            {
                // SAFETY: `meter` is a valid COM interface.
                if let Ok(peak) = unsafe { meter.GetPeakValue() } {
                    reading
                        .devices
                        .insert(device_id.clone(), peak.clamp(0.0, 1.0));
                }
            }

            // SAFETY: `device` is a valid COM interface; `Activate` returns
            // the session manager for this endpoint.
            let session_manager: IAudioSessionManager2 =
                match unsafe { device.Activate(CLSCTX_ALL, None) } {
                    Ok(session_manager) => session_manager,
                    Err(_) => continue,
                };

            // SAFETY: `session_manager` is a valid COM interface.
            let session_enumerator = match unsafe { session_manager.GetSessionEnumerator() } {
                Ok(session_enumerator) => session_enumerator,
                Err(_) => continue,
            };

            // SAFETY: `session_enumerator` is a valid COM interface.
            let session_count = match unsafe { session_enumerator.GetCount() } {
                Ok(session_count) => session_count,
                Err(_) => continue,
            };

            for session_index in 0..session_count {
                // SAFETY: `session_index` is in `0..session_count`, as reported
                // by the session enumerator.
                let control = match unsafe { session_enumerator.GetSession(session_index) } {
                    Ok(control) => control,
                    Err(_) => continue,
                };

                let control2: IAudioSessionControl2 = match control.cast() {
                    Ok(control2) => control2,
                    Err(_) => continue,
                };
                let meter: IAudioMeterInformation = match control.cast() {
                    Ok(meter) => meter,
                    Err(_) => continue,
                };

                // SAFETY: `control2` is a valid COM interface.
                let pid = match unsafe { control2.GetProcessId() } {
                    Ok(pid) => pid,
                    Err(_) => continue,
                };
                // PID 0 sessions are not backed by a user process.
                if pid == 0 {
                    continue;
                }
                seen_pids.insert(pid);

                // SAFETY: `meter` is a valid COM interface.
                let peak = match unsafe { meter.GetPeakValue() } {
                    Ok(peak) => peak.clamp(0.0, 1.0),
                    Err(_) => continue,
                };

                let exe_name = match self.exe_by_pid.get(&pid) {
                    Some(exe_name) => exe_name.clone(),
                    None => {
                        let exe_name = exe_name_for_pid(pid).to_lowercase();
                        self.exe_by_pid.insert(pid, exe_name.clone());
                        exe_name
                    }
                };
                if exe_name.is_empty() {
                    continue;
                }

                let entry = reading.apps.entry(exe_name).or_insert(0.0);
                *entry = entry.max(peak);
            }
        }

        // Drop cached names of processes that are gone since the last poll.
        self.exe_by_pid.retain(|pid, _| seen_pids.contains(pid));

        Ok(reading)
    }
}
