//! Greyscale text rasterisation through the Windows GDI.
//!
//! The tray number is drawn into a 32-bit top-down DIB section and read back as
//! one coverage byte per pixel. GDI's antialiased font quality (without
//! ClearType) produces greyscale coverage, which keeps the icon readable on
//! both light and dark taskbars. Every GDI object is deleted on all paths.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr::null_mut;
use core::slice;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, DrawTextW, GdiFlush,
    GetTextExtentPoint32W, GetTextFaceW, SelectObject, SetBkColor, SetBkMode,
    SetTextCharacterExtra, SetTextColor, ANTIALIASED_QUALITY, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DT_CENTER, DT_NOPREFIX,
    DT_SINGLELINE, DT_VCENTER, FF_DONTCARE, FONT_WEIGHT, FW_SEMIBOLD, HDC, HFONT, HGDIOBJ,
    OUT_DEFAULT_PRECIS, TRANSPARENT,
};

/// Extra space between characters, in pixels.
///
/// Bahnschrift's digits have almost no side bearing at this size, so without a
/// little tracking "48" or "49" still touches into a single blob. One pixel is
/// enough to leave a clear column between two digits; three-digit values stay
/// untracked so that "100" keeps as much height as possible.
fn character_extra(text: &str) -> i32 {
    if text.chars().count() == 2 {
        1
    } else {
        0
    }
}

/// Fonts to try, in order of preference. The first one that GDI really selects
/// (verified through `GetTextFaceW`, not just accepted by `CreateFontW`) wins.
/// The narrow Bahnschrift faces keep the two digits of a 16 px icon apart; the
/// Segoe faces are the fallback when Bahnschrift is not installed.
struct FontCandidate {
    face: &'static str,
    weight: FONT_WEIGHT,
}

const FONT_CANDIDATES: [FontCandidate; 4] = [
    FontCandidate {
        face: "Bahnschrift SemiBold Condensed",
        weight: FW_SEMIBOLD,
    },
    FontCandidate {
        face: "Bahnschrift SemiCondensed",
        weight: FW_SEMIBOLD,
    },
    FontCandidate {
        face: "Segoe UI Semibold",
        weight: FW_SEMIBOLD,
    },
    FontCandidate {
        face: "Segoe UI",
        weight: FW_SEMIBOLD,
    },
];

/// Smallest font size the auto-fit is allowed to choose.
const MIN_FONT_PX: u32 = 7;

/// First auto-fit candidate as a percentage of the target height. The font is
/// then reduced until it fits, so this only has to be a generous upper bound.
const START_HEIGHT_PERCENT: u32 = 85;

/// Measures `text` in pixels when rendered at `font_px`.
fn text_extent(text: &str, font_px: u32) -> Option<(i32, i32)> {
    let wide: Vec<u16> = text.encode_utf16().collect();
    if wide.is_empty() {
        return None;
    }

    // SAFETY: a null HDC asks for a DC compatible with the screen. The returned
    // DC is owned by this function and checked for validity before use.
    let dc = unsafe { CreateCompatibleDC(None) };
    if dc.is_invalid() {
        return None;
    }

    let Some((font, previous, _face)) = select_font(dc, font_px) else {
        // SAFETY: `dc` is a live DC owned by this function and is not used after.
        unsafe {
            let _ = DeleteDC(dc);
        }
        return None;
    };

    let mut size = SIZE::default();
    // SAFETY: `dc` is live with `font` selected and `wide`/`size` are valid for
    // the duration of the call. The character spacing matches the renderer.
    let ok = unsafe {
        SetTextCharacterExtra(dc, character_extra(text));
        GetTextExtentPoint32W(dc, &wide, &mut size)
    };

    // SAFETY: restore the previous object so the font may be deleted, then
    // release the objects owned by this function.
    unsafe {
        SelectObject(dc, previous);
    }
    delete_font(font);
    // SAFETY: `dc` is live, owned here, and not used after this call.
    unsafe {
        let _ = DeleteDC(dc);
    }

    ok.as_bool().then_some((size.cx, size.cy))
}

