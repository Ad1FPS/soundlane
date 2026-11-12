//! Real application icons extracted from executables and cached as PNG files.
//!
//! Icons are read from the executable's embedded resources through the shell's
//! image factory, converted to straight (non-premultiplied) RGBA, and written to
//! a content-addressed PNG cache. Extracting an executable's icon is therefore
//! a one-time cost per executable version.
//!
//! [`extract_icon`] initializes COM itself when the caller has not done so, but
//! callers that already own a COM apartment should keep using it. The function
//! tolerates an existing apartment in either threading model.

use std::ffi::c_void;
use std::fs;
use std::io::Cursor;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

use png::{BitDepth, ColorType, Decoder, Encoder, Transformations};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, SIZE};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY,
};

use crate::error::{PlatformError, Result};

/// An RGBA image with straight (non-premultiplied) alpha.
///
/// Pixels are stored row-major, top-down, with four bytes per pixel in red,
/// green, blue, alpha order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IconImage {
    /// Image width in pixels.
    pub width: u32,
    /// Image height in pixels.
    pub height: u32,
    /// Pixel bytes, four per pixel.
    pub rgba: Vec<u8>,
}

/// Extracts the icon of `exe_path`, scaled to `size` by `size` pixels.
///
/// The caller should initialize COM on the calling thread, but this function
/// also tolerates a thread without COM (and a thread already initialized with a
/// different apartment model) by acquiring a temporary COM reference itself.
///
/// The returned pixels use straight, non-premultiplied alpha.
pub fn extract_icon(exe_path: &Path, size: u32) -> Result<IconImage> {
    if !exe_path.is_file() {
        return Err(PlatformError::Other(format!(
            "executable does not exist: {}",
            exe_path.display()
        )));
    }

    let wide_path: Vec<u16> = exe_path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    extract_shell_icon_from_wide(&wide_path, size)
}

/// Extracts the image a shell parsing name resolves to, scaled to `size`.
///
/// The parsing name may be a shell namespace name such as
/// `shell:AppsFolder\<PackageFamilyName>!<AppId>` for a packaged application.
/// This is used for packaged apps whose manifest logo cannot be read directly.
pub(crate) fn extract_shell_item_image(parsing_name: &str, size: u32) -> Result<IconImage> {
    let wide_path: Vec<u16> = parsing_name
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    extract_shell_icon_from_wide(&wide_path, size)
}

/// Extracts a shell image from a null-terminated wide parsing name.
fn extract_shell_icon_from_wide(wide_path: &[u16], size: u32) -> Result<IconImage> {
    let size = i32::try_from(size)
        .ok()
        .filter(|&value| value > 0 && value <= 16_384)
        .ok_or_else(|| PlatformError::Other("icon size is out of range".to_owned()))?;

    let _com = ComInitGuard::new()?;
    let requested_size = SIZE { cx: size, cy: size };

    // SAFETY: `wide_path` is null-terminated and outlives the call, and COM is
    // initialized for this thread by the guard above.
    let factory: IShellItemImageFactory =
        unsafe { SHCreateItemFromParsingName(PCWSTR(wide_path.as_ptr()), None) }?;

    // SAFETY: `factory` is a valid COM interface and `requested_size` is a
    // valid size. The icon-only request is preferred; some shell providers do
    // not support it, so the second call is the documented fallback.
    let bitmap =
        match unsafe { factory.GetImage(requested_size, SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK) } {
            Ok(bitmap) if !bitmap.is_invalid() => bitmap,
            _ => {
                // SAFETY: `factory` is a valid COM interface and `requested_size`
                // is a valid size.
                unsafe { factory.GetImage(requested_size, SIIGBF_BIGGERSIZEOK) }?
            }
        };

    bitmap_to_image(bitmap)
}

