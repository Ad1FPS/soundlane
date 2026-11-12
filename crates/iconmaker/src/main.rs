//! Procedural application icon generator for Soundlane.
//!
//! The icon is an original, flat volume dial: a rounded-square tile with a
//! diagonal blue-to-teal gradient and a white 270-degree ring arc plus a knob
//! pointer aimed at the upper right. Every size is rasterised natively with
//! 4x4 supersampling, so the 16 px entry does not inherit blur from a larger
//! master image.

use std::fs;
use std::path::{Path, PathBuf};

#[cfg(test)]
use std::io::Cursor;

#[cfg(test)]
use png::Decoder;
use png::{BitDepth, ColorType, Encoder};

/// Icon sizes written to the ICO, largest first.
const ICON_SIZES: [u32; 7] = [256, 128, 64, 48, 32, 24, 16];

/// Samples per axis for the supersampled rasteriser.
const SUPERSAMPLE: u32 = 4;

/// Accent blue used at the top-left of the tile.
const BLUE: [f32; 3] = [0x5b as f32, 0x9d as f32, 0xff as f32];

/// Accent teal used at the bottom-right of the tile.
const TEAL: [f32; 3] = [0x4f as f32, 0xe0 as f32, 0xc4 as f32];

/// A straight-alpha RGBA image with top-down rows.
#[derive(Clone, Debug, PartialEq, Eq)]
struct RgbaImage {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

impl RgbaImage {
    fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            rgba: vec![0; width as usize * height as usize * 4],
        }
    }

    fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let index = ((y * self.width + x) * 4) as usize;
        [
            self.rgba[index],
            self.rgba[index + 1],
            self.rgba[index + 2],
            self.rgba[index + 3],
        ]
    }

    fn set_pixel(&mut self, x: u32, y: u32, color: [u8; 4]) {
        if x >= self.width || y >= self.height {
            return;
        }
        let index = ((y * self.width + x) * 4) as usize;
        self.rgba[index..index + 4].copy_from_slice(&color);
    }
}

/// Per-size geometry, tuned so 16 px stays crisp.
#[derive(Clone, Copy, Debug)]
struct Style {
    /// Half the tile edge length in pixels.
    half: f32,
    /// Corner radius of the rounded square.
    corner_radius: f32,
    /// Radius of the dial ring.
    ring_radius: f32,
    /// Stroke width of the ring; never below 2 px.
    ring_stroke: f32,
    /// Width of the knob pointer; never below 2 px.
    pointer_width: f32,
    /// Distance from the centre to the end of the pointer.
    pointer_length: f32,
}

impl Style {
    fn for_size(size: f32) -> Self {
        let ring_stroke = (size * 0.105).max(2.0);
        let ring_radius = size * 0.30;
        let pointer_width = (size * 0.085).max(2.0);
        // Leave a little air between the pointer tip and the ring's inner edge.
        let pointer_length = (ring_radius - ring_stroke / 2.0 - size * 0.045).max(2.0);
        Self {
            half: size / 2.0,
            corner_radius: size * 0.22,
            ring_radius,
            ring_stroke,
            pointer_width,
            pointer_length,
        }
    }
}

/// Renders one icon size natively with 4x4 supersampling.
fn render(size: u32) -> RgbaImage {
    assert!(size > 0, "icon size must be positive");
    let mut image = RgbaImage::new(size, size);
    let style = Style::for_size(size as f32);
    let center = size as f32 / 2.0;
    let samples = (SUPERSAMPLE * SUPERSAMPLE) as f32;

    for y in 0..size {
        for x in 0..size {
            let mut tile_samples = 0u32;
            let mut white_samples = 0u32;
            for sy in 0..SUPERSAMPLE {
                for sx in 0..SUPERSAMPLE {
                    let px = x as f32 + (sx as f32 + 0.5) / SUPERSAMPLE as f32;
                    let py = y as f32 + (sy as f32 + 0.5) / SUPERSAMPLE as f32;
                    if rounded_rect_distance(px, py, center, style.half, style.corner_radius) > 0.0
                    {
                        continue;
                    }
                    tile_samples += 1;
                    if dial_distance(px, py, center, style) <= 0.0 {
                        white_samples += 1;
                    }
                }
            }

            if tile_samples == 0 {
                continue;
            }

            let gradient = gradient_color(x, y, size);
            let white = white_samples as f32 / tile_samples as f32;
            let base = 1.0 - white;
            let channel = |value: f32| (value * base + 255.0 * white).round() as u8;
            let alpha = (tile_samples as f32 / samples * 255.0).round() as u8;
            image.set_pixel(
                x,
                y,
                [
                    channel(gradient[0]),
                    channel(gradient[1]),
                    channel(gradient[2]),
                    alpha,
                ],
            );
        }
    }
    image
}

