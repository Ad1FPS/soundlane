//! Converts a rendered [`RgbaImage`] into a Windows icon handle.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr::null_mut;
use core::slice;

use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS, HBITMAP, HGDIOBJ,
};
use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, DestroyIcon, HICON, ICONINFO};

use crate::render::RgbaImage;
use crate::{IconError, Result};

/// Owned `HICON`.
///
/// Dropping the handle destroys the icon.
pub struct IconHandle(HICON);

impl IconHandle {
    /// Returns the raw `HICON` value for handing to the tray API.
    pub fn as_raw(&self) -> isize {
        self.0 .0 as isize
    }
}

impl Drop for IconHandle {
    fn drop(&mut self) {
        // SAFETY: `self.0` is an icon created by `CreateIconIndirect` and owned
        // exclusively by this handle. Destroying it exactly once is required.
        unsafe {
            let _ = DestroyIcon(self.0);
        }
    }
}

/// Builds a 32-bit top-down icon from `img`.
///
/// The colour bitmap is a DIB section holding BGRA with premultiplied alpha;
/// the mask is an all-zero monochrome bitmap. Temporary GDI objects are
/// deleted on every path, including error paths.
pub fn to_hicon(img: &RgbaImage) -> Result<IconHandle> {
    if img.width == 0 || img.height == 0 {
        return Err(IconError::EmptyImage);
    }
    let expected = img.width as usize * img.height as usize * 4;
    if img.pixels.len() != expected {
        return Err(IconError::InvalidBuffer {
            width: img.width,
            height: img.height,
            expected,
            actual: img.pixels.len(),
        });
    }
    let width = i32::try_from(img.width).map_err(|_| IconError::ImageTooLarge)?;
    let height = i32::try_from(img.height).map_err(|_| IconError::ImageTooLarge)?;

    let bitmap_info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            // Negative height means a top-down DIB, matching our row order.
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            biSizeImage: expected as u32,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits: *mut c_void = null_mut();
    // SAFETY: `bitmap_info` is a fully initialised BITMAPINFO describing a
    // 32-bit top-down DIB. A null HDC and section handle are valid for
    // DIB_RGB_COLORS. `bits` receives a pointer valid for the lifetime of the
    // returned bitmap and is checked for null below.
    let color_bitmap =
        match unsafe { CreateDIBSection(None, &bitmap_info, DIB_RGB_COLORS, &mut bits, None, 0) } {
            Ok(bitmap) => bitmap,
            Err(error) => return Err(IconError::CreateDibSection(error)),
        };

    if bits.is_null() {
        delete_bitmap(color_bitmap);
        return Err(IconError::NullPixelBuffer);
    }

    // SAFETY: `bits` points to `expected` writable bytes inside the DIB
    // section, which we own and do not expose while this slice is alive. The
    // DIB is top-down and 32 bits per pixel, so it has exactly this layout.
    let destination = unsafe { slice::from_raw_parts_mut(bits.cast::<u8>(), expected) };
    for (source, target) in img
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .zip(destination.as_chunks_mut::<4>().0.iter_mut())
    {
        let alpha = u16::from(source[3]);
        target[0] = premultiply(source[2], alpha);
        target[1] = premultiply(source[1], alpha);
        target[2] = premultiply(source[0], alpha);
        target[3] = source[3];
    }

    // A monochrome mask uses WORD-aligned rows. Passing an all-zero buffer
    // avoids relying on unspecified content from `CreateBitmap(.., None)`.
    let mask_stride = img.width.div_ceil(16) as usize * 2;
    let mask_bits = vec![0u8; mask_stride * img.height as usize];
    // SAFETY: the buffer is valid for `mask_stride * img.height` bytes, which
    // covers a 1-bpp bitmap of the requested dimensions. `CreateBitmap` copies
    // the bits into the returned bitmap, so the buffer may be dropped after.
    let mask_bitmap = unsafe {
        CreateBitmap(
            width,
            height,
            1,
            1,
            Some(mask_bits.as_ptr().cast::<c_void>()),
        )
    };
    if mask_bitmap.is_invalid() {
        delete_bitmap(color_bitmap);
        return Err(IconError::CreateMask);
    }

    let icon_info = ICONINFO {
        fIcon: true.into(),
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: mask_bitmap,
        hbmColor: color_bitmap,
    };

    // SAFETY: `icon_info` references two live bitmaps of matching dimensions,
    // and `fIcon` marks it as an icon rather than a cursor. The system copies
    // the bitmaps into the icon, so they can be deleted afterwards.
    let icon = unsafe { CreateIconIndirect(&icon_info) };

    delete_bitmap(mask_bitmap);
    delete_bitmap(color_bitmap);

    icon.map(IconHandle).map_err(IconError::CreateIcon)
}

fn premultiply(channel: u8, alpha: u16) -> u8 {
    ((u16::from(channel) * alpha + 127) / 255) as u8
}

fn delete_bitmap(bitmap: HBITMAP) {
    if bitmap.is_invalid() {
        return;
    }
    // SAFETY: `bitmap` is a live bitmap owned by the caller, and it is not
    // used after this call.
    unsafe {
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::{render, IconSpec, TaskbarTheme};
    use std::sync::{Mutex, MutexGuard};
    use std::time::{Duration, Instant};
    use windows::Win32::System::Threading::{GetCurrentProcess, GetGuiResources, GR_GDIOBJECTS};

    static ICON_LOCK: Mutex<()> = Mutex::new(());

    fn lock() -> MutexGuard<'static, ()> {
        ICON_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn icon_spec() -> IconSpec<'static> {
        IconSpec {
            percent: Some(49),
            label: "Main",
            muted: false,
            theme: TaskbarTheme::Dark,
        }
    }

    #[test]
    fn to_hicon_succeeds_for_16_and_32_pixels() {
        let _guard = lock();
        for size in [16u32, 32] {
            let image = render(&icon_spec(), size);
            let handle = to_hicon(&image).expect("icon creation should succeed");
            assert_ne!(handle.as_raw(), 0);
        }
    }

    #[test]
    fn to_hicon_rejects_a_short_buffer() {
        let mut image = render(&icon_spec(), 32);
        image.pixels.truncate(3);
        assert!(matches!(
            to_hicon(&image),
            Err(IconError::InvalidBuffer { .. })
        ));
    }

    #[test]
    fn creating_and_dropping_2000_icons_does_not_leak_gdi_objects() {
        let _guard = lock();
        let image = render(&icon_spec(), 32);
        // SAFETY: `GetCurrentProcess` returns a pseudo-handle for this process
        // and `GetGuiResources` only reads its GDI object count.
        let before = unsafe { GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS) };
        let start = Instant::now();
        for _ in 0..2000 {
            let handle = to_hicon(&image).expect("icon creation should succeed");
            drop(handle);
        }
        let elapsed = start.elapsed();
        // SAFETY: same call as above; the pseudo-handle stays valid.
        let after = unsafe { GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS) };
        assert!(
            after.saturating_sub(before) < 20,
            "GDI object count grew from {before} to {after}"
        );
        assert!(
            elapsed < Duration::from_secs(30),
            "creating 2000 icons took {elapsed:?}"
        );
    }
}