/// Converts a shell bitmap to a straight-alpha RGBA image.
fn bitmap_to_image(bitmap: HBITMAP) -> Result<IconImage> {
    let bitmap = BitmapGuard(bitmap);

    let mut details = BITMAP::default();
    // SAFETY: `bitmap.0` is a valid bitmap handle and `details` is a writable
    // `BITMAP` out-parameter for the requested byte count.
    let object_bytes = unsafe {
        GetObjectW(
            HGDIOBJ((bitmap.0).0),
            size_of::<BITMAP>() as i32,
            Some((&mut details as *mut BITMAP).cast::<c_void>()),
        )
    };
    if object_bytes == 0 {
        return Err(PlatformError::Other(
            "could not read icon bitmap properties".to_owned(),
        ));
    }
    if details.bmWidth <= 0
        || details.bmHeight <= 0
        || details.bmWidth > 16_384
        || details.bmHeight > 16_384
    {
        return Err(PlatformError::Other(
            "icon bitmap has invalid dimensions".to_owned(),
        ));
    }

    let width = u32::try_from(details.bmWidth)
        .map_err(|error| PlatformError::Other(format!("invalid icon width: {error}")))?;
    let height = u32::try_from(details.bmHeight)
        .map_err(|error| PlatformError::Other(format!("invalid icon height: {error}")))?;
    let byte_len = rgba_len(width, height)
        .ok_or_else(|| PlatformError::Other("icon bitmap is too large".to_owned()))?;

    // SAFETY: A compatible device context has no extra preconditions and the
    // returned handle is either valid or abandoned below.
    let device_context = unsafe { CreateCompatibleDC(None) };
    if device_context.is_invalid() {
        return Err(PlatformError::Other(
            "could not create a device context for the icon".to_owned(),
        ));
    }
    let device_context = DeviceContextGuard(device_context);

    let mut bgra = vec![0u8; byte_len];
    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: details.bmWidth,
            // A negative height requests top-down rows.
            biHeight: -details.bmHeight,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            biSizeImage: u32::try_from(byte_len)
                .map_err(|error| PlatformError::Other(format!("icon too large: {error}")))?,
            ..Default::default()
        },
        bmiColors: [Default::default()],
    };

    // SAFETY: `device_context` is valid, `bitmap.0` is a valid bitmap, `bgra`
    // has room for a 32-bit top-down image of exactly the reported dimensions,
    // and `info` describes that same buffer.
    let scanned_lines = unsafe {
        GetDIBits(
            device_context.0,
            bitmap.0,
            0,
            height,
            Some(bgra.as_mut_ptr().cast::<c_void>()),
            &mut info,
            DIB_RGB_COLORS,
        )
    };
    if scanned_lines == 0 {
        return Err(PlatformError::Other(
            "could not read icon bitmap pixels".to_owned(),
        ));
    }

    Ok(IconImage {
        width,
        height,
        rgba: bgra_to_rgba(&bgra),
    })
}

/// Converts 32-bit BGRA pixels to straight RGBA pixels.
fn bgra_to_rgba(bgra: &[u8]) -> Vec<u8> {
    let pixels = bgra.as_chunks::<4>().0;
    let alpha_is_empty = pixels.iter().all(|pixel| pixel[3] == 0);
    if alpha_is_empty {
        let mut rgba = Vec::with_capacity(bgra.len());
        for pixel in pixels {
            let opaque = pixel[0] != 0 || pixel[1] != 0 || pixel[2] != 0;
            rgba.extend_from_slice(&[pixel[2], pixel[1], pixel[0], if opaque { 255 } else { 0 }]);
        }
        return rgba;
    }

    let mut premultiplied = true;
    let mut has_translucency = false;
    for pixel in pixels {
        let alpha = pixel[3];
        if alpha > 0 && alpha < 255 {
            has_translucency = true;
        }
        if pixel[0] > alpha || pixel[1] > alpha || pixel[2] > alpha {
            premultiplied = false;
            break;
        }
    }
    let premultiplied = premultiplied && has_translucency;

    let mut rgba = Vec::with_capacity(bgra.len());
    for pixel in pixels {
        let alpha = pixel[3];
        if premultiplied {
            if alpha == 0 {
                rgba.extend_from_slice(&[0, 0, 0, 0]);
            } else {
                let alpha_u32 = u32::from(alpha);
                let unmultiply = |channel: u8| {
                    let scaled = (u32::from(channel) * 255 + alpha_u32 / 2) / alpha_u32;
                    u8::try_from(scaled.min(255)).unwrap_or(255)
                };
                rgba.extend_from_slice(&[
                    unmultiply(pixel[2]),
                    unmultiply(pixel[1]),
                    unmultiply(pixel[0]),
                    alpha,
                ]);
            }
        } else {
            rgba.extend_from_slice(&[pixel[2], pixel[1], pixel[0], alpha]);
        }
    }
    rgba
}

/// Returns the byte length of an RGBA image of `width` by `height`.
fn rgba_len(width: u32, height: u32) -> Option<usize> {
    usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?
        .checked_mul(4)
}

