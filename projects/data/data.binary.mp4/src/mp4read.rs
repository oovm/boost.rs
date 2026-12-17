//! Reading back the video sample table of an MP4 this crate wrote.
//!
//! The portable encoder muxes one JPEG sample per frame with a `jpeg` sample
//! entry. AVFoundation does not open that entry, while ImageIO decodes the
//! JPEG frames themselves, so the macOS import path reaches the samples
//! through this reader instead of through the system demuxer.
//!
//! Only the layout [`crate::mp4::Muxer`] produces is understood: one sample
//! per chunk, with `stsd`, `stts`, `stsz`, `stco` (or `co64`) and a single
//! `stsc` entry. Anything else is reported as unsupported rather than guessed
//! at — this reader never pretends to be a general MP4 demuxer.

use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

use crate::Error;

/// Where the encoded samples of one video track live.
#[derive(Debug)]
pub struct VideoTrack {
    /// Sample entry four-character code (`jpeg` for the portable backend).
    pub fourcc: [u8; 4],
    /// Declared frame width in pixels.
    pub width: u16,
    /// Declared frame height in pixels.
    pub height: u16,
    /// Ticks per second for [`VideoTrack::durations`].
    pub timescale: u32,
    /// Byte offset and length of every sample, in presentation order.
    pub samples: Vec<(u64, u32)>,
    /// Duration of every sample, in track ticks.
    pub durations: Vec<u32>,
}

impl VideoTrack {
    /// Index of the sample covering `seconds`, clamped to the last sample.
    pub fn sample_at(&self, seconds: f64) -> usize {
        if self.samples.is_empty() {
            return 0;
        }
        let target = (seconds.max(0.0) * f64::from(self.timescale.max(1))) as u64;
        let mut elapsed = 0u64;
        for (index, &duration) in self.durations.iter().enumerate() {
            elapsed += u64::from(duration);
            if target < elapsed {
                return index;
            }
        }
        self.durations.len().saturating_sub(1)
    }

    /// Reads one encoded sample's bytes.
    pub fn read_sample(&self, path: &Path, index: usize) -> Result<Vec<u8>, Error> {
        let &(offset, size) =
            self.samples.get(index).ok_or_else(|| Error::media(format!("mp4read: {} has no video sample {index}", path.display())))?;
        let mut file = File::open(path).map_err(|error| Error::media(format!("mp4read: open {}: {error}", path.display())))?;
        file.seek(SeekFrom::Start(offset)).map_err(|error| Error::media(format!("mp4read: seek {}: {error}", path.display())))?;
        let mut bytes = vec![0u8; size as usize];
        file.read_exact(&mut bytes).map_err(|error| Error::media(format!("mp4read: read {}: {error}", path.display())))?;
        Ok(bytes)
    }
}

fn malformed(context: &str) -> Error {
    Error::media(format!("mp4read: {context}"))
}

/// Reads the first `vide` track of `path`.
///
/// A file this crate did not write may not parse at all; the caller treats
/// that as "not a portable delivery" and falls back to its own importer.
/// Public so a delivery's own sample table can be read back and checked
/// against what the render reported.
pub fn read_video_track(path: &Path) -> Result<VideoTrack, Error> {
    let moov = find_box_body(path, b"moov")?;
    let tracks = child_boxes(&moov)?;
    for &(kind, body) in &tracks {
        if &kind != b"trak" {
            continue;
        }
        let Some(media) = find(&child_boxes(body)?, b"mdia")
        else {
            continue;
        };
        let media_boxes = child_boxes(media)?;
        let Some(handler) = find(&media_boxes, b"hdlr")
        else {
            continue;
        };
        if handler.len() < 12 || &handler[8..12] != b"vide" {
            continue;
        }
        let Some(header) = find(&media_boxes, b"mdhd")
        else {
            continue;
        };
        let timescale = read_timescale(header)?;
        let Some(container) = find(&media_boxes, b"minf")
        else {
            continue;
        };
        let Some(table) = find(&child_boxes(container)?, b"stbl")
        else {
            continue;
        };
        let table = child_boxes(table)?;
        let Some(entry) = find(&table, b"stsd")
        else {
            continue;
        };
        let (fourcc, width, height) = read_sample_entry(entry)?;
        let durations = read_durations(&find(&table, b"stts").ok_or_else(|| malformed("video track has no stts"))?)?;
        let sizes = read_sizes(&find(&table, b"stsz").ok_or_else(|| malformed("video track has no stsz"))?)?;
        let offsets = match (find(&table, b"stco"), find(&table, b"co64")) {
            (Some(stco), _) => read_offsets(stco, false)?,
            (None, Some(co64)) => read_offsets(co64, true)?,
            (None, None) => return Err(malformed("video track has no chunk offsets")),
        };
        check_one_sample_per_chunk(&find(&table, b"stsc").ok_or_else(|| malformed("video track has no stsc"))?)?;
        if sizes.len() != offsets.len() {
            return Err(malformed("sample sizes and chunk offsets disagree"));
        }
        let samples = offsets.iter().copied().zip(sizes.iter().copied()).collect();
        return Ok(VideoTrack { fourcc, width, height, timescale, samples, durations });
    }
    Err(malformed("file has no video track"))
}

