//! Subtitle cues: from a production book to SRT and WebVTT.
//!
//! Cues are authored per shot (`Cue.range` is local to its scene), so the first
//! step is always the same: resolve each cue against the project timeline once.
//! Only then do line breaking, reading-speed checks and serialization run, and
//! every reader sees the same absolute frames the player receives.
//!
//! Rules that keep the output honest:
//!
//! - A cue that is too fast to read is an error naming the cue, not a silent
//!   retiming. The author either shortens the line or accepts a longer range.
//! - Line breaking is deterministic and character-width based; the text itself
//!   is never rewritten.
//! - Both writers share one formatter for timestamps, so SRT and WebVTT cannot
//!   disagree about when a cue starts.

use media_types::{Error, PlacedWord, TimeBase, WordTiming};
use data_model::{FromData, ToData};
use serde::{Deserialize, Serialize};

use crate::{
    production::{Cue, CueId, Production},
    scene::{Item, KaraokeSegment, KaraokeSpec, Project},
};

/// Line-breaking and reading-speed limits.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SubtitleStyle {
    /// Maximum characters per line.
    pub max_chars: usize,
    /// Maximum lines per cue.
    pub max_lines: usize,
    /// Shortest cue duration in frames.
    pub min_frames: u32,
    /// Maximum reading speed in characters per second.
    pub max_cps: f32,
    /// 字幕是否避开工程里声明的实心元素（下三分之一、卡片、图表等）。
    /// 缺省开启：被挡住的字幕移到上方，遮挡消失后回到下方。
    #[serde(default = "default_avoid")]
    pub avoid: bool,
}

fn default_avoid() -> bool {
    true
}

impl Default for SubtitleStyle {
    fn default() -> Self {
        Self { max_chars: 18, max_lines: 2, min_frames: 12, max_cps: 9.0, avoid: true }
    }
}

/// 字幕相对画面的竖直位置。
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum CueAnchor {
    /// 常规位置：画面底部安全边距之上。
    #[default]
    Bottom,
    /// 底部被实心元素占用时移到顶部。
    Top,
}

/// 字幕版式的竖直度量，与烧录画师的常量保持一致。
const ANCHOR_SIZE: f32 = 0.045;
const ANCHOR_LINE: f32 = ANCHOR_SIZE * 1.25;
const ANCHOR_MARGIN: f32 = 0.06;
const ANCHOR_PAD: f32 = 0.02;
const ANCHOR_SIDE: f32 = 0.05;

/// 一条字幕在画面里占据的横条。
fn cue_band(lines: usize, anchor: CueAnchor) -> [f32; 4] {
    let height = lines.max(1) as f32 * ANCHOR_LINE + ANCHOR_PAD;
    let (top, bottom) = match anchor {
        CueAnchor::Top => (ANCHOR_MARGIN, ANCHOR_MARGIN + height),
        CueAnchor::Bottom => (1.0 - ANCHOR_MARGIN - height, 1.0 - ANCHOR_MARGIN),
    };
    [ANCHOR_SIDE, top, 1.0 - ANCHOR_SIDE, bottom]
}

/// 两条横条重叠的面积；零表示互不相交。
fn band_overlap(band: [f32; 4], other: [f32; 4]) -> f32 {
    let width = band[2].min(other[2]) - band[0].max(other[0]);
    let height = band[3].min(other[3]) - band[1].max(other[1]);
    if width <= 0.0 || height <= 0.0 { 0.0 } else { width * height }
}

/// 收集字幕窗口内所有声明了实心框的元素。
///
/// 嵌套图层与遮罩组按各自的局部帧递归；实例按放置框计，不再展开组件内部，
/// 因为实例局部时间与放置位置已经决定了它覆盖的画面区域。
fn obstacle_boxes(project: &Project, window: [u32; 2], out: &mut Vec<[f32; 4]>) {
    for scene in &project.scenes {
        if scene.start >= window[1] || window[0] >= scene.start + scene.duration {
            continue;
        }
        for node in &scene.items {
            collect_obstacles(&node.item, scene.start, window, out);
        }
    }
}

fn collect_obstacles(item: &Item, base: u32, window: [u32; 2], out: &mut Vec<[f32; 4]>) {
    let (at, dur) = item.window();
    let (start, end) = (base + at, base + at + dur);
    if start >= window[1] || window[0] >= end {
        return;
    }
    match item {
        Item::Layer { items, .. } => {
            for child in items {
                collect_obstacles(&child.item, start, window, out);
            }
        }
        Item::Matte { items, matte, .. } => {
            for child in items {
                collect_obstacles(&child.item, start, window, out);
            }
            collect_obstacles(&matte.item, start, window, out);
        }
        _ => {
            if let Some(obstacle) = item.obstacle_box() {
                out.push(obstacle);
            }
        }
    }
}

