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

use media_types::{Error, TimeBase};
use serde::{Deserialize, Serialize};

use crate::{
    production::{Cue, CueId, Production},
    scene::{Item, Project},
};

/// Line-breaking and reading-speed limits.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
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
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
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
        else {
            lines.push(std::mem::take(&mut current));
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
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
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
}

