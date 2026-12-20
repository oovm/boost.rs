//! Sound-effect specifications, the parameter range contract and named presets.

use media_types::Error;
/// The family a sound belongs to. Families share a synthesis routine but differ
/// in attack, spectrum and tail.
#[derive(data_model::ToData, data_model::FromData, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Family {
    Whoosh,
    Impact,
    Riser,
    Tick,
    Glitch,
    Sub,
    Ambience,
    Sparkle,
    /// Close pass of a beating wing.
    Wing,
    /// Distant flutter with attenuated feather detail.
    Flock,
    /// Gusting air with a narrow resonant layer.
    ValleyWind,
    /// Needle contact, rebound and groove texture.
    Stylus,
}

impl Family {
    /// 全部音效家族，按合同声明顺序（绑定与 UI 都从这里列能力，
    /// 禁止手抄字符串数组）。
    pub const ALL: [Self; 12] = [
        Self::Whoosh,
        Self::Impact,
        Self::Riser,
        Self::Tick,
        Self::Glitch,
        Self::Sub,
        Self::Ambience,
        Self::Sparkle,
        Self::Wing,
        Self::Flock,
        Self::ValleyWind,
        Self::Stylus,
    ];

    /// The stable kebab-case name — the same spelling as the serde tag.
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Whoosh => "whoosh",
            Self::Impact => "impact",
            Self::Riser => "riser",
            Self::Tick => "tick",
            Self::Glitch => "glitch",
            Self::Sub => "sub",
            Self::Ambience => "ambience",
            Self::Sparkle => "sparkle",
            Self::Wing => "wing",
            Self::Flock => "flock",
            Self::ValleyWind => "valley-wind",
            Self::Stylus => "stylus",
        }
    }

    /// Parses the canonical family name. This is the authoritative resolution
    /// the OpenSFX binding used to duplicate; hosts must reuse it, not their
    /// own match table.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "whoosh" => Some(Self::Whoosh),
            "impact" => Some(Self::Impact),
            "riser" => Some(Self::Riser),
            "tick" => Some(Self::Tick),
            "glitch" => Some(Self::Glitch),
            "sub" => Some(Self::Sub),
            "ambience" => Some(Self::Ambience),
            "sparkle" => Some(Self::Sparkle),
            "wing" => Some(Self::Wing),
            "flock" => Some(Self::Flock),
            "valley-wind" => Some(Self::ValleyWind),
            "stylus" => Some(Self::Stylus),
            _ => None,
        }
    }
}

/// Shortest renderable length in seconds. Shorter specs are an input-contract
/// violation, never a silent clamp.
pub const MIN_DURATION: f32 = 0.01;
/// Lowest usable pitch multiplier, absorbed from the OpenSFX binding contract.
pub const MIN_PITCH: f32 = 0.05;

fn one() -> f32 {
    1.0
}

fn half() -> f32 {
    0.5
}

/// The unified seed default. `SfxSpec::new`, serde and host bindings all use
/// this value; `Rng` folds 0 into the same stream as 1, so the unification
/// changes no rendered sound.
pub const DEFAULT_SEED: u32 = 1;

fn default_seed() -> u32 {
    DEFAULT_SEED
}

/// Position at a time relative to the start of an effect.
#[derive(data_model::ToData, data_model::FromData, Clone, Copy, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SoundPosition {
    /// Time in seconds.
    pub at: f32,
    /// Stereo position in -1..=1.
    pub pan: f32,
    /// Distance in metres, with one metre as the direct reference.
    pub distance: f32,
}

/// 早期反射的空间：房间尺度与表面吸收。
///
/// 缺省不启用——不带 `room` 的音效保持既有波形契约，房间只在作者显式声明时
/// 参与合成，所以旧工程与黄金样本逐字节不变。
#[derive(data_model::ToData, data_model::FromData, Clone, Copy, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RoomSpec {
    /// 房间尺度 0..=1，1 是厅堂。
    #[serde(default = "half")]
    pub size: f32,
    /// 表面吸收 0..=1，1 是全吸声（只剩直达声）。
    #[serde(default = "half")]
    pub damp: f32,
}

impl Default for RoomSpec {
    fn default() -> Self {
        Self { size: 0.5, damp: 0.5 }
    }
}

/// Independent relative levels of a record pickup.
#[derive(data_model::ToData, data_model::FromData, Clone, Copy, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct StylusLayers {
    /// Initial impact, including the bright attack.
    #[serde(default = "one")]
    pub contact: f32,
    /// Secondary mechanical bounce.
    #[serde(default = "one")]
    pub rebound: f32,
    /// Continuous groove noise and dust.
    #[serde(default = "one")]
    pub surface: f32,
}