/// 为一条已换行的字幕选择竖直位置。
fn anchor_for(project: &Project, window: [u32; 2], lines: usize, style: &SubtitleStyle) -> CueAnchor {
    if !style.avoid {
        return CueAnchor::Bottom;
    }
    let mut obstacles = Vec::new();
    obstacle_boxes(project, window, &mut obstacles);
    let bottom_band = cue_band(lines, CueAnchor::Bottom);
    let top_band = cue_band(lines, CueAnchor::Top);
    let bottom_overlap: f32 = obstacles.iter().map(|obstacle| band_overlap(bottom_band, *obstacle)).sum();
    let top_overlap: f32 = obstacles.iter().map(|obstacle| band_overlap(top_band, *obstacle)).sum();
    if bottom_overlap <= 0.0 {
        CueAnchor::Bottom
    } else if top_overlap <= 0.0 {
        CueAnchor::Top
    } else if bottom_overlap <= top_overlap {
        // 两条横条都有遮挡时选重叠更少的一条；不因为版式冲突拒绝整条字幕，
        // 但位置仍是确定的，审看时能按同一帧复现。
        CueAnchor::Bottom
    } else {
        CueAnchor::Top
    }
}

/// One cue resolved to absolute project frames.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AbsoluteCue {
    /// Handle the cue came from.
    pub id: CueId,
    /// Absolute start frame (inclusive).
    pub start: u32,
    /// Absolute end frame (exclusive).
    pub end: u32,
    /// Text as displayed, already line-broken.
    pub lines: Vec<String>,
    /// 竖直位置：底部被占用时移到顶部。
    pub anchor: CueAnchor,
}

/// Resolves every cue against the project timeline.
///
/// A cue whose shot or scene is missing never reaches this point: the book has
/// to validate first, and this function reports the same problem if called on
/// an unvalidated book.
pub fn absolute_cues(project: &Project, production: &Production, style: &SubtitleStyle) -> Result<Vec<AbsoluteCue>, Error> {
    let mut resolved = Vec::with_capacity(production.cues.len());
    for cue in &production.cues {
        let Some(shot) = production.shots.iter().find(|shot| shot.id == cue.shot)
        else {
            return Err(Error::invalid_input(format!("cue `{}` references unknown shot `{}`", cue.id, cue.shot)));
        };
        let Some(scene) = project.scenes.iter().find(|scene| scene.id.as_deref() == Some(shot.scene.as_str()))
        else {
            return Err(Error::invalid_input(format!("shot `{}` references unknown scene `{}`", shot.id, shot.scene)));
        };
        let start = scene.start + cue.range[0];
        let end = scene.start + cue.range[1];
        let lines = wrap_text(&cue.text, style.max_chars, style.max_lines)?;
        let anchor = anchor_for(project, [start, end], lines.len(), style);
        resolved.push(AbsoluteCue { id: cue.id.clone(), start, end, lines, anchor });
    }
    resolved.sort_by_key(|cue| (cue.start, cue.end));
    Ok(resolved)
}

/// Breaks `text` into at most `max_lines` lines of `max_chars` characters.
///
/// Breaks prefer the punctuation marks a subtitle reader expects (`,，、。；;:
/// and spaces) and fall back to a hard break. More lines than `max_lines` is an
/// error: the caller shortens the line instead of shrinking the type.
pub fn wrap_text(text: &str, max_chars: usize, max_lines: usize) -> Result<Vec<String>, Error> {
    let max_chars = max_chars.max(1);
    let mut lines = Vec::new();
    let mut current = String::new();
    for ch in text.chars() {
        current.push(ch);
        if current.chars().count() < max_chars {
            continue;
        }
        if let Some(cut) = preferred_break(&current) {
            let (head, tail) = current.split_at(cut);
            lines.push(head.trim_end().to_owned());
            current = tail.trim_start().to_owned();
        }
        else if let Some(cut) = latin_word_start(&current) {
            // 拉丁词不切开：换行落在词前，词整体移到下一行。
            let (head, tail) = current.split_at(cut);
            lines.push(head.trim_end().to_owned());
            current = tail.to_owned();
        }
        else {
            let line = std::mem::take(&mut current);
            lines.push(line.trim_end().to_owned());
        }
    }
    if !current.trim().is_empty() {
        lines.push(current.trim().to_owned());
    }
    if lines.is_empty() {
        return Err(Error::invalid_input("a subtitle cue needs text"));
    }
    if lines.len() > max_lines {
        return Err(Error::invalid_input(format!("`{text}` needs {} lines at {max_chars} characters, more than {max_lines}", lines.len())));
    }
    Ok(lines)
}

