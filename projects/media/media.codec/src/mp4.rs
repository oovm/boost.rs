//! Minimal ISO base media file format (MP4) muxer, written from the
//! specification with no third-party container library.
//!
//! Sample data streams into a `mdat` as it is produced — frames never sit in
//! memory until the end of the render — and the `moov` metadata is written
//! after it once the sample table is complete. Every sample is its own
//! chunk, which keeps `stsc` at one entry and makes chunk offsets derivable
//! from the sample sizes alone.
//!
//! The muxer is codec-agnostic: it stamps whatever four-character code and
//! sample-entry children the caller passes (`jpeg` for the portable backend,
//! `avc1` with an `avcC` for a hardware H.264 path, `sowt` for PCM audio).

use std::{
    fs::File,
    io::{BufWriter, Seek, SeekFrom, Write},
    path::Path,
};

use media_types::Error;

/// Ticks per second on the video track: exact durations for every whole
/// frame rate without fractional ticks.
pub const VIDEO_TIMESCALE: u32 = 1_000_000;

/// One video track: the sample entry identity plus codec-specific children.
pub struct VideoParams {
    /// Sample entry four-character code, e.g. `*b"jpeg"` or `*b"avc1"`.
    pub fourcc: [u8; 4],
    /// Encoded frame width in pixels.
    pub width: u16,
    /// Encoded frame height in pixels.
    pub height: u16,
    /// Ticks per second on the video track. A rational frame rate declares its
    /// exact numerator here (NTSC: 30 000 ticks, 1 001 ticks per frame) so the
    /// sample table never rounds the clock.
    pub timescale: u32,
    /// Serialised child boxes of the sample entry (`avcC`, `pasp`, ...).
    pub entry_children: Vec<u8>,
}

/// One audio track.
pub struct AudioParams {
    /// Sample entry four-character code, e.g. `*b"sowt"` (PCM16 little
    /// endian) or `*b"mp4a"`.
    pub fourcc: [u8; 4],
    /// Sample rate in Hz; it doubles as the track timescale.
    pub sample_rate: u32,
    /// Channel count (1 or 2).
    pub channels: u16,
    /// Bits per sample (16 for the PCM path).
    pub bits: u16,
    /// Serialised child boxes of the sample entry (`esds`, `Qclt`, ...).
    pub entry_children: Vec<u8>,
}

/// Per-track sample bookkeeping collected while data streams out.
struct Track {
    sizes: Vec<u32>,
    durations: Vec<u32>,
    timescale: u32,
    /// Per-sample sync flag; only meaningful on the video track.
    syncs: Vec<bool>,
}

impl Track {
    fn new(timescale: u32) -> Self {
        Self { sizes: Vec::new(), durations: Vec::new(), timescale, syncs: Vec::new() }
    }

    fn push(&mut self, size: usize, duration: u32, sync: bool) -> Result<(), Error> {
        if size > u32::MAX as usize {
            return Err(Error::encode("mp4: sample larger than 4 GiB"));
        }
        self.sizes.push(size as u32);
        self.durations.push(duration);
        self.syncs.push(sync);
        Ok(())
    }

    fn duration_ticks(&self) -> u64 {
        self.durations.iter().map(|&d| u64::from(d)).sum()
    }
}

/// An open MP4 file being written sample by sample.
pub struct Muxer {
    file: BufWriter<File>,
    /// File offset of the 64-bit size field inside the `mdat` header.
    mdat_size_offset: u64,
    mdat_bytes: u64,
    mdat_payload_start: u64,
    video: Track,
    audio: Option<Track>,
    video_params: VideoParams,
    audio_params: Option<AudioParams>,
}

fn io_error(context: &str, error: std::io::Error) -> Error {
    Error::encode(format!("{context}: {error}"))
}

/// Appends a 32-bit box header plus body.
fn box_out(out: &mut Vec<u8>, fourcc: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(&((body.len() + 8) as u32).to_be_bytes());
    out.extend_from_slice(fourcc);
    out.extend_from_slice(body);
}

