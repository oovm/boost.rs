//! 文档里的时间轴音轨：嵌入 WAV 资产、轨道与片段。
//!
//! 这里只存数据、校验引用与序列化形状；取样、重采样、混音、波形与导出都在
//! `media.audio::timeline`。资产字节按 base64 存进文档，所以一份带声音的工程
//! 仍是单个自包含 JSON。
//!
//! 工程时钟是有理时间基（分子/分母帧率），片段记录工程起点帧与源入出样本
//! （半开区间 `[入, 出)`）。锁定标记只影响插入停顿时片段是否顺延，不改变
//! 已经保存的帧号。

use std::collections::BTreeSet;

use media_types::Error;

/// 音轨用途标签；文档拼写为 kebab-case。
#[derive(data_model::ToData, data_model::FromData, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum AudioTrackKind {
    /// 对白、独白与旁白。
    Dialogue,
    /// 动作拟音与音效。
    Sfx,
    /// 环境底声。
    Ambience,
    /// 配乐。
    Music,
}

/// 文档里的有理帧率。
#[derive(data_model::ToData, data_model::FromData, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AudioTimeBaseRecord {
    /// 帧率分子。
    pub numerator: u32,
    /// 帧率分母。
    pub denominator: u32,
}

/// 一份嵌入的 WAV 资产。
#[derive(data_model::ToData, data_model::FromData, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AudioAssetRecord {
    /// 文档内稳定的资产 id。
    pub id: String,
    /// 固定修订号；内容改动必须换修订。
    pub revision: u32,
    /// 媒体类型；目前只认 `audio/wav`。
    pub media_type: String,
    /// 原始 WAV 字节，按 base64 存进文档。
    #[serde(with = "crate::base64::bytes")]
    pub bytes: Vec<u8>,
}

fn default_gain() -> f32 {
    1.0
}

/// 文档里的一个音轨片段。
#[derive(data_model::ToData, data_model::FromData, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AudioClipRecord {
    /// 文档内唯一稳定的片段 id。
    pub id: String,
    /// 引用的资产 id。
    pub asset: String,
    /// 工程起点帧。
    pub start_frame: u32,
    /// 源起始样本（含）。
    pub source_in: usize,
    /// 源结束样本（不含）。
    pub source_out: usize,
    /// 片段线性增益，0..=4；缺省 1。
    #[serde(default = "default_gain")]
    pub gain: f32,
    /// 线性淡入长度（输出样本）；缺省 0。
    #[serde(default)]
    pub fade_in: u32,
    /// 线性淡出长度（输出样本）；缺省 0。
    #[serde(default)]
    pub fade_out: u32,
    /// 插入停顿时保持工程位置不动；缺省 false。
    #[serde(default)]
    pub locked: bool,
}

/// 文档里的一条音轨。
#[derive(data_model::ToData, data_model::FromData, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AudioTrackRecord {
    /// 文档内唯一稳定的轨道 id。
    pub id: String,
    /// 显示名称。
    pub name: String,
    /// 用途标签。
    pub kind: AudioTrackKind,
    /// 轨道线性增益，0..=4；缺省 1。
    #[serde(default = "default_gain")]
    pub gain: f32,
    /// 持久静音；缺省 false。
    #[serde(default)]
    pub muted: bool,
    /// 轨道上的片段；缺省为空。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clips: Vec<AudioClipRecord>,
}

/// 文档里的整条时间轴音轨。
#[derive(data_model::ToData, data_model::FromData, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AudioTimelineRecord {
    /// 工程有理时间基。
    pub time_base: AudioTimeBaseRecord,
    /// 工程样本率。
    pub sample_rate: u32,
    /// 工程总帧数。
    pub duration_frames: u32,
    /// 嵌入资产。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assets: Vec<AudioAssetRecord>,
    /// 音轨，按声明顺序叠放。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tracks: Vec<AudioTrackRecord>,
}