/// Byte index of a preferred break inside `text`, if one exists.
fn preferred_break(text: &str) -> Option<usize> {
    let mut best = None;
    for (index, ch) in text.char_indices() {
        if matches!(ch, '，' | ',' | '、' | '。' | '；' | ';' | ':' | '：' | ' ') {
            best = Some(index + ch.len_utf8());
        }
    }
    best.filter(|cut| *cut < text.len())
}

/// Byte index of the trailing ASCII word inside `text`, when one is being cut.
///
/// Only ASCII letters and digits count: CJK may break between characters, but a
/// Latin word split by the budget is a typographic error. `None` when the cut is
/// not inside a word or the whole line is one word.
fn latin_word_start(text: &str) -> Option<usize> {
    let mut start = None;
    for (index, ch) in text.char_indices() {
        if ch.is_ascii_alphanumeric() {
            start.get_or_insert(index);
        }
        else {
            start = None;
        }
    }
    start.filter(|cut| *cut > 0)
}

/// Checks reading speed and minimum duration, naming the first offending cue.
pub fn check_reading(cues: &[AbsoluteCue], style: &SubtitleStyle, time_base: TimeBase) -> Result<(), Error> {
    for cue in cues {
        let frames = cue.end.saturating_sub(cue.start);
        if frames < style.min_frames {
            return Err(Error::invalid_input(format!(
                "cue `{}` lasts {frames} frames, shorter than the {} frame minimum",
                cue.id, style.min_frames
            )));
        }
        let seconds = time_base.to_seconds(frames).max(0.001) as f32;
        let characters = cue.lines.iter().map(|line| line.chars().count()).sum::<usize>() as f32;
        let cps = characters / seconds;
        if cps > style.max_cps {
            return Err(Error::invalid_input(format!(
                "cue `{}` reads at {cps:.1} characters per second, above the {} limit",
                cue.id, style.max_cps
            )));
        }
    }
    Ok(())
}

/// Serializes cues as SubRip (`.srt`).
pub fn to_srt(cues: &[AbsoluteCue], time_base: TimeBase) -> String {
    let mut out = String::with_capacity(cues.len() * 96);
    for (index, cue) in cues.iter().enumerate() {
        out.push_str(&(index + 1).to_string());
        out.push('\n');
        out.push_str(&format!("{} --> {}\n", srt_time(cue.start, time_base), srt_time(cue.end, time_base)));
        for line in &cue.lines {
            out.push_str(line);
            out.push('\n');
        }
        out.push('\n');
    }
    out
}

/// Serializes cues as WebVTT (`.vtt`).
pub fn to_webvtt(cues: &[AbsoluteCue], time_base: TimeBase) -> String {
    let mut out = String::from("WEBVTT\n\n");
    for cue in cues {
        out.push_str(&format!("{} --> {}\n", vtt_time(cue.start, time_base), vtt_time(cue.end, time_base)));
        for line in &cue.lines {
            out.push_str(line);
            out.push('\n');
        }
        out.push('\n');
    }
    out
}

/// One SRT timestamp, e.g. `00:00:12,480`.
fn srt_time(frames: u32, time_base: TimeBase) -> String {
    let (hours, minutes, seconds, millis) = split_time(frames, time_base);
    format!("{hours:02}:{minutes:02}:{seconds:02},{millis:03}")
}

/// One WebVTT timestamp, e.g. `00:00:12.480`.
fn vtt_time(frames: u32, time_base: TimeBase) -> String {
    let (hours, minutes, seconds, millis) = split_time(frames, time_base);
    format!("{hours:02}:{minutes:02}:{seconds:02}.{millis:03}")
}

fn split_time(frames: u32, time_base: TimeBase) -> (u64, u64, u64, u64) {
    let millis = (time_base.to_seconds(frames) * 1000.0).round() as u64;
    (millis / 3_600_000, millis / 60_000 % 60, millis / 1000 % 60, millis % 1000)
}

/// Convenience: resolve, check and serialize in one call.
pub fn export(project: &Project, production: &Production, style: &SubtitleStyle, format: SubtitleFormat) -> Result<String, Error> {
    production.validate()?;
    let cues = absolute_cues(project, production, style)?;
    check_reading(&cues, style, project.time_base())?;
    Ok(match format {
        SubtitleFormat::Srt => to_srt(&cues, project.time_base()),
        SubtitleFormat::WebVtt => to_webvtt(&cues, project.time_base()),
    })
}

/// Supported subtitle files.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum SubtitleFormat {
    /// SubRip.
    Srt,
    /// WebVTT.
    WebVtt,
}

/// Recomputes cue text after an edit, keeping the identity and timing.
///
/// Editing a line is the common local revision; this returns the new cue so a
/// caller can decide whether the range still fits instead of editing in place
/// and losing the ability to diff.
#[must_use]
pub fn retimed(cue: &Cue, text: String) -> Cue {
    Cue { text, ..cue.clone() }
}

