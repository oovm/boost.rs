//! 声库：把一种音色的合成参数打包成可复用的命名风格。
//!
//! 这里的声库是零采样的：没有录音或权重，只有一组显式参数（共振峰缩放、
//! 气声、颤音、增益）。风格只覆盖这几个字段，音节、时值与种子仍由工程自己
//! 决定，所以同一个风格作用在任何歌上都只改音色、不改时间线。

use media_types::Error;

use crate::spec::VoiceSpec;

/// 一种命名音色。
pub struct VoiceStyle {
    /// 稳定名称，宿主存它而不是下标。
    pub name: &'static str,
    /// 一句话说明，给能力表与 UI 用。
    pub description: &'static str,
    /// 共振峰缩放，0.5..=2。
    pub formant_scale: f32,
    /// 气声，0..=1。
    pub breath: f32,
    /// 颤音速率（赫兹），0..=10。
    pub vibrato_rate_hz: f32,
    /// 颤音深度，0..=0.3。
    pub vibrato_depth: f32,
    /// 增益，0..=1。
    pub volume: f32,
}

/// 内置声库。名称稳定：宿主与工程存名称，增删条目不得改已有名称。
pub const STYLES: &[VoiceStyle] = &[
    VoiceStyle {
        name: "clear",
        description: "中性直声，颤音与气声都克制",
        formant_scale: 1.0,
        breath: 0.05,
        vibrato_rate_hz: 5.5,
        vibrato_depth: 0.02,
        volume: 0.8,
    },
    VoiceStyle {
        name: "breathy",
        description: "气声明显，适合贴耳低语",
        formant_scale: 1.0,
        breath: 0.35,
        vibrato_rate_hz: 5.0,
        vibrato_depth: 0.03,
        volume: 0.85,
    },
    VoiceStyle {
        name: "bright",
        description: "共振峰上移，幼态而明亮",
        formant_scale: 1.18,
        breath: 0.08,
        vibrato_rate_hz: 6.0,
        vibrato_depth: 0.025,
        volume: 0.8,
    },
    VoiceStyle {
        name: "deep",
        description: "共振峰下移，低沉宽厚",
        formant_scale: 0.82,
        breath: 0.1,
        vibrato_rate_hz: 5.0,
        vibrato_depth: 0.02,
        volume: 0.85,
    },
    VoiceStyle {
        name: "child",
        description: "共振峰明显上移的高音色",
        formant_scale: 1.3,
        breath: 0.06,
        vibrato_rate_hz: 6.5,
        vibrato_depth: 0.03,
        volume: 0.75,
    },
];

/// 按名称取内置风格。
#[must_use]
pub fn style(name: &str) -> Option<&'static VoiceStyle> {
    STYLES.iter().find(|style| style.name == name)
}

/// 全部内置风格名称，按声明顺序。
#[must_use]
pub fn style_names() -> Vec<&'static str> {
    STYLES.iter().map(|style| style.name).collect()
}

impl VoiceSpec {
    /// 把一种风格的音色参数应用到这首歌上，保留音节、时值、种子与词表。
    ///
    /// # Errors
    /// 风格里的参数越界是 `invalid_input`，与 [`VoiceSpec::validate`] 同一套域。
    pub fn with_style(mut self, style: &VoiceStyle) -> Result<Self, Error> {
        self.formant_scale = style.formant_scale;
        self.breath = style.breath;
        self.vibrato.rate_hz = style.vibrato_rate_hz;
        self.vibrato.depth = style.vibrato_depth;
        self.volume = style.volume;
        self.validate()?;
        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formant::render;
    use crate::spec::{Syllable, Vowel};

    fn song() -> VoiceSpec {
        let syllables = (0..3)
            .map(|index| Syllable { onset: None, vowel: Vowel::A, coda: None, pitch: 220.0 + index as f32 * 20.0, beats: 1.0 })
            .collect();
        VoiceSpec::new(syllables)
    }

    fn detail(frames: &[[f32; 2]]) -> f32 {
        let diff: f32 = frames.windows(2).map(|pair| (pair[1][0] - pair[0][0]).powi(2)).sum();
        diff / frames.iter().map(|frame| frame[0] * frame[0]).sum::<f32>()
    }

    #[test]
    fn every_style_is_in_range_and_named_stably() {
        let names = style_names();
        assert_eq!(names, ["clear", "breathy", "bright", "deep", "child"]);
        for entry in STYLES {
            assert!(style(entry.name).is_some(), "{} 能被解析回自己", entry.name);
            assert!((0.5..=2.0).contains(&entry.formant_scale), "{} 的共振峰缩放", entry.name);
            assert!((0.0..=1.0).contains(&entry.breath), "{} 的气声", entry.name);
            assert!((0.0..=10.0).contains(&entry.vibrato_rate_hz), "{} 的颤音速率", entry.name);
            assert!((0.0..=0.3).contains(&entry.vibrato_depth), "{} 的颤音深度", entry.name);
            assert!((0.0..=1.0).contains(&entry.volume), "{} 的增益", entry.name);
        }
        assert!(style("nope").is_none());
    }

    #[test]
    fn a_style_changes_the_timbre_and_not_the_timeline() {
        let base = song();
        let reference = render(&base, 44_100.0).expect("valid");
        let mut seen = Vec::new();
        for entry in STYLES {
            let styled = base.clone().with_style(entry).expect("风格参数合法");
            let rendered = render(&styled, 44_100.0).expect("valid");
            assert_eq!(rendered.len(), reference.len(), "{} 不改长度", entry.name);
            assert_eq!(styled.duration_seconds(), base.duration_seconds(), "{} 不改时间线", entry.name);
            if entry.name != "clear" {
                assert_ne!(rendered, reference, "{} 必须改音色", entry.name);
            }
            for (name, other) in &seen {
                assert_ne!(&rendered, other, "{} 与 {} 不能是同一段样本", entry.name, name);
            }
            seen.push((entry.name, rendered));
        }
    }

    #[test]
    fn a_higher_formant_scale_brightens_the_voice() {
        let bright = song().with_style(style("child").expect("child")).expect("valid");
        let deep = song().with_style(style("deep").expect("deep")).expect("valid");
        let bright = render(&bright, 44_100.0).expect("valid");
        let deep = render(&deep, 44_100.0).expect("valid");
        assert!(detail(&bright) > detail(&deep) * 1.2, "上移共振峰之后更亮: {} vs {}", detail(&bright), detail(&deep));
    }

    #[test]
    fn the_default_scale_keeps_the_waveform() {
        let base = song();
        let mut explicit = base.clone();
        explicit.formant_scale = 1.0;
        assert_eq!(render(&base, 44_100.0).expect("valid"), render(&explicit, 44_100.0).expect("valid"));
    }

    #[test]
    fn an_out_of_range_scale_is_rejected() {
        for scale in [0.4, 2.5, f32::NAN] {
            let mut spec = song();
            spec.formant_scale = scale;
            let error = render(&spec, 44_100.0).expect_err("越界缩放");
            assert_eq!(error.code(), "invalid_input", "{scale}");
            assert!(error.to_string().contains("formant scale"), "{error}");
        }
    }
}