/// Reads the body of the first top-level box with `kind`.
fn find_box_body(path: &Path, kind: &[u8; 4]) -> Result<Vec<u8>, Error> {
    let mut file = File::open(path).map_err(|error| Error::media(format!("mp4read: open {}: {error}", path.display())))?;
    let length = file.metadata().map_err(|error| Error::media(format!("mp4read: stat {}: {error}", path.display())))?.len();
    let mut offset = 0u64;
    while offset + 8 <= length {
        file.seek(SeekFrom::Start(offset)).map_err(|error| Error::media(format!("mp4read: seek {}: {error}", path.display())))?;
        let mut header = [0u8; 8];
        file.read_exact(&mut header).map_err(|error| Error::media(format!("mp4read: read {}: {error}", path.display())))?;
        let mut size = u64::from(u32::from_be_bytes([header[0], header[1], header[2], header[3]]));
        let mut header_len = 8u64;
        if size == 1 {
            let mut large = [0u8; 8];
            file.read_exact(&mut large).map_err(|error| Error::media(format!("mp4read: read {}: {error}", path.display())))?;
            size = u64::from_be_bytes(large);
            header_len = 16;
        }
        else if size == 0 {
            size = length - offset;
        }
        if size < header_len || offset.saturating_add(size) > length {
            return Err(malformed("truncated top-level box"));
        }
        if &header[4..8] == kind {
            // A sample table is small; a gigantic `moov` is not one of ours.
            let body = size - header_len;
            if body > (64 << 20) {
                return Err(malformed("metadata box is implausibly large"));
            }
            let mut data = vec![0u8; body as usize];
            file.read_exact(&mut data).map_err(|error| Error::media(format!("mp4read: read {}: {error}", path.display())))?;
            return Ok(data);
        }
        offset = offset.checked_add(size).ok_or_else(|| malformed("box offset overflow"))?;
    }
    Err(malformed("file has no moov box"))
}

/// Splits a container body into its child boxes.
fn child_boxes(data: &[u8]) -> Result<Vec<([u8; 4], &[u8])>, Error> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + 8 <= data.len() {
        let declared = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]);
        let mut kind = [0u8; 4];
        kind.copy_from_slice(&data[pos + 4..pos + 8]);
        let (size, header) = match declared {
            0 => (data.len() - pos, 8usize),
            1 => {
                if pos + 16 > data.len() {
                    return Err(malformed("truncated large box"));
                }
                let mut large = [0u8; 8];
                large.copy_from_slice(&data[pos + 8..pos + 16]);
                (u64::from_be_bytes(large) as usize, 16usize)
            }
            other => (other as usize, 8usize),
        };
        if size < header || pos + size > data.len() {
            return Err(malformed("truncated box"));
        }
        out.push((kind, &data[pos + header..pos + size]));
        pos += size;
    }
    Ok(out)
}

fn find<'a>(boxes: &[([u8; 4], &'a [u8])], kind: &[u8; 4]) -> Option<&'a [u8]> {
    boxes.iter().find(|(name, _)| name == kind).map(|(_, body)| *body)
}