/// What one cue edit affects.
///
/// A line change is local, but it can outgrow its line budget or its frame
/// range. Reporting the affected shots and panels lets a host re-render only
/// those storyboard rows instead of the whole book.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CueRevision {
    /// Cue handle that was edited.
    pub cue: CueId,
    /// New lines, or the reason the text cannot fit.
    pub lines: Result<Vec<String>, String>,
    /// Absolute frame range after the edit.
    pub range: [u32; 2],
    /// Shots whose panels overlap the cue.
    pub shots: Vec<String>,
    /// Panels whose range overlaps the cue.
    pub panels: Vec<String>,
    /// Reading-speed problem, when the new text is too fast for its range.
    pub reading: Option<String>,
    /// 修订后的竖直位置；换行数变化可能让避让结果改变。
    pub anchor: CueAnchor,
}

/// Recomputes one cue after its text changes, without mutating the book.
///
/// The caller writes the new text only when `lines` and `reading` are both
/// clean; a revision that no longer fits reports what to fix instead of
/// silently shrinking type or extending the cue.
pub fn revise_cue(project: &Project, production: &Production, cue: &CueId, text: &str, style: &SubtitleStyle) -> Result<CueRevision, Error> {
    let Some(existing) = production.cues.iter().find(|existing_cue| &existing_cue.id == cue)
    else {
        return Err(Error::invalid_input(format!("cue `{cue}` does not exist")));
    };
    let Some(shot) = production.shots.iter().find(|shot| shot.id == existing.shot)
    else {
        return Err(Error::invalid_input(format!("cue `{cue}` references unknown shot `{}`", existing.shot)));
    };
    let Some(scene) = project.scenes.iter().find(|scene| scene.id.as_deref() == Some(shot.scene.as_str()))
    else {
        return Err(Error::invalid_input(format!("shot `{}` references unknown scene `{}`", shot.id, shot.scene)));
    };

    let start = scene.start + existing.range[0];
    let end = scene.start + existing.range[1];
    let lines = wrap_text(text, style.max_chars, style.max_lines).map_err(|error| Error::invalid_input(error.message));
    let anchor = anchor_for(project, [start, end], lines.as_ref().map_or(1, Vec::len), style);
    let reading = match &lines {
        Ok(lines) => {
            let candidate = AbsoluteCue { id: existing.id.clone(), start, end, lines: lines.clone(), anchor };
            check_reading(std::slice::from_ref(&candidate), style, project.time_base()).err().map(|error| error.message)
        }
        Err(_) => None,
    };

    let mut panels = Vec::new();
    for panel in &shot.panels {
        let panel_start = scene.start + panel.range[0];
        let panel_end = scene.start + panel.range[1];
        if panel_start < end && start < panel_end {
            panels.push(panel.id.to_string());
        }
    }
    let shots = if panels.is_empty() { Vec::new() } else { vec![shot.id.to_string()] };

    Ok(CueRevision { cue: existing.id.clone(), lines: lines.map_err(|error| error.message), range: [start, end], shots, panels, reading, anchor })
}

/// 一条按实测词界切出的字幕。
#[derive(Serialize, data_model::ToData, Clone, Debug, PartialEq, Eq)]
pub struct AlignedCue {
    /// 绝对工程帧的半开区间。
    pub range: [u32; 2],
    /// 按 `SubtitleStyle` 换行后的行，与导出和烧录共用同一个换行器。
    pub lines: Vec<String>,
    /// 词按阅读顺序拼回的一行，用来写回 `Cue.text`。
    pub text: String,
}

/// 毫秒在给定时基下的帧位置，四舍五入到最近帧。
fn ms_to_frame(ms: u64, base: TimeBase) -> Result<u32, Error> {
    let numerator = u128::from(base.numerator());
    let denominator = u128::from(base.denominator());
    if numerator == 0 || denominator == 0 {
        return Err(Error::invalid_input("alignment needs a positive time base"));
    }
    let divisor = 1_000u128 * denominator;
    let frames = (u128::from(ms) * numerator + divisor / 2) / divisor;
    u32::try_from(frames).map_err(|_| Error::invalid_input("word timing exceeds the frame clock"))
}

/// 检查实测词界：非空、字序递增、终点晚于起点。
fn check_words(words: &[WordTiming]) -> Result<(), Error> {
    if words.is_empty() {
        return Err(Error::invalid_input("alignment requires measured words"));
    }
    let mut end_ms = 0;
    for (index, word) in words.iter().enumerate() {
        if word.text.trim().is_empty() || word.start_ms < end_ms || word.start_ms >= word.end_ms {
            return Err(Error::invalid_input(format!("invalid word {index} in the alignment")));
        }
        end_ms = word.end_ms;
    }
    Ok(())
}