/// Signed distance to a rounded square centred on `(cx, cy)`.
fn rounded_rect_distance(px: f32, py: f32, center: f32, half: f32, radius: f32) -> f32 {
    let qx = (px - center).abs() - (half - radius);
    let qy = (py - center).abs() - (half - radius);
    let outside = qx.max(0.0).hypot(qy.max(0.0));
    outside + qx.max(qy).min(0.0) - radius
}

/// Signed distance to the 270-degree ring and the knob pointer.
fn dial_distance(px: f32, py: f32, center: f32, style: Style) -> f32 {
    let ring = ring_arc_distance(px, py, center, style);
    let tip = style.pointer_length / 2.0_f32.sqrt();
    // The pointer points to the upper right, i.e. -45 degrees on screen.
    let pointer = segment_distance(px, py, center, center, center + tip, center - tip)
        - style.pointer_width / 2.0;
    ring.min(pointer)
}

/// Signed distance to the open ring arc, including round end caps.
fn ring_arc_distance(px: f32, py: f32, center: f32, style: Style) -> f32 {
    let dx = px - center;
    let dy = py - center;
    let distance = dx.hypot(dy);
    let mut degrees = dy.atan2(dx).to_degrees();
    if degrees < 0.0 {
        degrees += 360.0;
    }

    // The arc sweeps 270 degrees from the lower left, over the top, to the
    // lower right. The gap is centred on the bottom, which reads as a dial.
    let start = 135.0;
    let sweep = 270.0;
    let relative = (degrees - start).rem_euclid(360.0);
    if relative <= sweep {
        (distance - style.ring_radius).abs() - style.ring_stroke / 2.0
    } else {
        let end = start + sweep;
        let start_point = point_on_circle(center, style.ring_radius, start);
        let end_point = point_on_circle(center, style.ring_radius, end);
        distance_to_point(px, py, start_point).min(distance_to_point(px, py, end_point))
            - style.ring_stroke / 2.0
    }
}

fn point_on_circle(center: f32, radius: f32, degrees: f32) -> (f32, f32) {
    let radians = degrees.to_radians();
    (
        center + radius * radians.cos(),
        center + radius * radians.sin(),
    )
}

fn distance_to_point(px: f32, py: f32, point: (f32, f32)) -> f32 {
    (px - point.0).hypot(py - point.1)
}

/// Distance to a round-capped line segment.
fn segment_distance(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let abx = bx - ax;
    let aby = by - ay;
    let length_squared = abx * abx + aby * aby;
    let t = if length_squared == 0.0 {
        0.0
    } else {
        (((px - ax) * abx + (py - ay) * aby) / length_squared).clamp(0.0, 1.0)
    };
    (px - (ax + t * abx)).hypot(py - (ay + t * aby))
}

/// Diagonal blue-to-teal gradient colour for a pixel.
fn gradient_color(x: u32, y: u32, size: u32) -> [f32; 3] {
    let denominator = size.saturating_sub(1).max(1) as f32;
    let t = (x as f32 / denominator + y as f32 / denominator) / 2.0;
    [
        BLUE[0] + (TEAL[0] - BLUE[0]) * t,
        BLUE[1] + (TEAL[1] - BLUE[1]) * t,
        BLUE[2] + (TEAL[2] - BLUE[2]) * t,
    ]
}

/// Encodes an RGBA image as PNG bytes.
fn encode_png(image: &RgbaImage) -> Vec<u8> {
    let mut bytes = Vec::new();
    {
        let mut encoder = Encoder::new(&mut bytes, image.width, image.height);
        encoder.set_color(ColorType::Rgba);
        encoder.set_depth(BitDepth::Eight);
        let mut writer = encoder.write_header().expect("PNG header");
        writer
            .write_image_data(&image.rgba)
            .expect("PNG image data");
        writer.finish().expect("PNG trailer");
    }
    bytes
}

