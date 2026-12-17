//! Project measured speech onto the picture clock, splitting only in measured gaps.
use media_types::{Error, TimeBase};
use media_voice::{PlacedWord, WordTiming};
use serde::{Deserialize, Serialize};

/// An insert before a zero-based word index in the original recording.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pause {
    /// First word following the gap.
    pub before: usize,
    /// Number of additional silent picture frames.
    pub frames: u32,
}

/// A source interval on the film clock. The final interval preserves the recorded tail.
#[derive(Serialize)]
pub struct Segment {
    /// Absolute project start frame.
    pub at: u32,
    /// Frame offset in the recording.
    pub offset: u32,
    /// Source length or through the end of the recording.
    pub duration: Option<u32>,
}

/// Projected boundaries, retaining the order and text of the input words.
#[derive(Serialize)]
pub struct Narration {
    /// Words placed on the project clock; every later subtitle, highlight
    /// and action reads these ranges instead of re-projecting milliseconds.
    pub words: Vec<PlacedWord>,
    /// Audio edits to apply to the same source.
    pub segments: Vec<Segment>,
}

/// Insert room in measured gaps without guessing syllables or cutting phonemes.
/// Leave one frame on either side of every split for fades within the gap.
/// Words project through the same rational time base as subtitles and accents.
pub fn project(words: &[WordTiming], base: TimeBase, at: u32, pauses: &[Pause]) -> Result<Narration, Error> {
    if words.is_empty() || base.numerator() == 0 {
        return Err(Error::invalid_input("narration requires words and a positive time base"));
    }
    let num = u128::from(base.numerator());
    let den = u128::from(base.denominator()) * 1000;
    let add = |a: u32, b: u32| a.checked_add(b).ok_or_else(|| Error::invalid_input("narration exceeds the frame clock"));
    let mut previous = 0;
    for pause in pauses {
        if pause.before <= previous || pause.before >= words.len() || pause.frames == 0 {
            return Err(Error::invalid_input("pauses require increasing interior word indices and positive frames"));
        }
        previous = pause.before;
    }
    let mut ranges = Vec::with_capacity(words.len());
    let mut clips = Vec::with_capacity(pauses.len() + 1);
    let mut shift = at;
    let mut offset = 0;
    let mut end_ms = 0;
    for (i, word) in words.iter().enumerate() {
        if word.text.trim().is_empty() || word.start_ms < end_ms || word.start_ms >= word.end_ms
            || u128::from(word.end_ms) * num > u128::from(u32::MAX - 1) * den
        {
            return Err(Error::invalid_input(format!("invalid narration word {i}")));
        }
        if let Some(pause) = pauses.get(clips.len()).filter(|p| p.before == i) {
            let left = ((u128::from(end_ms) * num + den - 1) / den) as u32;
            let right = (u128::from(word.start_ms) * num / den) as u32;
            if right.saturating_sub(left) < 2 {
                return Err(Error::invalid_input(format!("no safe narration gap before word {i}")));
            }
            let cut = left + (right - left) / 2;
            clips.push(Segment { at: add(offset, shift)?, offset, duration: Some(cut - offset) });
            offset = cut;
            shift = add(shift, pause.frames)?;
        }
        let [start, end] = word.frame_range_base(base);
        ranges.push(PlacedWord { text: word.text.clone(), range: [add(start, shift)?, add(end, shift)?] });
        end_ms = word.end_ms;
    }
    clips.push(Segment { at: add(offset, shift)?, offset, duration: None });
    Ok(Narration { words: ranges, segments: clips })
}

#[test]
fn insert_moves_audio_and_words_by_the_same_amount() {
    let words = [(0, 470), (700, 920), (1150, 1300)].map(|(start_ms, end_ms)| WordTiming { start_ms, end_ms, text: "音".into() });
    let take = project(&words, TimeBase::from_fps(30), 3, &[Pause { before: 1, frames: 9 }, Pause { before: 2, frames: 6 }]).unwrap();
    assert_eq!(take.words.iter().map(|word| word.range).collect::<Vec<_>>(), [[3, 17], [33, 40], [53, 57]]);
    assert!(take.words.iter().all(|word| word.text == "音"));
    assert_eq!(take.segments.iter().map(|s| s.at - s.offset).collect::<Vec<_>>(), [3, 12, 18]);
    assert_eq!(take.segments.last().unwrap().duration, None);
}

#[test]
fn the_ntsc_rate_projects_words_on_the_rational_clock() {
    // 600 s at 30000/1001 lands on 17982, not on the integer-hint frame 18000.
    let words = [WordTiming { start_ms: 600_000, end_ms: 601_000, text: "阈值".into() }];
    let base = TimeBase::rational(30_000, 1001).unwrap();
    let take = project(&words, base, 0, &[]).unwrap();
    assert_eq!(take.words[0].range, [17_982, 18_012]);
    let whole = project(&words, TimeBase::from_fps(30), 0, &[]).unwrap();
    assert_eq!(whole.words[0].range, [18_000, 18_030]);
}
