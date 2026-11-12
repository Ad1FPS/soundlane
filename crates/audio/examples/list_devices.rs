//! Prints the active render devices, marking the default one.

use mixer_audio::{list_devices, ComGuard, Result};

fn main() {
    if let Err(error) = run() {
        eprintln!("error: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let _com = ComGuard::new()?;

    for device in list_devices()? {
        let marker = if device.is_default { "*" } else { " " };
        println!(
            "{} {} | {:.0}% | {} | {}",
            marker,
            device.name,
            device.volume * 100.0,
            device.muted,
            device.id
        );
    }

    Ok(())
}