/// Appends a full box (version byte and 24-bit flags ahead of the body).
fn full_box(out: &mut Vec<u8>, fourcc: &[u8; 4], version: u8, flags: u32, body: &[u8]) {
    let mut padded = Vec::with_capacity(4 + body.len());
    padded.push(version);
    padded.extend_from_slice(&flags.to_be_bytes()[1..]);
    padded.extend_from_slice(body);
    box_out(out, fourcc, &padded);
}

/// Identity transform matrix (three 16.16 / 2.30 columns, big endian).
const MATRIX: [u8; 36] = {
    let mut m = [0u8; 36];
    m[3] = 1; // a = 0x00010000
    m[11] = 1; // b = 0x00010000
    m[32] = 0x40; // u = 0x40000000
    m
};

impl Muxer {
    /// Creates `path` and writes the `ftyp` and the `mdat` header.
    pub fn open(path: &Path, video: VideoParams, audio: Option<AudioParams>) -> Result<Self, Error> {
        if audio.as_ref().is_some_and(|a| a.channels == 0 || a.channels > 2) {
            return Err(Error::invalid_input("mp4: audio channels must be 1 or 2"));
        }
        if audio.as_ref().is_some_and(|a| a.sample_rate == 0) {
            return Err(Error::invalid_input("mp4: audio sample rate must be positive"));
        }
        if video.timescale == 0 {
            return Err(Error::invalid_input("mp4: video timescale must be positive"));
        }
        let file = File::create(path).map_err(|e| io_error(&format!("create {}", path.display()), e))?;
        let mut file = BufWriter::new(file);

        let mut ftyp = Vec::new();
        ftyp.extend_from_slice(b"isom");
        ftyp.extend_from_slice(&0x0000_0200u32.to_be_bytes());
        ftyp.extend_from_slice(b"isomiso2mp41");
        let mut head = Vec::new();
        box_out(&mut head, b"ftyp", &ftyp);

        // 64-bit `mdat` header: size field = 1, then the real 64-bit size.
        // The fixed 16-byte header lets the payload start be known upfront.
        head.extend_from_slice(&1u32.to_be_bytes());
        head.extend_from_slice(b"mdat");
        let mdat_size_offset = head.len() as u64;
        head.extend_from_slice(&0u64.to_be_bytes());

        let mdat_payload_start = head.len() as u64;
        file.write_all(&head).map_err(|e| io_error("write header", e))?;

        Ok(Self {
            file,
            mdat_size_offset,
            mdat_bytes: 0,
            mdat_payload_start,
            video: Track::new(video.timescale),
            audio: audio.as_ref().map(|a| Track::new(a.sample_rate)),
            video_params: video,
            audio_params: audio,
        })
    }

    /// Appends one encoded video sample of `duration` ticks.
    ///
    /// `sync` marks a random-access point (an IDR keyframe for H.264); when
    /// any sample is not sync, the track gets an `stss` listing the sync
    /// samples so seeking does not guess.
    pub fn write_video_sample(&mut self, data: &[u8], duration: u32, sync: bool) -> Result<(), Error> {
        self.video.push(data.len(), duration, sync)?;
        self.file.write_all(data).map_err(|e| io_error("write video sample", e))?;
        self.mdat_bytes += data.len() as u64;
        Ok(())
    }

    /// Replaces the video sample entry's child boxes before `finish`.
    ///
    /// A hardware encoder only reveals its parameter set (`avcC`) after the
    /// first frame, while the muxer streams `mdat` from frame one — the
    /// children therefore have to be attachable after opening.
    pub fn set_video_entry_children(&mut self, children: Vec<u8>) {
        self.video_params.entry_children = children;
    }

    /// Appends one encoded audio sample of `duration` ticks.
    pub fn write_audio_sample(&mut self, data: &[u8], duration: u32) -> Result<(), Error> {
        if self.audio.is_none() {
            return Err(Error::invalid_input("mp4: this file was opened without an audio track"));
        }
        self.audio.as_mut().expect("checked").push(data.len(), duration, true)?;
        self.file.write_all(data).map_err(|e| io_error("write audio sample", e))?;
        self.mdat_bytes += data.len() as u64;
        Ok(())
    }

