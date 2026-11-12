use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    slint_build::compile("ui/main.slint").expect("failed to compile the Slint UI");
    embed_windows_resources();
}

/// Embeds the generated icon and version information in the Windows executable.
///
/// Resource compilation needs `rc.exe` from the Windows SDK. It is optional:
/// if the toolchain or SDK is missing, the build keeps working without the
/// resource and prints a cargo warning instead of failing.
fn embed_windows_resources() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let icon = manifest_dir.join("assets").join("icon.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    if !icon.is_file() {
        println!(
            "cargo:warning=application icon {} is missing; run `cargo run -p mixer-iconmaker`",
            icon.display()
        );
        return;
    }

    let profile_version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.1.1".to_owned());
    let version = version_quad(&profile_version);
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let rc_path = out_dir.join("soundlane-resources.rc");
    let rc = resource_script(&icon.to_string_lossy(), &version);
    if let Err(error) = fs::write(&rc_path, rc) {
        println!("cargo:warning=could not write the resource script: {error}");
        return;
    }

    match embed_resource::compile(&rc_path, embed_resource::NONE).manifest_optional() {
        Ok(()) => {}
        Err(error) => {
            println!(
                "cargo:warning=Windows icon/version resource not embedded \
                 (rc.exe unavailable or failed): {error}"
            );
        }
    }
}

/// Splits a crate version into the four numeric components used by VERSIONINFO.
fn version_quad(version: &str) -> [u16; 4] {
    let mut numbers = [0u16; 4];
    for (slot, part) in numbers.iter_mut().zip(version.split('.')) {
        let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
        *slot = digits.parse().unwrap_or(0);
    }
    numbers
}

/// Builds the minimal resource script: icon resource 1 plus VERSIONINFO.
///
/// The icon is deliberately a numeric resource id (`1 ICON`), not a named one,
/// because `platform::window_icon` loads `MAKEINTRESOURCEW(1)`. The first icon
/// group in the executable is also the one Explorer shows for the exe.
fn resource_script(icon_path: &str, version: &[u16; 4]) -> String {
    let escaped_icon = icon_path.replace('\\', "\\\\");
    let [major, minor, patch, build] = *version;
    format!(
        "1 ICON \"{escaped_icon}\"\n\
         1 VERSIONINFO\n\
         FILEVERSION {major},{minor},{patch},{build}\n\
         PRODUCTVERSION {major},{minor},{patch},{build}\n\
         FILEFLAGSMASK 0x3fL\n\
         FILEFLAGS 0x0L\n\
         FILEOS 0x40004L\n\
         FILETYPE 0x1L\n\
         FILESUBTYPE 0x0L\n\
         BEGIN\n\
         \x20\x20BLOCK \"StringFileInfo\"\n\
         \x20\x20BEGIN\n\
         \x20\x20\x20\x20BLOCK \"040904b0\"\n\
         \x20\x20\x20\x20BEGIN\n\
         \x20\x20\x20\x20\x20\x20VALUE \"ProductName\", \"Soundlane\"\n\
         \x20\x20\x20\x20\x20\x20VALUE \"FileDescription\", \"Per-group volume control for the keyboard knob\"\n\
         \x20\x20\x20\x20\x20\x20VALUE \"CompanyName\", \"Ad1FPS\"\n\
         \x20\x20\x20\x20\x20\x20VALUE \"InternalName\", \"soundlane.exe\"\n\
         \x20\x20\x20\x20\x20\x20VALUE \"OriginalFilename\", \"soundlane.exe\"\n\
         \x20\x20\x20\x20\x20\x20VALUE \"LegalCopyright\", \"Ad1FPS\"\n\
         \x20\x20\x20\x20\x20\x20VALUE \"FileVersion\", \"{major}.{minor}.{patch}.{build}\"\n\
         \x20\x20\x20\x20\x20\x20VALUE \"ProductVersion\", \"{major}.{minor}.{patch}.{build}\"\n\
         \x20\x20\x20\x20END\n\
         \x20\x20END\n\
         \x20\x20BLOCK \"VarFileInfo\"\n\
         \x20\x20BEGIN\n\
         \x20\x20\x20\x20VALUE \"Translation\", 0x409, 1200\n\
         \x20\x20END\n\
         END\n"
    )
}
