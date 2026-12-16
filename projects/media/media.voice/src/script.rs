//! 长稿的分段合成与词界合并。
//!
//! 远端朗读服务一次只适合一段话：整篇发过去既可能超出服务上限，也让修改一句
//! 就要整篇重合成。分段带来两个必须自己负责的约束：
//!
//! - **一致性**：每段都用同一音色、同一语速、同一份边界开关，只有文本不同；
//!   参数漂移会让段与段之间听起来换了人。
//! - **时间轴**：逐段返回的词界必须平移到拼接音频自己的素材时间上，段间停顿
//!   只属于编排时间轴。每段真实时长从 MP3 帧头读出，不按比特率猜。
//!
//! 切分只按句末标点与硬长度上限，文本不改写；停顿不写进音频，只体现在
//! `SynthChunk::at_ms` 的编排位置上，因此单文件的词界可以直接对着解码出的
//! 采样核验。合成的执行本身由调用方注入，所以这里可以在没有网络的情况下验证。

use media_types::Error;
use serde::{Deserialize, Serialize};

use crate::{bridge::WordTiming, readaloud::SynthesisRequest};

/// 长稿切分与合并的上限。
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ScriptLimits {
    /// 单段最大字符数；超出的句子在逗号、冒号或空格处再切。
    #[serde(default = "default_max_chars")]
    pub max_chars: usize,
    /// 段间停顿毫秒，只计入时间轴。
    #[serde(default = "default_gap_ms")]
    pub gap_ms: u64,
}

fn default_max_chars() -> usize {
    180
}

fn default_gap_ms() -> u64 {
    220
}

impl Default for ScriptLimits {
    fn default() -> Self {
        Self { max_chars: default_max_chars(), gap_ms: default_gap_ms() }
    }
}

/// 句末标点：这些字符之后就是新的一段。
const SENTENCE_ENDS: &[char] = &['。', '！', '？', '；', '…', '!', '?', ';', '．'];

/// 句内软断点：句子超过上限时优先在这里切开。
const SOFT_BREAKS: &[char] = &['，', '、', '：', ',', ':', '；', ';', ' ', '\t', '\n'];

/// 紧跟句末标点的收尾符号，留在本句末尾。
const TRAILING_MARKS: &[char] = &['”', '’', '"', '\'', '）', ')', '】', ']', '」', '』', '》', '〉'];

/// 把一份长稿切成逐段可合成的片段。
///
/// 先按句末标点切句，再对超过 `max_chars` 的句子在软断点处切分；都没有时按
/// 字符硬切。空稿与零上限都是显式错误，切分不会返回空片段。
pub fn split_script(text: &str, limits: ScriptLimits) -> Result<Vec<String>, Error> {
    if limits.max_chars == 0 {
        return Err(Error::invalid_input("script limits need a positive max_chars"));
    }
    let normalized = normalize(text);
    if normalized.is_empty() {
        return Err(Error::invalid_input("script has no text to speak"));
    }
    let chars: Vec<char> = normalized.chars().collect();
    let mut sentences: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        current.push(ch);
        index += 1;
        let ends = SENTENCE_ENDS.contains(&ch) || (ch == '.' && chars.get(index).map_or(true, |next| next.is_whitespace()));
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
    let mut chunks = Vec::with_capacity(sentences.len());
    for sentence in &sentences {
        chunks.extend(split_long(sentence, limits.max_chars));
    }
    if chunks.is_empty() {
        return Err(Error::invalid_input("script has no text to speak"));
    }
    Ok(chunks)
}

/// 合并行内空白，切分不需要知道原来的换行。
fn normalize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut space = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            space = true;
            continue;
        }
        if space && !out.is_empty() {
            out.push(' ');
        }
        space = false;
        out.push(ch);
    }
    out
}

/// 把一句超过上限的话在软断点处切开，底层再按字符硬切。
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

/// MPEG 音频帧的形状：每帧样本数。
///
/// 只认 Layer III（朗读服务输出的就是 Layer III）；版本决定 1152 或 576。
fn samples_per_frame(header: u32) -> Option<usize> {
    let version = (header >> 19) & 0b11;
    let layer = (header >> 17) & 0b11;
    if layer != 0b01 || version == 0b01 {
        return None;
    }
    Some(if version == 0b11 { 1152 } else { 576 })
}