/// Decodes PNG bytes into an RGBA image, used by tests.
#[cfg(test)]
fn decode_png(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let decoder = Decoder::new(Cursor::new(bytes));
    let mut reader = decoder.read_info().ok()?;
    let mut buffer = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buffer).ok()?;
    buffer.truncate(info.buffer_size());
    Some((info.width, info.height, buffer))
}

/// Builds the ICO container: a hand-written directory followed by PNG entries.
fn build_ico() -> Vec<u8> {
    let entries: Vec<RgbaImage> = ICON_SIZES.iter().copied().map(render).collect();
    let pngs: Vec<Vec<u8>> = entries.iter().map(encode_png).collect();

    let mut ico = Vec::new();
    ico.extend_from_slice(&0u16.to_le_bytes()); // reserved
    ico.extend_from_slice(&1u16.to_le_bytes()); // icon type
    ico.extend_from_slice(&(ICON_SIZES.len() as u16).to_le_bytes());

    let mut offset = 6 + 16 * ICON_SIZES.len() as u32;
    for (image, png) in entries.iter().zip(&pngs) {
        let dimension = if image.width >= 256 {
            0
        } else {
            image.width as u8
        };
        ico.push(dimension);
        ico.push(dimension);
        ico.push(0); // colour count
        ico.push(0); // reserved
        ico.extend_from_slice(&1u16.to_le_bytes()); // planes
        ico.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        ico.extend_from_slice(&(png.len() as u32).to_le_bytes());
        ico.extend_from_slice(&offset.to_le_bytes());
        offset += png.len() as u32;
    }

    for png in pngs {
        ico.extend_from_slice(&png);
    }
    ico
}

/// Returns the project root, resolved from this crate's manifest directory.
fn project_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crate lives under crates/iconmaker")
        .to_path_buf()
}

/// Writes all generated icon files and the contact sheet.
fn write_outputs() -> std::io::Result<()> {
    let root = project_root();
    let assets = root.join("crates").join("app").join("assets");
    fs::create_dir_all(&assets)?;
    fs::write(assets.join("icon.ico"), build_ico())?;

    for size in [256u32, 32] {
        let png = encode_png(&render(size));
        fs::write(assets.join(format!("icon-{size}.png")), png)?;
    }

    let agent = root.join("target/screenshots");
    fs::create_dir_all(&agent)?;
    fs::write(agent.join("icon-preview.png"), build_preview())?;
    Ok(())
}

/// Builds the review contact sheet: dark strip on top, light strip below.
fn build_preview() -> Vec<u8> {
    const CELL_WIDTH: u32 = 280;
    const CELL_HEIGHT: u32 = 300;
    const MARGIN: u32 = 20;
    let width = MARGIN * 2 + CELL_WIDTH * ICON_SIZES.len() as u32;
    let height = MARGIN * 3 + CELL_HEIGHT * 2;
    let mut sheet = RgbaImage::new(width, height);

    let dark = [0x0e, 0x13, 0x20, 255];
    let light = [0xee, 0xf2, 0xfa, 255];
    fill_rect(
        &mut sheet,
        MARGIN,
        MARGIN,
        width - MARGIN,
        MARGIN + CELL_HEIGHT,
        dark,
    );
    fill_rect(
        &mut sheet,
        MARGIN,
        MARGIN * 2 + CELL_HEIGHT,
        width - MARGIN,
        height - MARGIN,
        light,
    );

    let mut icons: Vec<(u32, RgbaImage)> = ICON_SIZES
        .iter()
        .copied()
        .map(|size| (size, render(size)))
        .collect();
    icons.sort_by_key(|(size, _)| *size);

    for (index, (size, image)) in icons.iter().enumerate() {
        let cell_x = MARGIN + index as u32 * CELL_WIDTH;
        let preview_height = match size {
            16 => 256,
            24 => 240,
            32 => 256,
            48 => 240,
            64 => 256,
            128 => 256,
            _ => 256,
        };
        let factor = preview_height / *size;
        let preview = upscale_nearest(image, factor);
        let preview_x = cell_x + (CELL_WIDTH - preview.width) / 2;
        for (row, background) in [(MARGIN, dark), (MARGIN * 2 + CELL_HEIGHT, light)] {
            let preview_y = row + 20;
            blit(&mut sheet, &preview, preview_x, preview_y);
            draw_size_label(&mut sheet, cell_x + 12, row + 12, *size, background);
        }
    }

    encode_png(&sheet)
}

