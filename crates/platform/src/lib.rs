//! Windows platform integration for the sound mixer.
//!
//! This crate owns the Windows-specific pieces that are independent of audio:
//! per-user launch-at-logon registration through the registry, the
//! single-instance mutex guard, and application icon extraction and caching.

pub mod appcommand;
pub mod autostart;
pub mod chime;
mod error;
pub mod exe_path;
pub mod filedialog;
pub mod icons;
pub mod integrity;
pub mod overlay;
pub mod packaged_apps;
pub mod power;
pub mod raw_input;
pub mod single_instance;
pub mod system;
pub mod theme;
pub mod window_icon;

pub use appcommand::{
    decode_appcommand, AppCommand, AppCommandInterceptor, APPCOMMAND_VOLUME_DOWN,
    APPCOMMAND_VOLUME_MUTE, APPCOMMAND_VOLUME_UP, WM_APPCOMMAND,
};
pub use autostart::{build_command_line, is_autostart_enabled, remove_autostart, set_autostart};
pub use chime::{play_mute_chime, play_unmute_chime};
pub use error::{PlatformError, Result};
pub use exe_path::{find_exe_path, find_shortcut_icon, find_shortcut_icon_candidates};
pub use filedialog::pick_exe_file;
pub use icons::{
    cache_key, decode_png, default_icon_dir, encode_png, extract_icon, fallback_color,
    fallback_letter, IconCache, IconImage,
};
pub use integrity::{integrity_level, IntegrityLevel};
pub use overlay::{
    apply_overlay_window_style, foreground_window, primary_monitor_work_area, show_no_activate,
};
pub use packaged_apps::{find_packaged_app_icon, IconSource, IconSourceRoute};
pub use power::{
    boost_current_thread, disable_power_throttling, raise_process_priority, PowerResult,
};
pub use raw_input::{removal_entries, remove_raw_input_registrations, RawInputRemoval};
pub use single_instance::{acquire, signal_existing_instance, InstanceGuard, ShowListener};
pub use system::{attach_parent_console, foreground_process_name, small_icon_size};
pub use theme::{system_taskbar_uses_light_theme, system_uses_light_theme};
pub use window_icon::set_window_icon;

/// Returns the name of this crate.
pub fn crate_name() -> &'static str {
    "mixer-platform"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crate_name_is_mixer_platform() {
        assert_eq!(crate_name(), "mixer-platform");
    }
}