/// 词与词之间只在两侧都是拉丁字母或数字时补一个空格。
fn needs_space(left: char, right: char) -> bool {
    left.is_ascii_alphanumeric() && right.is_ascii_alphanumeric()
}

/// 把一组词按阅读顺序拼成一行，中文词之间不补空格。
fn join_words(words: &[PlacedWord], out: &mut String) {
    for word in words {
        let text = word.text.trim();
        if let (Some(last), Some(first)) = (out.chars().last(), text.chars().next()) {
            if needs_space(last, first) {
                out.push(' ');
            }
        }
        out.push_str(text);
    }
}

/// 在字符切片里查找一段字符。
fn find_chars(haystack: &[char], from: usize, needle: &[char]) -> Option<usize> {
    if needle.is_empty() || from + needle.len() > haystack.len() {
        return None;
    }
    (from..=haystack.len() - needle.len()).find(|start| haystack[*start..*start + needle.len()] == *needle)
}

/// 把原始毫秒词界放到工程时钟上，供兼容入口复用同一条范围路径。
fn place_words(words: &[WordTiming], at: u32, base: TimeBase, overflow: &'static str) -> Result<Vec<PlacedWord>, Error> {
    check_words(words)?;
    if base.numerator() == 0 || base.denominator() == 0 {
        return Err(Error::invalid_input("alignment needs a positive time base"));
    }
    let mut placed = Vec::with_capacity(words.len());
    for word in words {
        let start = at.checked_add(ms_to_frame(word.start_ms, base)?).ok_or_else(|| Error::invalid_input(overflow))?;
        let end = at.checked_add(ms_to_frame(word.end_ms, base)?).ok_or_else(|| Error::invalid_input(overflow))?;
        placed.push(PlacedWord { text: word.text.clone(), range: [start, end.max(start + 1)] });
    }
    Ok(placed)
}

/// 校验已编排词范围：非空、文本非空、区间有效且互不重叠。
fn check_placed(words: &[PlacedWord], base: TimeBase) -> Result<(), Error> {
    if base.numerator() == 0 || base.denominator() == 0 {
        return Err(Error::invalid_input("alignment needs a positive time base"));
    }
    if words.is_empty() {
        return Err(Error::invalid_input("alignment requires measured words"));
    }
    let mut previous_end = 0u32;
    for (index, word) in words.iter().enumerate() {
        if word.text.trim().is_empty() || word.range[0] >= word.range[1] || (index > 0 && word.range[0] < previous_end) {
            return Err(Error::invalid_input(format!("invalid word {index} in the alignment")));
        }
        previous_end = word.range[1];
    }
    Ok(())
}

/// 把已经编排好的词范围切成字幕行。
///
/// 断句只看已编排范围：词间帧间隔在有理时钟上精确比较 `gap_ms`，或者再加一个
/// 词会超过 `style.max_chars`。起点和终点直接取词范围，不再从毫秒重复取整，
/// 所以插入停顿后的旁白、字幕与高亮落在同一组帧上。
pub fn align_cues_placed(words: &[PlacedWord], base: TimeBase, style: &SubtitleStyle, gap_ms: u64) -> Result<Vec<AlignedCue>, Error> {
    check_placed(words, base)?;
    let max_chars = style.max_chars.max(1);
    let gap_breaks = |previous: usize, index: usize| -> bool {
        if gap_ms == 0 {
            return false;
        }
        let gap = u128::from(words[index].range[0].saturating_sub(words[previous].range[1]));
        gap * 1_000 * u128::from(base.denominator()) >= u128::from(gap_ms) * u128::from(base.numerator())
    };
    let mut bounds: Vec<[usize; 2]> = Vec::new();
    let mut start_index = 0usize;
    let mut length = 0usize;
    for (index, word) in words.iter().enumerate() {
        let width = word.text.trim().chars().count();
        let would = if index == start_index { width } else { length + width + 1 };
        if index > start_index && (gap_breaks(index - 1, index) || would > max_chars) {
            bounds.push([start_index, index]);
            start_index = index;
            length = width;
        }
        else {
            length = would;
        }
    }
    bounds.push([start_index, words.len()]);

    let mut cues = Vec::with_capacity(bounds.len());
    for (position, [first, last]) in bounds.iter().enumerate() {
        let start = words[*first].range[0];
        let end = words[last - 1].range[1].max(start + 1);
        let mut text = String::new();
        join_words(&words[*first..*last], &mut text);
        let lines = wrap_text(&text, style.max_chars, style.max_lines)?;
        let frames = end - start;
        if frames < style.min_frames {
            return Err(Error::invalid_input(format!(
                "aligned cue {position} lasts {frames} frames, shorter than the {} frame minimum",
                style.min_frames
            )));
        }
        let seconds = base.to_seconds(frames).max(0.001) as f32;
        let characters = lines.iter().map(|line| line.chars().count()).sum::<usize>() as f32;
        let cps = characters / seconds;
        if cps > style.max_cps {
            return Err(Error::invalid_input(format!(
                "aligned cue {position} reads at {cps:.1} characters per second, above the {} limit",
                style.max_cps
            )));
        }
        cues.push(AlignedCue { range: [start, end], lines, text });
    }
    Ok(cues)
}

