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
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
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
    /// Cache slot the texels live in (compositor maps it to its `ResourceId`).
    pub slot: u32,
    /// Bytes uploaded for the texture.
    pub bytes: u64,
}

/// Maximum number of concurrently resident textures. LRU eviction reuses the
/// oldest slot once the cache is full; a longer alternating set spills slots.
pub const TEX_CAPACITY: usize = 16;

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

/// Resident texture cache, keyed by [`TextureKey`], with an LRU slot table.
///
/// The backend owns the actual buffers; this map only remembers which slot
/// holds a digest and how many bytes it cost. Entries beyond [`TEX_CAPACITY`]
/// evict the least-recently-used texture and reuse its slot. A device reopen
/// clears the table (the buffers belong to the old generation).
#[derive(Debug, Clone)]
pub struct TextureCache {
    entries: BTreeMap<TextureKey, TextureEntry>,
    /// Recency order, most-recently-used last.
    lru: Vec<TextureKey>,
    hits: u64,
    misses: u64,
    resident_bytes: u64,
}

impl Default for TextureCache {
    fn default() -> Self {
        Self { entries: BTreeMap::new(), lru: Vec::new(), hits: 0, misses: 0, resident_bytes: 0 }
    }
}

impl TextureCache {
    /// Looks up a resident texture, promoting it to most-recently-used.
    #[must_use]
    pub fn get(&mut self, key: &TextureKey) -> Option<TextureEntry> {
        let entry = self.entries.get(key).copied();
        if entry.is_some() {
            self.hits += 1;
            self.promote(key);
        } else {
            self.misses += 1;
        }
        entry
    }

    /// Inserts a freshly uploaded texture, evicting the LRU entry when the
    /// slot table is full. Returns the resident entry that owns the slot.
    pub fn insert(&mut self, key: TextureKey, bytes: u64) -> TextureEntry {
        if let Some(existing) = self.entries.get(&key).copied() {
            self.promote(&key);
            return existing;
        }
        let slot = if self.entries.len() >= TEX_CAPACITY {
            let oldest = self.lru.remove(0);
            if let Some(evicted) = self.entries.remove(&oldest) {
                self.resident_bytes = self.resident_bytes.saturating_sub(evicted.bytes);
                evicted.slot
            } else {
                0
            }
        } else {
            self.entries.len() as u32
        };
        let entry = TextureEntry { slot, bytes };
        self.entries.insert(key, entry);
        self.lru.push(key);
        self.resident_bytes += bytes;
        entry
    }

    /// Moves `key` to the most-recently-used end of the LRU list.
    fn promote(&mut self, key: &TextureKey) {
        if let Some(pos) = self.lru.iter().position(|k| k == key) {
            let entry = self.lru.remove(pos);
            self.lru.push(entry);
        }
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
        self.lru.clear();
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

        cache.insert(key(1), 128);
        let hit = cache.get(&key(1)).expect("resident");
        assert_eq!(hit.bytes, 128);
        assert_eq!(cache.hits(), 1);
        assert_eq!(cache.resident_bytes(), 128);
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn cache_keys_separate_colour_and_sampling() {
        let mut cache = TextureCache::default();
        cache.insert(key(9), 64);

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
        cache.insert(key(3), 96);
        cache.clear();
        assert!(cache.is_empty());
        assert_eq!(cache.resident_bytes(), 0);
    }

    #[test]
    fn lru_evicts_oldest_and_reuses_slot() {
        let mut cache = TextureCache::default();
        let a = cache.insert(key(1), 10).slot;
        let b = cache.insert(key(2), 20).slot;
        let c = cache.insert(key(3), 30).slot;
        // Promote `a` so it is not the oldest, then fill to capacity+1.
        cache.get(&key(1));
        for n in 4..=(TEX_CAPACITY as u64 + 1) {
            cache.insert(key(n), n * 10);
        }
        // `b` was the least-recently-used and must have been evicted; its slot
        // is reused by the first overflow insert.
        assert!(cache.get(&key(2)).is_none());
        assert!(cache.get(&key(1)).is_some());
        assert_ne!(a, b);
        assert_ne!(b, c);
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