/// Picks the largest font size (at least 7 px) whose text fits the requested
/// box. Larger canvases use GDI's measured extent; compact ones are checked
/// against their rasterised ink (see [`fit_small_font_px`]).
///
/// At compact sizes the fit is checked against the rasterised ink instead of the
/// font's cell metrics: GDI's cell height includes leading and descent, while a
/// digit only occupies its cap height. This lets the number grow until its
/// actual pixels fill the 16 px icon.
///
/// Returning `None` means GDI could not measure or draw the text, or even the
/// minimum size does not fit; callers then fall back to the bitmap font.
pub fn fit_font_px(text: &str, width: u32, height: u32) -> Option<u32> {
    if text.is_empty() || width == 0 || height == 0 {
        return None;
    }
    if height <= 16 {
        return fit_small_font_px(text, width, height);
    }

    let max_width = width.saturating_sub(1);
    let start = (height.saturating_mul(START_HEIGHT_PERCENT) / 100).max(MIN_FONT_PX);

    (MIN_FONT_PX..=start).rev().find(|&font_px| {
        text_extent(text, font_px).is_some_and(|(text_width, text_height)| {
            text_width >= 0
                && text_height >= 0
                && u32::try_from(text_width).is_ok_and(|value| value <= max_width)
                && u32::try_from(text_height).is_ok_and(|value| value <= height)
        })
    })
}

/// Fits a compact number by rasterising it and checking the actual ink.
///
/// The largest candidate must leave one empty column on the left and right.
/// Two-digit values additionally need a visible gap between the digits, which
/// is why [`character_extra`] adds a pixel of tracking at this size.
fn fit_small_font_px(text: &str, width: u32, height: u32) -> Option<u32> {
    if width < 3 || height < 3 {
        return None;
    }
    // Bahnschrift digits are only about 0.6 em tall, so a cell height well above
    // the canvas still produces ink that fits. This upper bound gives roughly a
    // 12 px cap height at 16 px before the width/margin check takes over.
    let start = (height.saturating_mul(125) / 100).max(MIN_FONT_PX);
    let needs_gap = text.chars().count() == 2;

    (MIN_FONT_PX..=start).rev().find(|&font_px| {
        let Some(coverage) = render_text_coverage(text, width, height, font_px) else {
            return false;
        };
        let Some((left, _top, right, bottom)) = ink_bounds(&coverage, width, height) else {
            return false;
        };
        left >= 1
            && right + 1 < width
            && bottom < height
            && (!needs_gap || has_column_gap(&coverage, width, height))
    })
}

