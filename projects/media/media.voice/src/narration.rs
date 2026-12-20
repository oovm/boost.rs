//! 解说稿的时间轴规划：切成语音段，定停顿，排出起始时刻。
//!
//! 这一层不合成声音，只回答三个问题：切在哪、停多久、从什么时候开始。它服务
//! 于解说这类长稿：先拿到一份可审看的时间轴，再决定用哪个后端念（引擎可由
//! [`crate::routing`] 按声明挑），两端互不耦合。
//!
//! 切分规则是确定的：
//!
//! - 空行分段，段内按句末标点断句，超过 `max_chars` 的句子在逗号、冒号或空格处
//!   再切，文本不被改写，只被切开；
//! - 停顿长度由切点决定：句内软断点用 `clause_gap_ms`，句末用 `sentence_gap_ms`，
//!   段末用 `paragraph_gap_ms`，最后一段之后为零；
//! - 每段时长按 `ms_per_char × 字符数` 估，`at_ms` 是前面所有段与停顿的累计，
//!   所以整条计划的总长恒等于各段时长与停顿之和。

use media_types::Error;

/// 句末标点：这些字符之后就是新的一句。
const SENTENCE_ENDS: &[char] = &['。', '！', '？', '；', '…', '!', '?', ';', '．'];

/// 句内软断点：句子超过上限时优先在这里切开。
const SOFT_BREAKS: &[char] = &['，', '、', '：', ',', ':', '；', ';', ' ', '\t'];

/// 紧跟句末标点的收尾符号，留在本句末尾。
const TRAILING_MARKS: &[char] = &['”', '’', '"', '\'', '）', ')', '】', ']', '」', '』', '》', '〉'];

fn default_max_chars() -> usize {
    120
}

fn default_ms_per_char() -> u64 {
    220
}

fn default_sentence_gap_ms() -> u64 {
    260
}

fn default_clause_gap_ms() -> u64 {
    120
}

fn default_paragraph_gap_ms() -> u64 {
    520
}

/// 解说稿的切分与计时上限。
#[derive(data_model::ToData, data_model::FromData, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct NarrationLimits {
    /// 单段最大字符数，缺省 120。
    #[serde(default = "default_max_chars")]
    pub max_chars: usize,
    /// 每个字符的朗读时长（毫秒），缺省 220，约合每秒 4.5 字。
    #[serde(default = "default_ms_per_char")]
    pub ms_per_char: u64,
    /// 句末停顿，缺省 260 毫秒。
    #[serde(default = "default_sentence_gap_ms")]
    pub sentence_gap_ms: u64,
    /// 句内停顿，缺省 120 毫秒。
    #[serde(default = "default_clause_gap_ms")]
    pub clause_gap_ms: u64,
    /// 段末停顿，缺省 520 毫秒。
    #[serde(default = "default_paragraph_gap_ms")]
    pub paragraph_gap_ms: u64,
}

impl Default for NarrationLimits {
    fn default() -> Self {
        Self {
            max_chars: default_max_chars(),
            ms_per_char: default_ms_per_char(),
            sentence_gap_ms: default_sentence_gap_ms(),
            clause_gap_ms: default_clause_gap_ms(),
            paragraph_gap_ms: default_paragraph_gap_ms(),
        }
    }
}

impl NarrationLimits {
    /// 校验输入：一切为零的预算都是显式错误，不做静默回落。
    pub fn validate(&self) -> Result<(), Error> {
        if self.max_chars == 0 {
            return Err(Error::invalid_input("narration needs a positive max_chars"));
        }
        if self.ms_per_char == 0 {
            return Err(Error::invalid_input("narration needs a positive ms_per_char"));
        }
        for (name, gap) in
            [("sentence_gap_ms", self.sentence_gap_ms), ("clause_gap_ms", self.clause_gap_ms), ("paragraph_gap_ms", self.paragraph_gap_ms)]
        {
            if gap > 10_000 {
                return Err(Error::invalid_input(format!("narration {name} {gap} must be at most 10000")));
            }
        }
        Ok(())
    }
}

