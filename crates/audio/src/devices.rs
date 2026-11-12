//! Render-endpoint enumeration and per-device volume control.
//!
//! An "audio device" here is an active render endpoint of the system audio
//! stack, as exposed by the Windows multimedia device enumerator. Every public
//! operation re-enumerates devices from scratch, so endpoints that are plugged
//! in or removed after an earlier call are picked up automatically; this crate
//! deliberately installs no COM notification callbacks.

use windows::core::{GUID, HSTRING};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    eMultimedia, eRender, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToStringAlloc};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL, STGM_READ};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;

use crate::error::{AudioError, Result};

/// A single active render endpoint.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioDevice {
    /// Endpoint id (`IMMDevice::GetId`) of the device.
    pub id: String,
    /// Friendly name from `PKEY_Device_FriendlyName`, or the id when the
    /// property is unreadable.
    pub name: String,
    /// Master volume in the range `0.0..=1.0`.
    pub volume: f32,
    /// Whether the device is muted.
    pub muted: bool,
    /// Whether this is the default multimedia render endpoint.
    pub is_default: bool,
}

/// Lists all active render endpoints.
///
/// The caller must initialize COM on the calling thread first, for example
/// with [`crate::ComGuard`]. Devices are re-enumerated on each call, so
/// endpoints that were plugged in after a previous call are included. An
/// endpoint whose volume or mute state cannot be read is skipped.
pub fn list_devices() -> Result<Vec<AudioDevice>> {
    let enumerator = device_enumerator()?;

    // SAFETY: `enumerator` is a valid COM interface. Only active render
    // endpoints are requested.
    let devices = unsafe { enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)? };

    // SAFETY: `devices` is a valid COM interface.
    let device_count = unsafe { devices.GetCount()? };

    // The default endpoint is looked up once for the whole enumeration.
    let default_id = default_device_id(&enumerator);
    let mut result = Vec::with_capacity(device_count as usize);

    for device_index in 0..device_count {
        // SAFETY: `device_index` is in `0..device_count`, as reported by the
        // device collection.
        let device = match unsafe { devices.Item(device_index) } {
            Ok(device) => device,
            Err(_) => continue,
        };

        let id = match device_id_for(&device) {
            Ok(id) => id,
            Err(_) => continue,
        };

        let endpoint_volume = match endpoint_volume_for(&device) {
            Ok(endpoint_volume) => endpoint_volume,
            Err(_) => continue,
        };

        // SAFETY: `endpoint_volume` is a valid COM interface.
        let volume = match unsafe { endpoint_volume.GetMasterVolumeLevelScalar() } {
            Ok(volume) => volume,
            Err(_) => continue,
        };

        // SAFETY: `endpoint_volume` is a valid COM interface.
        let muted = match unsafe { endpoint_volume.GetMute() } {
            Ok(muted) => muted.as_bool(),
            Err(_) => continue,
        };

        let name = display_name(
            property_store_string(&device, &PKEY_Device_FriendlyName).as_deref(),
            &id,
        );
        let is_default = default_id.as_deref() == Some(id.as_str());

        result.push(AudioDevice {
            id,
            name,
            volume,
            muted,
            is_default,
        });
    }

    Ok(result)
}

/// Sets the master volume of the device with `device_id`.
///
/// The volume is clamped to `0.0..=1.0`. Returns `Ok(false)` when the device
/// no longer exists or is not active, for example because it was unplugged;
/// that is not an error. The caller must initialize COM first.
pub fn set_device_volume(device_id: &str, volume: f32) -> Result<bool> {
    let enumerator = device_enumerator()?;
    let Some(device) = active_device(&enumerator, device_id) else {
        return Ok(false);
    };

    let endpoint_volume = match endpoint_volume_for(&device) {
        Ok(endpoint_volume) => endpoint_volume,
        Err(_) => return Ok(false),
    };

    // SAFETY: `endpoint_volume` is a valid COM interface and the all-zero GUID
    // means "no event context".
    unsafe { endpoint_volume.SetMasterVolumeLevelScalar(volume.clamp(0.0, 1.0), &GUID::zeroed())? };

    Ok(true)
}

/// Mutes or unmutes the device with `device_id`.
///
/// Returns `Ok(false)` when the device no longer exists or is not active, for
/// example because it was unplugged; that is not an error. The caller must
/// initialize COM first.
pub fn set_device_mute(device_id: &str, muted: bool) -> Result<bool> {
    let enumerator = device_enumerator()?;
    let Some(device) = active_device(&enumerator, device_id) else {
        return Ok(false);
    };

    let endpoint_volume = match endpoint_volume_for(&device) {
        Ok(endpoint_volume) => endpoint_volume,
        Err(_) => return Ok(false),
    };

    // SAFETY: `endpoint_volume` is a valid COM interface and the all-zero GUID
    // means "no event context".
    unsafe { endpoint_volume.SetMute(muted, &GUID::zeroed())? };

    Ok(true)
}

/// Returns the master volume of the device with `device_id`, or `None` when
/// the device no longer exists or is not active.
///
/// The caller must initialize COM first.
pub fn get_device_volume(device_id: &str) -> Result<Option<f32>> {
    let enumerator = device_enumerator()?;
    let Some(device) = active_device(&enumerator, device_id) else {
        return Ok(None);
    };

    let endpoint_volume = match endpoint_volume_for(&device) {
        Ok(endpoint_volume) => endpoint_volume,
        Err(_) => return Ok(None),
    };

    // SAFETY: `endpoint_volume` is a valid COM interface.
    let volume = unsafe { endpoint_volume.GetMasterVolumeLevelScalar()? };

    Ok(Some(volume))
}

