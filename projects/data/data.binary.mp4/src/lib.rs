//! ISO base media MP4 bitstream owner: the progressive muxer and the sample
//! table reader used by portable video backends.
//!
//! This crate owns only the container layout: boxes, sample tables, chunk
//! offsets and the progressive `moov`/`mdat` interleaving. Codec payloads and
//! host bridges stay in the media layer.
#![warn(missing_docs)]

use std::fmt;

/// A failure while writing or reading an MP4 bitstream.
#[derive(Debug)]
pub struct Error {
    /// Stable code matching the media error contract.
    pub code: &'static str,
    /// Human-readable detail.
    pub message: String,
}

impl Error {
    /// An input contract was violated.
    #[must_use]
    pub fn invalid_input(message: impl Into<String>) -> Self {
        Self { code: "invalid_input", message: message.into() }
    }

    /// The encoder backend failed.
    #[must_use]
    pub fn encode(message: impl Into<String>) -> Self {
        Self { code: "encode", message: message.into() }
    }

    /// Imported media could not be opened or decoded.
    #[must_use]
    pub fn media(message: impl Into<String>) -> Self {
        Self { code: "media", message: message.into() }
    }

    /// The requested container feature is not supported.
    #[must_use]
    pub fn unsupported(message: impl Into<String>) -> Self {
        Self { code: "unsupported_platform", message: message.into() }
    }

    /// An I/O step failed.
    #[must_use]
    pub fn io(message: impl Into<String>) -> Self {
        Self { code: "io", message: message.into() }
    }

    /// The stable code for hosts.
    #[must_use]
    pub fn code(&self) -> &'static str {
        self.code
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(value: std::io::Error) -> Self {
        Self::io(value.to_string())
    }
}

pub mod mp4;
pub mod mp4read;

#[cfg(test)]
mod tests {
    use super::{Error, mp4::{AudioParams, Muxer, VideoParams}, mp4read::read_video_track};
    use std::path::PathBuf;

    fn temp_path(label: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("clock").as_nanos();
        std::env::temp_dir().join(format!("data-binary-mp4-{}-{nanos}-{label}.mp4", std::process::id()))
    }

    #[test]
    fn muxer_round_trips_video_samples_and_durations() {
        let path = temp_path("video");
        let mut muxer = Muxer::open(
            &path,
            VideoParams { fourcc: *b"jpeg", width: 64, height: 48, timescale: 30_000, entry_children: Vec::new() },
            Some(AudioParams { fourcc: *b"sowt", sample_rate: 44_100, channels: 2, bits: 16, entry_children: Vec::new() }),
        )
        .expect("open muxer");
        muxer.write_video_sample(&[1, 2, 3], 1_001, true).expect("first frame");
        muxer.write_video_sample(&[4, 5, 6, 7], 1_001, false).expect("second frame");
        muxer.write_audio_sample(&[0u8; 8], 4).expect("audio chunk");
        muxer.finish().expect("finish");

        let track = read_video_track(&path).expect("read track");
        assert_eq!(&track.fourcc, b"jpeg");
        assert_eq!((track.width, track.height), (64, 48));
        assert_eq!(track.timescale, 30_000);
        assert_eq!(track.durations, vec![1_001, 1_001]);
        assert_eq!(track.samples.len(), 2);
        assert_eq!(track.read_sample(&path, 0).expect("sample 0"), vec![1, 2, 3]);
        assert_eq!(track.read_sample(&path, 1).expect("sample 1"), vec![4, 5, 6, 7]);
        assert_eq!(track.sample_at(0.0), 0);
        assert_eq!(track.sample_at(0.04), 1);
        assert_eq!(track.sample_at(5.0), 1, "clamped to the last sample");
        let missing = track.read_sample(&path, 2).expect_err("out of range sample");
        assert_eq!(missing.code(), "media");

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn invalid_parameters_and_foreign_files_report_codes() {
        let path = temp_path("bad");
        let error = Muxer::open(
            &path,
            VideoParams { fourcc: *b"jpeg", width: 16, height: 16, timescale: 24, entry_children: Vec::new() },
            Some(AudioParams { fourcc: *b"sowt", sample_rate: 44_100, channels: 0, bits: 16, entry_children: Vec::new() }),
        )
        .err()
        .expect("zero channels rejected");
        assert_eq!(error.code(), "invalid_input");
        assert!(matches!(
            Muxer::open(
                &path,
                VideoParams { fourcc: *b"jpeg", width: 16, height: 16, timescale: 0, entry_children: Vec::new() },
                None,
            ),
            Err(Error { code: "invalid_input", .. })
        ));

        let foreign = temp_path("foreign");
        std::fs::write(&foreign, b"not an mp4 at all").expect("write foreign file");
        let error = read_video_track(&foreign).expect_err("foreign bytes rejected");
        assert_eq!(error.code(), "media");
        assert!(error.to_string().contains("mp4read:"));

        let _ = std::fs::remove_file(&foreign);
    }
}
