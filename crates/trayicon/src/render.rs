//! Tray icon rendering into straight (non-premultiplied) RGBA.
//!
//! Large icons are drawn on a 32x32 master canvas and then box-filtered to the
//! requested output size. The number is rasterised by GDI with an antialiased
//! Segoe UI face and auto-fitted to its region; the label uses a 3x5 bitmap
//! font and is always one line, truncated to eight characters.
//!
//! Icons at 16 px and below are instead rendered natively at 16x16: there is
//! no label and no level bar, just the number filling the icon. If GDI text
//! rendering fails, the embedded 5x7 bitmap font is used as a fallback.

use crate::font;
use crate::gdi_text;

/// Size of the canvas the layout is designed for.
pub const MASTER_SIZE: u32 = 32;

/// Size of the compact, label-free icon.
const SMALL_SIZE: u32 = 16;

/// Taskbar background the icon will be shown on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TaskbarTheme {
    /// Dark taskbar: light text.
    Dark,
    /// Light taskbar: near-black text.
    Light,
}

/// Everything needed to draw one tray icon.
pub struct IconSpec<'a> {
    /// Volume percentage, clamped to `0..=100`. `None` draws `--`.
    pub percent: Option<u8>,
    /// Group name; ASCII lowercase is upper-cased and unsupported characters
    /// render as `?`.
    pub label: &'a str,
    /// When muted the number is red and the label is dimmed.
    pub muted: bool,
    /// Colours are chosen for this taskbar background.
    pub theme: TaskbarTheme,
}

/// A straight-alpha RGBA image, rows stored top-down.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl RgbaImage {
    fn transparent(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            pixels: vec![0; width as usize * height as usize * 4],
        }
    }

    fn set(&mut self, x: u32, y: u32, color: [u8; 4]) {
        if x >= self.width || y >= self.height {
            return;
        }
        let index = ((y * self.width + x) * 4) as usize;
        self.pixels[index..index + 4].copy_from_slice(&color);
    }

    /// Returns the RGBA pixel at `(x, y)`.
    ///
    /// # Panics
    ///
    /// Panics when the coordinate is outside the image.
    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        assert!(x < self.width && y < self.height, "pixel out of bounds");
        let index = ((y * self.width + x) * 4) as usize;
        [
            self.pixels[index],
            self.pixels[index + 1],
            self.pixels[index + 2],
            self.pixels[index + 3],
        ]
    }
}

const DARK_NUMBER: [u8; 4] = [0xFF, 0xFF, 0xFF, 0xFF];
const DARK_LABEL: [u8; 4] = [0xB8, 0xC4, 0xE0, 0xFF];
const LIGHT_NUMBER: [u8; 4] = [0x1A, 0x1F, 0x2E, 0xFF];
const LIGHT_LABEL: [u8; 4] = [0x4A, 0x54, 0x68, 0xFF];
const MUTED_NUMBER: [u8; 4] = [0xFF, 0x5A, 0x5A, 0xFF];
const DARK_MUTED_LABEL: [u8; 4] = [0xB0, 0x6A, 0x6A, 0xFF];
const LIGHT_MUTED_LABEL: [u8; 4] = [0xA0, 0x5A, 0x5A, 0xFF];

const NUMBER_TOP: u32 = 1;
const NUMBER_SPACING: u32 = 1;
const NUMBER_SCALE_Y: u32 = 2;
const SMALL_NUMBER_TOP: u32 = 1;
const SMALL_NUMBER_SCALE_Y: u32 = 2;
const SMALL_NUMBER_SPACING: u32 = 1;
/// Height of the master number region, above the label region.
const MASTER_NUMBER_HEIGHT: u32 = 18;
const LABEL_REGION_TOP: u32 = 19;
const LABEL_REGION_HEIGHT: u32 = 13;
const LABEL_TOP: u32 = LABEL_REGION_TOP + (LABEL_REGION_HEIGHT - font::LABEL_HEIGHT) / 2;