/// Bounding box `(left, top, right, bottom)` of non-zero coverage bytes.
fn ink_bounds(coverage: &[u8], width: u32, height: u32) -> Option<(u32, u32, u32, u32)> {
    let mut bounds: Option<(u32, u32, u32, u32)> = None;
    for y in 0..height {
        for x in 0..width {
            if coverage[(y * width + x) as usize] == 0 {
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

/// Returns whether a column between the outermost inked columns is nearly
/// empty. Two-digit numbers need such a column so they read as separate digits
/// rather than one blob.
fn has_column_gap(coverage: &[u8], width: u32, height: u32) -> bool {
    let column_alpha = |x: u32| {
        (0..height)
            .map(|y| coverage[(y * width + x) as usize])
            .max()
            .unwrap_or(0)
    };
    let Some(first) = (0..width).find(|&x| column_alpha(x) > 0) else {
        return false;
    };
    let Some(last) = (0..width).rev().find(|&x| column_alpha(x) > 0) else {
        return false;
    };
    (first + 1..last).any(|x| column_alpha(x) < 40)
}

/// Renders `text` white on black into a `width` x `height` top-down DIB and
/// returns one alpha-coverage byte per pixel.
///
/// The red channel is used because [`ANTIALIASED_QUALITY`] rendering is
/// greyscale. `None` is returned when the text is empty, a GDI object cannot be
/// created, or drawing fails.
pub fn render_text_coverage(text: &str, width: u32, height: u32, font_px: u32) -> Option<Vec<u8>> {
    if text.is_empty() || width == 0 || height == 0 || font_px == 0 {
        return None;
    }
    let pixel_count = (width as usize).checked_mul(height as usize)?;
    let width_i = i32::try_from(width).ok()?;
    let height_i = i32::try_from(height).ok()?;
    let byte_count = pixel_count.checked_mul(4)?;
    let Ok(byte_count_u32) = u32::try_from(byte_count) else {
        return None;
    };

    let bitmap_info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width_i,
            // Negative height means a top-down DIB, matching our row order.
            biHeight: -height_i,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            biSizeImage: byte_count_u32,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits: *mut c_void = null_mut();
    // SAFETY: `bitmap_info` describes a 32-bit top-down DIB, and a null HDC and
    // section handle are valid for DIB_RGB_COLORS. `bits` receives the pixel
    // buffer pointer, which is checked for null below.
    let bitmap =
        match unsafe { CreateDIBSection(None, &bitmap_info, DIB_RGB_COLORS, &mut bits, None, 0) } {
            Ok(bitmap) => bitmap,
            Err(_) => return None,
        };
    if bits.is_null() {
        delete_bitmap(bitmap);
        return None;
    }

    // SAFETY: a null HDC asks for a DC compatible with the screen. The returned
    // DC is owned by this function and checked for validity before use.
    let dc = unsafe { CreateCompatibleDC(None) };
    if dc.is_invalid() {
        delete_bitmap(bitmap);
        return None;
    }

    // Select the DIB section into the memory DC so GDI draws into our pixels.
    // SAFETY: both handles are live and owned here; the previous object is
    // restored before the bitmap is deleted.
    let previous_bitmap = unsafe { SelectObject(dc, HGDIOBJ(bitmap.0)) };
    if previous_bitmap.is_invalid() {
        // SAFETY: `dc` and `bitmap` are live, owned here, and not used after.
        unsafe {
            let _ = DeleteDC(dc);
        }
        delete_bitmap(bitmap);
        return None;
    }

    let (font, previous_font, _face) = match select_font(dc, font_px) {
        Some(selected) => selected,
        None => {
            // SAFETY: restore and release the objects owned by this function.
            unsafe {
                SelectObject(dc, previous_bitmap);
            }
            // SAFETY: `dc` and `bitmap` are live, owned here, and not used after.
            unsafe {
                let _ = DeleteDC(dc);
            }
            delete_bitmap(bitmap);
            return None;
        }
    };

    // SAFETY: `bits` points to `byte_count` writable bytes inside the DIB
    // section owned above. The slice does not outlive the bitmap.
    let destination = unsafe { slice::from_raw_parts_mut(bits.cast::<u8>(), byte_count) };
    destination.fill(0);

    let mut wide: Vec<u16> = text.encode_utf16().collect();
    if wide.is_empty() {
        // SAFETY: restore and release the GDI objects owned by this function.
        unsafe {
            SelectObject(dc, previous_font);
            SelectObject(dc, previous_bitmap);
        }
        delete_font(font);
        // SAFETY: `dc` and `bitmap` are live, owned here, and not used after.
        unsafe {
            let _ = DeleteDC(dc);
        }
        delete_bitmap(bitmap);
        return None;
    }
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: width_i,
        bottom: height_i,
    };

    // SAFETY: `dc` is live with `font` selected into the DIB section; `wide`
    // and `rect` are valid for the call. Text is white on the zeroed black
    // background and centred both ways.
    let drawn = unsafe {
        SetBkMode(dc, TRANSPARENT);
        SetBkColor(dc, COLORREF(0));
        SetTextColor(dc, COLORREF(0x00FF_FFFF));
        SetTextCharacterExtra(dc, character_extra(text));
        DrawTextW(
            dc,
            &mut wide,
            &mut rect,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        )
    };

    // Make sure batched GDI drawing has reached the DIB before reading it.
    // SAFETY: GdiFlush takes no arguments and only flushes this thread's GDI
    // batch.
    unsafe {
        let _ = GdiFlush();
    }

    let mut coverage = vec![0u8; pixel_count];
    if drawn > 0 {
        for (index, pixel) in destination.as_chunks::<4>().0.iter().enumerate() {
            // 32-bit BI_RGB is BGRA in memory; the red channel carries the
            // greyscale antialiasing coverage.
            coverage[index] = pixel[2];
        }
    }

    // SAFETY: restore the previous objects before deleting the font and
    // bitmap, then release the DC owned by this function.
    unsafe {
        SelectObject(dc, previous_font);
        SelectObject(dc, previous_bitmap);
    }
    delete_font(font);
    // SAFETY: `dc` and `bitmap` are live, owned here, and not used after.
    unsafe {
        let _ = DeleteDC(dc);
    }
    delete_bitmap(bitmap);

    (drawn > 0).then_some(coverage)
}

/// Selects the first candidate font that GDI really provides into `dc`.
///
/// `CreateFontW` happily accepts a name that does not exist and silently
/// substitutes another face, so the selected face is read back with
/// `GetTextFaceW` and compared case-insensitively. Bahnschrift is a variable
/// font whose named instances are not guaranteed on older Windows versions;
/// when neither narrow instance is selected, the Segoe UI fallbacks are used.
///
/// Returns the font, the object that was selected before it (so the caller can
/// restore the DC) and the face name that was actually selected.
fn select_font(dc: HDC, font_px: u32) -> Option<(HFONT, HGDIOBJ, &'static str)> {
    for candidate in FONT_CANDIDATES {
        let Some(font) = create_font(font_px, candidate.face, candidate.weight) else {
            continue;
        };
        // SAFETY: `dc` is a live DC and `font` is a live font. SelectObject
        // does not take ownership; the previous object is restored below or by
        // the caller.
        let previous = unsafe { SelectObject(dc, HGDIOBJ(font.0)) };
        if previous.is_invalid() {
            delete_font(font);
            continue;
        }
        let actual = text_face(dc);
        if actual.eq_ignore_ascii_case(candidate.face) {
            return Some((font, previous, candidate.face));
        }
        // SAFETY: restore the object that was selected before this candidate.
        unsafe {
            SelectObject(dc, previous);
        }
        delete_font(font);
    }

    // GDI may substitute a face even for Segoe UI. Rather than fail without
    // any text, keep the substitute and report the requested fallback.
    let font = create_font(font_px, "Segoe UI", FW_SEMIBOLD)?;
    // SAFETY: `dc` is live and `font` is live. SelectObject does not take
    // ownership; the previous object is restored by the caller.
    let previous = unsafe { SelectObject(dc, HGDIOBJ(font.0)) };
    if previous.is_invalid() {
        delete_font(font);
        return None;
    }
    Some((font, previous, "Segoe UI"))
}

/// Reads the face name GDI selected into `dc`.
fn text_face(dc: HDC) -> String {
    let mut buffer = [0u16; 64];
    // SAFETY: `dc` is live and `buffer` is valid for its whole length.
    let length = unsafe { GetTextFaceW(dc, Some(&mut buffer)) };
    if length <= 0 {
        return String::new();
    }
    let length = (length as usize).saturating_sub(1).min(buffer.len());
    String::from_utf16_lossy(&buffer[..length])
}

/// Returns the face name the renderer would use at `font_px`, for tests and
/// diagnostics. Returns `None` when even a fallback font cannot be selected.
#[cfg(test)]
pub(crate) fn selected_face_name(font_px: u32) -> Option<&'static str> {
    // SAFETY: a null HDC asks for a DC compatible with the screen. The returned
    // DC is owned by this function and checked for validity before use.
    let dc = unsafe { CreateCompatibleDC(None) };
    if dc.is_invalid() {
        return None;
    }
    let selected = select_font(dc, font_px);
    let face = selected.as_ref().map(|(_, _, face)| *face);
    if let Some((font, previous, _)) = selected {
        // SAFETY: restore and release the objects owned by this function.
        unsafe {
            SelectObject(dc, previous);
        }
        delete_font(font);
    }
    // SAFETY: `dc` is live, owned here, and not used after this call.
    unsafe {
        let _ = DeleteDC(dc);
    }
    face
}

/// Creates an antialiased font for the requested face and weight.
fn create_font(font_px: u32, face: &str, weight: FONT_WEIGHT) -> Option<HFONT> {
    let height = i32::try_from(font_px).ok()?;
    let wide: Vec<u16> = face.encode_utf16().chain([0]).collect();
    // SAFETY: all arguments are plain values and `wide` is a
    // NUL-terminated UTF-16 face name that outlives the call. The returned font
    // is owned by the caller.
    let font = unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            weight.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY,
            (DEFAULT_PITCH.0 as u32) | (FF_DONTCARE.0 as u32),
            PCWSTR(wide.as_ptr()),
        )
    };
    (!font.is_invalid()).then_some(font)
}

