//! Writes a contact sheet of tray icons for manual pixel inspection.
//!
//! Usage: `cargo run -p mixer-trayicon --example preview [output.png]`

use std::error::Error;
use std::fs::{create_dir_all, File};
use std::io::BufWriter;
use std::path::Path;

use mixer_trayicon::{render, IconSpec, RgbaImage, TaskbarTheme};

const SCALE: u32 = 6;
const GAP: u32 = 6;
const CELL: u32 = 32 * SCALE;
const SHEET_BACKGROUND: [u8; 4] = [0x40, 0x40, 0x40, 0xFF];
const DARK_BACKGROUND: [u8; 4] = [0x20, 0x20, 0x20, 0xFF];
const LIGHT_BACKGROUND: [u8; 4] = [0xF3, 0xF3, 0xF3, 0xFF];
const SIZES: [u32; 4] = [16, 20, 24, 32];
const ROWS: [(Option<u8>, bool); 6] = [
    (Some(0), false),
    (Some(5), false),
    (Some(49), false),
    (Some(100), false),
    (None, false),
    (Some(49), true),
];

fn main() -> Result<(), Box<dyn Error>> {
    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "target/screenshots/tray-preview.png".to_string());
    if let Some(parent) = Path::new(&path).parent() {
        if !parent.as_os_str().is_empty() {
            create_dir_all(parent)?;
        }
    }

    let columns = SIZES.len() * 2;
    let width = GAP + columns as u32 * (CELL + GAP);
    let height = GAP + ROWS.len() as u32 * (CELL + GAP);
    let mut sheet = RgbaImage {
        width,
        height,
        pixels: vec![0; width as usize * height as usize * 4],
    };
    fill(&mut sheet, 0, 0, width, height, SHEET_BACKGROUND);

    for (row_index, (percent, muted)) in ROWS.iter().enumerate() {
        for column in 0..columns {
            let dark = column < SIZES.len();
            let theme = if dark {
                TaskbarTheme::Dark
            } else {
                TaskbarTheme::Light
            };
            let size = SIZES[column % SIZES.len()];
            let spec = IconSpec {
                percent: *percent,
                label: "Main",
                muted: *muted,
                theme,
            };
            let icon = render(&spec, size);

            let cell_x = GAP + column as u32 * (CELL + GAP);
            let cell_y = GAP + row_index as u32 * (CELL + GAP);
            let background = if dark {
                DARK_BACKGROUND
            } else {
                LIGHT_BACKGROUND
            };
            fill(&mut sheet, cell_x, cell_y, CELL, CELL, background);
            let scaled_size = size * SCALE;
            blit_nearest(
                &icon,
                &mut sheet,
                cell_x + (CELL - scaled_size) / 2,
                cell_y + (CELL - scaled_size) / 2,
            );
        }
    }

    let file = File::create(&path)?;
    let writer = BufWriter::new(file);
    let mut encoder = png::Encoder::new(writer, sheet.width, sheet.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut png_writer = encoder.write_header()?;
    png_writer.write_image_data(&sheet.pixels)?;
    png_writer.finish()?;

    println!("wrote {path}");
    Ok(())
}

fn fill(target: &mut RgbaImage, x: u32, y: u32, width: u32, height: u32, color: [u8; 4]) {
    for py in y..y + height {
        for px in x..x + width {
            put_pixel(target, px, py, color);
        }
    }
}

fn blit_nearest(source: &RgbaImage, target: &mut RgbaImage, target_x: u32, target_y: u32) {
    for y in 0..source.height {
        for x in 0..source.width {
            let color = source.pixel(x, y);
            for dy in 0..SCALE {
                for dx in 0..SCALE {
                    blend_pixel(
                        target,
                        target_x + x * SCALE + dx,
                        target_y + y * SCALE + dy,
                        color,
                    );
                }
            }
        }
    }
}

/// Composites a straight-alpha source pixel over the opaque contact sheet.
fn blend_pixel(target: &mut RgbaImage, x: u32, y: u32, color: [u8; 4]) {
    if x >= target.width || y >= target.height || color[3] == 0 {
        return;
    }
    let index = ((y * target.width + x) * 4) as usize;
    if color[3] == 255 {
        target.pixels[index..index + 4].copy_from_slice(&color);
        return;
    }
    let alpha = u32::from(color[3]);
    let inverse = 255 - alpha;
    for (target_channel, source_channel) in
        target.pixels[index..index + 3].iter_mut().zip(&color[..3])
    {
        *target_channel =
            ((u32::from(*source_channel) * alpha + u32::from(*target_channel) * inverse + 127)
                / 255) as u8;
    }
    target.pixels[index + 3] = 255;
}

fn put_pixel(target: &mut RgbaImage, x: u32, y: u32, color: [u8; 4]) {
    if x >= target.width || y >= target.height {
        return;
    }
    let index = ((y * target.width + x) * 4) as usize;
    target.pixels[index..index + 4].copy_from_slice(&color);
}
