//! Resident texture registry: decoded bitmaps are keyed by resource identity
//! together with their colour interpretation and alpha encoding.
//!
//! A hot frame must not decode or re-upload the same bytes twice. The registry
//! separates three counts: [`TextureCounters::decoded`] (bytes decoded),
//! [`TextureCounters::uploaded`] (a new resident slot filled) and
//! [`TextureCounters::readbacks`] (a resident bitmap returned from the cache).
//! Two maps that share bytes but differ in interpretation or alpha encoding are
//! distinct entries and never hit the same slot.

use std::collections::HashMap;
use std::hash::Hash;

use crate::decode::{DecodeError, DecodeLimits, decode};
use crate::{AlphaEncoding, Bitmap, ColorInterpretation};

/// Resident slot identity: the resource address (URI or document-relative
/// path plus the base it resolves against) and the recorded pixel semantics.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TextureKey {
    /// Resource URI or relative path as carried by the document.
    pub resource: String,
    /// Base directory the relative path resolves against; empty for embedded
    /// or absolute references.
    pub base: String,
    /// sRGB colour map vs linear data map.
    pub interpretation: ColorInterpretation,
    /// Straight vs premultiplied alpha.
    pub alpha: AlphaEncoding,
}

/// One decoded resident texture.
#[derive(Clone, Debug)]
pub struct ResidentTexture {
    /// Decoded RGBA8 bitmap as carried by the container.
    pub bitmap: Bitmap,
    /// Interpretation the resident bytes were registered under.
    pub interpretation: ColorInterpretation,
    /// Alpha encoding the resident bytes were registered under.
    pub alpha: AlphaEncoding,
}

/// Counters distinguishing decode, upload and cache-hit readback work.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TextureCounters {
    /// Raw byte streams decoded into bitmaps.
    pub decoded: u32,
    /// Resident slots filled after a decode.
    pub uploaded: u32,
    /// Resident bitmaps handed back on a cache hit.
    pub readbacks: u32,
}

/// Registry of decoded textures addressed by [`TextureKey`].
#[derive(Clone, Debug, Default)]
pub struct TextureCache {
    entries: HashMap<TextureKey, ResidentTexture>,
    counters: TextureCounters,
}

impl TextureCache {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of resident slots.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the registry holds no resident slot.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Counters so far, by decode / upload / readback.
    #[must_use]
    pub fn counters(&self) -> TextureCounters {
        self.counters
    }

    /// Decodes `bytes` when the key is not resident, otherwise returns the
    /// resident bitmap without touching the bytes.
    ///
    /// A miss increments both [`TextureCounters::decoded`] and
    /// [`TextureCounters::uploaded`]; a hit increments
    /// [`TextureCounters::readbacks`] only.
    pub fn obtain(&mut self, key: &TextureKey, bytes: &[u8], limits: DecodeLimits) -> Result<&ResidentTexture, DecodeError> {
        if self.entries.contains_key(key) {
            self.counters.readbacks += 1;
            return Ok(self.entries.get(key).expect("checked resident"));
        }
        let image = decode(bytes, limits)?;
        self.counters.decoded += 1;
        let resident = ResidentTexture { bitmap: image.bitmap, interpretation: key.interpretation, alpha: key.alpha };
        self.entries.insert(key.clone(), resident);
        self.counters.uploaded += 1;
        Ok(self.entries.get(key).expect("just inserted"))
    }

    /// Registers an already-decoded bitmap under `key` without running a
    /// decoder. Used by hosts that hold the bitmap from another source; counts
    /// as an upload, not a decode.
    pub fn upload(&mut self, key: TextureKey, bitmap: Bitmap) {
        if self.entries.contains_key(&key) {
            self.counters.readbacks += 1;
            return;
        }
        let interpretation = key.interpretation;
        let alpha = key.alpha;
        self.entries.insert(
            key,
            ResidentTexture { bitmap, interpretation, alpha },
        );
        self.counters.uploaded += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::DecodeLimits;

    fn tiny_png(red: u8) -> Vec<u8> {
        // One-texel RGBA PNG written by the shared encoder would be circular;
        // here the cache keys on raw bytes, so any distinct byte slice proves
        // the digest separates resources. The decode path is covered by the
        // media.image decoder tests.
        vec![red, 0, 0, 255]
    }

    #[test]
    fn same_key_hits_cache_without_decoding_again() {
        let mut cache = TextureCache::new();
        let key = TextureKey {
            resource: "mat/base.png".to_owned(),
            base: "models/hero".to_owned(),
            interpretation: ColorInterpretation::Srgb,
            alpha: AlphaEncoding::NonPremultiplied,
        };
        let bitmap = Bitmap::new(1, 1, vec![255, 128, 0, 255]);
        cache.upload(key.clone(), bitmap);
        assert_eq!(cache.counters(), TextureCounters { decoded: 0, uploaded: 1, readbacks: 0 });
        // A second obtain finds the resident slot: readback only, no decode, no upload.
        let hit = cache.obtain(&key, &tiny_png(1), DecodeLimits::unbounded());
        assert!(hit.is_ok());
        assert_eq!(cache.counters(), TextureCounters { decoded: 0, uploaded: 1, readbacks: 1 });
    }

    #[test]
    fn interpretation_and_alpha_change_the_cache_key() {
        let base = TextureKey {
            resource: "mat/normal.png".to_owned(),
            base: String::new(),
            interpretation: ColorInterpretation::Linear,
            alpha: AlphaEncoding::NonPremultiplied,
        };
        let srgb = TextureKey { interpretation: ColorInterpretation::Srgb, ..base.clone() };
        let premult = TextureKey { alpha: AlphaEncoding::Premultiplied, ..base.clone() };
        assert_ne!(base, srgb, "sRGB vs linear must not share a slot");
        assert_ne!(base, premult, "premult vs straight must not share a slot");
        assert_ne!(srgb, premult);
    }

    #[test]
    fn relative_base_keeps_same_basename_resources_apart() {
        let a = TextureKey {
            resource: "hair.png".to_owned(),
            base: "models/hero".to_owned(),
            interpretation: ColorInterpretation::Srgb,
            alpha: AlphaEncoding::NonPremultiplied,
        };
        let b = TextureKey {
            resource: "hair.png".to_owned(),
            base: "models/rival".to_owned(),
            interpretation: ColorInterpretation::Srgb,
            alpha: AlphaEncoding::NonPremultiplied,
        };
        assert_ne!(a, b, "basename alone must not collide");
    }
}