    /// Patches the `mdat` size and appends the `moov`. Consumes the muxer,
    /// flushing the writer and closing the file.
    pub fn finish(mut self) -> Result<(), Error> {
        let moov = self.build_moov();
        let mdat_size_offset = self.mdat_size_offset;
        let total = 16 + self.mdat_bytes;
        self.file.flush().map_err(|e| io_error("flush mdat", e))?;
        let mut inner = self.file.into_inner().map_err(|e| io_error("close buffer", e.into_error()))?;
        inner.seek(SeekFrom::Start(mdat_size_offset)).map_err(|e| io_error("seek mdat size", e))?;
        inner.write_all(&total.to_be_bytes()).map_err(|e| io_error("patch mdat size", e))?;
        inner.seek(SeekFrom::End(0)).map_err(|e| io_error("seek end", e))?;
        inner.write_all(&moov).map_err(|e| io_error("write moov", e))?;
        inner.flush().map_err(|e| io_error("flush moov", e))
    }

    fn build_moov(&self) -> Vec<u8> {
        let mut moov = Vec::new();
        let video_seconds_ms = |track: &Track| track.duration_ticks() * 1000 / u64::from(track.timescale);
        let video_duration = video_seconds_ms(&self.video);
        let duration = self.audio.as_ref().map_or(video_duration, |a| video_duration.max(video_seconds_ms(a)));

        let mut mvhd = Vec::new();
        mvhd.extend_from_slice(&[0; 8]); // creation
        mvhd.extend_from_slice(&[0; 8]); // modification
        mvhd.extend_from_slice(&1000u32.to_be_bytes());
        mvhd.extend_from_slice(&duration.to_be_bytes());
        mvhd.extend_from_slice(&0x0001_0000u32.to_be_bytes()); // rate 1.0
        mvhd.extend_from_slice(&0x0100u16.to_be_bytes()); // volume 1.0
        mvhd.extend_from_slice(&[0; 10]); // reserved
        mvhd.extend_from_slice(&MATRIX);
        mvhd.extend_from_slice(&[0; 24]); // pre_defined
        mvhd.extend_from_slice(&3u32.to_be_bytes()); // next track id
        full_box(&mut moov, b"mvhd", 1, 0, &mvhd);

        moov.extend_from_slice(&self.build_trak(1, &self.video, &self.video_params.entry_children, true));
        if let (Some(track), Some(params)) = (&self.audio, &self.audio_params) {
            moov.extend_from_slice(&self.build_trak(2, track, &params.entry_children, false));
        }

        let mut out = Vec::new();
        box_out(&mut out, b"moov", &moov);
        out
    }