impl AudioTimelineRecord {
    /// 校验结构与引用。
    ///
    /// 资产只核对媒体类型与 RIFF/WAVE 头，不在文档校验阶段解码整段 PCM；
    /// 能否解码到样本由导出或混音阶段报告。
    ///
    /// # Errors
    /// 样本率、时间基、资产/轨道/片段 id 唯一性、资产引用、增益范围、片段
    /// 起点或源区间不合法时返回 `invalid_input`。
    pub fn validate(&self) -> Result<(), Error> {
        if !(8_000..=192_000).contains(&self.sample_rate) {
            return Err(Error::invalid_input(format!(
                "audio timeline sample rate {} must be within 8000..=192000",
                self.sample_rate
            )));
        }
        if self.time_base.numerator == 0 || self.time_base.denominator == 0 {
            return Err(Error::invalid_input("audio timeline time base must be positive"));
        }
        if self.duration_frames == 0 {
            return Err(Error::invalid_input("audio timeline needs at least one frame"));
        }
        let mut asset_ids = BTreeSet::new();
        for asset in &self.assets {
            if asset.id.trim().is_empty() || !asset_ids.insert(asset.id.as_str()) {
                return Err(Error::invalid_input(format!("invalid or duplicate audio asset id `{}`", asset.id)));
            }
            if asset.media_type != "audio/wav" {
                return Err(Error::invalid_input(format!(
                    "audio asset `{}` has media type `{}`, only `audio/wav` is accepted",
                    asset.id, asset.media_type
                )));
            }
            if asset.bytes.len() < 12 || &asset.bytes[..4] != b"RIFF" || &asset.bytes[8..12] != b"WAVE" {
                return Err(Error::invalid_input(format!("audio asset `{}` must be a RIFF/WAVE payload", asset.id)));
            }
        }
        let mut track_ids = BTreeSet::new();
        let mut clip_ids = BTreeSet::new();
        for track in &self.tracks {
            if track.id.trim().is_empty() || !track_ids.insert(track.id.as_str()) {
                return Err(Error::invalid_input(format!("invalid or duplicate audio track id `{}`", track.id)));
            }
            if track.name.trim().is_empty() {
                return Err(Error::invalid_input(format!("audio track `{}` needs a name", track.id)));
            }
            if !track.gain.is_finite() || !(0.0..=4.0).contains(&track.gain) {
                return Err(Error::invalid_input(format!(
                    "audio track `{}` gain {} must be finite and within 0..=4",
                    track.id, track.gain
                )));
            }
            for clip in &track.clips {
                if clip.id.trim().is_empty() || !clip_ids.insert(clip.id.as_str()) {
                    return Err(Error::invalid_input(format!("invalid or duplicate audio clip id `{}`", clip.id)));
                }
                if !asset_ids.contains(clip.asset.as_str()) {
                    return Err(Error::invalid_input(format!(
                        "audio track `{}` clip `{}` references missing asset `{}`",
                        track.id, clip.id, clip.asset
                    )));
                }
                if clip.start_frame >= self.duration_frames {
                    return Err(Error::invalid_input(format!(
                        "audio track `{}` clip `{}` starts at frame {} outside the {} frame timeline",
                        track.id, clip.id, clip.start_frame, self.duration_frames
                    )));
                }
                if clip.source_in >= clip.source_out {
                    return Err(Error::invalid_input(format!(
                        "audio track `{}` clip `{}` source range {}..{} must be non-empty and increasing",
                        track.id, clip.id, clip.source_in, clip.source_out
                    )));
                }
                if !clip.gain.is_finite() || !(0.0..=4.0).contains(&clip.gain) {
                    return Err(Error::invalid_input(format!(
                        "audio track `{}` clip `{}` gain {} must be finite and within 0..=4",
                        track.id, clip.id, clip.gain
                    )));
                }
            }
        }
        Ok(())
    }