fn delete_font(font: HFONT) {
    if font.is_invalid() {
        return;
    }
    // SAFETY: `font` is a live font owned by the caller and is not used after.
    unsafe {
        let _ = DeleteObject(HGDIOBJ(font.0));
    }
}

fn delete_bitmap(bitmap: windows::Win32::Graphics::Gdi::HBITMAP) {
    if bitmap.is_invalid() {
        return;
    }
    // SAFETY: `bitmap` is a live bitmap owned by the caller and is not used
    // after. The DIB pixel slice has already ended.
    unsafe {
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gdi_available() -> bool {
        if render_text_coverage("48", 16, 16, 13).is_none() {
            eprintln!("skipping GDI text test: antialiased font rendering is unavailable");
            return false;
        }
        true
    }

    #[test]
    fn coverage_has_one_byte_per_pixel_and_antialiased_edges() {
        if !gdi_available() {
            return;
        }
        let coverage = render_text_coverage("48", 16, 16, 13).expect("text should rasterise");
        assert_eq!(coverage.len(), 16 * 16);
        assert!(
            coverage.iter().any(|&value| value > 0),
            "text should produce visible pixels"
        );
        assert!(
            coverage.iter().any(|&value| (1..255).contains(&value)),
            "text should contain antialiased edge pixels"
        );
    }

    #[test]
    fn master_fit_respects_measured_width_and_height() {
        if !gdi_available() {
            return;
        }
        for text in ["5", "48", "100", "--"] {
            let font_px = fit_font_px(text, 32, 18).expect("text should fit at 32 px");
            assert!(font_px >= 7);
            let (width, height) = text_extent(text, font_px).expect("extent should measure");
            assert!(width <= 31, "{text:?} at {font_px}px is {width}px wide");
            assert!(height <= 18, "{text:?} at {font_px}px is {height}px high");
        }
    }

    #[test]
    fn empty_and_zero_sized_requests_return_none() {
        assert!(render_text_coverage("", 16, 16, 13).is_none());
        assert!(render_text_coverage("48", 0, 16, 13).is_none());
        assert!(render_text_coverage("48", 16, 0, 13).is_none());
        assert!(fit_font_px("48", 0, 16).is_none());
    }

    #[test]
    fn selected_face_is_a_documented_candidate() {
        let Some(face) = selected_face_name(16) else {
            eprintln!("skipping GDI face test: no font could be selected");
            return;
        };
        eprintln!("16px number face: {face}");
        assert!(
            FONT_CANDIDATES
                .iter()
                .any(|candidate| candidate.face.eq_ignore_ascii_case(face)),
            "unexpected GDI face {face:?}"
        );
    }

    #[test]
    fn compact_auto_fit_uses_rendered_ink_bounds() {
        if !gdi_available() {
            return;
        }
        for text in ["5", "48", "100", "--"] {
            let font_px = fit_font_px(text, 16, 16).expect("text should fit at 16 px");
            assert!(font_px >= 7);
            let coverage = render_text_coverage(text, 16, 16, font_px).expect("text rasterises");
            let (left, top, right, bottom) =
                ink_bounds(&coverage, 16, 16).expect("fit text has ink");
            assert!(left >= 1, "{text:?} has no left margin");
            assert!(right + 1 < 16, "{text:?} has no right margin");
            assert!(top < 16 && bottom < 16, "{text:?} is clipped vertically");
        }
    }
}