/// 比特率表（kbps），按 MPEG1 与 MPEG2/2.5 分开。
fn bitrate_kbps(version: u32, index: u32) -> Option<u32> {
    const MPEG1: [u32; 14] = [32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320];
    const MPEG2: [u32; 14] = [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
    if index == 0 || index == 15 {
        return None;
    }
    let table = if version == 0b11 { MPEG1 } else { MPEG2 };
    table.get((index - 1) as usize).copied()
}

/// 采样率表。
fn sample_rate_hz(version: u32, index: u32) -> Option<u32> {
    const MPEG1: [u32; 3] = [44_100, 48_000, 32_000];
    const MPEG2: [u32; 3] = [22_050, 24_000, 16_000];
    const MPEG25: [u32; 3] = [11_025, 12_000, 8_000];
    if index > 2 {
        return None;
    }
    let table = match version {
        0b11 => MPEG1,
        0b10 => MPEG2,
        _ => MPEG25,
    };
    table.get(index as usize).copied()
}

/// 从 MP3 帧头累计真实时长。
///
/// 逐帧走 `sync`、版本、比特率、采样率与填充位，遇到不完整或不是帧序列的
/// 字节就报错——把长度算短会让词界整体前移，比直接失败更难查。
pub fn mp3_duration_ms(mp3: &[u8]) -> Result<u32, Error> {
    let mut offset = 0usize;
    if mp3.len() >= 10 && &mp3[..3] == b"ID3" {
        let size =
            (u32::from(mp3[6] & 0x7f) << 21) | (u32::from(mp3[7] & 0x7f) << 14) | (u32::from(mp3[8] & 0x7f) << 7) | u32::from(mp3[9] & 0x7f);
        offset = 10 + size as usize;
    }
    let mut frames = 0usize;
    let mut microseconds: u128 = 0;
    while offset < mp3.len() {
        if mp3.len() - offset < 4 {
            return Err(Error::invalid_input("mp3 stream ends inside a frame header"));
        }
        let header = u32::from_be_bytes([mp3[offset], mp3[offset + 1], mp3[offset + 2], mp3[offset + 3]]);
        if header & 0xffe0_0000 != 0xffe0_0000 {
            return Err(Error::invalid_input(format!("mp3 stream has no frame header at byte {offset}")));
        }
        let version = (header >> 19) & 0b11;
        let samples = samples_per_frame(header).ok_or_else(|| Error::invalid_input("mp3 stream is not MPEG Layer III"))?;
        let bitrate =
            bitrate_kbps(version, (header >> 12) & 0b1111).ok_or_else(|| Error::invalid_input("mp3 frame declares an invalid bitrate"))?;
        let rate =
            sample_rate_hz(version, (header >> 10) & 0b11).ok_or_else(|| Error::invalid_input("mp3 frame declares an invalid sample rate"))?;
        let padding = usize::from((header >> 9) & 1 == 1);
        let coefficients = if version == 0b11 { 144 } else { 72 };
        let length = (coefficients * bitrate * 1000 / rate) as usize + padding;
        if length == 0 || offset + length > mp3.len() {
            return Err(Error::invalid_input(format!("mp3 frame at byte {offset} is truncated")));
        }
        microseconds += samples as u128 * 1_000_000 / u128::from(rate);
        frames += 1;
        offset += length;
    }
    if frames == 0 {
        return Err(Error::invalid_input("mp3 stream has no audio frames"));
    }
    Ok((microseconds / 1_000) as u32)
}

/// 一段合成音频在两条时间轴上的位置。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SynthChunk {
    /// 这一段的文本，与切分结果逐字一致。
    pub text: String,
    /// 编排起点（毫秒）：包含之前各段的音频时长与段间停顿。
    pub at_ms: u64,
    /// 素材起点（毫秒）：这一段在拼接音频文件内的实际偏移，不含停顿。
    pub asset_at_ms: u64,
    /// 这一段的真实音频时长（毫秒）。
    pub duration_ms: u32,
    /// 这一段 MP3 字节在拼接流里的起点。
    pub mp3_start: usize,
    /// 这一段 MP3 字节的长度。
    pub mp3_len: usize,
}

/// 长稿分段合成的结果。
#[derive(Debug)]
pub struct LongSynthesis {
    /// 每段的文本、编排起点、素材起点与时长。
    pub chunks: Vec<SynthChunk>,
    /// 各段按顺序拼接的完整 MP3 字节流，不含任何停顿。
    pub mp3: Vec<u8>,
    /// 全篇词界，落在拼接音频的素材时间上；编排投影用 `chunks` 换算。
    pub timings: Vec<WordTiming>,
}

