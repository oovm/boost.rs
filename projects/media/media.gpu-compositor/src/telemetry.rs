//! GPU compositor telemetry and the texture cache.
//!
//! The render report has to say, without guessing, where each draw went and how
//! much device memory and traffic the GPU path used. This module owns the
//! counters that [`crate::compositor::GpuCompositor`] accumulates and the
//! resource cache that lets a static layer skip a re-upload on a hot frame.
//!
//! ## Texture cache key
//!
//! A cached texture identity is the tuple of:
//!
//! - the FNV-1a digest of the decoded RGBA8 bytes,
//! - the colour interpretation (straight / premultiplied, sRGB / linear),
//! - the sampling mode (nearest / bilinear),
//! - the device generation (a cache invalidates when the device is reopened).
//!
//! Two images that share bytes but differ in colour interpretation or sampling
//! are different textures; re-uploading the same digest again is a cache miss
//! the report has to see, not a silent second copy.

use std::collections::BTreeMap;

use serde::Serialize;

/// Colour interpretation carried by a source texture.
///
/// Kept as a small integer so the cache key stays plain data and does not
/// borrow a colour enum from the raster contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum ColorInterpretation {
    /// Straight (non-premultiplied) sRGB display bytes.
    StraightSrgb = 0,
    /// Premultiplied alpha sRGB display bytes.
    PremultipliedSrgb = 1,
}

/// Sampling mode a texture is bound with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Sampling {
    /// Nearest neighbour, no interpolation.
    Nearest = 0,
    /// Bilinear interpolation between texels.
    Bilinear = 1,
}

/// Identity of a cached device texture.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TextureKey {
    /// FNV-1a digest of the decoded RGBA8 source bytes.
    pub digest: u64,
    /// How the source channels are interpreted.
    pub color: ColorInterpretation,
    /// How the texture is sampled.
    pub sampling: Sampling,
    /// Device generation: a reopened device invalidates every entry.
    pub device_generation: u32,
}

/// One resident texture in the device buffer map.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextureEntry {
    /// Backend buffer holding the texels (resource id integer; the dx12
    /// compositor maps it to its `ResourceId`).
    pub id: u32,
    /// Bytes uploaded for the texture.
    pub bytes: u64,
}

/// Counters accumulated by the GPU compositor since the last report.
///
/// Wall-time intervals are reported separately from GPU dispatch so an
/// inclusive CPU section and an exclusive GPU section are never mechanically
/// added: see [`crate::compositor::GpuTimings`] for the stage breakdown.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct GpuTelemetry {
    /// Texture lookups served from the cache.
    pub texture_hits: u64,
    /// Texture lookups that had to upload a fresh buffer.
    pub texture_misses: u64,
    /// Number of source/gradient uploads into device memory.
    pub upload_calls: u64,
    /// Bytes uploaded into device memory.
    pub upload_bytes: u64,
    /// Number of device-to-host readbacks.
    pub readback_calls: u64,
    /// Bytes read back to host memory.
    pub readback_bytes: u64,
    /// Time spent waiting for the device to finish, in microseconds.
    pub sync_wait_micros: u64,
    /// High-water mark of resident texture/target bytes observed, in bytes.
    pub vram_peak_bytes: u64,
    /// Times the device was reported lost (device-removed verdict), including
    /// failures the compositor recovered from by reopening.
    pub device_loss_count: u64,
}

impl GpuTelemetry {
    /// Records one upload of `bytes` bytes.
    pub fn record_upload(&mut self, bytes: u64) {
        self.upload_calls += 1;
        self.upload_bytes += bytes;
    }

    /// Records one readback of `bytes` bytes.
    pub fn record_readback(&mut self, bytes: u64) {
        self.readback_calls += 1;
        self.readback_bytes += bytes;
    }

    /// Raises the VRAM high-water mark to at least `resident_bytes`.
    pub fn observe_resident(&mut self, resident_bytes: u64) {
        self.vram_peak_bytes = self.vram_peak_bytes.max(resident_bytes);
    }
}

