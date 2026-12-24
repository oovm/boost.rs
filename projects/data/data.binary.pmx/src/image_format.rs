//! Content-based image format detection for PMX texture references.
//!
//! PNG and JPEG are decoded by the shared [`media-image`] decoders; BMP, TGA
//! and the MMD sphere map containers are recognized from their signature and
//! reported as "not decoded by this stage" instead of being guessed. Extension
//! is never used as the primary evidence: a resource is identified by what its
//! bytes are.
//!
//! [`media-image`]: ../../media.image/src/lib.rs

/// Container a texture resource carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ImageFormat {
    /// PNG (RFC 2083).
    Png,
    /// Baseline JPEG (ITU-T T.81).
    Jpeg,
    /// Windows BMP.
    Bmp,
    /// TGA / Truevision image.
    Tga,
    /// MMD spherical environment map (`.spa`).
    SphereSpa,
    /// MMD spherical environment map (`.sph`).
    SphereSph,
    /// Bytes do not match a known signature.
    #[default]
    Unknown,
}

impl ImageFormat {
    /// Whether the shared `media.image` decoders can decode this container now.
    #[must_use]
    pub fn is_decodable_by_shared_image(self) -> bool {
        matches!(self, Self::Png | Self::Jpeg)
    }

    /// Stable label for the loss report.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpeg",
            Self::Bmp => "bmp",
            Self::Tga => "tga",
            Self::SphereSpa => "spa",
            Self::SphereSph => "sph",
            Self::Unknown => "unknown",
        }
    }
}

/// Detect the format from the resource bytes' content signature.
#[must_use]
pub fn detect(bytes: &[u8]) -> ImageFormat {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return ImageFormat::Png;
    }
    if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        return ImageFormat::Jpeg;
    }
    if bytes.starts_with(b"BM") {
        return ImageFormat::Bmp;
    }
    // TGA has no fixed magic: the first two bytes (ID length and color-map
    // type) are weak evidence. It is left to the caller's extension hint; a
    // bare TGA blob without signature is reported unknown rather than guessed.
    ImageFormat::Unknown
}

/// Refine a detected format with the stored file extension when the content
/// signature alone is inconclusive.
///
/// The extension only disambiguates formats that have no magic (TGA, spa,
/// sph); it never overrides a content detection.
#[must_use]
pub fn with_extension_hint(format: ImageFormat, extension: &str) -> ImageFormat {
    if format != ImageFormat::Unknown {
        return format;
    }
    match extension.to_ascii_lowercase().as_str() {
        "tga" | "targa" => ImageFormat::Tga,
        "spa" => ImageFormat::SphereSpa,
        "sph" => ImageFormat::SphereSph,
        _ => ImageFormat::Unknown,
    }
}
