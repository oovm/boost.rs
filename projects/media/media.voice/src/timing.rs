//! 词级对齐：把歌词里的词映射到音节的时间上。
//!
//! 合成是确定性的、按音节驱动的，所以每个音节的起止不是估计出来的，而是由
//! `beats` 与 `tempo_bpm` 直接算出来的：第 `i` 个音节从前面所有 `beats` 与
//! 换气之和开始，唱自己的 `beats`。词只是把连续的音节分组，因此词的时间就是
//! 它第一个音节的起点到最后一个音节的终点，不需要强制对齐，也不容忍近似。

use media_types::Error;

use crate::spec::VoiceSpec;

/// 歌词里的一个词：文本加它唱几个音节。
#[derive(Clone, Debug, data_model::ToData, data_model::FromData, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WordSpan {
    /// 词的文本，不能为空。
    pub text: String,
    /// 这个词覆盖几个连续音节，必须大于零。
    pub syllables: usize,
}

/// 一个音节的起止（秒）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SyllableTiming {
    /// 音节下标。
    pub index: usize,
    /// 起点（秒）。
    pub start: f32,
    /// 终点（秒），等于下一个音节的起点。
    pub end: f32,
}

/// 一个词在时间线上的位置与它覆盖的音节区间。
#[derive(Clone, Debug, PartialEq)]
pub struct AlignedWord {
    /// 词的文本。
    pub text: String,
    /// 起点（秒），等于第一个音节的起点。
    pub start: f32,
    /// 终点（秒），等于最后一个音节的终点。
    pub end: f32,
    /// 覆盖的音节下标区间，半开。
    pub syllables: std::ops::Range<usize>,
}

/// 一次对齐的完整结果。
#[derive(Clone, Debug, PartialEq)]
pub struct Alignment {
    /// 整首歌的时长（秒），含收尾的换气。
    pub duration: f32,
    /// 按声明顺序的词；没有声明词时为空。
    pub words: Vec<AlignedWord>,
    /// 每个音节的起止。
    pub syllables: Vec<SyllableTiming>,
}

impl VoiceSpec {
    /// 每个音节的起止（秒），换气点把后面的音节整体后移。
    ///
    /// # Errors
    /// 合同不合法时是 `invalid_input`，与 [`VoiceSpec::validate`] 同一套范围。
    pub fn syllable_timings(&self) -> Result<Vec<SyllableTiming>, Error> {
        let layout = self.seconds_layout()?;
        Ok(self.timings(&layout))
    }

    /// 音节时间加按词分组的时间。
    ///
    /// `words` 为空时只返回音节时间；声明了词就必须恰好覆盖整段歌词，否则
    /// 报 `invalid_input` 而不是把剩下的音节塞进最后一个词。`duration` 含
    /// 收尾的换气，因此与 `VoiceSpec::duration_seconds` 始终一致。
    ///
    /// # Errors
    /// 见 [`VoiceSpec::syllable_timings`]；词的音节数之和与歌词不符也是
    /// `invalid_input`。
    pub fn align(&self) -> Result<Alignment, Error> {
        let layout = self.seconds_layout()?;
        let syllables = self.timings(&layout);
        let words = self.word_spans(&layout)?;
        Ok(Alignment { duration: self.duration_seconds(), words, syllables })
    }

    /// 每个音节的起止，布局已经是秒。
    fn timings(&self, layout: &[(f32, f32)]) -> Vec<SyllableTiming> {
        layout.iter().enumerate().map(|(index, (start, end))| SyllableTiming { index, start: *start, end: *end }).collect()
    }

    /// 每个音节的起止（秒）：换气把游标推后，速率按所在段落取值。
    fn seconds_layout(&self) -> Result<Vec<(f32, f32)>, Error> {
        self.validate()?;
        let mut cursor = 0.0_f32;
        let mut layout = Vec::with_capacity(self.syllables.len());
        for (index, syllable) in self.syllables.iter().enumerate() {
            let seconds_per_beat = 60.0 / self.tempo_at(index);
            cursor += self.rest_beats_before(index) * seconds_per_beat;
            let end = cursor + syllable.beats * seconds_per_beat;
            layout.push((cursor, end));
            cursor = end;
        }
        Ok(layout)
    }