/// Resident texture cache, keyed by [`TextureKey`].
///
/// The backend owns the actual buffers; this map only remembers which resource
/// id holds a digest and how many bytes it cost. Eviction on pressure is not
/// implemented yet: entries live for the run, and a device reopen clears them.
#[derive(Debug, Clone, Default)]
pub struct TextureCache {
    entries: BTreeMap<TextureKey, TextureEntry>,
    hits: u64,
    misses: u64,
    resident_bytes: u64,
}

impl TextureCache {
    /// Looks up a resident texture.
    #[must_use]
    pub fn get(&mut self, key: &TextureKey) -> Option<TextureEntry> {
        let entry = self.entries.get(key).copied();
        if entry.is_some() {
            self.hits += 1;
        } else {
            self.misses += 1;
        }
        entry
    }

    /// Inserts a freshly uploaded texture. Returns the previous entry for the
    /// same key, if one existed (the caller owns freeing the old buffer).
    pub fn insert(&mut self, key: TextureKey, entry: TextureEntry) -> Option<TextureEntry> {
        self.resident_bytes += entry.bytes;
        self.entries.insert(key, entry)
    }

    /// Number of resident textures.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the cache holds no texture.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Resident bytes currently tracked.
    #[must_use]
    pub fn resident_bytes(&self) -> u64 {
        self.resident_bytes
    }

    /// Lookup hits since the last reset.
    #[must_use]
    pub fn hits(&self) -> u64 {
        self.hits
    }

    /// Lookup misses since the last reset.
    #[must_use]
    pub fn misses(&self) -> u64 {
        self.misses
    }

    /// Drops every entry (called when the device generation changes).
    pub fn clear(&mut self) {
        self.entries.clear();
        self.resident_bytes = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(digest: u64) -> TextureKey {
        TextureKey {
            digest,
            color: ColorInterpretation::StraightSrgb,
            sampling: Sampling::Bilinear,
            device_generation: 0,
        }
    }

    #[test]
    fn cache_reports_hit_after_insert_and_miss_before() {
        let mut cache = TextureCache::default();
        let missing = cache.get(&key(1));
        assert!(missing.is_none());
        assert_eq!(cache.misses(), 1);
        assert_eq!(cache.hits(), 0);

        let entry = TextureEntry { id: 7, bytes: 128 };
        cache.insert(key(1), entry);
        let hit = cache.get(&key(1)).expect("resident");
        assert_eq!(hit.id, 7);
        assert_eq!(cache.hits(), 1);
        assert_eq!(cache.resident_bytes(), 128);
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn cache_keys_separate_colour_and_sampling() {
        let mut cache = TextureCache::default();
        let entry = TextureEntry { id: 1, bytes: 64 };
        cache.insert(key(9), entry);

        let mut premultiplied = key(9);
        premultiplied.color = ColorInterpretation::PremultipliedSrgb;
        assert!(cache.get(&premultiplied).is_none());

        let mut nearest = key(9);
        nearest.sampling = Sampling::Nearest;
        assert!(cache.get(&nearest).is_none());
        assert_eq!(cache.misses(), 2);
    }

    #[test]
    fn clear_drops_entries_and_resident_bytes() {
        let mut cache = TextureCache::default();
        cache.insert(key(3), TextureEntry { id: 2, bytes: 96 });
        cache.clear();
        assert!(cache.is_empty());
        assert_eq!(cache.resident_bytes(), 0);
    }

    #[test]
    fn telemetry_accumulates_upload_readback_and_resident() {
        let mut telemetry = GpuTelemetry::default();
        telemetry.record_upload(512);
        telemetry.record_upload(256);
        telemetry.record_readback(1024);
        telemetry.observe_resident(2048);
        telemetry.observe_resident(512);
        assert_eq!(telemetry.upload_calls, 2);
        assert_eq!(telemetry.upload_bytes, 768);
        assert_eq!(telemetry.readback_calls, 1);
        assert_eq!(telemetry.readback_bytes, 1024);
        assert_eq!(telemetry.vram_peak_bytes, 2048);
    }
}