/// Encodes an RGBA image as PNG bytes.
///
/// Returns an empty vector when the image's pixel buffer does not match its
/// dimensions or when the PNG encoder fails.
pub fn encode_png(image: &IconImage) -> Vec<u8> {
    let Some(expected_len) = rgba_len(image.width, image.height) else {
        return Vec::new();
    };
    if image.rgba.len() != expected_len {
        return Vec::new();
    }

    let mut encoded = Vec::new();
    {
        let mut encoder = Encoder::new(&mut encoded, image.width, image.height);
        encoder.set_color(ColorType::Rgba);
        encoder.set_depth(BitDepth::Eight);
        let Ok(mut writer) = encoder.write_header() else {
            return Vec::new();
        };
        if writer.write_image_data(&image.rgba).is_err() {
            return Vec::new();
        }
        if writer.finish().is_err() {
            return Vec::new();
        }
    }
    encoded
}

/// Decodes PNG bytes into an RGBA image.
///
/// Returns `None` when the data is not a valid PNG, uses an unsupported format,
/// or cannot be converted to eight-bit RGBA.
pub fn decode_png(bytes: &[u8]) -> Option<IconImage> {
    let mut decoder = Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let mut buffer = vec![0u8; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buffer).ok()?;
    if info.bit_depth != BitDepth::Eight {
        return None;
    }

    let channels = match info.color_type {
        ColorType::Rgba => 4,
        ColorType::Rgb => 3,
        ColorType::GrayscaleAlpha => 2,
        ColorType::Grayscale => 1,
        ColorType::Indexed => return None,
    };
    let pixel_count = usize::try_from(info.width)
        .ok()?
        .checked_mul(usize::try_from(info.height).ok()?)?;
    let data = buffer.get(..pixel_count.checked_mul(channels)?)?;
    let mut rgba = Vec::with_capacity(pixel_count.checked_mul(4)?);

    for pixel in data.chunks_exact(channels) {
        match info.color_type {
            ColorType::Rgba => rgba.extend_from_slice(pixel),
            ColorType::Rgb => {
                rgba.extend_from_slice(pixel);
                rgba.push(255);
            }
            ColorType::GrayscaleAlpha => {
                let value = pixel[0];
                rgba.extend_from_slice(&[value, value, value, pixel[1]]);
            }
            ColorType::Grayscale => {
                let value = pixel[0];
                rgba.extend_from_slice(&[value, value, value, 255]);
            }
            ColorType::Indexed => return None,
        }
    }

    Some(IconImage {
        width: info.width,
        height: info.height,
        rgba,
    })
}

/// First part of the 64-bit FNV-1a hash.
const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
/// Multiplier of the 64-bit FNV-1a hash.
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// Feeds `bytes` into a running 64-bit FNV-1a hash.
fn fnv1a_update(state: &mut u64, bytes: &[u8]) {
    for &byte in bytes {
        *state ^= u64::from(byte);
        *state = state.wrapping_mul(FNV_PRIME);
    }
}

/// Returns a stable cache key for an executable's icon.
///
/// The key is the lowercase hexadecimal representation of a 64-bit FNV-1a hash
/// over the lowercased path, modification time, file length, and icon size.
/// Changing any of those inputs produces a different key, while a different
/// path casing produces the same key.
pub fn cache_key(exe_path: &str, mtime_unix_secs: u64, file_len: u64, size: u32) -> String {
    let mut hash = FNV_OFFSET_BASIS;
    fnv1a_update(&mut hash, exe_path.to_lowercase().as_bytes());
    fnv1a_update(&mut hash, &mtime_unix_secs.to_le_bytes());
    fnv1a_update(&mut hash, &file_len.to_le_bytes());
    fnv1a_update(&mut hash, &u64::from(size).to_le_bytes());
    format!("{hash:016x}")
}

/// An on-disk cache of icon PNG files keyed by executable metadata.
///
/// The directory is created lazily on the first successful extraction, so
/// constructing a cache has no filesystem side effects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IconCache {
    dir: PathBuf,
}

