//! Extracts an executable's 48-pixel icon into a PNG file.
//!
//! Usage: `icon_dump <exe path> <out.png>`

use std::error::Error;
use std::fs;
use std::path::Path;
use std::process::ExitCode;

use mixer_platform::{encode_png, extract_icon};

fn main() -> ExitCode {
    let mut arguments = std::env::args_os().skip(1);
    let Some(exe_path) = arguments.next() else {
        print_usage();
        return ExitCode::from(2);
    };
    let Some(out_path) = arguments.next() else {
        print_usage();
        return ExitCode::from(2);
    };
    if arguments.next().is_some() {
        print_usage();
        return ExitCode::from(2);
    }

    match run(Path::new(&exe_path), Path::new(&out_path)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(exe_path: &Path, out_path: &Path) -> Result<(), Box<dyn Error>> {
    let image = extract_icon(exe_path, 48)?;
    let png = encode_png(&image);
    if png.is_empty() {
        return Err("could not encode the icon as PNG".into());
    }
    if let Some(parent) = out_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }
    fs::write(out_path, png)?;
    println!(
        "wrote {}x{} icon from {} to {}",
        image.width,
        image.height,
        exe_path.display(),
        out_path.display()
    );
    Ok(())
}

fn print_usage() {
    eprintln!("usage: icon_dump <exe path> <out.png>");
}
