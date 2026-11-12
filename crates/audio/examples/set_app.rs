//! Changes the volume or mute state of every session owned by an executable.
//!
//! Usage: `set_app <exe> <0-100|mute|unmute>`.

use mixer_audio::{get_exe_mute, get_exe_volume, set_exe_mute, set_exe_volume, ComGuard, Result};

const USAGE: &str = "usage: set_app <exe> <0-100|mute|unmute>";

fn main() {
    if let Err(error) = run() {
        eprintln!("error: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 3 {
        bad_usage();
    }

    let _com = ComGuard::new()?;
    let exe = &args[1];

    match args[2].to_ascii_lowercase().as_str() {
        "mute" => {
            let changed = set_exe_mute(exe, true)?;
            println!("changed {changed} session(s)");
            match get_exe_mute(exe)? {
                Some(true) => println!("{exe} is muted"),
                Some(false) => println!("{exe} is not fully muted"),
                None => println!("{exe} has no audio session"),
            }
        }
        "unmute" => {
            let changed = set_exe_mute(exe, false)?;
            println!("changed {changed} session(s)");
            match get_exe_mute(exe)? {
                Some(true) => println!("{exe} is muted"),
                Some(false) => println!("{exe} is not muted"),
                None => println!("{exe} has no audio session"),
            }
        }
        value => {
            let Ok(percent) = value.parse::<f32>() else {
                bad_usage();
            };
            if !(0.0..=100.0).contains(&percent) {
                bad_usage();
            }

            let changed = set_exe_volume(exe, percent / 100.0)?;
            println!("changed {changed} session(s)");
            match get_exe_volume(exe)? {
                Some(volume) => println!("{exe} volume is {:.0}%", volume * 100.0),
                None => println!("{exe} has no audio session"),
            }
        }
    }

    Ok(())
}

/// Prints the usage message and exits with a failure code.
fn bad_usage() -> ! {
    eprintln!("{USAGE}");
    std::process::exit(1);
}
