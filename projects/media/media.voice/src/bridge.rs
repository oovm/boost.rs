//! Running a declared bridged engine as a child process.
//!
//! A bridged backend is an engine with its own host process. This module owns
//! the parts that are the same for every such engine: the command line shape,
//! the word timings the engine writes, and the failure contract.
//!
//! It deliberately does not hide the process: the caller states the program and
//! the arguments. Nothing is downloaded, installed or retried here, and a failing
//! engine returns an error instead of falling back to another voice.
//!
//! Word timings arrive as SRT cues from engines that report them. They are the
//! measured alignment; a cue that only has estimated timing must not claim these
//! numbers.

use media_types::{Error, TimeBase};
use serde::{Deserialize, Serialize};

/// One resolved word or phrase boundary reported by the engine.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct WordTiming {
    /// Start in milliseconds from the beginning of the audio.
    pub start_ms: u64,
    /// End in milliseconds.
    pub end_ms: u64,
    /// Text the engine aligned.
    pub text: String,
}

impl WordTiming {
    /// Absolute frame range at `fps`, rounded to the nearest frame.
    #[must_use]
    pub fn frame_range(&self, fps: u32) -> [u32; 2] {
        self.frame_range_base(TimeBase::from_fps(fps.max(1)))
    }

    /// Absolute frame range on an exact rational time base, rounded to the
    /// nearest frame. Integer fps hints and rational rates must project through
    /// this one path so every entry lands the same word on the same frame.
    #[must_use]
    pub fn frame_range_base(&self, base: TimeBase) -> [u32; 2] {
        let num = u128::from(base.numerator());
        let den = u128::from(base.denominator()) * 1000;
        let start = (u128::from(self.start_ms) * num * 2 + den) / (den * 2);
        let end = (u128::from(self.end_ms) * num * 2 + den) / (den * 2);
        [start as u32, end.max(start + 1) as u32]
    }
}

/// One measured word placed on the project frame clock.
///
/// `range` is the authoritative half-open absolute frame interval after any
/// arrangement (such as inserted pauses). Cues, karaoke highlights and picture
/// timing consume this placed record instead of projecting milliseconds again.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct PlacedWord {
    /// Measured word text, unchanged by arrangement.
    pub text: String,
    /// Absolute half-open project frame range `[start, end)`.
    pub range: [u32; 2],
}

/// One program invocation: the executable and its arguments, nothing else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BridgeCommand {
    /// Program to start.
    pub program: String,
    /// Arguments in order.
    pub args: Vec<String>,
}

/// Parses the SRT the engine writes for word boundaries.
///
/// Only the timing and text are read; styling and cue numbering are ignored.
/// A block without a valid `start --> end` line is an error, because a partial
/// alignment that silently drops words would look like a successful run.
pub fn parse_word_srt(body: &str) -> Result<Vec<WordTiming>, Error> {
    let mut timings = Vec::new();
    for block in body.split("\n\n") {
        let mut lines = block.lines().filter(|line| !line.trim().is_empty());
        let Some(header) = lines.find(|line| line.contains("-->"))
        else {
            continue;
        };
        let (start, end) = header.split_once("-->").ok_or_else(|| Error::invalid_input("word subtitle header is not `start --> end`"))?;
        let start = parse_srt_time(start.trim())?;
        let end = parse_srt_time(end.trim())?;
        let text: String = lines.collect::<Vec<_>>().join(" ");
        if text.trim().is_empty() {
            continue;
        }
        if end <= start {
            return Err(Error::invalid_input(format!("word subtitle `{}` ends before it starts", text.trim())));
        }
        timings.push(WordTiming { start_ms: start, end_ms: end, text: text.trim().to_owned() });
    }
    Ok(timings)
}

/// Parses `HH:MM:SS,mmm` (or `.mmm`) into milliseconds.
fn parse_srt_time(value: &str) -> Result<u64, Error> {
    let normalized = value.replace('.', ",");
    let (clock, millis) = normalized.split_once(',').ok_or_else(|| Error::invalid_input(format!("time `{value}` has no milliseconds")))?;
    let mut parts = clock.split(':');
    let (h, m, s) = match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(h), Some(m), Some(s), None) => (h, m, s),
        _ => return Err(Error::invalid_input(format!("time `{value}` is not `HH:MM:SS,mmm`"))),
    };
    let parse = |part: &str| part.parse::<u64>().map_err(|_| Error::invalid_input(format!("time `{value}` has a non-numeric field")));
    let millis = millis.parse::<u64>().map_err(|_| Error::invalid_input(format!("time `{value}` has non-numeric milliseconds")))?;
    if millis >= 1000 {
        return Err(Error::invalid_input(format!("time `{value}` has more than 999 milliseconds")));
    }
    Ok(parse(h)? * 3_600_000 + parse(m)? * 60_000 + parse(s)? * 1000 + millis)
}

/// Runs the command and requires the engine to exit successfully.
///
/// Output files are read by the caller with `media.codec`; this function only
/// owns the process: a non-zero exit is an `encode` error carrying the exit
/// code and stderr, and nothing is retried.
pub fn run_bridge(command: &BridgeCommand) -> Result<(), Error> {
    let output = std::process::Command::new(&command.program)
        .args(&command.args)
        .output()
        .map_err(|error| Error::io(format!("cannot start `{}`: {error}", command.program)))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(Error::encode(format!("`{}` exited with {}: {}", command.program, output.status.code().unwrap_or(-1), stderr.trim())));
    }
    Ok(())
}
