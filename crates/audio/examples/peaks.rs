//! Prints the live peak levels of the playing apps and devices a few times.

use std::time::Duration;

use mixer_audio::{ComGuard, PeakMeter, Result};

fn main() {
    if let Err(error) = run() {
        eprintln!("error: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let _com = ComGuard::new()?;
    let mut meter = PeakMeter::new();

    for poll in 0..30 {
        let reading = meter.read()?;

        let mut apps: Vec<(&String, &f32)> = reading
            .apps
            .iter()
            .filter(|(_, peak)| **peak > 0.0)
            .collect();
        apps.sort_by(|left, right| left.0.cmp(right.0));
        let mut devices: Vec<(&String, &f32)> = reading
            .devices
            .iter()
            .filter(|(_, peak)| **peak > 0.0)
            .collect();
        devices.sort_by(|left, right| left.0.cmp(right.0));

        println!(
            "poll {poll:02}  apps: {}  devices: {}",
            format_peaks(&apps),
            format_peaks(&devices)
        );
        std::thread::sleep(Duration::from_millis(100));
    }

    Ok(())
}

/// Formats `name=peak` pairs as one comma-separated line.
fn format_peaks(peaks: &[(&String, &f32)]) -> String {
    if peaks.is_empty() {
        return "-".to_string();
    }
    peaks
        .iter()
        .map(|(name, peak)| format!("{name}={peak:.2}"))
        .collect::<Vec<_>>()
        .join(", ")
}