/// 把实测词界切成字幕行。
///
/// 兼容入口：先把毫秒词界放到工程时钟上，再走 [`align_cues_placed`]，保证
/// 两种输入使用同一套断句与取帧规则。返回的是绝对工程帧，写回生产册时由调用
/// 方减去场景起点。
pub fn align_cues(words: &[WordTiming], at: u32, base: TimeBase, style: &SubtitleStyle, gap_ms: u64) -> Result<Vec<AlignedCue>, Error> {
    let placed = place_words(words, at, base, "alignment exceeds the frame clock")?;
    align_cues_placed(&placed, base, style, gap_ms)
}

/// 把已编排词范围映射成 `content` 上的卡拉 OK 高亮区间。
///
/// 结果与手写 `KaraokeSpec` 完全同构：`start`/`end` 是 `content` 的 Unicode
/// 标量索引，`at_frame` 直接取词范围的起点，与旁白和字幕同一组帧。词与词之间
/// 以及结尾的标点并入前一个词的区间，标点就不会晚一拍才亮。词表里出现
/// `content` 找不到的词是错误，而不是悄悄丢一个词。
pub fn align_karaoke_placed(content: &str, words: &[PlacedWord], color: impl Into<String>) -> Result<KaraokeSpec, Error> {
    let chars: Vec<char> = content.chars().collect();
    if chars.is_empty() {
        return Err(Error::invalid_input("karaoke needs content"));
    }
    if words.is_empty() {
        return Err(Error::invalid_input("alignment requires measured words"));
    }
    let mut segments: Vec<KaraokeSegment> = Vec::new();
    let mut cursor = 0usize;
    for (index, word) in words.iter().enumerate() {
        let needle: Vec<char> = word.text.chars().filter(|ch| !ch.is_whitespace()).collect();
        if needle.is_empty() {
            return Err(Error::invalid_input(format!("word {index} is empty")));
        }
        let Some(found) = find_chars(&chars, cursor, &needle)
        else {
            return Err(Error::invalid_input(format!(
                "word {index} `{}` is not in the content after character {cursor}",
                word.text.trim()
            )));
        };
        if let Some(last) = segments.last_mut() {
            last.end = found;
        }
        let end = found + needle.len();
        segments.push(KaraokeSegment { start: found, end, at_frame: word.range[0] });
        cursor = end;
    }
    if let Some(last) = segments.last_mut() {
        last.end = chars.len();
    }
    Ok(KaraokeSpec { color: color.into(), segments })
}

