//! Prints the audio sessions of the default render endpoint.

use mixer_audio::{list_sessions, ComGuard, Result};

fn main() {
    if let Err(error) = run() {
        eprintln!("error: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let _com = ComGuard::new()?;

    for session in list_sessions()? {
        println!(
            "{}  {}  {}  {:.0}%  {}",
            session.pid,
            session.exe_name,
            session.exe_path,
            session.volume * 100.0,
            session.muted
        );
    }

    Ok(())
}
