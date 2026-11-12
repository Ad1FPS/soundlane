//! Launching a downloaded Windows installer.

use std::path::Path;
use std::process::Command;

use crate::error::{Error, Result};

/// Build the command used to run an installer.
///
/// MSI packages go through `msiexec.exe` in passive mode with no reboot.
/// Executables are launched directly with no extra arguments.
pub fn installer_command(path: &Path) -> (String, Vec<String>) {
    if is_msi(path) {
        (
            "msiexec.exe".to_string(),
            vec![
                "/i".to_string(),
                path.to_string_lossy().into_owned(),
                "/passive".to_string(),
                "/norestart".to_string(),
            ],
        )
    } else {
        (path.to_string_lossy().into_owned(), Vec::new())
    }
}

/// Start an installer without waiting for it to finish.
///
/// The caller is expected to exit the application after this returns so the
/// installer can replace the running executable.
pub fn launch_installer(path: &Path) -> Result<()> {
    let (program, args) = installer_command(path);
    let mut command = Command::new(program);
    command.args(args);

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;

        // CREATE_NO_WINDOW keeps console helpers hidden; DETACHED_PROCESS
        // prevents the installer from inheriting our console and lifetime.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        command.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
    }

    command.spawn().map(|_child| ()).map_err(Error::from)
}

fn is_msi(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("msi"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn msi_uses_msiexec_passive() {
        let (program, args) = installer_command(Path::new(r"C:\Updates\Sound Mixer.msi"));
        assert_eq!(program, "msiexec.exe");
        assert_eq!(
            args,
            vec![
                "/i".to_string(),
                r"C:\Updates\Sound Mixer.msi".to_string(),
                "/passive".to_string(),
                "/norestart".to_string(),
            ]
        );
    }

    #[test]
    fn msi_extension_is_case_insensitive() {
        let (program, _) = installer_command(Path::new(r"C:\Updates\SoundMixer.MSI"));
        assert_eq!(program, "msiexec.exe");
    }

    #[test]
    fn exe_launches_directly_without_args() {
        let (program, args) = installer_command(Path::new(r"C:\Updates\setup.exe"));
        assert_eq!(program, r"C:\Updates\setup.exe");
        assert!(args.is_empty());
    }
}