    /// 在 `at_frame` 之前插入 `frames` 帧停顿：未锁定且起点不早于插入点的
    /// 片段顺延，锁定的片段留在原位，工程总帧数增加。
    ///
    /// # Errors
    /// 时间轴结构非法、插入帧数为 0、插入点越过结尾或帧号溢出时返回
    /// `invalid_input`。
    pub fn insert_frames(&mut self, at_frame: u32, frames: u32) -> Result<(), Error> {
        self.validate()?;
        if frames == 0 {
            return Err(Error::invalid_input("an inserted pause needs at least one frame"));
        }
        if at_frame > self.duration_frames {
            return Err(Error::invalid_input(format!(
                "cannot insert at frame {at_frame} past the {} frame timeline",
                self.duration_frames
            )));
        }
        let duration = self
            .duration_frames
            .checked_add(frames)
            .ok_or_else(|| Error::invalid_input("inserted pause exceeds the frame clock"))?;
        for track in &self.tracks {
            for clip in &track.clips {
                if !clip.locked && clip.start_frame >= at_frame && clip.start_frame.checked_add(frames).is_none() {
                    return Err(Error::invalid_input(format!(
                        "audio track `{}` clip `{}` moves past the frame clock",
                        track.id, clip.id
                    )));
                }
            }
        }
        self.duration_frames = duration;
        for track in &mut self.tracks {
            for clip in &mut track.clips {
                if !clip.locked && clip.start_frame >= at_frame {
                    clip.start_frame += frames;
                }
            }
        }
        Ok(())
    }
}