/// 一段待朗读的文本，连同它之后的停顿与起始时刻。
#[derive(data_model::ToData, data_model::FromData, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct NarrationSegment {
    /// 段序号，从零开始。
    pub index: usize,
    /// 要念的文本，未被改写。
    pub text: String,
    /// 字符数。
    pub chars: usize,
    /// 起始时刻（毫秒），从整条稿的开头算。
    pub at_ms: u64,
    /// 按字数的估计时长（毫秒）。
    pub duration_ms: u64,
    /// 这段之后的停顿（毫秒），最后一段为零。
    pub pause_ms: u64,
}

/// 一条解说稿的时间轴计划。
#[derive(data_model::ToData, data_model::FromData, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct NarrationPlan {
    /// 按朗读顺序排列的段落。
    pub segments: Vec<NarrationSegment>,
    /// 全部文本的字符数。
    pub chars: usize,
    /// 全部朗读时长之和（毫秒）。
    pub speech_ms: u64,
    /// 全部停顿之和（毫秒）。
    pub pause_ms: u64,
    /// 整条计划的总长（毫秒）。
    pub total_ms: u64,
}

/// 一个切点的停顿类别，决定这段之后停多久。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pause {
    /// 句内软断点。
    Clause,
    /// 句末。
    Sentence,
    /// 段末。
    Paragraph,
    /// 整条稿的末尾。
    End,
}

/// 规划一条解说稿的时间轴。
///
/// 空稿、全空白稿、零预算与超过一万毫秒的停顿都是 `invalid_input`。
pub fn plan_narration(script: &str, limits: NarrationLimits) -> Result<NarrationPlan, Error> {
    limits.validate()?;
    let paragraphs = split_paragraphs(script);
    if paragraphs.is_empty() {
        return Err(Error::invalid_input("narration script has no text to speak"));
    }
    // 先把每段切成「文本 + 切点」，再统一计时，切分与计时互不干扰。
    let mut pieces: Vec<(String, Pause)> = Vec::new();
    let mut paragraphs_seen = 0usize;
    for paragraph in &paragraphs {
        paragraphs_seen += 1;
        let last_paragraph = paragraphs_seen == paragraphs.len();
        let sentences = split_sentences(paragraph);
        let sentence_count = sentences.len();
        for (position, sentence) in sentences.into_iter().enumerate() {
            let tail =
                if position + 1 == sentence_count { if last_paragraph { Pause::End } else { Pause::Paragraph } } else { Pause::Sentence };
            let mut chunks = split_long(&sentence, limits.max_chars);
            let last = chunks.len().saturating_sub(1);
            for (chunk_index, chunk) in chunks.drain(..).enumerate() {
                let pause = if chunk_index == last { tail } else { Pause::Clause };
                pieces.push((chunk, pause));
            }
        }
    }
    let mut segments = Vec::with_capacity(pieces.len());
    let mut at_ms = 0u64;
    let mut chars = 0usize;
    let mut speech_ms = 0u64;
    let mut pause_ms = 0u64;
    for (index, (text, pause)) in pieces.iter().enumerate() {
        let count = text.chars().count();
        let duration_ms = count as u64 * limits.ms_per_char;
        let gap = match pause {
            Pause::Clause => limits.clause_gap_ms,
            Pause::Sentence => limits.sentence_gap_ms,
            Pause::Paragraph => limits.paragraph_gap_ms,
            Pause::End => 0,
        };
        segments.push(NarrationSegment { index, text: text.clone(), chars: count, at_ms, duration_ms, pause_ms: gap });
        at_ms += duration_ms + gap;
        chars += count;
        speech_ms += duration_ms;
        pause_ms += gap;
    }
    Ok(NarrationPlan { segments, chars, speech_ms, pause_ms, total_ms: at_ms })
}