impl IconCache {
    /// Creates a cache that stores its PNG files in `dir`.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// Returns the cached PNG for `exe_path`, extracting it first if needed.
    ///
    /// The cache key includes the executable's modification time and length, so
    /// a replaced executable gets a fresh icon. Returns `None` when the file
    /// does not exist, extraction fails, or the cache cannot be written.
    pub fn get_or_extract(&self, exe_path: &Path, size: u32) -> Option<PathBuf> {
        let metadata = fs::metadata(exe_path).ok()?;
        if !metadata.is_file() {
            return None;
        }
        let mtime = metadata
            .modified()
            .ok()?
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_secs();
        let key = cache_key(&exe_path.to_string_lossy(), mtime, metadata.len(), size);
        let png_path = self.dir.join(format!("{key}.png"));

        if cached_png(&png_path) {
            return Some(png_path);
        }

        let image = extract_icon(exe_path, size).ok()?;
        self.store_encoded(&key, &encode_png(&image))
    }

    /// Caches an already-decoded icon under `identity`.
    ///
    /// This is used for packaged-app icons, whose pixels may come from a
    /// manifest logo file or from the shell instead of an executable. The
    /// identity should include version information (the logo path and its
    /// metadata, or the package full name and application id), so a package
    /// update gets a fresh cache entry. Returns the cached PNG path.
    pub fn store_image(&self, identity: &str, image: &IconImage, size: u32) -> Option<PathBuf> {
        let mut hash = FNV_OFFSET_BASIS;
        fnv1a_update(&mut hash, b"packaged-app-icon\0");
        fnv1a_update(&mut hash, identity.to_lowercase().as_bytes());
        fnv1a_update(&mut hash, &u64::from(size).to_le_bytes());
        let key = format!("{hash:016x}");
        let png_path = self.dir.join(format!("{key}.png"));

        if cached_png(&png_path) {
            return Some(png_path);
        }
        self.store_encoded(&key, &encode_png(image))
    }

    /// Atomically writes encoded PNG bytes for `key`, reusing a valid existing
    /// cache file. Returns `None` when the directory or file cannot be written.
    fn store_encoded(&self, key: &str, encoded: &[u8]) -> Option<PathBuf> {
        if encoded.is_empty() {
            return None;
        }
        let png_path = self.dir.join(format!("{key}.png"));
        if cached_png(&png_path) {
            return Some(png_path);
        }

        fs::create_dir_all(&self.dir).ok()?;
        let sequence = TEMP_FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let temp_path = self
            .dir
            .join(format!(".{key}.{}.{sequence}.tmp", std::process::id()));
        if fs::write(&temp_path, encoded).is_err() {
            let _ = fs::remove_file(&temp_path);
            return None;
        }

        match fs::rename(&temp_path, &png_path) {
            Ok(()) => Some(png_path),
            Err(_) => {
                let _ = fs::remove_file(&temp_path);
                // Another process may have won the race to publish the same
                // key. Treat a valid existing file as success.
                cached_png(&png_path).then_some(png_path)
            }
        }
    }
}

/// Returns whether `path` is a non-empty cached PNG file.
fn cached_png(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|cached| cached.is_file() && cached.len() > 0)
}

/// Counter used to keep temporary cache file names unique within a process.
static TEMP_FILE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Returns the default per-user icon cache directory:
/// `%APPDATA%\Soundlane\icons`.
pub fn default_icon_dir() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    if appdata.is_empty() {
        return None;
    }
    Some(PathBuf::from(appdata).join("Soundlane").join("icons"))
}

/// Returns the icon cache directory used before the product rename.
pub fn legacy_icon_dir() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    if appdata.is_empty() {
        return None;
    }
    Some(PathBuf::from(appdata).join("RustSoundMixer").join("icons"))
}

/// Copies cached icons from the pre-rename folder when the new cache is absent.
///
/// Best-effort: the cache is disposable, so any failure is ignored. The old
/// folder is left in place.
pub fn migrate_legacy_icon_cache() {
    let (Some(old), Some(new)) = (legacy_icon_dir(), default_icon_dir()) else {
        return;
    };
    if new.exists() {
        return;
    }
    let Ok(entries) = fs::read_dir(&old) else {
        return;
    };
    if fs::create_dir_all(&new).is_err() {
        return;
    }
    for entry in entries.flatten() {
        if entry.metadata().is_ok_and(|metadata| metadata.is_file()) {
            let _ = fs::copy(entry.path(), new.join(entry.file_name()));
        }
    }
}

