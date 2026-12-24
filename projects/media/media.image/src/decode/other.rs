//! Diagnostic entry points for container formats this card does not decode
//! yet.
//!
//! DDS, PSD and EXR are recognized by their signature and fail with a stable
//! [`DecodeError::Unsupported`] naming the format, instead of being silently
//! dropped as an unknown signature. These functions deliberately parse no
//! pixel payload and pull in no third-party codec or external process.

use super::{DecodeError, DecodeLimits, DecodedImage};

/// DDS four-character magic, stored little-endian: `DDS ` (`0x20534444`).
pub(crate) const DDS_MAGIC: &[u8; 4] = b"DDS ";

/// PSD signature: the ASCII string `8BPS`.
pub(crate) const PSD_MAGIC: &[u8; 4] = b"8BPS";

/// OpenEXR magic: `\x76/1\x01`.
pub(crate) const EXR_MAGIC: &[u8; 4] = &[0x76, 0x2F, 0x31, 0x01];

/// Recognizes a DDS file and returns a stable unsupported-format error.
///
/// A DDS payload is not decoded here; the returned [`DecodeError::Unsupported`]
/// names the format so callers can report it instead of treating it as an
/// unknown signature.
pub fn decode_dds(bytes: &[u8], _limits: DecodeLimits) -> Result<DecodedImage, DecodeError> {
    if !bytes.starts_with(DDS_MAGIC) {
        return Err(DecodeError::WrongSignature);
    }
    Err(DecodeError::Unsupported("DDS container decoding is not implemented"))
}

/// Recognizes a PSD file and returns a stable unsupported-format error.
pub fn decode_psd(bytes: &[u8], _limits: DecodeLimits) -> Result<DecodedImage, DecodeError> {
    if !bytes.starts_with(PSD_MAGIC) {
        return Err(DecodeError::WrongSignature);
    }
    Err(DecodeError::Unsupported("PSD composite decoding is not implemented"))
}

/// Recognizes an OpenEXR file and returns a stable unsupported-format error.
pub fn decode_exr(bytes: &[u8], _limits: DecodeLimits) -> Result<DecodedImage, DecodeError> {
    if !bytes.starts_with(EXR_MAGIC) {
        return Err(DecodeError::WrongSignature);
    }
    Err(DecodeError::Unsupported("OpenEXR decoding is not implemented"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dds_signature_is_reported_as_unsupported() {
        let bytes = [b'D', b'D', b'S', b' ', 1, 2, 3];
        let err = decode_dds(&bytes, DecodeLimits::unbounded()).expect_err("dds");
        assert!(matches!(err, DecodeError::Unsupported("DDS container decoding is not implemented")));
    }

    #[test]
    fn psd_signature_is_reported_as_unsupported() {
        let bytes = b"8BPS\x00\x01";
        let err = decode_psd(bytes, DecodeLimits::unbounded()).expect_err("psd");
        assert!(matches!(err, DecodeError::Unsupported("PSD composite decoding is not implemented")));
    }

    #[test]
    fn exr_signature_is_reported_as_unsupported() {
        let bytes = [0x76, 0x2F, 0x31, 0x01, 0, 0];
        let err = decode_exr(&bytes, DecodeLimits::unbounded()).expect_err("exr");
        assert!(matches!(err, DecodeError::Unsupported("OpenEXR decoding is not implemented")));
    }

    #[test]
    fn mismatched_signature_is_wrong_signature() {
        let bytes = [0; 8];
        assert!(matches!(decode_dds(&bytes, DecodeLimits::unbounded()), Err(DecodeError::WrongSignature)));
        assert!(matches!(decode_psd(&bytes, DecodeLimits::unbounded()), Err(DecodeError::WrongSignature)));
        assert!(matches!(decode_exr(&bytes, DecodeLimits::unbounded()), Err(DecodeError::WrongSignature)));
    }
}