/// 空行分段；行内换行只当空白处理。
fn split_paragraphs(script: &str) -> Vec<String> {
    let mut paragraphs = Vec::new();
    let mut current = String::new();
    let mut newlines = 0usize;
    for ch in script.chars() {
        if ch == '\n' || ch == '\r' {
            newlines += 1;
            continue;
        }
        if newlines >= 2 {
            let trimmed = current.trim();
            if !trimmed.is_empty() {
                paragraphs.push(trimmed.to_owned());
            }
            current.clear();
        }
        else if newlines == 1 && !current.is_empty() {
            current.push(' ');
        }
        newlines = 0;
        current.push(ch);
    }
    let trimmed = current.trim();
    if !trimmed.is_empty() {
        paragraphs.push(trimmed.to_owned());
    }
    paragraphs
}

/// 段内断句：句末标点之后就是新的一句，收尾符号留在本句。
fn split_sentences(paragraph: &str) -> Vec<String> {
    let chars: Vec<char> = paragraph.chars().collect();
    let mut sentences = Vec::new();
    let mut current = String::new();
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        current.push(ch);
        index += 1;
        let ends = SENTENCE_ENDS.contains(&ch) || (ch == '.' && chars.get(index).is_none_or(|next| next.is_whitespace()));
        if ends {
            while let Some(next) = chars.get(index).filter(|next| TRAILING_MARKS.contains(next)) {
                current.push(*next);
                index += 1;
            }
            let sentence = current.trim();
            if !sentence.is_empty() {
                sentences.push(sentence.to_owned());
            }
            current.clear();
        }
    }
    let tail = current.trim();
    if !tail.is_empty() {
        sentences.push(tail.to_owned());
    }
    sentences
}

/// 超过上限的句子在软断点处切开，底层按字符硬切；文本不改写。
fn split_long(sentence: &str, max_chars: usize) -> Vec<String> {
    let chars: Vec<char> = sentence.chars().collect();
    if chars.len() <= max_chars {
        return vec![sentence.to_owned()];
    }
    let mut pieces = Vec::new();
    let mut start = 0usize;
    while chars.len() - start > max_chars {
        let window_end = start + max_chars;
        let cut = (start..window_end)
            .rev()
            .find(|index| SOFT_BREAKS.contains(&chars[*index]))
            .map(|index| if chars[index].is_whitespace() { index } else { index + 1 })
            .filter(|cut| *cut > start)
            .unwrap_or(window_end);
        let piece: String = chars[start..cut].iter().collect();
        let piece = piece.trim();
        if !piece.is_empty() {
            pieces.push(piece.to_owned());
        }
        start = cut;
        while start < chars.len() && chars[start].is_whitespace() {
            start += 1;
        }
    }
    let tail: String = chars[start..].iter().collect();
    let tail = tail.trim();
    if !tail.is_empty() {
        pieces.push(tail.to_owned());
    }
    pieces
}

#[cfg(test)]
mod narration_tests {
    use super::*;

    /// 一句话之内：只有一段带句末停顿，其余为零。
    #[test]
    fn sentences_in_one_paragraph_are_split_with_a_sentence_gap() {
        let plan = plan_narration("先看这一帧。再看下一帧！", NarrationLimits::default()).expect("plan");
        assert_eq!(plan.segments.len(), 2);
        assert_eq!(plan.segments[0].text, "先看这一帧。");
        assert_eq!(plan.segments[0].pause_ms, 260);
        assert_eq!(plan.segments[1].pause_ms, 0);
        assert_eq!(plan.segments[1].at_ms, plan.segments[0].duration_ms + 260);
        assert_eq!(plan.pause_ms, 260);
    }

    /// 空行分段的停顿比句末长，最后一段之后不再停顿。
    #[test]
    fn paragraphs_pause_longer_than_sentences() {
        let plan = plan_narration("第一段。\n\n第二段。", NarrationLimits::default()).expect("plan");
        assert_eq!(plan.segments.len(), 2);
        assert_eq!(plan.segments[0].pause_ms, 520);
        assert_eq!(plan.segments[1].pause_ms, 0);
        assert!(plan.segments[0].pause_ms > plan.segments[0].chars as u64);
    }

