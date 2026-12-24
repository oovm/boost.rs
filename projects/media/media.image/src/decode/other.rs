//! Signature constants for the DDS, PSD and EXR container formats.
//!
//! The decoders themselves live in [`super::dds`], [`super::psd`] and
//! [`super::exr`]; this module only keeps the four-byte magics the router
//! matches on, so every format is recognized by signature even when the
//! particular variant it carries is rejected as unsupported.

/// DDS four-character magic, stored little-endian: `DDS ` (`0x20534444`).
pub(crate) const DDS_MAGIC: &[u8; 4] = b"DDS ";

/// PSD signature: the ASCII string `8BPS`.
pub(crate) const PSD_MAGIC: &[u8; 4] = b"8BPS";

/// OpenEXR magic: `\x76/1\x01`.
pub(crate) const EXR_MAGIC: &[u8; 4] = &[0x76, 0x2F, 0x31, 0x01];