/// 接触材质：同一击打家族按材质换共振与衰减。
///
/// 材质只影响接触声（`impact` 与 `tick`）。未声明材质时保持原波形，所以旧工程
/// 与黄金样本逐字节不变；声明后由 [`Material`] 决定分音比例、余响长度与噪声
/// 亮度，`brightness` 仍在材质之上做整体明暗调节。
#[derive(data_model::ToData, data_model::FromData, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Material {
    /// 未声明：走家族原有波形。
    #[default]
    Neutral,
    /// 木质：中频干响，余响很短。
    Wood,
    /// 金属：非整数分音，长余响。
    Metal,
    /// 玻璃：高分音，亮而脆。
    Glass,
    /// 石头：低频闷响，几乎没有余响。
    Stone,
    /// 布料：几乎没有音高，只有一段暗噪声。
    Cloth,
    /// 水：带通溅射，噪声比音高更明显。
    Water,
    /// 纸：极短的高频碎裂。
    Paper,
}

impl Material {
    /// 全部材质，按合同声明顺序（能力表与 UI 都从这里列，禁止手抄）。
    pub const ALL: [Self; 8] = [Self::Neutral, Self::Wood, Self::Metal, Self::Glass, Self::Stone, Self::Cloth, Self::Water, Self::Paper];

    /// 与 serde tag 一致的 kebab-case 拼写。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Neutral => "neutral",
            Self::Wood => "wood",
            Self::Metal => "metal",
            Self::Glass => "glass",
            Self::Stone => "stone",
            Self::Cloth => "cloth",
            Self::Water => "water",
            Self::Paper => "paper",
        }
    }

    /// 解析正式拼写。拼写的唯一持有者在这里，宿主不得另抄 match 表。
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|material| material.as_str() == name)
    }
}

/// One renderable sound, reproducible from its spec and seed.
#[derive(data_model::ToData, data_model::FromData, Clone, Debug, PartialEq)]
pub struct SfxSpec {
    /// Optional path in listener space. The first position starts at zero.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path: Vec<SoundPosition>,
    /// 显式声明的反射空间；缺省关闭，声像与距离仍按既有方式处理。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room: Option<RoomSpec>,
    /// Optional stylus layer mix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layers: Option<StylusLayers>,
    /// 接触材质：只对 `impact` 与 `tick` 有效，缺省保持家族原波形。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub material: Option<Material>,
    pub family: Family,
    /// Deterministic seed for every noise and random choice in the voice.
    #[serde(default = "default_seed")]
    pub seed: u32,
    /// Length in seconds.
    pub duration: f32,
    /// Pitch multiplier, 1.0 is the family default.
    #[serde(default = "one")]
    pub pitch: f32,
    /// 0 is dark and muffled, 1 is bright and hissy.
    #[serde(default = "half")]
    pub brightness: f32,
    /// Output gain, 0..1.
    #[serde(default = "one")]
    pub intensity: f32,
    /// Stereo position, -1 left to 1 right.
    #[serde(default)]
    pub pan: f32,
}

impl SfxSpec {
    #[must_use]
    pub fn new(family: Family, duration: f32) -> Self {
        Self {
            family,
            seed: DEFAULT_SEED,
            duration,
            pitch: 1.0,
            brightness: 0.5,
            intensity: 1.0,
            pan: 0.0,
            path: Vec::new(),
            room: None,
            layers: None,
            material: None,
        }
    }

    #[must_use]
    pub fn with(mut self, seed: u32, pitch: f32, brightness: f32) -> Self {
        self.seed = seed;
        self.pitch = pitch;
        self.brightness = brightness;
        self
    }