/// Renders a tray icon.
///
/// Sizes 1 through 16 use the compact, label-free 16x16 layout (smaller
/// requests are box-filtered from it); 24 and 32 are box-filtered from or
/// returned directly as the 32 px master; any other larger size is box-filtered
/// from the master too. Size 0 produces an empty image.
pub fn render(spec: &IconSpec, size: u32) -> RgbaImage {
    if size == 0 {
        return RgbaImage::transparent(0, 0);
    }
    if size <= SMALL_SIZE {
        let native = render_small(spec);
        return if size == SMALL_SIZE {
            native
        } else {
            resample_box(&native, size, size)
        };
    }
    let master = render_master(spec);
    if size == MASTER_SIZE {
        master
    } else {
        resample_box(&master, size, size)
    }
}

fn number_color(spec: &IconSpec) -> [u8; 4] {
    if spec.muted {
        MUTED_NUMBER
    } else {
        match spec.theme {
            TaskbarTheme::Dark => DARK_NUMBER,
            TaskbarTheme::Light => LIGHT_NUMBER,
        }
    }
}

fn label_color(spec: &IconSpec) -> [u8; 4] {
    if spec.muted {
        match spec.theme {
            TaskbarTheme::Dark => DARK_MUTED_LABEL,
            TaskbarTheme::Light => LIGHT_MUTED_LABEL,
        }
    } else {
        match spec.theme {
            TaskbarTheme::Dark => DARK_LABEL,
            TaskbarTheme::Light => LIGHT_LABEL,
        }
    }
}

fn render_master(spec: &IconSpec) -> RgbaImage {
    let mut image = RgbaImage::transparent(MASTER_SIZE, MASTER_SIZE);
    draw_number(&mut image, &number_text(spec.percent), number_color(spec));
    draw_label(&mut image, spec.label, label_color(spec));
    image
}

fn render_small(spec: &IconSpec) -> RgbaImage {
    let mut image = RgbaImage::transparent(SMALL_SIZE, SMALL_SIZE);
    draw_small_number(&mut image, &number_text(spec.percent), number_color(spec));
    image
}

fn number_text(percent: Option<u8>) -> String {
    match percent {
        Some(value) => value.min(100).to_string(),
        None => "--".to_string(),
    }
}

fn draw_number(image: &mut RgbaImage, text: &str, color: [u8; 4]) {
    if draw_gdi_number(
        image,
        text,
        color,
        0,
        NUMBER_TOP,
        MASTER_SIZE,
        MASTER_NUMBER_HEIGHT,
    ) {
        return;
    }
    draw_bitmap_number(image, text, color);
}

fn draw_small_number(image: &mut RgbaImage, text: &str, color: [u8; 4]) {
    if draw_gdi_number(image, text, color, 0, 0, SMALL_SIZE, SMALL_SIZE) {
        return;
    }
    draw_bitmap_small_number(image, text, color);
}

/// Draws the number with GDI's antialiased font into the given region.
///
/// Returns `false` when GDI text rasterisation is unavailable, so the caller
/// can fall back to the embedded bitmap font.
fn draw_gdi_number(
    image: &mut RgbaImage,
    text: &str,
    color: [u8; 4],
    x: u32,
    y: u32,
    width: u32,
    height: u32,
) -> bool {
    let Some(font_px) = gdi_text::fit_font_px(text, width, height) else {
        return false;
    };
    let Some(coverage) = gdi_text::render_text_coverage(text, width, height, font_px) else {
        return false;
    };
    if coverage.len() != width as usize * height as usize {
        return false;
    }
    for (index, &coverage_alpha) in coverage.iter().enumerate() {
        if coverage_alpha == 0 {
            continue;
        }
        let alpha = ((u16::from(coverage_alpha) * u16::from(color[3]) + 127) / 255) as u8;
        if alpha == 0 {
            continue;
        }
        let pixel_x = x + index as u32 % width;
        let pixel_y = y + index as u32 / width;
        image.set(pixel_x, pixel_y, [color[0], color[1], color[2], alpha]);
    }
    true
}

fn draw_bitmap_number(image: &mut RgbaImage, text: &str, color: [u8; 4]) {
    let glyph_count = text.chars().count() as u32;
    if glyph_count == 0 {
        return;
    }
    let width = glyph_count * font::NUMBER_WIDTH + (glyph_count - 1) * NUMBER_SPACING;
    let x = (MASTER_SIZE - width) / 2;
    for (index, c) in text.chars().enumerate() {
        let Some(glyph) = font::number_glyph(c) else {
            continue;
        };
        debug_assert_eq!(glyph.len(), font::NUMBER_HEIGHT as usize);
        let glyph_x = x + index as u32 * (font::NUMBER_WIDTH + NUMBER_SPACING);
        draw_glyph(
            image,
            glyph,
            font::NUMBER_WIDTH,
            glyph_x,
            NUMBER_TOP,
            (1, NUMBER_SCALE_Y),
            color,
        );
    }
}