    /// 长句在软断点处切开，切点用句内停顿，全文不丢字。
    #[test]
    fn an_over_long_sentence_breaks_at_a_soft_break_and_keeps_every_character() {
        let clause = "这是一句很长的解说词，用来验证切分不会改写字，";
        let mut script: String = std::iter::repeat_n(clause, 6).collect();
        script.push('。');
        let limits = NarrationLimits { max_chars: 40, ..NarrationLimits::default() };
        let plan = plan_narration(&script, limits).expect("plan");
        assert!(plan.segments.len() > 3, "长句被切成多段");
        for segment in &plan.segments {
            assert!(segment.chars <= 40, "每段都在上限内: {}", segment.chars);
        }
        let joined: String = plan.segments.iter().map(|segment| segment.text.clone()).collect();
        assert_eq!(joined.chars().filter(|ch| !ch.is_whitespace()).count(), script.chars().filter(|ch| !ch.is_whitespace()).count());
        let internal = plan.segments.iter().filter(|segment| segment.pause_ms == 120).count();
        assert!(internal >= 1, "句内切点用句内停顿");
        assert_eq!(plan.pause_ms, plan.segments.iter().map(|segment| segment.pause_ms).sum::<u64>());
    }

    /// 时间轴累计：每段起点等于前面所有时长与停顿之和，总和自洽。
    #[test]
    fn the_timeline_accumulates_and_the_totals_add_up() {
        let plan = plan_narration("甲。乙！\n\n丙？", NarrationLimits::default()).expect("plan");
        let mut expected = 0u64;
        for segment in &plan.segments {
            assert_eq!(segment.at_ms, expected);
            assert_eq!(segment.duration_ms, segment.chars as u64 * 220);
            expected += segment.duration_ms + segment.pause_ms;
        }
        assert_eq!(plan.total_ms, expected);
        assert_eq!(plan.total_ms, plan.speech_ms + plan.pause_ms);
        assert_eq!(plan.chars, plan.segments.iter().map(|segment| segment.chars).sum::<usize>());
    }

    /// 空稿与零预算都是显式错误。
    #[test]
    fn an_empty_script_or_a_zero_budget_is_refused() {
        assert_eq!(plan_narration("   \n\n  ", NarrationLimits::default()).expect_err("blank").code(), "invalid_input");
        assert_eq!(
            plan_narration("甲。", NarrationLimits { max_chars: 0, ..NarrationLimits::default() }).expect_err("budget").code(),
            "invalid_input"
        );
        assert_eq!(
            plan_narration("甲。", NarrationLimits { ms_per_char: 0, ..NarrationLimits::default() }).expect_err("pace").code(),
            "invalid_input"
        );
        assert_eq!(
            plan_narration("甲。", NarrationLimits { paragraph_gap_ms: 20_000, ..NarrationLimits::default() }).expect_err("gap").code(),
            "invalid_input"
        );
    }

    /// 计划按上游拼写往返，绑定层只做 camelCase 映射。
    #[test]
    fn the_plan_round_trips_through_json() {
        let limits = NarrationLimits { max_chars: 60, ..NarrationLimits::default() };
        let text = data_text_json::data::to_json_string(&data_model::ToData::to_data(&limits)).expect("limits json");
        assert!(text.contains("\"max_chars\":60"), "{text}");
        let value = data_text_json::data::parse_data(&text).expect("parse");
        assert_eq!(<NarrationLimits as data_model::FromData>::from_data(&value).expect("back"), limits);
        let plan = plan_narration("甲。乙。", limits).expect("plan");
        let text = data_text_json::data::to_json_string(&data_model::ToData::to_data(&plan)).expect("plan json");
        let value = data_text_json::data::parse_data(&text).expect("parse");
        assert_eq!(<NarrationPlan as data_model::FromData>::from_data(&value).expect("plan back"), plan);
    }
}