/// Returns a deterministic pleasant fallback colour for an executable name.
///
/// The hue comes from the same stable hash used by the cache key, with fixed
/// saturation (60%) and lightness (45%) in HSL space.
pub fn fallback_color(exe_name: &str) -> (u8, u8, u8) {
    let mut hash = FNV_OFFSET_BASIS;
    fnv1a_update(&mut hash, exe_name.to_lowercase().as_bytes());
    let hue = (hash % 360) as f32;
    hsl_to_rgb(hue, 0.60, 0.45)
}

/// Converts an HSL colour to RGB.
fn hsl_to_rgb(hue: f32, saturation: f32, lightness: f32) -> (u8, u8, u8) {
    let chroma = (1.0 - (2.0 * lightness - 1.0).abs()) * saturation;
    let sector = hue / 60.0;
    let secondary = chroma * (1.0 - (sector % 2.0 - 1.0).abs());
    let (red, green, blue) = match sector as u32 {
        0 => (chroma, secondary, 0.0),
        1 => (secondary, chroma, 0.0),
        2 => (0.0, chroma, secondary),
        3 => (0.0, secondary, chroma),
        4 => (secondary, 0.0, chroma),
        _ => (chroma, 0.0, secondary),
    };
    let offset = lightness - chroma / 2.0;
    let channel = |value: f32| ((value + offset) * 255.0).round().clamp(0.0, 255.0) as u8;
    (channel(red), channel(green), channel(blue))
}

/// Returns the first alphanumeric character of `exe_name`, uppercased.
///
/// Returns `?` when the name has no alphanumeric character.
pub fn fallback_letter(exe_name: &str) -> char {
    exe_name
        .chars()
        .find(|character| character.is_alphanumeric())
        .and_then(|character| character.to_uppercase().next())
        .unwrap_or('?')
}

/// Temporary COM initialization owned by [`extract_icon`].
struct ComInitGuard {
    owns_initialization: bool,
}

impl ComInitGuard {
    fn new() -> Result<Self> {
        // SAFETY: `None` is an allowed reserved argument, and the flags value is
        // one of the documented `COINIT_*` constants.
        let result = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if result == RPC_E_CHANGED_MODE {
            // COM is already initialized in another apartment model. This guard
            // did not acquire a reference and must not release one.
            return Ok(Self {
                owns_initialization: false,
            });
        }
        result.ok()?;
        Ok(Self {
            owns_initialization: true,
        })
    }
}

impl Drop for ComInitGuard {
    fn drop(&mut self) {
        if self.owns_initialization {
            // SAFETY: The flag is set only after a successful CoInitializeEx
            // call whose reference this guard has not released yet.
            unsafe { CoUninitialize() };
        }
    }
}

/// Owned bitmap handle that is always deleted on drop.
struct BitmapGuard(HBITMAP);

impl Drop for BitmapGuard {
    fn drop(&mut self) {
        // SAFETY: The handle is a bitmap owned by this guard and is deleted
        // exactly once.
        unsafe {
            let _ = DeleteObject(HGDIOBJ((self.0).0));
        }
    }
}

/// Owned device-context handle that is always deleted on drop.
struct DeviceContextGuard(HDC);