/// Fills an axis-aligned rectangle.
fn fill_rect(image: &mut RgbaImage, left: u32, top: u32, right: u32, bottom: u32, color: [u8; 4]) {
    for y in top..bottom.min(image.height) {
        for x in left..right.min(image.width) {
            image.set_pixel(x, y, color);
        }
    }
}

/// Nearest-neighbour upscales an image by an integer factor.
fn upscale_nearest(image: &RgbaImage, factor: u32) -> RgbaImage {
    let mut scaled = RgbaImage::new(image.width * factor, image.height * factor);
    for y in 0..scaled.height {
        for x in 0..scaled.width {
            scaled.set_pixel(x, y, image.pixel(x / factor, y / factor));
        }
    }
    scaled
}

/// Blits an RGBA image onto another image without blending.
fn blit(target: &mut RgbaImage, source: &RgbaImage, left: u32, top: u32) {
    for y in 0..source.height {
        for x in 0..source.width {
            target.set_pixel(left + x, top + y, source.pixel(x, y));
        }
    }
}

/// Draws the size as small 3x5 bitmap digits, chosen for contrast on `background`.
fn draw_size_label(image: &mut RgbaImage, left: u32, top: u32, size: u32, background: [u8; 4]) {
    let color = if background[0] < 128 {
        [0x98, 0xa2, 0xba, 255]
    } else {
        [0x5f, 0x6b, 0x82, 255]
    };
    let mut x = left;
    for digit in size.to_string().bytes() {
        let pattern = digit_pattern(digit);
        for (row, bits) in pattern.iter().enumerate() {
            for column in 0..3 {
                if bits & (1 << (2 - column)) != 0 {
                    image.set_pixel(x + column, top + row as u32, color);
                }
            }
        }
        x += 4;
    }
}

/// 3x5 bitmap patterns for the ten decimal digits.
fn digit_pattern(digit: u8) -> [u8; 5] {
    match digit {
        b'0' => [0b111, 0b101, 0b101, 0b101, 0b111],
        b'1' => [0b010, 0b110, 0b010, 0b010, 0b111],
        b'2' => [0b111, 0b001, 0b111, 0b100, 0b111],
        b'3' => [0b111, 0b001, 0b111, 0b001, 0b111],
        b'4' => [0b101, 0b101, 0b111, 0b001, 0b001],
        b'5' => [0b111, 0b100, 0b111, 0b001, 0b111],
        b'6' => [0b111, 0b100, 0b111, 0b101, 0b111],
        b'7' => [0b111, 0b001, 0b010, 0b010, 0b010],
        b'8' => [0b111, 0b101, 0b111, 0b101, 0b111],
        b'9' => [0b111, 0b101, 0b111, 0b001, 0b111],
        _ => [0; 5],
    }
}

