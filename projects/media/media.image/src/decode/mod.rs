//! Portable pure-Rust decoders for PNG and baseline JPEG.
//!
//! These decoders read the format specifications directly (RFC 2083 / ITU-T
//! T.81) and never call a host codec: the same bytes decode the same way on
//! every platform `media.image` runs on. Anything outside the supported
//! variant set (interlaced PNG, progressive JPEG, arithmetic coding) fails
//! with an explicit [`DecodeError::Unsupported`] instead of guessing, and
//! allocation is bounded by [`DecodeLimits::max_pixels`] before any pixel
//! buffer is created.
//!
//! EXIF orientation is reported as a field on [`DecodedImage`]; the decoder
//! never rotates pixels itself. Applying it is the consumer's decision.

mod bmp;
mod exif;
mod jpeg;
mod png;
mod tga;

use std::fmt;

use crate::Bitmap;

pub use bmp::decode_bmp;
pub use jpeg::decode_jpeg;
pub use png::decode_png;
pub use tga::decode_tga;

/// EXIF orientation of the stored pixels, values 1..=8.
///
/// The transform describes how to map the stored grid to the intended
/// display: `TopLeft` stores the image as it should be shown, the other
/// variants are rotations and mirrors applied in the direction the name
/// reads (e.g. `RightTop` is the stored grid rotated 90° clockwise).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum Orientation {
    /// Row 0 is the top, column 0 is the left: store as-is.
    #[default]
    TopLeft = 1,
    /// Mirror along the vertical axis.
    TopRight = 2,
    /// Rotate 180°.
    BottomRight = 3,
    /// Mirror along the horizontal axis.
    BottomLeft = 4,
    /// Mirror along the top-left diagonal (transpose).
    LeftTop = 5,
    /// Rotate 90° clockwise.
    RightTop = 6,
    /// Mirror along the top-right diagonal (anti-transpose).
    LeftBottom = 7,
    /// Rotate 90° counter-clockwise.
    RightBottom = 8,
}

impl Orientation {
    /// Maps a raw EXIF `Orientation` tag value onto the enum.
    #[must_use]
    pub const fn from_exif(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::TopLeft),
            2 => Some(Self::TopRight),
            3 => Some(Self::BottomRight),
            4 => Some(Self::BottomLeft),
            5 => Some(Self::LeftTop),
            6 => Some(Self::RightTop),
            7 => Some(Self::LeftBottom),
            8 => Some(Self::RightBottom),
            _ => None,
        }
    }

    /// The raw EXIF tag value for this orientation.
    #[must_use]
    pub const fn to_exif(self) -> u8 {
        self as u8
    }
}

/// Allocation budget one decode call may not exceed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodeLimits {
    /// Maximum decoded pixel count (width × height) checked against the
    /// header before any pixel buffer is allocated.
    pub max_pixels: usize,
}

impl DecodeLimits {
    /// No cap: the container's declared size is trusted.
    #[must_use]
    pub const fn unbounded() -> Self {
        Self { max_pixels: usize::MAX }
    }

    /// A pixel budget: anything whose header declares more pixels fails
    /// before allocation.
    #[must_use]
    pub const fn pixel_budget(max_pixels: usize) -> Self {
        Self { max_pixels }
    }

    /// Checks a header-declared size against the budget.
    pub(crate) fn check_size(self, width: u32, height: u32) -> Result<(), DecodeError> {
        let pixels = u64::from(width).saturating_mul(u64::from(height));
        if pixels > self.max_pixels as u64 {
            return Err(DecodeError::PixelBudget { width, height, max_pixels: self.max_pixels });
        }
        Ok(())
    }
}

impl Default for DecodeLimits {
    fn default() -> Self {
        Self::unbounded()
    }
}

/// A decoded still image and the orientation its container declared.
#[derive(Debug, Clone)]
pub struct DecodedImage {
    /// Pixels as stored by the container, RGBA8.
    pub bitmap: Bitmap,
    /// EXIF orientation of `bitmap`; `TopLeft` when no orientation was found.
    pub orientation: Orientation,
}

/// Why a byte stream was not decodable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    /// The bytes do not start with the signature of the expected format.
    WrongSignature,
    /// Input ended in the middle of a structure at `offset`.
    Truncated {
        /// Byte offset where the input ran out.
        offset: usize,
    },
    /// The CRC of chunk `kind` did not match its payload.
    ChunkCrc {
        /// Four-letter chunk type.
        kind: [u8; 4],
        /// Checksum stored in the file.
        expected: u32,
        /// Checksum computed over the payload.
        actual: u32,
    },
    /// The stream uses a variant this decoder deliberately does not support.
    Unsupported(&'static str),
    /// The structure is malformed: bad marker, missing or duplicated chunk.
    Malformed(&'static str),
    /// The header declares more pixels than the budget allows.
    PixelBudget {
        /// Declared width.
        width: u32,
        /// Declared height.
        height: u32,
        /// Budget that was exceeded.
        max_pixels: usize,
    },
    /// The compressed payload failed to inflate.
    Compressed(String),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WrongSignature => f.write_str("bytes do not carry a PNG or JPEG signature"),
            Self::Truncated { offset } => write!(f, "input ended at offset {offset}"),
            Self::ChunkCrc { kind, expected, actual } => {
                let kind = core::str::from_utf8(kind).unwrap_or("????");
                write!(f, "chunk {kind} CRC mismatch: expected {expected:#010x}, computed {actual:#010x}")
            }
            Self::Unsupported(variant) => write!(f, "unsupported variant: {variant}"),
            Self::Malformed(detail) => write!(f, "malformed stream: {detail}"),
            Self::PixelBudget { width, height, max_pixels } => {
                write!(f, "declared {width}x{height} exceeds the {max_pixels} pixel budget")
            }
            Self::Compressed(detail) => write!(f, "compressed payload failed: {detail}"),
        }
    }
}

impl std::error::Error for DecodeError {}

/// Decodes `bytes` by sniffing the container signature.
///
/// PNG goes to [`decode_png`], JPEG to [`decode_jpeg`]; anything else fails
/// with [`DecodeError::WrongSignature`] without touching the payload.
pub fn decode(bytes: &[u8], limits: DecodeLimits) -> Result<DecodedImage, DecodeError> {
    if bytes.starts_with(png::SIGNATURE) {
        decode_png(bytes, limits)
    }
    else if bytes.starts_with(jpeg::SIGNATURE) {
        decode_jpeg(bytes, limits)
    }
    else {
        Err(DecodeError::WrongSignature)
    }
}