fn draw_bitmap_small_number(image: &mut RgbaImage, text: &str, color: [u8; 4]) {
    let glyph_count = text.chars().count() as u32;
    if glyph_count == 0 {
        return;
    }
    if glyph_count <= 2 {
        let width = glyph_count * font::NUMBER_WIDTH + (glyph_count - 1) * SMALL_NUMBER_SPACING;
        let x = (SMALL_SIZE - width) / 2;
        for (index, c) in text.chars().enumerate() {
            let Some(glyph) = font::number_glyph(c) else {
                continue;
            };
            debug_assert_eq!(glyph.len(), font::NUMBER_HEIGHT as usize);
            let glyph_x = x + index as u32 * (font::NUMBER_WIDTH + SMALL_NUMBER_SPACING);
            draw_glyph(
                image,
                glyph,
                font::NUMBER_WIDTH,
                glyph_x,
                SMALL_NUMBER_TOP,
                (1, SMALL_NUMBER_SCALE_Y),
                color,
            );
        }
    } else {
        let width =
            glyph_count * font::SMALL_NUMBER_WIDTH + (glyph_count - 1) * SMALL_NUMBER_SPACING;
        let x = (SMALL_SIZE - width) / 2;
        let y = (SMALL_SIZE - font::SMALL_NUMBER_HEIGHT * SMALL_NUMBER_SCALE_Y) / 2;
        for (index, c) in text.chars().enumerate() {
            let Some(glyph) = font::small_number_glyph(c) else {
                continue;
            };
            debug_assert_eq!(glyph.len(), font::SMALL_NUMBER_HEIGHT as usize);
            let glyph_x = x + index as u32 * (font::SMALL_NUMBER_WIDTH + SMALL_NUMBER_SPACING);
            draw_glyph(
                image,
                glyph,
                font::SMALL_NUMBER_WIDTH,
                glyph_x,
                y,
                (1, SMALL_NUMBER_SCALE_Y),
                color,
            );
        }
    }
}

fn draw_label(image: &mut RgbaImage, label: &str, color: [u8; 4]) {
    let chars = normalize_label(label);
    let glyph_count = chars.len() as u32;
    if glyph_count == 0 {
        return;
    }
    let width = glyph_count * font::LABEL_WIDTH + (glyph_count - 1);
    let x = (MASTER_SIZE - width) / 2;
    for (index, c) in chars.iter().enumerate() {
        let Some(glyph) = font::label_glyph(*c) else {
            continue;
        };
        let glyph_x = x + index as u32 * (font::LABEL_WIDTH + 1);
        draw_glyph(
            image,
            glyph,
            font::LABEL_WIDTH,
            glyph_x,
            LABEL_TOP,
            (1, 1),
            color,
        );
    }
}

/// Upper-cases the label, maps unsupported characters to `?` and truncates to
/// eight characters. A truncated label ends in `.` as its eighth character.
fn normalize_label(label: &str) -> Vec<char> {
    let mut chars: Vec<char> = label
        .chars()
        .map(|c| {
            let upper = c.to_ascii_uppercase();
            if font::label_glyph(upper).is_some() {
                upper
            } else {
                '?'
            }
        })
        .collect();
    if chars.len() > 8 {
        chars.truncate(7);
        chars.push('.');
    }
    chars
}

fn draw_glyph(
    image: &mut RgbaImage,
    rows: &[u8],
    glyph_width: u32,
    x: u32,
    y: u32,
    scale: (u32, u32),
    color: [u8; 4],
) {
    let (scale_x, scale_y) = scale;
    for (row, bits) in rows.iter().enumerate() {
        for col in 0..glyph_width {
            let mask = 1u8 << (glyph_width - 1 - col);
            if bits & mask == 0 {
                continue;
            }
            for dy in 0..scale_y {
                for dx in 0..scale_x {
                    image.set(x + col * scale_x + dx, y + row as u32 * scale_y + dy, color);
                }
            }
        }
    }
}

