//! Small command-line front end for the updater.
//!
//! Usage: `cargo run -p mixer-updater --example update_cli -- check 0.1.0`
//!
//! `RSM_UPDATE_URL` selects the manifest endpoint; otherwise the production
//! GitHub Releases URL is used. No installer is downloaded or launched.

use std::env;
use std::process::ExitCode;

use mixer_updater::check_latest;

fn main() -> ExitCode {
    let mut args = env::args().skip(1);
    let command = args.next();
    let current_version = args.next();

    match (command.as_deref(), current_version) {
        (Some("check"), Some(current_version)) => match check_latest(&current_version) {
            Ok(Some(info)) => {
                println!("Update available: {}", info.version);
                if let Some(notes) = info.notes.as_deref().filter(|notes| !notes.is_empty()) {
                    println!("Notes: {notes}");
                }
                println!("URL: {}", info.url);
                ExitCode::SUCCESS
            }
            Ok(None) => {
                println!("Up to date (current version {current_version}).");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("update check failed: {err}");
                ExitCode::FAILURE
            }
        },
        _ => {
            eprintln!("usage: update_cli check <current_version>");
            ExitCode::from(2)
        }
    }
}