/// 分段合成一份长稿，并把词界平移到拼接音频的素材时间轴。
///
/// `synthesize_one` 由调用方提供：远端服务、本地引擎或测试夹具。每次调用都收到
/// 同一音色、同一语速和同一份边界开关，只有 `text` 不同。段间停顿只进入
/// `chunks[].at_ms` 的编排时间，绝不写进音频，也绝不加进 `timings`——单文件
/// 返回的词界必须能对着解码采样直接核验。任一词界落在本段音频之外都是错误，
/// 不会被静默裁剪。
pub fn synthesize_long(
    request: &SynthesisRequest,
    limits: ScriptLimits,
    mut synthesize_one: impl FnMut(&SynthesisRequest) -> Result<crate::readaloud::Synthesis, Error>,
) -> Result<LongSynthesis, Error> {
    let pieces = split_script(&request.text, limits)?;
    let mut mp3 = Vec::new();
    let mut chunks = Vec::with_capacity(pieces.len());
    let mut timings = Vec::new();
    let mut asset_ms = 0u64;
    let mut at_ms = 0u64;
    for (index, text) in pieces.iter().enumerate() {
        let chunk_request = SynthesisRequest { text: text.clone(), ..request.clone() };
        let chunk = synthesize_one(&chunk_request)?;
        let duration_ms = mp3_duration_ms(&chunk.mp3)?;
        for timing in &chunk.timings {
            if timing.start_ms >= timing.end_ms || timing.end_ms > u64::from(duration_ms) {
                return Err(Error::invalid_input(format!(
                    "chunk {index} boundary `{}` {}..{} ms is outside its {duration_ms} ms audio",
                    timing.text, timing.start_ms, timing.end_ms
                )));
            }
            timings.push(WordTiming { start_ms: timing.start_ms + asset_ms, end_ms: timing.end_ms + asset_ms, text: timing.text.clone() });
        }
        chunks.push(SynthChunk {
            text: text.clone(),
            at_ms,
            asset_at_ms: asset_ms,
            duration_ms,
            mp3_start: mp3.len(),
            mp3_len: chunk.mp3.len(),
        });
        mp3.extend_from_slice(&chunk.mp3);
        asset_ms += u64::from(duration_ms);
        at_ms = asset_ms + limits.gap_ms * (index + 1) as u64;
    }
    Ok(LongSynthesis { chunks, mp3, timings })
}