fn resample_box(source: &RgbaImage, width: u32, height: u32) -> RgbaImage {
    let mut output = RgbaImage::transparent(width, height);
    if width == 0
        || height == 0
        || source.width == 0
        || source.height == 0
        || source.pixels.len() != source.width as usize * source.height as usize * 4
    {
        return output;
    }

    let scale_x = f64::from(source.width) / f64::from(width);
    let scale_y = f64::from(source.height) / f64::from(height);

    for dy in 0..height {
        let source_y0 = f64::from(dy) * scale_y;
        let source_y1 = f64::from(dy + 1) * scale_y;
        let start_y = source_y0.floor() as u32;
        let end_y = (source_y1.ceil() as u32).min(source.height);
        for dx in 0..width {
            let source_x0 = f64::from(dx) * scale_x;
            let source_x1 = f64::from(dx + 1) * scale_x;
            let start_x = source_x0.floor() as u32;
            let end_x = (source_x1.ceil() as u32).min(source.width);

            // Accumulate premultiplied colour so transparent background pixels
            // do not darken glyph edges.
            let mut sum = [0.0f64; 4];
            let mut weight = 0.0f64;
            for sy in start_y..end_y {
                let y_weight =
                    (source_y1.min(f64::from(sy + 1)) - source_y0.max(f64::from(sy))).max(0.0);
                if y_weight <= 0.0 {
                    continue;
                }
                for sx in start_x..end_x {
                    let x_weight =
                        (source_x1.min(f64::from(sx + 1)) - source_x0.max(f64::from(sx))).max(0.0);
                    if x_weight <= 0.0 {
                        continue;
                    }
                    let area = x_weight * y_weight;
                    let pixel = source.pixel(sx, sy);
                    let alpha = f64::from(pixel[3]) / 255.0;
                    sum[0] += f64::from(pixel[0]) * alpha * area;
                    sum[1] += f64::from(pixel[1]) * alpha * area;
                    sum[2] += f64::from(pixel[2]) * alpha * area;
                    sum[3] += alpha * area;
                    weight += area;
                }
            }

            if weight > 0.0 && sum[3] > 0.0 {
                let alpha = sum[3] / weight;
                output.set(
                    dx,
                    dy,
                    [
                        (sum[0] / sum[3]).round().clamp(0.0, 255.0) as u8,
                        (sum[1] / sum[3]).round().clamp(0.0, 255.0) as u8,
                        (sum[2] / sum[3]).round().clamp(0.0, 255.0) as u8,
                        (alpha * 255.0).round().clamp(0.0, 255.0) as u8,
                    ],
                );
            }
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec<'a>(percent: Option<u8>, label: &'a str) -> IconSpec<'a> {
        IconSpec {
            percent,
            label,
            muted: false,
            theme: TaskbarTheme::Dark,
        }
    }

    fn contains_color(image: &RgbaImage, color: [u8; 4]) -> bool {
        image.pixels.as_chunks::<4>().0.contains(&color)
    }

    fn has_opaque_in_rows(image: &RgbaImage, start: u32, end: u32) -> bool {
        (start..end.min(image.height)).any(|y| (0..image.width).any(|x| image.pixel(x, y)[3] != 0))
    }

    fn opaque_count(image: &RgbaImage) -> usize {
        image
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|pixel| pixel[3] != 0)
            .count()
    }

    /// GDI text rasterisation can be unavailable in very restricted sandboxes.
    /// The rendering tests skip rather than fail when that happens.
    fn gdi_available() -> bool {
        let available = gdi_text::fit_font_px("48", 16, 16).is_some()
            && gdi_text::render_text_coverage("48", 16, 16, 13).is_some();
        if !available {
            eprintln!("skipping GDI rendering test: antialiased font rasterisation is unavailable");
        }
        available
    }

    /// Bounding box `(left, top, right, bottom)` of non-transparent pixels.
    fn alpha_bounds(image: &RgbaImage) -> Option<(u32, u32, u32, u32)> {
        let mut bounds: Option<(u32, u32, u32, u32)> = None;
        for y in 0..image.height {
            for x in 0..image.width {
                if image.pixel(x, y)[3] == 0 {
                    continue;
                }
                bounds = Some(match bounds {
                    None => (x, y, x, y),
                    Some((left, top, right, bottom)) => {
                        (left.min(x), top.min(y), right.max(x), bottom.max(y))
                    }
                });
            }
        }
        bounds
    }

    /// Largest alpha in one column.
    fn max_column_alpha(image: &RgbaImage, x: u32) -> u8 {
        (0..image.height)
            .map(|y| image.pixel(x, y)[3])
            .max()
            .unwrap_or(0)
    }

    /// Whether a column strictly between the outer inked columns is almost
    /// empty, i.e. the digits read separately instead of as one blob.
    fn has_visible_column_gap(image: &RgbaImage) -> bool {
        let Some((left, _, right, _)) = alpha_bounds(image) else {
            return false;
        };
        (left + 1..right).any(|x| max_column_alpha(image, x) < 40)
    }

    fn write_png(path: &std::path::Path, image: &RgbaImage) -> std::io::Result<()> {
        let file = std::fs::File::create(path)?;
        let writer = std::io::BufWriter::new(file);
        let mut encoder = png::Encoder::new(writer, image.width, image.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut png = encoder.write_header().map_err(std::io::Error::other)?;
        png.write_image_data(&image.pixels)
            .map_err(std::io::Error::other)?;
        png.finish().map_err(std::io::Error::other)?;
        Ok(())
    }

    #[test]
    fn buffer_length_matches_dimensions_for_all_sizes() {
        let icon = spec(Some(49), "Main");
        for size in [1, 15, 16, 17, 20, 24, 32, 48] {
            let image = render(&icon, size);
            assert_eq!(image.width, size);
            assert_eq!(image.height, size);
            assert_eq!(
                image.pixels.len(),
                size as usize * size as usize * 4,
                "wrong buffer length for {size}px"
            );
        }
        assert_eq!(render(&icon, 0).pixels.len(), 0);
    }

    #[test]
    fn corners_are_fully_transparent() {
        let icon = spec(Some(100), "Main");
        for size in [16, 20, 24, 32, 48] {
            let image = render(&icon, size);
            let last = size - 1;
            for (x, y) in [(0, 0), (last, 0), (0, last), (last, last)] {
                assert_eq!(image.pixel(x, y)[3], 0, "corner was opaque at {size}px");
            }
        }

        let empty = render(&spec(Some(0), "Main"), SMALL_SIZE);
        let last = SMALL_SIZE - 1;
        for (x, y) in [(0, 0), (last, 0), (0, last), (last, last)] {
            assert_eq!(empty.pixel(x, y)[3], 0, "corner was opaque at 16px");
        }
    }

    #[test]
    fn number_and_label_pixels_are_in_their_regions() {
        let image = render(&spec(Some(49), "Main"), 32);
        assert!(
            has_opaque_in_rows(&image, NUMBER_TOP, LABEL_REGION_TOP),
            "number area is empty"
        );
        assert!(
            has_opaque_in_rows(&image, LABEL_REGION_TOP, MASTER_SIZE),
            "label area is empty"
        );
        assert!(contains_color(&image, DARK_NUMBER));
        assert!(contains_color(&image, DARK_LABEL));
        assert!(opaque_count(&image) > 0, "icon should have visible pixels");
    }

    #[test]
    fn number_dominates_the_label() {
        let image = render(&spec(Some(49), "Main"), 32);
        let number_pixels = (NUMBER_TOP..LABEL_REGION_TOP)
            .flat_map(|y| (0..MASTER_SIZE).map(move |x| (x, y)))
            .filter(|&(x, y)| image.pixel(x, y)[3] != 0)
            .count();
        let label_pixels = (LABEL_REGION_TOP..MASTER_SIZE)
            .flat_map(|y| (0..MASTER_SIZE).map(move |x| (x, y)))
            .filter(|&(x, y)| image.pixel(x, y)[3] != 0)
            .count();
        assert!(
            number_pixels > label_pixels,
            "number {number_pixels} should dominate label {label_pixels}"
        );
    }

    #[test]
    fn muted_icon_is_red_and_unmuted_is_not() {
        let muted = IconSpec {
            percent: Some(49),
            label: "Main",
            muted: true,
            theme: TaskbarTheme::Dark,
        };
        let muted_image = render(&muted, 32);
        let plain_image = render(&spec(Some(49), "Main"), 32);
        assert!(contains_color(&muted_image, MUTED_NUMBER));
        assert!(!contains_color(&plain_image, MUTED_NUMBER));
        assert!(!plain_image
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .any(|pixel| pixel[0] > 200 && pixel[1] < 120 && pixel[2] < 120));
    }

    #[test]
    fn dark_and_light_themes_use_different_colours() {
        let dark = render(&spec(Some(49), "Main"), 32);
        let light_spec = IconSpec {
            theme: TaskbarTheme::Light,
            ..spec(Some(49), "Main")
        };
        let light = render(&light_spec, 32);
        assert!(contains_color(&dark, DARK_NUMBER));
        assert!(contains_color(&dark, DARK_LABEL));
        assert!(contains_color(&light, LIGHT_NUMBER));
        assert!(contains_color(&light, LIGHT_LABEL));
        assert!(!contains_color(&dark, LIGHT_NUMBER));
        assert!(!contains_color(&light, DARK_NUMBER));
        assert_ne!(dark.pixels, light.pixels);

        let light_small = IconSpec {
            theme: TaskbarTheme::Light,
            ..spec(Some(49), "Main")
        };
        assert_ne!(
            render(&spec(Some(49), "Main"), SMALL_SIZE).pixels,
            render(&light_small, SMALL_SIZE).pixels,
            "16px light and dark icons should differ"
        );
    }

    #[test]
    fn percent_values_are_clamped_and_none_draws_dashes() {
        for percent in [0, 5, 49, 100, 255] {
            let image = render(&spec(Some(percent), "Main"), 32);
            assert!(has_opaque_in_rows(&image, 1, 15));
        }
        assert_eq!(
            render(&spec(Some(100), "Main"), 32).pixels,
            render(&spec(Some(255), "Main"), 32).pixels
        );
        let dashes = render(&spec(None, "Main"), 32);
        assert!(has_opaque_in_rows(&dashes, NUMBER_TOP, LABEL_REGION_TOP));
        let small_dashes = render(&spec(None, "Main"), SMALL_SIZE);
        assert!(has_opaque_in_rows(&small_dashes, 0, SMALL_SIZE));
    }

    #[test]
    fn empty_and_long_labels_are_handled() {
        let empty = render(&spec(Some(49), ""), 32);
        assert!(!has_opaque_in_rows(&empty, LABEL_REGION_TOP, MASTER_SIZE));

        let long = render(&spec(Some(49), "ABCDEFGHIJKLMNOP"), 32);
        let truncated = render(&spec(Some(49), "ABCDEFG."), 32);
        assert_eq!(long.pixels, truncated.pixels);
        assert!(has_opaque_in_rows(&long, LABEL_REGION_TOP, MASTER_SIZE));
    }

    #[test]
    fn unsupported_label_characters_render_as_question_marks() {
        assert_eq!(
            render(&spec(Some(49), "café"), 32).pixels,
            render(&spec(Some(49), "CAF?"), 32).pixels
        );
        assert_eq!(
            render(&spec(Some(49), "42%"), 32).pixels,
            render(&spec(Some(49), "42?"), 32).pixels
        );
    }

    #[test]
    fn sixteen_pixel_48_is_antialiased_without_a_level_bar() {
        if !gdi_available() {
            return;
        }
        let image = render(&spec(Some(48), "Main"), SMALL_SIZE);
        let antialiased = image
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|pixel| (1..255).contains(&pixel[3]))
            .count();
        assert!(
            antialiased > 0,
            "16px number should have partially transparent edge pixels"
        );

        for x in 0..SMALL_SIZE {
            assert_eq!(
                image.pixel(x, SMALL_SIZE - 1)[3],
                0,
                "the bottom row must stay empty (no level bar) at ({x})"
            );
        }
    }

    #[test]
    fn sixteen_pixel_two_digit_numbers_have_a_visible_gap() {
        if !gdi_available() {
            return;
        }
        let face = gdi_text::selected_face_name(16).expect("a GDI face should be selected");
        eprintln!("16px number face: {face}");

        for percent in [48, 49, 88, 69] {
            let image = render(&spec(Some(percent), ""), SMALL_SIZE);
            let (left, _, right, bottom) = alpha_bounds(&image).expect("number should draw");
            assert!(left >= 1, "{percent} has no left margin: {left}");
            assert!(
                right + 1 < SMALL_SIZE,
                "{percent} has no right margin: {right}"
            );
            assert!(
                bottom < SMALL_SIZE,
                "{percent} is clipped at the bottom: {bottom}"
            );
            assert!(
                has_visible_column_gap(&image),
                "{percent} at 16 px has no empty column between its digits"
            );
        }

        let image = render(&spec(Some(100), ""), SMALL_SIZE);
        let (left, _, right, bottom) = alpha_bounds(&image).expect("100 should draw");
        assert!(left >= 1, "100 has no left margin: {left}");
        assert!(right + 1 < SMALL_SIZE, "100 has no right margin: {right}");
        assert!(
            bottom < SMALL_SIZE,
            "100 is clipped at the bottom: {bottom}"
        );
    }

    #[test]
    fn sixteen_pixel_icon_is_native_and_label_free() {
        let icon = spec(Some(49), "Main");
        let native = render(&icon, SMALL_SIZE);
        let downscaled = resample_box(&render_master(&icon), SMALL_SIZE, SMALL_SIZE);
        assert_ne!(
            native.pixels, downscaled.pixels,
            "16px icon should not be the downscaled master"
        );
        assert!(!contains_color(&native, DARK_LABEL));
        assert!(opaque_count(&native) > 0, "icon should have visible pixels");
    }

    #[test]
    fn sixteen_pixel_muted_number_is_red() {
        let muted = IconSpec {
            percent: Some(49),
            label: "Main",
            muted: true,
            theme: TaskbarTheme::Dark,
        };
        let image = render(&muted, SMALL_SIZE);
        assert!(contains_color(&image, MUTED_NUMBER));
        for pixel in image.pixels.as_chunks::<4>().0 {
            if pixel[3] == 0 {
                continue;
            }
            assert!(
                pixel[0] > pixel[1] && pixel[0] > pixel[2],
                "muted 16px pixel is not red: {pixel:?}"
            );
        }
    }

    #[test]
    fn every_percent_and_none_renders_at_every_size() {
        for size in [1, 15, 16, 17, 20, 24, 32, 48] {
            for percent in (0..=100u8).map(Some).chain([None]) {
                let image = render(&spec(percent, "Main"), size);
                assert_eq!((image.width, image.height), (size, size));
                assert_eq!(image.pixels.len(), size as usize * size as usize * 4);
            }
        }
    }

    #[test]
    fn three_digit_number_fits_inside_the_canvas() {
        if !gdi_available() {
            return;
        }
        let image = render(&spec(Some(100), "Main"), SMALL_SIZE);
        let (left, top, right, bottom) = alpha_bounds(&image).expect("100 should draw pixels");
        assert!(left < SMALL_SIZE / 4, "100 has no ink in the left quarter");
        assert!(
            right >= SMALL_SIZE * 3 / 4,
            "100 has no ink in the right quarter"
        );
        assert!(top < SMALL_SIZE, "100 starts above the canvas");
        assert!(bottom < SMALL_SIZE, "100 ends below the canvas");

        for x in 0..SMALL_SIZE {
            assert_eq!(image.pixel(x, SMALL_SIZE - 1)[3], 0);
        }
    }

    #[test]
    fn identical_specs_render_identical_bytes() {
        for size in [SMALL_SIZE, MASTER_SIZE] {
            let first = render(&spec(Some(48), "Main"), size);
            let second = render(&spec(Some(48), "Main"), size);
            assert_eq!(first.pixels, second.pixels, "rendering differs at {size}px");
        }
    }

    fn fill_rect(image: &mut RgbaImage, x: u32, y: u32, width: u32, height: u32, color: [u8; 4]) {
        for py in y..(y + height).min(image.height) {
            for px in x..(x + width).min(image.width) {
                image.set(px, py, color);
            }
        }
    }

    /// Composites a straight-alpha source pixel over an opaque sheet pixel.
    fn blend_over(image: &mut RgbaImage, x: u32, y: u32, color: [u8; 4]) {
        if x >= image.width || y >= image.height || color[3] == 0 {
            return;
        }
        if color[3] == 255 {
            image.set(x, y, color);
            return;
        }
        let index = ((y * image.width + x) * 4) as usize;
        let alpha = u32::from(color[3]);
        let inverse = 255 - alpha;
        for (target, source) in image.pixels[index..index + 3].iter_mut().zip(&color[..3]) {
            *target =
                ((u32::from(*source) * alpha + u32::from(*target) * inverse + 127) / 255) as u8;
        }
        image.pixels[index + 3] = 255;
    }

    fn blit_nearest_scaled(source: &RgbaImage, target: &mut RgbaImage, x: u32, y: u32, scale: u32) {
        for source_y in 0..source.height {
            for source_x in 0..source.width {
                let color = source.pixel(source_x, source_y);
                for dy in 0..scale {
                    for dx in 0..scale {
                        blend_over(
                            target,
                            x + source_x * scale + dx,
                            y + source_y * scale + dy,
                            color,
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn writes_preview_pngs_to_target_test_tmp() {
        if !gdi_available() {
            return;
        }
        if let Some(face) = gdi_text::selected_face_name(16) {
            eprintln!("16px number face: {face}");
        }
        let output_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("target")
            .join("test-tmp");
        std::fs::create_dir_all(&output_dir).expect("create PNG output directory");

        let rows = [
            ("5", Some(5), false),
            ("48", Some(48), false),
            ("69", Some(69), false),
            ("100", Some(100), false),
            ("muted48", Some(48), true),
        ];
        let themes = [("dark", TaskbarTheme::Dark), ("light", TaskbarTheme::Light)];
        let mut written = Vec::new();
        for size in [SMALL_SIZE, MASTER_SIZE] {
            for (theme_name, theme) in themes {
                for (value_name, percent, muted) in rows {
                    let icon = IconSpec {
                        percent,
                        label: "Main",
                        muted,
                        theme,
                    };
                    let image = render(&icon, size);
                    let name = format!("tray-{size}-{value_name}-{theme_name}.png");
                    write_png(&output_dir.join(&name), &image)
                        .unwrap_or_else(|error| panic!("write {name}: {error}"));
                    written.push(name);
                }
            }
        }

        // Contact sheet: the required 16 px values, 8x nearest-neighbour.
        const SCALE: u32 = 8;
        const GAP: u32 = 8;
        let cell = SMALL_SIZE * SCALE;
        let width = GAP + themes.len() as u32 * (cell + GAP);
        let height = GAP + rows.len() as u32 * (cell + GAP);
        let mut sheet = RgbaImage {
            width,
            height,
            pixels: vec![0; width as usize * height as usize * 4],
        };
        fill_rect(&mut sheet, 0, 0, width, height, [0x40, 0x40, 0x40, 0xFF]);
        for (row_index, (_, percent, muted)) in rows.iter().enumerate() {
            for (column, (_, theme)) in themes.iter().enumerate() {
                let icon = IconSpec {
                    percent: *percent,
                    label: "",
                    muted: *muted,
                    theme: *theme,
                };
                let background = match theme {
                    TaskbarTheme::Dark => [0x20, 0x20, 0x20, 0xFF],
                    TaskbarTheme::Light => [0xF3, 0xF3, 0xF3, 0xFF],
                };
                let cell_x = GAP + column as u32 * (cell + GAP);
                let cell_y = GAP + row_index as u32 * (cell + GAP);
                fill_rect(&mut sheet, cell_x, cell_y, cell, cell, background);
                blit_nearest_scaled(
                    &render(&icon, SMALL_SIZE),
                    &mut sheet,
                    cell_x,
                    cell_y,
                    SCALE,
                );
            }
        }
        let contact_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("target/screenshots");
        std::fs::create_dir_all(&contact_dir).expect("create contact sheet directory");
        write_png(&contact_dir.join("tray-new.png"), &sheet).expect("write target/screenshots/tray-new.png");

        eprintln!(
            "wrote PNG previews: {} and target/screenshots/tray-new.png",
            written.join(", ")
        );
    }

    #[test]
    fn non_standard_size_is_resampled() {
        let image = render(&spec(Some(49), "Main"), 20);
        assert_eq!((image.width, image.height), (20, 20));
        assert_eq!(image.pixels.len(), 20 * 20 * 4);
        assert!(has_opaque_in_rows(&image, 0, 20));
    }
}