/// Returns whether the device with `device_id` is muted, or `None` when the
/// device no longer exists or is not active.
///
/// The caller must initialize COM first.
pub fn get_device_mute(device_id: &str) -> Result<Option<bool>> {
    let enumerator = device_enumerator()?;
    let Some(device) = active_device(&enumerator, device_id) else {
        return Ok(None);
    };

    let endpoint_volume = match endpoint_volume_for(&device) {
        Ok(endpoint_volume) => endpoint_volume,
        Err(_) => return Ok(None),
    };

    // SAFETY: `endpoint_volume` is a valid COM interface.
    let muted = unsafe { endpoint_volume.GetMute()? };

    Ok(Some(muted.as_bool()))
}

/// Creates the multimedia device enumerator.
fn device_enumerator() -> Result<IMMDeviceEnumerator> {
    // SAFETY: COM is initialized by the caller, and the CLSID/IID pair comes
    // from the windows crate bindings.
    let enumerator = unsafe {
        CoCreateInstance(
            &MMDeviceEnumerator,
            None::<&windows::core::IUnknown>,
            CLSCTX_ALL,
        )?
    };

    Ok(enumerator)
}

/// Returns the id of the default multimedia render endpoint, if there is one.
fn default_device_id(enumerator: &IMMDeviceEnumerator) -> Option<String> {
    // SAFETY: `enumerator` is a valid COM interface.
    let device = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia) }.ok()?;

    device_id_for(&device).ok()
}

/// Looks up `device_id` and returns it only when it is still an active
/// endpoint.
///
/// A missing device, a failed state query, or an inactive (unplugged) device
/// all yield `None` rather than an error: these are ordinary races for a
/// device that can disappear at any time.
fn active_device(enumerator: &IMMDeviceEnumerator, device_id: &str) -> Option<IMMDevice> {
    let device_id = HSTRING::from(device_id);

    // SAFETY: `enumerator` is a valid COM interface and `device_id` is a
    // null-terminated UTF-16 string.
    let device = unsafe { enumerator.GetDevice(&device_id) }.ok()?;

    // SAFETY: `device` is a valid COM interface.
    let state = unsafe { device.GetState() }.ok()?;

    (state == DEVICE_STATE_ACTIVE).then_some(device)
}

/// Activates the endpoint volume interface of `device`.
fn endpoint_volume_for(device: &IMMDevice) -> windows::core::Result<IAudioEndpointVolume> {
    // SAFETY: `device` is a valid COM interface; `IAudioEndpointVolume` is the
    // documented activation interface for an audio endpoint.
    unsafe { device.Activate(CLSCTX_ALL, None) }
}

/// Returns the endpoint id of `device`.
fn device_id_for(device: &IMMDevice) -> Result<String> {
    // SAFETY: `device` is a valid COM interface. On success `GetId` returns a
    // null-terminated string allocated with `CoTaskMemAlloc`.
    let raw_id = unsafe { device.GetId()? };

    if raw_id.is_null() {
        return Err(AudioError::Other("audio endpoint id is null".to_owned()));
    }

    // SAFETY: `raw_id` points to a null-terminated UTF-16 string allocated by
    // `GetId`.
    let result = unsafe { raw_id.to_string() };
    // SAFETY: `raw_id` was allocated with `CoTaskMemAlloc` by `GetId` and is
    // freed exactly once here, after it has been copied into a `String`.
    unsafe { CoTaskMemFree(Some(raw_id.0 as *const core::ffi::c_void)) };

    result.map_err(|error| AudioError::Other(error.to_string()))
}

/// Reads a string property from the device's property store.
fn property_store_string(device: &IMMDevice, key: &PROPERTYKEY) -> Option<String> {
    // SAFETY: `device` is a valid COM interface; `STGM_READ` requests read-only
    // access to its property store.
    let store: IPropertyStore = unsafe { device.OpenPropertyStore(STGM_READ) }.ok()?;

    // SAFETY: `store` is a valid COM interface and `key` is a valid property
    // key. The returned `PROPVARIANT` owns its value and is cleared below.
    let mut value = unsafe { store.GetValue(key) }.ok()?;

    // SAFETY: `value` is a valid `PROPVARIANT`. The allocated string is copied
    // below and freed explicitly.
    let raw_string = unsafe { PropVariantToStringAlloc(&value) }.ok();

    // SAFETY: `value` came from `IPropertyStore::GetValue` and has not been
    // cleared yet; this releases the string it holds exactly once.
    let _ = unsafe { PropVariantClear(&mut value) };

    let raw_string = raw_string?;
    if raw_string.is_null() {
        return None;
    }

    // SAFETY: `raw_string` points to a null-terminated UTF-16 string allocated
    // by `PropVariantToStringAlloc`.
    let result = unsafe { raw_string.to_string() }.ok();

    // SAFETY: `raw_string` is still allocated and is freed exactly once here,
    // after it has been copied into a `String`.
    unsafe { CoTaskMemFree(Some(raw_string.0 as *const core::ffi::c_void)) };

    result
}

/// Chooses the display name of a device, falling back to its id when the
/// friendly name is missing or blank.
fn display_name(friendly_name: Option<&str>, id: &str) -> String {
    friendly_name
        .filter(|name| !name.trim().is_empty())
        .map_or_else(|| id.to_owned(), str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::display_name;

    #[test]
    fn uses_friendly_name_when_present() {
        assert_eq!(
            display_name(Some("Speakers (Realtek)"), "endpoint-id"),
            "Speakers (Realtek)"
        );
    }

    #[test]
    fn falls_back_to_id_when_name_is_missing() {
        assert_eq!(display_name(None, "endpoint-id"), "endpoint-id");
    }

    #[test]
    fn falls_back_to_id_when_name_is_blank() {
        assert_eq!(display_name(Some("   "), "endpoint-id"), "endpoint-id");
    }
}