    /// 把词分组解析成时间区间，并检查覆盖率。
    fn word_spans(&self, layout: &[(f32, f32)]) -> Result<Vec<AlignedWord>, Error> {
        if self.words.is_empty() {
            return Ok(Vec::new());
        }
        let covered: usize = self.words.iter().map(|word| word.syllables).sum();
        if covered != self.syllables.len() {
            return Err(Error::invalid_input(format!("voice: words cover {covered} syllables but the lyric has {}", self.syllables.len())));
        }
        let mut start = 0;
        let mut words = Vec::with_capacity(self.words.len());
        for word in &self.words {
            let end = start + word.syllables;
            words.push(AlignedWord { text: word.text.clone(), start: layout[start].0, end: layout[end - 1].1, syllables: start..end });
            start = end;
        }
        Ok(words)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::Vowel;

    fn syllable(beats: f32) -> crate::spec::Syllable {
        crate::spec::Syllable { onset: None, vowel: Vowel::A, coda: None, pitch: 220.0, beats }
    }

    fn song(beats: &[f32]) -> VoiceSpec {
        VoiceSpec::new(beats.iter().map(|beats| syllable(*beats)).collect())
    }

    #[test]
    fn syllable_timings_follow_the_tempo() {
        let spec = song(&[1.0, 1.0]);
        let timings = spec.syllable_timings().expect("valid");
        assert_eq!(timings.len(), 2);
        assert!((timings[0].start - 0.0).abs() < 1e-6);
        assert!((timings[0].end - 0.5).abs() < 1e-6, "120 BPM 一拍半秒");
        assert!((timings[1].start - 0.5).abs() < 1e-6);
        assert!((timings[1].end - 1.0).abs() < 1e-6);
        assert!((spec.duration_seconds() - 1.0).abs() < 1e-6);

        // 变速只改秒数，不改结构。
        let mut faster = spec.clone();
        faster.tempo_bpm = 240.0;
        let timings = faster.syllable_timings().expect("valid");
        assert!((timings[1].end - 0.5).abs() < 1e-6, "240 BPM 时整首半秒");
    }

    #[test]
    fn words_group_consecutive_syllables() {
        let mut spec = song(&[1.0, 1.0, 1.0, 1.0]);
        spec.words = vec![WordSpan { text: "春风".into(), syllables: 2 }, WordSpan { text: "十里".into(), syllables: 2 }];
        let aligned = spec.align().expect("valid");
        assert_eq!(aligned.words.len(), 2);
        assert_eq!(aligned.words[0].syllables, 0..2);
        assert!((aligned.words[0].start - 0.0).abs() < 1e-6);
        assert!((aligned.words[0].end - 1.0).abs() < 1e-6);
        assert_eq!(aligned.words[1].syllables, 2..4);
        assert!((aligned.words[1].start - 1.0).abs() < 1e-6);
        assert!((aligned.words[1].end - 2.0).abs() < 1e-6, "词尾是最后一个音节的终点");
        assert!((aligned.duration - spec.duration_seconds()).abs() < 1e-6);
        assert_eq!(aligned.syllables.len(), 4);
    }

    #[test]
    fn an_uncovered_lyric_is_rejected() {
        let mut short = song(&[1.0, 1.0, 1.0]);
        short.words = vec![WordSpan { text: "春风".into(), syllables: 2 }];
        let error = short.align().expect_err("漏掉一个音节");
        assert!(error.to_string().contains("cover 2 syllables but the lyric has 3"), "{error}");

        let mut over = song(&[1.0]);
        over.words = vec![WordSpan { text: "春风".into(), syllables: 2 }];
        assert!(over.validate().is_err(), "词比音节多也要拒绝");

        let mut zero = song(&[1.0]);
        zero.words = vec![WordSpan { text: "春风".into(), syllables: 0 }, WordSpan { text: "十里".into(), syllables: 1 }];
        assert!(zero.validate().is_err(), "零音节词拒绝");

        let mut empty = song(&[1.0]);
        empty.words = vec![WordSpan { text: "  ".into(), syllables: 1 }];
        assert!(empty.validate().is_err(), "空文本拒绝");
    }

    #[test]
    fn a_song_without_words_still_aligns_its_syllables() {
        let spec = song(&[0.5, 1.5]);
        let aligned = spec.align().expect("valid");
        assert!(aligned.words.is_empty(), "没有词时只给音节时间");
        assert_eq!(aligned.syllables.len(), 2);
        assert!((aligned.duration - 1.0).abs() < 1e-6, "两拍在 120 BPM 下是一秒");
    }

    #[test]
    fn a_rest_pushes_the_next_syllable_back() {
        let mut spec = song(&[1.0, 1.0]);
        spec.rests = vec![crate::spec::Rest { before: 1, beats: 1.0 }];
        let timings = spec.syllable_timings().expect("valid");
        assert!((timings[0].end - 0.5).abs() < 1e-6);
        assert!((timings[1].start - 1.0).abs() < 1e-6, "换气一拍把第二个音节推到一秒");
        assert!((timings[1].end - 1.5).abs() < 1e-6);
        assert!((spec.duration_seconds() - 1.5).abs() < 1e-6);

        // 开头与收尾的换气都算进时长。
        spec.rests = vec![
            crate::spec::Rest { before: 0, beats: 0.5 },
            crate::spec::Rest { before: 1, beats: 1.0 },
            crate::spec::Rest { before: 2, beats: 0.5 },
        ];
        let aligned = spec.align().expect("valid");
        assert!((aligned.syllables[0].start - 0.25).abs() < 1e-6, "开头换气把整段推后");
        assert!((aligned.duration - 2.0).abs() < 1e-6, "两拍音节加两拍换气");
    }

    #[test]
    fn a_word_ends_at_its_last_syllable_not_at_the_next_one() {
        let mut spec = song(&[1.0, 1.0, 1.0]);
        spec.words = vec![WordSpan { text: "春风".into(), syllables: 2 }, WordSpan { text: "里".into(), syllables: 1 }];
        spec.rests = vec![crate::spec::Rest { before: 2, beats: 1.0 }];
        let aligned = spec.align().expect("valid");
        assert!((aligned.words[0].start - 0.0).abs() < 1e-6);
        assert!((aligned.words[0].end - 1.0).abs() < 1e-6, "词尾是最后一个音节的终点");
        assert!((aligned.words[1].start - 1.5).abs() < 1e-6, "换气之后才开始下一个词");
    }

    #[test]
    fn rests_outside_the_lyric_are_rejected() {
        let mut spec = song(&[1.0]);
        spec.rests = vec![crate::spec::Rest { before: 2, beats: 1.0 }];
        assert!(spec.validate().is_err(), "换气点超出音节数");
        spec.rests = vec![crate::spec::Rest { before: 1, beats: 0.0 }];
        assert!(spec.validate().is_err(), "零拍换气");
        spec.rests = vec![crate::spec::Rest { before: 1, beats: 1.0 }, crate::spec::Rest { before: 1, beats: 0.5 }];
        assert!(spec.validate().is_err(), "同一位置两处换气");
        // 缺省为空，旧歌的 JSON 不带这个字段。
        let json = data_text_json::data::to_json_string(&data_model::ToData::to_data(&song(&[1.0]))).expect("json");
        assert!(!json.contains("rests"), "{json}");
    }

    #[test]
    fn a_section_changes_the_rate_from_its_syllable() {
        let mut spec = song(&[1.0, 1.0]);
        spec.sections = vec![crate::spec::Section { from: 1, tempo_bpm: Some(240.0), volume: None, formant_scale: None }];
        let timings = spec.syllable_timings().expect("valid");
        assert!((timings[0].end - 0.5).abs() < 1e-6, "120 BPM 一拍半秒");
        assert!((timings[1].start - 0.5).abs() < 1e-6);
        assert!((timings[1].end - 0.75).abs() < 1e-6, "240 BPM 一拍四分之一秒");
        assert!((spec.duration_seconds() - 0.75).abs() < 1e-6);

        // 段落之前的音节仍按整首速率，收尾换气按最后一段的速率。
        spec.rests = vec![crate::spec::Rest { before: 2, beats: 1.0 }];
        assert!((spec.duration_seconds() - 1.0).abs() < 1e-6, "收尾一拍按 240 BPM 是四分之一秒");
    }

    #[test]
    fn invalid_sections_are_rejected() {
        let mut spec = song(&[1.0, 1.0]);
        spec.sections = vec![crate::spec::Section { from: 2, tempo_bpm: Some(240.0), volume: None, formant_scale: None }];
        assert!(spec.validate().is_err(), "段落起点超出歌词");
        spec.sections = vec![
            crate::spec::Section { from: 1, tempo_bpm: Some(240.0), volume: None, formant_scale: None },
            crate::spec::Section { from: 1, tempo_bpm: Some(120.0), volume: None, formant_scale: None },
        ];
        assert!(spec.validate().is_err(), "同一起点两段");
        spec.sections = vec![crate::spec::Section { from: 1, tempo_bpm: None, volume: None, formant_scale: None }];
        assert!(spec.validate().is_err(), "空段落没有覆盖");
        spec.sections = vec![crate::spec::Section { from: 1, tempo_bpm: Some(500.0), volume: None, formant_scale: None }];
        assert!(spec.validate().is_err(), "速率越界");
        spec.sections = vec![crate::spec::Section { from: 1, tempo_bpm: None, volume: Some(1.5), formant_scale: None }];
        assert!(spec.validate().is_err(), "音量越界");
        spec.sections = vec![crate::spec::Section { from: 1, tempo_bpm: None, volume: None, formant_scale: Some(0.1) }];
        assert!(spec.validate().is_err(), "共振峰缩放越界");
        // 缺省为空，旧歌 JSON 不带这个字段。
        let json = data_text_json::data::to_json_string(&data_model::ToData::to_data(&song(&[1.0]))).expect("json");
        assert!(!json.contains("sections"), "{json}");
    }

    #[test]
    fn word_spans_stay_off_the_wire_by_default() {
        let spec = song(&[1.0]);
        let json = data_text_json::data::to_json_string(&data_model::ToData::to_data(&spec)).expect("json");
        assert!(!json.contains("words"), "缺省不落字段");
        let mut with_words = spec;
        with_words.words = vec![WordSpan { text: "春风".into(), syllables: 1 }];
        let json = data_text_json::data::to_json_string(&data_model::ToData::to_data(&with_words)).expect("json");
        assert!(json.contains("\"words\":[{\"text\":\"春风\",\"syllables\":1}]"), "{json}");
        let value = data_text_json::data::parse_data(&json).expect("parse");
        let read = <VoiceSpec as data_model::FromData>::from_data(&value).expect("read back");
        assert_eq!(read.words, with_words.words);
        let bad = data_text_json::data::parse_data(r#"{"syllables":[],"words":[{"text":"a","syllables":1,"extra":1}]}"#).expect("parse");
        assert!(<VoiceSpec as data_model::FromData>::from_data(&bad).is_err());
    }
}