    /// Checks the parameter range contract in the Rust domain.
    ///
    /// Out-of-range or non-finite values are an explicit `invalid_input`
    /// error: the silent clamping the OpenSFX N-API used to apply before
    /// calling the core is not duplicated here, and hosts must not re-add it.
    /// A finite `pan` outside -1..1 is widened to the pan edges by
    /// `media_digital_signal_processing::pan_gains` — the documented pan behaviour of the source
    /// implementation, preserved deliberately.
    pub fn validate(&self) -> Result<(), Error> {
        if !self.duration.is_finite() || self.duration < MIN_DURATION {
            return Err(Error::invalid_input(format!("sfx duration {} must be at least {MIN_DURATION} seconds", self.duration)));
        }
        if !self.pitch.is_finite() || self.pitch < MIN_PITCH {
            return Err(Error::invalid_input(format!("sfx pitch {} must be at least {MIN_PITCH}", self.pitch)));
        }
        for (name, value) in [("brightness", self.brightness), ("intensity", self.intensity)] {
            if !value.is_finite() || !(0.0..=1.0).contains(&value) {
                return Err(Error::invalid_input(format!("sfx {name} {value} must be within 0..=1")));
            }
        }
        if !self.pan.is_finite() {
            return Err(Error::invalid_input(format!("sfx pan {} must be finite", self.pan)));
        }
        if let Some(layers) = self.layers {
            if self.family != Family::Stylus || [layers.contact, layers.rebound, layers.surface].iter().any(|v| !(0.0..=1.0).contains(v)) {
                return Err(Error::invalid_input("stylus layers require the stylus family and gains in 0..=1"));
            }
        }
        if let Some(material) = self.material {
            if !matches!(self.family, Family::Impact | Family::Tick) {
                return Err(Error::invalid_input(format!(
                    "material {} requires the impact or tick family, not {}",
                    material.as_str(),
                    self.family.as_str()
                )));
            }
        }
        if let Some(room) = self.room {
            if !room.size.is_finite() || !(0.0..=1.0).contains(&room.size) || !room.damp.is_finite() || !(0.0..=1.0).contains(&room.damp) {
                return Err(Error::invalid_input(format!("sfx room size {} and damp {} must be within 0..=1", room.size, room.damp)));
            }
        }
        let mut last = -1.0;
        for (i, p) in self.path.iter().enumerate() {
            if (i == 0 && p.at != 0.0)
                || p.at <= last
                || !(0.0..=self.duration).contains(&p.at)
                || !(-1.0..=1.0).contains(&p.pan)
                || !(0.1..=1000.0).contains(&p.distance)
            {
                return Err(Error::invalid_input(format!("invalid sound path point {i}: check time, pan and distance")));
            }
            last = p.at;
        }
        Ok(())
    }
}

/// A named preset, ready to render or to hand to a host UI.
pub struct Preset {
    pub name: &'static str,
    pub description: &'static str,
    pub spec: SfxSpec,
}

const fn spec(family: Family, duration: f32, seed: u32, pitch: f32, brightness: f32) -> SfxSpec {
    SfxSpec { family, seed, duration, pitch, brightness, intensity: 1.0, pan: 0.0, path: Vec::new(), room: None, layers: None, material: None }
}

/// The shipped catalogue. Names are stable: hosts store them, not indices.
pub const PRESETS: &[Preset] = &[
    Preset { name: "whoosh-soft", description: "Air moving past the camera, no edge", spec: spec(Family::Whoosh, 0.9, 11, 1.0, 0.35) },
    Preset { name: "whoosh-metal", description: "Brighter sweep for hard cuts", spec: spec(Family::Whoosh, 0.7, 23, 1.35, 0.8) },
    Preset { name: "impact-deep", description: "Sub-heavy land for a title card", spec: spec(Family::Impact, 1.4, 31, 0.85, 0.25) },
    Preset { name: "impact-snap", description: "Short transient for UI and beats", spec: spec(Family::Impact, 0.45, 37, 1.2, 0.6) },
    Preset { name: "riser-tension", description: "Six-second build into a reveal", spec: spec(Family::Riser, 6.0, 41, 1.0, 0.55) },
    Preset { name: "tick-clean", description: "Neutral timekeeping click", spec: spec(Family::Tick, 0.12, 47, 1.0, 0.5) },
    Preset { name: "glitch-data", description: "Broken-stream stutter for transitions", spec: spec(Family::Glitch, 0.8, 53, 1.0, 0.7) },
    Preset { name: "sub-drop", description: "Low sine falling away", spec: spec(Family::Sub, 2.2, 59, 0.9, 0.2) },
    Preset { name: "ambience-night", description: "Quiet air bed to sit under narration", spec: spec(Family::Ambience, 8.0, 61, 1.0, 0.3) },
    Preset { name: "sparkle-rise", description: "Scattered high pings", spec: spec(Family::Sparkle, 1.6, 67, 1.1, 0.85) },
];

/// Looks a preset up by name.
#[must_use]
pub fn preset(name: &str) -> Option<SfxSpec> {
    PRESETS.iter().find(|p| p.name == name).map(|p| p.spec.clone())
}

/// Every preset name, in catalogue order.
#[must_use]
pub fn preset_names() -> Vec<&'static str> {
    PRESETS.iter().map(|p| p.name).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 能力表必须与解析器互为逆：`ALL` 漏一项或拼写漂移都会让绑定层
    /// 报出上游拒绝的名字。
    #[test]
    fn the_family_capability_table_round_trips_through_parse() {
        assert_eq!(Family::ALL.len(), 12);
        for family in Family::ALL {
            assert_eq!(Family::parse(family.as_str()), Some(family), "round trip for {}", family.as_str());
        }
        assert_eq!(Family::ALL.iter().filter(|f| *f == &Family::ValleyWind).count(), 1, "no duplicate entries");
        assert_eq!(Family::parse("nope"), None);
    }
}