    fn build_trak(&self, id: u32, track: &Track, entry_children: &[u8], is_video: bool) -> Vec<u8> {
        let mut trak = Vec::new();
        let duration_ticks = track.duration_ticks();
        let duration_ms = duration_ticks * 1000 / u64::from(track.timescale);

        // --- tkhd ---
        let mut tkhd = Vec::new();
        tkhd.extend_from_slice(&[0; 8]); // creation
        tkhd.extend_from_slice(&[0; 8]); // modification
        tkhd.extend_from_slice(&id.to_be_bytes());
        tkhd.extend_from_slice(&[0; 4]); // reserved
        tkhd.extend_from_slice(&duration_ms.to_be_bytes());
        tkhd.extend_from_slice(&[0; 8]); // reserved
        tkhd.extend_from_slice(&0u16.to_be_bytes()); // layer
        tkhd.extend_from_slice(&0u16.to_be_bytes()); // alternate group
        let volume: u16 = if is_video { 0 } else { 0x0100 };
        tkhd.extend_from_slice(&volume.to_be_bytes());
        tkhd.extend_from_slice(&[0; 2]); // reserved
        tkhd.extend_from_slice(&MATRIX);
        if is_video {
            tkhd.extend_from_slice(&(u32::from(self.video_params.width) << 16).to_be_bytes());
            tkhd.extend_from_slice(&(u32::from(self.video_params.height) << 16).to_be_bytes());
        }
        else {
            tkhd.extend_from_slice(&[0; 8]); // width/height zero for audio
        }
        // flags: enabled | in movie | (preview for video)
        full_box(&mut trak, b"tkhd", 1, if is_video { 7 } else { 3 }, &tkhd);

        let mut mdia = Vec::new();

        // --- mdhd ---
        let mut mdhd = Vec::new();
        mdhd.extend_from_slice(&[0; 8]);
        mdhd.extend_from_slice(&[0; 8]);
        mdhd.extend_from_slice(&track.timescale.to_be_bytes());
        mdhd.extend_from_slice(&duration_ticks.to_be_bytes());
        mdhd.extend_from_slice(&0x55C4u16.to_be_bytes()); // "und"
        mdhd.extend_from_slice(&0u16.to_be_bytes());
        full_box(&mut mdia, b"mdhd", 1, 0, &mdhd);

        // --- hdlr ---
        let mut hdlr = Vec::new();
        hdlr.extend_from_slice(&0u32.to_be_bytes());
        hdlr.extend_from_slice(if is_video { b"vide" } else { b"soun" });
        hdlr.extend_from_slice(&[0; 12]);
        hdlr.push(0); // empty name
        full_box(&mut mdia, b"hdlr", 0, 0, &hdlr);

        let mut minf = Vec::new();
        if is_video {
            full_box(&mut minf, b"vmhd", 1, 1, &[0; 8]); // graphicsmode 0, opcolor 0
        }
        else {
            full_box(&mut minf, b"smhd", 0, 0, &[0; 4]); // balance 0
        }

        // --- dinf > dref > url (self-contained) ---
        let mut dref_body = Vec::new();
        dref_body.extend_from_slice(&1u32.to_be_bytes());
        let mut url = Vec::new();
        full_box(&mut url, b"url ", 0, 1, &[]);
        dref_body.extend_from_slice(&url);
        let mut dinf = Vec::new();
        full_box(&mut dinf, b"dref", 0, 0, &dref_body);
        box_out(&mut minf, b"dinf", &dinf);

        let mut stbl = Vec::new();
        stbl.extend_from_slice(&self.build_stsd(is_video, entry_children));
        stbl.extend_from_slice(&build_stts(&track.durations));

        // One sample per chunk: a single stsc entry covers the whole track.
        let mut stsc = Vec::new();
        stsc.extend_from_slice(&1u32.to_be_bytes()); // entry count
        stsc.extend_from_slice(&1u32.to_be_bytes()); // first chunk
        stsc.extend_from_slice(&1u32.to_be_bytes()); // samples per chunk
        stsc.extend_from_slice(&1u32.to_be_bytes()); // sample description index
        full_box(&mut stbl, b"stsc", 0, 0, &stsc);

        // --- stsz ---
        let uniform = track.sizes.first().is_some_and(|&first| track.sizes.iter().all(|&s| s == first));
        let shared_size = if uniform { track.sizes.first().copied().unwrap_or(0) } else { 0 };
        let mut stsz = Vec::new();
        stsz.extend_from_slice(&shared_size.to_be_bytes());
        stsz.extend_from_slice(&(track.sizes.len() as u32).to_be_bytes());
        if !uniform {
            for &size in &track.sizes {
                stsz.extend_from_slice(&size.to_be_bytes());
            }
        }
        full_box(&mut stbl, b"stsz", 0, 0, &stsz);

        // --- stco: every sample is its own chunk, offsets accumulate ---
        let mut stco = Vec::new();
        stco.extend_from_slice(&(track.sizes.len() as u32).to_be_bytes());
        let mut offset = self.mdat_payload_start;
        for &size in &track.sizes {
            if offset > u32::MAX as u64 {
                break; // a >4 GiB file needs `co64`; out of scope for the fallback
            }
            stco.extend_from_slice(&(offset as u32).to_be_bytes());
            offset += u64::from(size);
        }
        full_box(&mut stbl, b"stco", 0, 0, &stco);

        // --- stss: only needed once some sample is not a random-access point ---
        if is_video && track.syncs.iter().any(|&sync| !sync) {
            let mut stss = Vec::new();
            let syncs: Vec<u32> = track.syncs.iter().enumerate().filter(|&(_, &sync)| sync).map(|(index, _)| (index + 1) as u32).collect();
            stss.extend_from_slice(&(syncs.len() as u32).to_be_bytes());
            for sample in syncs {
                stss.extend_from_slice(&sample.to_be_bytes());
            }
            full_box(&mut stbl, b"stss", 0, 0, &stss);
        }

        box_out(&mut minf, b"stbl", &stbl);
        box_out(&mut mdia, b"minf", &minf);
        box_out(&mut trak, b"mdia", &mdia);

        let mut out = Vec::new();
        box_out(&mut out, b"trak", &trak);
        out
    }