/// 把实测词界映射成 `content` 上的卡拉 OK 高亮区间。
///
/// 兼容入口：复用 [`align_karaoke_placed`]，不另写一套取帧规则。
pub fn align_karaoke(content: &str, words: &[WordTiming], at: u32, base: TimeBase, color: impl Into<String>) -> Result<KaraokeSpec, Error> {
    let placed = place_words(words, at, base, "karaoke exceeds the frame clock")?;
    align_karaoke_placed(content, &placed, color)
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn production(project: &serde_json::Value) -> Production {
        serde_json::from_value(json!({
            "project": project,
            "shots": [{"id": "s1", "scene": "a"}],
            "cues": [
                {"id": "c1", "shot": "s1", "range": [0, 24], "text": "先看请求再看结果", "timing": {"kind": "estimated"}},
                {"id": "c2", "shot": "s1", "range": [24, 48], "text": "然后回到起点", "timing": {"kind": "estimated"}}
            ]
        }))
        .unwrap()
    }

    fn project(items: serde_json::Value) -> serde_json::Value {
        json!({
            "width": 64, "height": 64, "fps": 24, "duration_frames": 48,
            "scenes": [{"id": "a", "start": 0, "duration": 48, "items": items}]
        })
    }

    fn anchors(project: &serde_json::Value, style: &SubtitleStyle) -> Vec<CueAnchor> {
        let parsed: Project = serde_json::from_value(project.clone()).unwrap();
        let book = production(project);
        absolute_cues(&parsed, &book, style).unwrap().into_iter().map(|cue| cue.anchor).collect()
    }

    #[test]
    fn cues_move_above_a_lower_third_and_restore_after_it() {
        let project = project(json!([{
            "kind": "card", "at": 0, "dur": 24, "x": 0.5, "y": 0.85, "w": 0.8, "h": 0.18,
            "title": "下三分之一"
        }]));
        let style = SubtitleStyle::default();
        assert_eq!(anchors(&project, &style), vec![CueAnchor::Top, CueAnchor::Bottom]);
        let relaxed = SubtitleStyle { avoid: false, ..style };
        assert_eq!(anchors(&project, &relaxed), vec![CueAnchor::Bottom, CueAnchor::Bottom]);
    }

    #[test]
    fn nested_layers_avoid_with_their_local_time() {
        let project = project(json!([{
            "kind": "layer", "at": 12, "dur": 24, "zoom_from": 1.0, "zoom_to": 1.0, "edge": 0.0,
            "items": [{
                "kind": "shape", "shape": "rect", "at": 0, "dur": 24,
                "x": 0.5, "y": 0.85, "w": 0.8, "h": 0.18, "color": "#ffffff"
            }]
        }]));
        // 图层从 12 帧才开始，但两条字幕都与它相交，因此都移到顶部。
        assert_eq!(anchors(&project, &SubtitleStyle::default()), vec![CueAnchor::Top, CueAnchor::Top]);
    }

    #[test]
    fn full_frame_backgrounds_are_not_obstacles() {
        let project = project(json!([{
            "kind": "shape", "shape": "rect", "at": 0, "dur": 48,
            "x": 0.5, "y": 0.5, "w": 1.0, "h": 1.0, "color": "#101010"
        }]));
        assert_eq!(anchors(&project, &SubtitleStyle::default()), vec![CueAnchor::Bottom, CueAnchor::Bottom]);
    }

    #[test]
    fn revisions_report_the_anchor_after_wrapping() {
        let project = project(json!([{
            "kind": "card", "at": 0, "dur": 48, "x": 0.5, "y": 0.85, "w": 0.8, "h": 0.18,
            "title": "下三分之一"
        }]));
        let parsed: Project = serde_json::from_value(project.clone()).unwrap();
        let book = production(&project);
        let cue = CueId::new("c1").unwrap();
        let revision = revise_cue(&parsed, &book, &cue, "改成两行的一段更长的字幕文字", &SubtitleStyle::default()).unwrap();
        assert!(revision.lines.is_ok());
        assert_eq!(revision.anchor, CueAnchor::Top);
        // 换行与阅读时长仍走原合同，避让不改变导出的时间轴。
        let text = export(&parsed, &book, &SubtitleStyle::default(), SubtitleFormat::Srt).unwrap();
        assert!(text.contains("00:00:00,000 --> 00:00:01,000"));
    }
    #[test]
    fn latin_words_are_never_split_by_the_character_budget() {
        // 旧行为会把 `exploration` 拆在词中：`A careful ex` / `ploration of`。
        assert_eq!(wrap_text("A careful exploration of basins", 12, 3).unwrap(), ["A careful", "exploration", "of basins"]);
        // CJK 仍按字断行，这条规则不会让中文变得僵硬。
        assert_eq!(wrap_text("先看水位到达阈值", 4, 2).unwrap(), ["先看水位", "到达阈值"]);
        // 单个词比整行还长时仍硬切，行数超限照旧报错。
        assert_eq!(wrap_text("comprehensive", 6, 3).unwrap(), ["compre", "hensiv", "e"]);
        assert!(wrap_text("comprehensive", 6, 2).is_err());
    }

    fn measured(words: &[(&str, u64, u64)]) -> Vec<WordTiming> {
        words
            .iter()
            .map(|(text, start_ms, end_ms)| WordTiming { text: (*text).to_owned(), start_ms: *start_ms, end_ms: *end_ms })
            .collect()
    }

    #[test]
    fn measured_pauses_split_subtitles_without_cutting_words() {
        let words = measured(&[("先看", 0, 470), ("水位", 700, 920), ("到达", 1150, 1300)]);
        let base = TimeBase::from_fps(30);
        let style = SubtitleStyle { min_frames: 4, max_cps: 20.0, ..SubtitleStyle::default() };
        let cues = align_cues(&words, 0, base, &style, 200).unwrap();
        assert_eq!(cues.iter().map(|cue| cue.range).collect::<Vec<_>>(), [[0, 14], [21, 28], [35, 39]]);
        assert_eq!(cues.iter().map(|cue| cue.text.as_str()).collect::<Vec<_>>(), ["先看", "水位", "到达"]);

        // 同样的词把停顿门槛放高就是一个整句，不按字符数硬切。
        let whole = align_cues(&words, 0, base, &style, 500).unwrap();
        assert_eq!(whole.len(), 1);
        assert_eq!(whole[0].text, "先看水位到达");
        assert_eq!(whole[0].range, [0, 39]);
    }

    #[test]
    fn aligned_lines_respect_the_character_budget() {
        let words = measured(&[("Water", 0, 300), ("fills", 350, 600), ("the", 650, 760), ("basin", 800, 1100)]);
        let base = TimeBase::from_fps(30);
        let roomy = SubtitleStyle { max_chars: 24, max_cps: 40.0, ..SubtitleStyle::default() };
        let cues = align_cues(&words, 0, base, &roomy, 500).unwrap();
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].text, "Water fills the basin", "拉丁词之间保留空格");
        assert_eq!(cues[0].range, [0, 33]);

        let narrow = SubtitleStyle { max_chars: 12, min_frames: 4, max_cps: 100.0, ..roomy };
        let split = align_cues(&words, 0, base, &narrow, 500).unwrap();
        assert_eq!(split.iter().map(|cue| cue.text.as_str()).collect::<Vec<_>>(), ["Water fills", "the basin"]);
    }

    #[test]
    fn aligned_cues_report_runs_that_are_too_short_or_too_fast() {
        let words = measured(&[("先看", 0, 100)]);
        let base = TimeBase::from_fps(30);
        let short = align_cues(&words, 0, base, &SubtitleStyle::default(), 500).unwrap_err();
        assert!(short.message.contains("shorter than the 12 frame minimum"), "{}", short.message);
        let fast = SubtitleStyle { min_frames: 1, max_cps: 1.0, ..SubtitleStyle::default() };
        let hurried = align_cues(&words, 0, base, &fast, 500).unwrap_err();
        assert!(hurried.message.contains("characters per second"), "{}", hurried.message);
    }

    #[test]
    fn a_rational_time_base_keeps_ntsc_cues_on_the_exact_frame() {
        let words = measured(&[("先看", 0, 1001)]);
        let base = TimeBase::rational(30000, 1001).unwrap();
        let style = SubtitleStyle { min_frames: 1, ..SubtitleStyle::default() };
        let cues = align_cues(&words, 0, base, &style, 500).unwrap();
        assert_eq!(cues[0].range, [0, 30], "1001 ms 在 30000/1001 下正好 30 帧");
    }

    #[test]
    fn karaoke_segments_follow_measured_word_starts() {
        let words = measured(&[("蓄水", 0, 400), ("到达", 420, 700), ("阈值", 760, 1000)]);
        let base = TimeBase::from_fps(30);
        let spec = align_karaoke("蓄水到达阈值。", &words, 0, base, "#7aa2ff").unwrap();
        let spans = spec.segments.iter().map(|segment| (segment.start, segment.end, segment.at_frame)).collect::<Vec<_>>();
        assert_eq!(spans, [(0, 2, 0), (2, 4, 13), (4, 7, 23)], "结尾标点跟着最后一个词亮");
        assert_eq!(spec.color, "#7aa2ff");

        let spaced = measured(&[("先看", 0, 400), ("再看", 500, 900)]);
        let marked = align_karaoke("先看，再看", &spaced, 0, base, "#ffffff").unwrap();
        let spans = marked.segments.iter().map(|segment| (segment.start, segment.end)).collect::<Vec<_>>();
        assert_eq!(spans, [(0, 3), (3, 5)], "词间顿号并入前一个词");
    }

    #[test]
    fn karaoke_rejects_a_word_the_content_never_contains() {
        let words = measured(&[("先看", 0, 400)]);
        let error = align_karaoke("再看一次", &words, 0, TimeBase::from_fps(30), "#ffffff").unwrap_err();
        assert!(error.message.contains("not in the content"), "{}", error.message);
    }

    #[test]
    fn karaoke_wire_names_the_activation_frame() {
        let words = measured(&[("先看", 0, 400)]);
        let spec = align_karaoke("先看", &words, 6, TimeBase::from_fps(30), "#ffffff").unwrap();
        let wire = serde_json::to_value(&spec).unwrap();
        assert_eq!(wire["segments"][0]["at_frame"], serde_json::json!(6));
        assert_eq!(wire["segments"][0]["start"], serde_json::json!(0));
    }

    #[test]
    fn placed_ranges_cut_cues_and_karaoke_without_reprojecting_ms() {
        let placed = [
            PlacedWord { text: "蓄水".into(), range: [0, 12] },
            PlacedWord { text: "到达".into(), range: [13, 21] },
            // 6 inserted frames moved this word from 33 to 39.
            PlacedWord { text: "阈值".into(), range: [39, 46] },
        ];
        let base = TimeBase::rational(30000, 1001).unwrap();
        let style = SubtitleStyle { min_frames: 4, ..SubtitleStyle::default() };
        let cues = align_cues_placed(&placed, base, &style, 300).unwrap();
        assert_eq!(cues.last().unwrap().range, [39, 46], "the last cue follows the placed range");
        let spec = align_karaoke_placed("蓄水到达阈值。", &placed, "#7aa2ff").unwrap();
        assert_eq!(spec.segments[2].at_frame, 39, "karaoke starts on the same frame as the narration");
    }
}

