//! Verifies a file against a base64 minisign signature using the release public key.
//! Usage: verify_file <file> <latest.json>   (reads windows-x86_64-msi signature)
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 3 {
        eprintln!("usage: verify_file <file> <latest.json>");
        return ExitCode::from(2);
    }
    let data = match std::fs::read(&args[1]) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("cannot read file: {e}");
            return ExitCode::from(2);
        }
    };
    let text = match std::fs::read_to_string(&args[2]) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("cannot read manifest: {e}");
            return ExitCode::from(2);
        }
    };
    let manifest = match mixer_updater::Manifest::parse(text.trim_start_matches('\u{feff}')) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("bad manifest: {e}");
            return ExitCode::from(2);
        }
    };
    let Some((platform, entry)) = manifest.select_platform() else {
        eprintln!("no platform entry");
        return ExitCode::from(2);
    };
    match mixer_updater::verify_signature(
        &data,
        &entry.signature,
        mixer_updater::UPDATER_PUBKEY_BASE64,
    ) {
        Ok(()) => {
            println!("signature OK for {platform} (version {})", manifest.version);
            ExitCode::SUCCESS
        }
        Err(e) => {
            println!("signature INVALID: {e}");
            ExitCode::from(1)
        }
    }
}