    fn build_stsd(&self, is_video: bool, entry_children: &[u8]) -> Vec<u8> {
        let mut entry = Vec::new();
        let fourcc;
        if is_video {
            let params = &self.video_params;
            fourcc = params.fourcc;
            entry.extend_from_slice(&[0; 6]); // reserved
            entry.extend_from_slice(&1u16.to_be_bytes()); // data reference index
            entry.extend_from_slice(&[0; 4]); // pre_defined + reserved
            entry.extend_from_slice(&[0; 12]); // pre_defined[3]
            entry.extend_from_slice(&params.width.to_be_bytes());
            entry.extend_from_slice(&params.height.to_be_bytes());
            entry.extend_from_slice(&0x0048_0000u32.to_be_bytes()); // 72 dpi horizontal
            entry.extend_from_slice(&0x0048_0000u32.to_be_bytes()); // 72 dpi vertical
            entry.extend_from_slice(&0u32.to_be_bytes()); // reserved
            entry.extend_from_slice(&1u32.to_be_bytes()); // frame count
            entry.extend_from_slice(&[0; 32]); // compressor name
            entry.extend_from_slice(&24u16.to_be_bytes()); // depth
            entry.extend_from_slice(&(-1i16).to_be_bytes()); // pre_defined
        }
        else {
            let params = self.audio_params.as_ref().expect("audio track implies params");
            fourcc = params.fourcc;
            entry.extend_from_slice(&[0; 6]); // reserved
            entry.extend_from_slice(&1u16.to_be_bytes()); // data reference index
            entry.extend_from_slice(&[0; 4]); // version + revision
            entry.extend_from_slice(&0u32.to_be_bytes()); // reserved
            entry.extend_from_slice(&params.channels.to_be_bytes());
            entry.extend_from_slice(&params.bits.to_be_bytes());
            entry.extend_from_slice(&[0; 4]); // pre_defined + reserved
            entry.extend_from_slice(&(params.sample_rate << 16).to_be_bytes()); // 16.16 rate
        }
        entry.extend_from_slice(entry_children);

        let mut body = Vec::new();
        box_out(&mut body, &fourcc, &entry);
        let mut stsd = Vec::new();
        stsd.extend_from_slice(&1u32.to_be_bytes()); // entry count
        stsd.extend_from_slice(&body);
        let mut out = Vec::new();
        full_box(&mut out, b"stsd", 0, 0, &stsd);
        out
    }
}

/// Run-length encodes the sample durations into an `stts` box.
fn build_stts(durations: &[u32]) -> Vec<u8> {
    let mut body = Vec::new();
    let mut runs: Vec<(u32, u32)> = Vec::new(); // (count, delta)
    for &d in durations {
        match runs.last_mut() {
            Some((count, delta)) if *delta == d => *count += 1,
            _ => runs.push((1, d)),
        }
    }
    body.extend_from_slice(&(runs.len() as u32).to_be_bytes());
    for (count, delta) in runs {
        body.extend_from_slice(&count.to_be_bytes());
        body.extend_from_slice(&delta.to_be_bytes());
    }
    let mut out = Vec::new();
    full_box(&mut out, b"stts", 0, 0, &body);
    out
}