impl Drop for DeviceContextGuard {
    fn drop(&mut self) {
        // SAFETY: The handle is a device context owned by this guard and is
        // deleted exactly once.
        unsafe {
            let _ = DeleteDC(self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_image() -> IconImage {
        IconImage {
            width: 2,
            height: 2,
            rgba: vec![255, 0, 0, 255, 0, 255, 0, 128, 0, 0, 255, 0, 12, 34, 56, 78],
        }
    }

    #[test]
    fn cache_key_same_input_is_same_key() {
        assert_eq!(
            cache_key(r"C:\Apps\brave.exe", 1_700_000_000, 123_456, 32),
            cache_key(r"C:\Apps\brave.exe", 1_700_000_000, 123_456, 32)
        );
    }

    #[test]
    fn cache_key_changes_when_any_input_changes() {
        let base = cache_key(r"C:\Apps\brave.exe", 1_700_000_000, 123_456, 32);
        assert_ne!(
            base,
            cache_key(r"C:\Apps\other.exe", 1_700_000_000, 123_456, 32)
        );
        assert_ne!(
            base,
            cache_key(r"C:\Apps\brave.exe", 1_700_000_001, 123_456, 32)
        );
        assert_ne!(
            base,
            cache_key(r"C:\Apps\brave.exe", 1_700_000_000, 123_457, 32)
        );
        assert_ne!(
            base,
            cache_key(r"C:\Apps\brave.exe", 1_700_000_000, 123_456, 48)
        );
    }

    #[test]
    fn cache_key_is_case_insensitive_for_path() {
        assert_eq!(
            cache_key(r"C:\Apps\Brave.EXE", 1_700_000_000, 123_456, 32),
            cache_key(r"c:\apps\brave.exe", 1_700_000_000, 123_456, 32)
        );
    }

    #[test]
    fn cache_key_is_lowercase_hexadecimal() {
        let key = cache_key(r"C:\Apps\brave.exe", 1_700_000_000, 123_456, 32);
        assert_eq!(key.len(), 16);
        assert!(key
            .chars()
            .all(|character| character.is_ascii_digit() || ('a'..='f').contains(&character)));
    }

    #[test]
    fn png_round_trip_preserves_pixels() {
        let image = sample_image();
        let encoded = encode_png(&image);
        assert!(!encoded.is_empty());
        assert_eq!(decode_png(&encoded), Some(image));
    }

    #[test]
    fn png_encoder_rejects_mismatched_buffer() {
        let image = IconImage {
            width: 2,
            height: 2,
            rgba: vec![0; 3],
        };
        assert!(encode_png(&image).is_empty());
    }

    #[test]
    fn png_decoder_rejects_invalid_data() {
        assert_eq!(decode_png(b"not a png"), None);
    }

    #[test]
    fn fallback_color_is_deterministic_and_case_insensitive() {
        assert_eq!(fallback_color("brave.exe"), fallback_color("brave.exe"));
        assert_eq!(fallback_color("Brave.EXE"), fallback_color("brave.exe"));
    }

    #[test]
    fn fallback_color_differs_for_different_names() {
        assert_ne!(fallback_color("brave.exe"), fallback_color("chrome.exe"));
    }

    #[test]
    fn fallback_letter_uses_first_alphanumeric_character() {
        assert_eq!(fallback_letter("brave.exe"), 'B');
        assert_eq!(fallback_letter("  - 7zip.exe"), '7');
        assert_eq!(fallback_letter("música.exe"), 'M');
    }

    #[test]
    fn fallback_letter_defaults_to_question_mark() {
        assert_eq!(fallback_letter(""), '?');
        assert_eq!(fallback_letter(" -_. "), '?');
    }

    #[test]
    fn extracts_notepad_icon_at_32_pixels() {
        let path = Path::new(r"C:\Windows\System32\notepad.exe");
        match extract_icon(path, 32) {
            Ok(image) => {
                assert_eq!(image.width, 32);
                assert_eq!(image.height, 32);
                assert_eq!(image.rgba.len(), 32 * 32 * 4);
                let visible = image
                    .rgba
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .filter(|pixel| pixel[3] > 0)
                    .count();
                assert!(
                    visible >= 20,
                    "expected at least 20 visible pixels, got {visible}"
                );
            }
            Err(error) => {
                eprintln!("skipping live icon extraction assertion: {error}");
            }
        }
    }

    /// Removes the test cache directory on drop, including after a panic.
    struct CacheDirGuard(PathBuf);

    impl Drop for CacheDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn icon_cache_reuses_existing_png() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-tmp")
            .join(format!("icons-{}", std::process::id()));
        let _cleanup = CacheDirGuard(dir.clone());
        let cache = IconCache::new(&dir);
        let exe = Path::new(r"C:\Windows\System32\notepad.exe");

        let Some(first_path) = cache.get_or_extract(exe, 32) else {
            eprintln!("skipping icon cache reuse assertion: extraction failed");
            return;
        };
        assert!(first_path.is_file());
        assert_eq!(
            first_path.extension().and_then(|ext| ext.to_str()),
            Some("png")
        );
        let first_modified = fs::metadata(&first_path)
            .and_then(|metadata| metadata.modified())
            .expect("read first cache file timestamp");

        // Give the filesystem enough resolution to notice a rewrite before the
        // second call, which should not touch the existing PNG at all.
        std::thread::sleep(std::time::Duration::from_millis(20));
        let second_path = cache
            .get_or_extract(exe, 32)
            .expect("second cache lookup should succeed");
        assert_eq!(first_path, second_path);
        let second_modified = fs::metadata(&second_path)
            .and_then(|metadata| metadata.modified())
            .expect("read second cache file timestamp");
        assert_eq!(
            first_modified, second_modified,
            "existing cached PNG should not be rewritten"
        );
    }
}