/// 判定字节是否带 RIFF/WAVE 容器头。
#[must_use]
pub fn is_wav_container(bytes: &[u8]) -> bool {
    bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WAVE"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wav_header() -> Vec<u8> {
        b"RIFF\x24\x00\x00\x00WAVEfmt ".to_vec()
    }

    fn timeline() -> AudioTimelineRecord {
        AudioTimelineRecord {
            time_base: AudioTimeBaseRecord { numerator: 24, denominator: 1 },
            sample_rate: 48_000,
            duration_frames: 192,
            assets: vec![AudioAssetRecord {
                id: "breath".to_owned(),
                revision: 1,
                media_type: "audio/wav".to_owned(),
                bytes: wav_header(),
            }],
            tracks: vec![AudioTrackRecord {
                id: "voice".to_owned(),
                name: "Voice".to_owned(),
                kind: AudioTrackKind::Dialogue,
                gain: 1.0,
                muted: false,
                clips: vec![AudioClipRecord {
                    id: "breath-in".to_owned(),
                    asset: "breath".to_owned(),
                    start_frame: 36,
                    source_in: 0,
                    source_out: 48_000,
                    gain: 0.8,
                    fade_in: 0,
                    fade_out: 0,
                    locked: false,
                }],
            }],
        }
    }

    #[test]
    fn a_record_validates_and_round_trips_through_json() {
        let record = timeline();
        record.validate().expect("valid record");
        let text = data_text_json::data::to_json_string(&data_model::ToData::to_data(&record)).expect("json");
        assert!(text.contains("\"sampleRate\":48000"), "{text}");
        assert!(text.contains("\"durationFrames\":192"), "{text}");
        assert!(text.contains("\"timeBase\":{\"numerator\":24,\"denominator\":1}"), "{text}");
        assert!(text.contains("\"kind\":\"dialogue\""), "{text}");
        assert!(text.contains("\"startFrame\":36"), "{text}");
        let value = data_text_json::data::parse_data(&text).expect("parse");
        let parsed = <AudioTimelineRecord as data_model::FromData>::from_data(&value).expect("decode");
        assert_eq!(parsed, record);
    }

    #[test]
    fn json_defaults_keep_hand_written_documents_valid() {
        let value = data_model::data_json!({
            "timeBase": {"numerator": 24, "denominator": 1},
            "sampleRate": 48000,
            "durationFrames": 24,
            "assets": [{"id":"a","revision":1,"mediaType":"audio/wav","bytes":crate::base64::encode(&wav_header())}],
            "tracks": [{"id":"t","name":"T","kind":"sfx","clips":[{"id":"c","asset":"a","startFrame":0,"sourceIn":0,"sourceOut":10}]}]
        });
        let record = <AudioTimelineRecord as data_model::FromData>::from_data(&value).expect("defaults parse");
        record.validate().expect("defaults validate");
        assert_eq!(record.tracks[0].gain, 1.0);
        assert!(!record.tracks[0].muted);
        assert_eq!(record.tracks[0].clips[0].gain, 1.0);
        assert_eq!((record.tracks[0].clips[0].fade_in, record.tracks[0].clips[0].fade_out), (0, 0));
        assert!(!record.tracks[0].clips[0].locked);
    }

    #[test]
    fn validation_names_broken_assets_and_references() {
        let mut broken = timeline();
        broken.assets[0].media_type = "audio/mpeg".to_owned();
        assert!(broken.validate().unwrap_err().message.contains("only `audio/wav`"));
        let mut broken = timeline();
        broken.assets[0].bytes = b"ID3 not a wave".to_vec();
        assert!(broken.validate().unwrap_err().message.contains("RIFF/WAVE"));
        let mut broken = timeline();
        broken.tracks[0].clips[0].asset = "ghost".to_owned();
        let error = broken.validate().unwrap_err();
        assert!(error.message.contains("voice") && error.message.contains("breath-in") && error.message.contains("ghost"));
        let mut broken = timeline();
        broken.tracks[0].clips[0].start_frame = 192;
        assert!(broken.validate().unwrap_err().message.contains("outside the 192 frame timeline"));
        let mut broken = timeline();
        broken.tracks[0].clips[0].source_in = 20;
        broken.tracks[0].clips[0].source_out = 20;
        assert!(broken.validate().unwrap_err().message.contains("non-empty"));
        let mut broken = timeline();
        broken.tracks[0].clips[0].gain = f32::NAN;
        assert!(broken.validate().unwrap_err().message.contains("gain"));
        let mut broken = timeline();
        broken.sample_rate = 0;
        assert!(broken.validate().unwrap_err().message.contains("sample rate"));
    }

    #[test]
    fn insert_frames_keeps_locked_clips_and_refuses_bad_pauses() {
        let mut record = timeline();
        record.tracks[0].clips.push(AudioClipRecord {
            id: "locked-cloth".to_owned(),
            asset: "breath".to_owned(),
            start_frame: 36,
            source_in: 0,
            source_out: 1000,
            gain: 1.0,
            fade_in: 0,
            fade_out: 0,
            locked: true,
        });
        record.insert_frames(36, 6).expect("insert");
        assert_eq!(record.duration_frames, 198);
        assert_eq!(record.tracks[0].clips[0].start_frame, 42);
        assert_eq!(record.tracks[0].clips[1].start_frame, 36);
        assert!(record.insert_frames(36, 0).is_err());
        assert!(record.insert_frames(500, 1).is_err());
    }

    #[test]
    fn a_document_round_trips_its_audio_and_reports_audio_changes() {
        use crate::{MeshDocument, PresenceChange};

        let mut document = MeshDocument::new();
        let record = timeline();
        document.set_audio(Some(record.clone())).expect("valid audio");
        let text = document.to_json().expect("json");
        let reopened = MeshDocument::from_json(&text).expect("reopen");
        assert_eq!(reopened.audio(), Some(&record));

        let before = document.clone();
        let mut edited = record.clone();
        edited.tracks[0].clips[0].start_frame = 40;
        document.set_audio(Some(edited)).expect("edit");
        assert_eq!(document.changes_since(&before).audio, Some(PresenceChange::Changed));
        document.set_audio(None).expect("remove audio");
        assert_eq!(document.changes_since(&before).audio, Some(PresenceChange::Removed));

        let mut bad = timeline();
        bad.sample_rate = 0;
        assert!(document.set_audio(Some(bad)).is_err());
        assert!(document.audio().is_none(), "a refused record leaves the document untouched");
        let geometry_only = MeshDocument::new();
        assert_eq!(geometry_only.changes_since(&geometry_only).audio, None);
    }
}