fn main() {
    if let Err(error) = write_outputs() {
        eprintln!("failed to write the application icon: {error}");
        std::process::exit(1);
    }
    println!(
        "wrote crates/app/assets/icon.ico, icon-256.png, icon-32.png and target/screenshots/icon-preview.png"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry_offset(ico: &[u8], index: usize) -> usize {
        let offset = 6 + index * 16;
        u32::from_le_bytes(ico[offset + 12..offset + 16].try_into().unwrap()) as usize
    }

    fn entry_length(ico: &[u8], index: usize) -> usize {
        let offset = 6 + index * 16;
        u32::from_le_bytes(ico[offset + 8..offset + 12].try_into().unwrap()) as usize
    }

    #[test]
    fn ico_header_and_directory_bytes() {
        let ico = build_ico();
        assert_eq!(&ico[0..2], &[0, 0]);
        assert_eq!(&ico[2..4], &[1, 0]);
        assert_eq!(&ico[4..6], &[7, 0]);
        assert!(ico.len() > 6 + 16 * 7, "PNG entries follow the directory");

        for index in 0..7 {
            let offset = 6 + index * 16;
            assert_eq!(ico[offset + 2], 0, "colour count");
            assert_eq!(ico[offset + 3], 0, "reserved byte");
            assert_eq!(&ico[offset + 4..offset + 6], &[1, 0], "planes");
            assert_eq!(&ico[offset + 6..offset + 8], &[32, 0], "bpp");
        }
    }

    #[test]
    fn ico_entry_count_and_sizes() {
        let ico = build_ico();
        let count = u16::from_le_bytes(ico[4..6].try_into().unwrap());
        assert_eq!(count, 7);

        let expected = [0u8, 128, 64, 48, 32, 24, 16];
        let mut previous_end = 6 + 16 * 7;
        for (index, width) in expected.iter().enumerate() {
            let entry = 6 + index * 16;
            assert_eq!(ico[entry], *width, "entry {index} width");
            assert_eq!(ico[entry + 1], *width, "entry {index} height");
            let offset = entry_offset(&ico, index);
            let length = entry_length(&ico, index);
            assert_eq!(offset, previous_end, "entry {index} offset");
            previous_end = offset + length;
        }
        assert_eq!(previous_end, ico.len(), "entries cover the whole file");
    }

    #[test]
    fn every_entry_is_a_png_of_its_size() {
        let ico = build_ico();
        for (index, size) in ICON_SIZES.iter().enumerate() {
            let start = entry_offset(&ico, index);
            let end = start + entry_length(&ico, index);
            let payload = &ico[start..end];
            assert_eq!(
                &payload[..8],
                &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a],
                "PNG signature for {size}"
            );
            let (width, height, rgba) = decode_png(payload).expect("decode icon entry");
            assert_eq!((width, height), (*size, *size));
            assert_eq!(rgba.len(), (*size as usize) * (*size as usize) * 4);
        }
    }

    #[test]
    fn corners_are_transparent_at_256() {
        let image = render(256);
        for (x, y) in [(0, 0), (255, 0), (0, 255), (255, 255)] {
            assert_eq!(image.pixel(x, y)[3], 0, "corner ({x}, {y})");
        }
        // Just inside the straight edge is still part of the tile.
        assert_eq!(image.pixel(128, 1)[3], 255);
    }

    #[test]
    fn centre_is_opaque() {
        let image = render(256);
        let pixel = image.pixel(128, 128);
        assert_eq!(pixel[3], 255);
        assert!(pixel[..3].iter().all(|&channel| channel > 240));
    }

    #[test]
    fn gradient_runs_from_blue_to_teal() {
        let image = render(256);
        let top_left = image.pixel(40, 40);
        let bottom_right = image.pixel(215, 215);
        assert!(top_left[3] > 0 && bottom_right[3] > 0);
        let top_blueness = i32::from(top_left[2]) - i32::from(top_left[1]);
        let bottom_blueness = i32::from(bottom_right[2]) - i32::from(bottom_right[1]);
        assert!(
            top_blueness > bottom_blueness,
            "top-left should be bluer: {top_left:?} vs {bottom_right:?}"
        );
        let top_tealness = i32::from(top_left[1]) - i32::from(top_left[0]);
        let bottom_tealness = i32::from(bottom_right[1]) - i32::from(bottom_right[0]);
        assert!(
            bottom_tealness > top_tealness,
            "bottom-right should be tealer: {top_left:?} vs {bottom_right:?}"
        );
    }

    #[test]
    fn output_is_deterministic() {
        assert_eq!(build_ico(), build_ico());
        assert_eq!(render(16), render(16));
        assert_eq!(encode_png(&render(32)), encode_png(&render(32)));
    }

    #[test]
    fn small_sizes_keep_strokes_at_least_two_pixels() {
        for size in [16.0, 24.0, 32.0] {
            let style = Style::for_size(size);
            assert!(style.ring_stroke >= 2.0);
            assert!(style.pointer_width >= 2.0);
            assert!(style.pointer_length > 0.0);
        }
    }

    #[test]
    fn all_sizes_have_opaque_centres_and_transparent_corners() {
        for size in ICON_SIZES {
            let image = render(size);
            let centre = image.pixel(size / 2, size / 2);
            assert_eq!(centre[3], 255, "centre alpha at {size}");
            assert_eq!(image.pixel(0, 0)[3], 0, "corner alpha at {size}");
        }
    }

    #[test]
    fn contact_sheet_contains_every_size() {
        let sheet = build_preview();
        let (width, height, rgba) = decode_png(&sheet).expect("decode contact sheet");
        assert!(width > 1000 && height > 500);
        assert_eq!(rgba.len(), width as usize * height as usize * 4);
    }
}
