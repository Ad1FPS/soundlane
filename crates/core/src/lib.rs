//! Pure, platform-independent mixer logic.

pub mod config;
pub mod group;
pub mod mixer;
pub mod settings;
pub mod taper;

pub use config::{
    default_config_dir, default_config_path, Config, ConfigError, KeyBindings, LoadOutcome, Theme,
    UiSettings, CONFIG_VERSION,
};
pub use group::{Group, GroupId};
pub use mixer::{Effect, Mixer, Observed};
pub use settings::Settings;
pub use taper::{level_to_scalar, scalar_to_level};

/// Returns the name of this crate.
pub fn crate_name() -> &'static str {
    "mixer-core"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crate_name_is_mixer_core() {
        assert_eq!(crate_name(), "mixer-core");
    }
}