fn read_u16(data: &[u8], at: usize) -> Result<u16, Error> {
    data.get(at..at + 2).map(|bytes| u16::from_be_bytes([bytes[0], bytes[1]])).ok_or_else(|| malformed("truncated field"))
}

fn read_u32(data: &[u8], at: usize) -> Result<u32, Error> {
    data.get(at..at + 4).map(|bytes| u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])).ok_or_else(|| malformed("truncated field"))
}

fn read_u64(data: &[u8], at: usize) -> Result<u64, Error> {
    let mut value = [0u8; 8];
    value.copy_from_slice(data.get(at..at + 8).ok_or_else(|| malformed("truncated field"))?);
    Ok(u64::from_be_bytes(value))
}

/// `mdhd`: the track timescale sits after the version-dependent timestamps.
fn read_timescale(mdhd: &[u8]) -> Result<u32, Error> {
    match mdhd.first().copied() {
        Some(1) => read_u32(mdhd, 20),
        Some(0) => read_u32(mdhd, 12),
        _ => Err(malformed("unknown mdhd version")),
    }
}

/// `stsd`: the first entry's four-character code and declared frame size.
fn read_sample_entry(stsd: &[u8]) -> Result<([u8; 4], u16, u16), Error> {
    let count = read_u32(stsd, 4)?;
    if count == 0 {
        return Err(malformed("stsd has no sample entry"));
    }
    // Version and flags, entry count, box header, then the 24-byte visual
    // sample entry preamble that ends with the declared frame size.
    let mut fourcc = [0u8; 4];
    fourcc.copy_from_slice(stsd.get(12..16).ok_or_else(|| malformed("truncated stsd entry"))?);
    let width = read_u16(stsd, 16 + 24)?;
    let height = read_u16(stsd, 16 + 26)?;
    Ok((fourcc, width, height))
}

/// `stts`: one duration per sample, expanded from the run-length table.
fn read_durations(stts: &[u8]) -> Result<Vec<u32>, Error> {
    let runs = read_u32(stts, 4)? as usize;
    let mut out = Vec::new();
    for run in 0..runs {
        let at = 8 + run * 8;
        let count = read_u32(stts, at)?;
        let delta = read_u32(stts, at + 4)?;
        if out.len() + count as usize > 1_000_000 {
            return Err(malformed("stts declares implausibly many samples"));
        }
        out.extend(std::iter::repeat_n(delta, count as usize));
    }
    Ok(out)
}

/// `stsz`: one size per sample.
fn read_sizes(stsz: &[u8]) -> Result<Vec<u32>, Error> {
    let uniform = read_u32(stsz, 4)?;
    let count = read_u32(stsz, 8)? as usize;
    if uniform != 0 {
        return Ok(vec![uniform; count]);
    }
    if count > 1_000_000 {
        return Err(malformed("stsz declares implausibly many samples"));
    }
    let mut out = Vec::with_capacity(count);
    for index in 0..count {
        out.push(read_u32(stsz, 12 + index * 4)?);
    }
    Ok(out)
}

/// `stco` / `co64`: one chunk offset per sample in this crate's layout.
fn read_offsets(box_body: &[u8], wide: bool) -> Result<Vec<u64>, Error> {
    let count = read_u32(box_body, 4)? as usize;
    if count > 1_000_000 {
        return Err(malformed("chunk table declares implausibly many entries"));
    }
    let mut out = Vec::with_capacity(count);
    for index in 0..count {
        let offset = if wide { read_u64(box_body, 8 + index * 8)? } else { u64::from(read_u32(box_body, 8 + index * 4)?) };
        out.push(offset);
    }
    Ok(out)
}

/// Rejects a file whose chunking is not the muxer's one-sample-per-chunk.
fn check_one_sample_per_chunk(stsc: &[u8]) -> Result<(), Error> {
    let entries = read_u32(stsc, 4)?;
    let first_chunk = read_u32(stsc, 8)?;
    let samples_per_chunk = read_u32(stsc, 12)?;
    if entries != 1 || first_chunk != 1 || samples_per_chunk != 1 {
        return Err(Error::unsupported("mp4read: only one sample per chunk is supported"));
    }
    Ok(())
}