/// 只重做一段，两侧素材保留各自的原始身份。
///
/// 新音频替换该段的字节区间，之后各段的素材起点、编排起点与词界按实测差值
/// 平移；本段之前的字节、时长和词界逐字不动。停顿仍只属于编排时间轴，替换
/// 不会重复插入停顿。任一段越界或新音频的词界越出自身时长都是显式错误，
/// 已经完成的替换不会半途改写调用方的数据。
///
/// # Errors
/// 下标越界、新音频不是完整帧序列、或词界落在新段之外时返回 `invalid_input`。
pub fn replace_chunk(
    synthesis: &mut LongSynthesis,
    request: &SynthesisRequest,
    limits: ScriptLimits,
    index: usize,
    mut synthesize_one: impl FnMut(&SynthesisRequest) -> Result<crate::readaloud::Synthesis, Error>,
) -> Result<(), Error> {
    if index >= synthesis.chunks.len() {
        return Err(Error::invalid_input(format!("script chunk {index} is outside the {} recorded chunks", synthesis.chunks.len())));
    }
    let pieces = split_script(&request.text, limits)?;
    if index >= pieces.len() || pieces[index] != synthesis.chunks[index].text {
        return Err(Error::invalid_input(format!(
            "script chunk {index} does not match the recorded text; re-split the script before replacing it"
        )));
    }
    let chunk_request = SynthesisRequest { text: pieces[index].clone(), ..request.clone() };
    let fresh = synthesize_one(&chunk_request)?;
    let duration_ms = mp3_duration_ms(&fresh.mp3)?;
    let old = &synthesis.chunks[index];
    let mut remapped = Vec::with_capacity(fresh.timings.len());
    for timing in &fresh.timings {
        if timing.start_ms >= timing.end_ms || timing.end_ms > u64::from(duration_ms) {
            return Err(Error::invalid_input(format!(
                "chunk {index} boundary `{}` {}..{} ms is outside its {duration_ms} ms audio",
                timing.text, timing.start_ms, timing.end_ms
            )));
        }
        remapped.push(WordTiming { start_ms: timing.start_ms + old.asset_at_ms, end_ms: timing.end_ms + old.asset_at_ms, text: timing.text.clone() });
    }
    let delta_ms = i64::from(duration_ms) - i64::from(old.duration_ms);
    let old_end_ms = old.asset_at_ms + u64::from(old.duration_ms);
    let old_end_byte = old.mp3_start + old.mp3_len;

    // Splice the bytes, then rebuild both clocks. Timings before the replaced
    // range stand; timings inside it are replaced wholesale; timings after it
    // shift by the measured difference because the audio ahead moved.
    synthesis.mp3.splice(old.mp3_start..old_end_byte, fresh.mp3.iter().copied());
    let mut timings = Vec::with_capacity(synthesis.timings.len() + remapped.len());
    for timing in &synthesis.timings {
        if timing.end_ms <= old.asset_at_ms {
            timings.push(timing.clone());
        }
        else if timing.start_ms >= old_end_ms {
            timings.push(WordTiming {
                start_ms: (timing.start_ms as i64 + delta_ms) as u64,
                end_ms: (timing.end_ms as i64 + delta_ms) as u64,
                text: timing.text.clone(),
            });
        }
    }
    timings.extend(remapped);
    timings.sort_by_key(|timing| timing.start_ms);
    synthesis.timings = timings;
    synthesis.chunks[index].duration_ms = duration_ms;
    synthesis.chunks[index].mp3_len = fresh.mp3.len();
    let mut byte_cursor = 0usize;
    let mut ms_cursor = 0u64;
    for (position, chunk) in synthesis.chunks.iter_mut().enumerate() {
        chunk.mp3_start = byte_cursor;
        chunk.asset_at_ms = ms_cursor;
        chunk.at_ms = ms_cursor + position as u64 * limits.gap_ms;
        byte_cursor += chunk.mp3_len;
        ms_cursor += u64::from(chunk.duration_ms);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::readaloud::Synthesis;

    /// 三帧 44.1 kHz、64 kbps、Layer III：每帧 208 字节、1152 个样本。
    fn frames(count: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(count * 208);
        for _ in 0..count {
            let mut frame = vec![0u8; 208];
            frame[0] = 0xff;
            frame[1] = 0xfb;
            frame[2] = 0x50;
            frame[3] = 0x00;
            out.extend_from_slice(&frame);
        }
        out
    }

    #[test]
    fn sentences_split_on_punctuation_and_keep_closing_quotes() {
        let chunks = split_script("先看水位。他说：“到了！”然后回落？", ScriptLimits::default()).unwrap();
        assert_eq!(chunks, ["先看水位。", "他说：“到了！”", "然后回落？"]);
    }

    #[test]
    fn a_long_sentence_splits_at_soft_breaks_without_rewriting_text() {
        let sentence = "先看水位到达阈值然后回落，再看第二轮蓄水到达同样的阈值，最后回到起点。";
        let limits = ScriptLimits { max_chars: 16, gap_ms: 0 };
        let chunks = split_script(sentence, limits).unwrap();
        assert!(chunks.len() > 1, "长句必须被切开");
        assert!(chunks.iter().all(|chunk| chunk.chars().count() <= 16), "{chunks:?}");
        assert_eq!(chunks.concat(), sentence, "切分不改写文本");
    }

    #[test]
    fn an_empty_script_or_zero_budget_is_rejected() {
        assert!(split_script("   \n\t ", ScriptLimits::default()).is_err());
        assert!(split_script("先看", ScriptLimits { max_chars: 0, gap_ms: 0 }).is_err());
    }

    #[test]
    fn the_duration_comes_from_real_frames() {
        assert_eq!(mp3_duration_ms(&frames(3)).unwrap(), 78, "3 × 1152 / 44100 s");
        assert_eq!(mp3_duration_ms(&frames(1)).unwrap(), 26);
        assert!(mp3_duration_ms(&[0u8; 4]).is_err(), "全零不是帧头");
        let mut truncated = frames(2);
        truncated.truncate(truncated.len() - 1);
        assert!(mp3_duration_ms(&truncated).is_err(), "截断的帧必须报错");
        assert!(mp3_duration_ms(&[]).is_err());
    }

    #[test]
    fn long_synthesis_offsets_timings_by_measured_audio() {
        let request = SynthesisRequest {
            text: "先看。回落。".to_owned(),
            voice: "zh-CN-XiaoxiaoNeural".to_owned(),
            rate_percent: 10,
            word_boundaries: true,
        };
        let mut calls = Vec::new();
        let limits = ScriptLimits { max_chars: 180, gap_ms: 220 };
        let result = synthesize_long(&request, limits, |chunk| {
            calls.push(chunk.text.clone());
            let count = if calls.len() == 1 { 4 } else { 2 };
            let end_ms = if calls.len() == 1 { 100 } else { 40 };
            Ok(Synthesis {
                mp3: frames(count),
                timings: vec![WordTiming { start_ms: 0, end_ms, text: chunk.text.trim_end_matches('。').to_owned() }],
            })
        })
        .unwrap();

        assert_eq!(calls, ["先看。", "回落。"]);
        assert_eq!(result.chunks[0].at_ms, 0);
        assert_eq!(result.chunks[0].asset_at_ms, 0);
        assert_eq!(result.chunks[0].duration_ms, 104);
        assert_eq!(result.chunks[1].asset_at_ms, 104, "素材起点只累计真实音频");
        assert_eq!(result.chunks[1].at_ms, 104 + 220, "编排起点才含停顿");
        assert_eq!(result.chunks[1].duration_ms, 52);
        assert_eq!(result.mp3.len(), 6 * 208, "拼接保留每段字节");
        assert_eq!(result.timings[0].start_ms, 0);
        assert_eq!(result.timings[1].start_ms, 104, "单文件词界落在素材时间上，不重复加停顿");
        assert_eq!(result.timings[1].end_ms, 144);
        let asset_total = result.chunks.iter().map(|chunk| u64::from(chunk.duration_ms)).sum::<u64>();
        assert!(result.timings.iter().all(|timing| timing.end_ms <= asset_total), "词界不出素材边界");
        assert!(result.timings.windows(2).all(|pair| pair[0].start_ms <= pair[1].start_ms));
    }

    #[test]
    fn a_zero_gap_puts_both_clocks_on_the_same_millisecond() {
        let request =
            SynthesisRequest { text: "一句。".to_owned(), voice: "zh-CN-XiaoxiaoNeural".to_owned(), rate_percent: 0, word_boundaries: true };
        let result = synthesize_long(&request, ScriptLimits { max_chars: 180, gap_ms: 0 }, |chunk| {
            Ok(Synthesis {
                mp3: frames(4),
                timings: vec![WordTiming { start_ms: 0, end_ms: 100, text: chunk.text.trim_end_matches('。').to_owned() }],
            })
        })
        .unwrap();
        assert_eq!(result.chunks.len(), 1);
        assert_eq!((result.chunks[0].at_ms, result.chunks[0].asset_at_ms), (0, 0));
        assert_eq!((result.timings[0].start_ms, result.timings[0].end_ms), (0, 100));
    }

    #[test]
    fn replacing_the_middle_keeps_both_neighbours_and_shifts_only_the_tail() {
        let request = SynthesisRequest {
            text: "第一。第二。第三。".to_owned(),
            voice: "zh-CN-XiaoxiaoNeural".to_owned(),
            rate_percent: 0,
            word_boundaries: true,
        };
        let limits = ScriptLimits { max_chars: 180, gap_ms: 220 };
        let mut synthesis = synthesize_long(&request, limits, |chunk| {
            let count = if chunk.text == "第二。" { 4 } else { 2 };
            let end = if chunk.text == "第二。" { 100 } else { 50 };
            Ok(Synthesis {
                mp3: frames(count),
                timings: vec![WordTiming { start_ms: 0, end_ms: end, text: chunk.text.trim_end_matches('。').to_owned() }],
            })
        })
        .unwrap();
        let head_bytes = synthesis.chunks[0].mp3_start..synthesis.chunks[0].mp3_start + synthesis.chunks[0].mp3_len;
        let head_mp3 = synthesis.mp3[head_bytes.clone()].to_vec();
        let head_timing = synthesis.timings[0].clone();
        assert_eq!(synthesis.chunks[1].asset_at_ms, 52, "middle starts after the first 52 ms");
        assert_eq!(synthesis.chunks[2].asset_at_ms, 52 + 104, "tail starts after the middle 104 ms");

        // The middle takes twice the frames; the tail must shift by +104 ms.
        replace_chunk(&mut synthesis, &request, limits, 1, |chunk| {
            assert_eq!(chunk.text, "第二。", "only the replaced text is requested");
            Ok(Synthesis {
                mp3: frames(8),
                timings: vec![WordTiming { start_ms: 0, end_ms: 200, text: "第二".to_owned() }],
            })
        })
        .unwrap();

        assert_eq!(synthesis.mp3[head_bytes].to_vec(), head_mp3, "the head bytes stand");
        assert_eq!(synthesis.timings[0], head_timing, "the head word stands");
        assert_eq!(synthesis.chunks[1].duration_ms, 208);
        assert_eq!(synthesis.chunks[1].asset_at_ms, 52);
        assert_eq!(synthesis.chunks[2].asset_at_ms, 52 + 208, "the tail shifts by the measured difference");
        assert_eq!(synthesis.chunks[2].at_ms, 52 + 208 + 220 + 220, "each earlier chunk keeps its pause");
        assert_eq!(synthesis.timings.len(), 3, "one word per chunk");
        assert_eq!(synthesis.timings[1].text, "第二");
        assert_eq!(synthesis.timings[1].start_ms, 52);
        assert_eq!(synthesis.timings[2].text, "第三");
        assert_eq!(synthesis.timings[2].start_ms, 52 + 208, "the tail word follows the new middle");
        assert!(synthesis.timings.windows(2).all(|pair| pair[0].end_ms <= pair[1].start_ms), "word order stands");
        let total: usize = synthesis.chunks.iter().map(|chunk| chunk.mp3_len).sum();
        assert_eq!(synthesis.mp3.len(), total, "the stream is exactly the sum of chunks");
    }

    #[test]
    fn a_replacement_names_the_recorded_chunk_or_refuses() {
        let request =
            SynthesisRequest { text: "一句。".to_owned(), voice: "zh-CN-XiaoxiaoNeural".to_owned(), rate_percent: 0, word_boundaries: true };
        let limits = ScriptLimits::default();
        let mut synthesis =
            synthesize_long(&request, limits, |chunk| Ok(Synthesis { mp3: frames(1), timings: vec![WordTiming { start_ms: 0, end_ms: 20, text: chunk.text.clone() }] })).unwrap();
        let other = SynthesisRequest { text: "完全不同的一句。".to_owned(), ..request.clone() };
        let error = replace_chunk(&mut synthesis, &other, limits, 0, |_| Ok(Synthesis { mp3: frames(1), timings: vec![] })).unwrap_err();
        assert!(error.message.contains("does not match the recorded text"), "{}", error.message);
        assert!(replace_chunk(&mut synthesis, &request, limits, 5, |_| Ok(Synthesis { mp3: frames(1), timings: vec![] })).is_err());
    }

    #[test]
    fn every_chunk_reuses_the_voice_rate_and_boundary_switch() {
        let request = SynthesisRequest {
            text: "第一句。第二句。".to_owned(),
            voice: "zh-CN-YunxiNeural".to_owned(),
            rate_percent: -5,
            word_boundaries: false,
        };
        let mut seen = Vec::new();
        let result = synthesize_long(&request, ScriptLimits::default(), |chunk| {
            seen.push(chunk.clone());
            Ok(Synthesis { mp3: frames(1), timings: Vec::new() })
        })
        .unwrap();
        assert_eq!(result.chunks.len(), 2);
        assert!(seen.iter().all(|chunk| chunk.voice == "zh-CN-YunxiNeural" && chunk.rate_percent == -5 && !chunk.word_boundaries));
        assert!(seen.iter().all(|chunk| !chunk.text.is_empty()));
    }

    #[test]
    fn a_boundary_outside_its_chunk_is_rejected() {
        let request =
            SynthesisRequest { text: "一句。".to_owned(), voice: "zh-CN-XiaoxiaoNeural".to_owned(), rate_percent: 0, word_boundaries: true };
        let error = synthesize_long(&request, ScriptLimits::default(), |_| {
            Ok(Synthesis { mp3: frames(1), timings: vec![WordTiming { start_ms: 20, end_ms: 90, text: "一句".to_owned() }] })
        })
        .unwrap_err();
        assert!(error.message.contains("outside its 26 ms audio"), "{}", error.message);
    }
}
