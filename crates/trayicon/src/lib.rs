//! Tray icon renderer for the sound mixer.
//!
//! Renders the selected group's volume as a large, antialiased number with the
//! group name beneath it. The number is rasterised with the Windows GDI; the
//! label uses an embedded pixel font. At 16 px a compact label-free variant
//! fills the icon with just the number. The renderer produces straight RGBA;
//! [`to_hicon`] converts that image into a Win32 icon for the tray.

mod font;
mod gdi_text;
mod hicon;
mod render;

pub use hicon::{to_hicon, IconHandle};
pub use render::{render, IconSpec, RgbaImage, TaskbarTheme, MASTER_SIZE};

use thiserror::Error;

/// Errors from the tray icon layer.
#[derive(Debug, Error)]
pub enum IconError {
    /// An icon cannot be built from an empty image.
    #[error("icon image must not be empty")]
    EmptyImage,
    /// The image dimensions do not fit Win32 bitmap coordinates.
    #[error("image is too large for a Win32 bitmap")]
    ImageTooLarge,
    /// The RGBA buffer is not `width * height * 4` bytes long.
    #[error("RGBA buffer length {actual} does not match {width}x{height} ({expected} bytes)")]
    InvalidBuffer {
        /// Image width.
        width: u32,
        /// Image height.
        height: u32,
        /// Required buffer length.
        expected: usize,
        /// Actual buffer length.
        actual: usize,
    },
    /// Creating the colour DIB section failed.
    #[error("CreateDIBSection failed: {0}")]
    CreateDibSection(#[source] windows::core::Error),
    /// The DIB section was created without a pixel buffer.
    #[error("CreateDIBSection returned a null pixel buffer")]
    NullPixelBuffer,
    /// Creating the mask bitmap failed.
    #[error("CreateBitmap for the icon mask failed")]
    CreateMask,
    /// Creating the icon from the two bitmaps failed.
    #[error("CreateIconIndirect failed: {0}")]
    CreateIcon(#[source] windows::core::Error),
}

/// Result type for this crate.
pub type Result<T> = std::result::Result<T, IconError>;

/// Returns the name of this crate.
pub fn crate_name() -> &'static str {
    "mixer-trayicon"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crate_name_is_mixer_trayicon() {
        assert_eq!(crate_name(), "mixer-trayicon");
    }
}
