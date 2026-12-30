//! 只读观察：类型化探针字段与按相位观测记录。

use std::{collections::BTreeMap, fmt};

use sparkle_ecs::World;
use sparkle_runtime::{KeyCode, Phase};

use crate::json;

/// 探针值。浮点使用 `Float`，不混入指针或布局地址。
#[derive(Debug, Clone, PartialEq)]
pub enum ProbeValue {
    /// 字段不存在（只用于差异报告）。
    Absent,
    /// 空值。
    Null,
    /// 布尔。
    Bool(bool),
    /// 有符号整数。
    Int(i64),
    /// 浮点。
    Float(f64),
    /// 文本。
    Text(String),
}

impl ProbeValue {
    /// 转为 `f64`（整数与浮点）。
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Float(v) => Some(*v),
            Self::Int(v) => Some(*v as f64),
            _ => None,
        }
    }

    /// 转为有符号整数。
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(v) => Some(*v),
            _ => None,
        }
    }

    /// 是否在期望容差内与 `actual` 相等。
    pub fn matches(&self, actual: &ProbeValue, tolerance: crate::scenario::Tolerance) -> bool {
        match (self, actual) {
            (Self::Float(a), Self::Float(b)) => tolerance.accepts(*a, *b),
            (Self::Float(a), Self::Int(b)) | (Self::Int(b), Self::Float(a)) => tolerance.accepts(*a, *b as f64),
            (Self::Int(a), Self::Int(b)) => a == b,
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::Text(a), Self::Text(b)) => a == b,
            (Self::Null, Self::Null) => true,
            (Self::Absent, Self::Absent) => true,
            _ => false,
        }
    }

    /// JSON 文本表示；`Absent` 输出 `null` 并由差异报告文本区分。
    pub fn to_json(&self) -> String {
        match self {
            Self::Absent | Self::Null => "null".to_string(),
            Self::Bool(v) => json::bool_str(*v).to_string(),
            Self::Int(v) => v.to_string(),
            Self::Float(v) => {
                if v.is_nan() {
                    "\"NaN\"".to_string()
                }
                else if v.is_infinite() {
                    if v.is_sign_positive() { "\"Infinity\"".to_string() } else { "\"-Infinity\"".to_string() }
                }
                else {
                    let s = format!("{v}");
                    if s.contains('.') || s.contains('e') || s.contains('E') { s } else { format!("{s}.0") }
                }
            }
            Self::Text(v) => json::escape(v),
        }
    }
}

impl fmt::Display for ProbeValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Absent => f.write_str("<absent>"),
            Self::Null => f.write_str("null"),
            Self::Bool(v) => write!(f, "{v}"),
            Self::Int(v) => write!(f, "{v}"),
            Self::Float(v) => write!(f, "{v}"),
            Self::Text(v) => f.write_str(v),
        }
    }
}

impl From<bool> for ProbeValue {
    fn from(v: bool) -> Self {
        Self::Bool(v)
    }
}

impl From<i64> for ProbeValue {
    fn from(v: i64) -> Self {
        Self::Int(v)
    }
}

impl From<i32> for ProbeValue {
    fn from(v: i32) -> Self {
        Self::Int(i64::from(v))
    }
}

impl From<u32> for ProbeValue {
    fn from(v: u32) -> Self {
        Self::Int(i64::from(v))
    }
}

impl From<u64> for ProbeValue {
    fn from(v: u64) -> Self {
        Self::Int(v as i64)
    }
}

impl From<usize> for ProbeValue {
    fn from(v: usize) -> Self {
        Self::Int(v as i64)
    }
}

impl From<f64> for ProbeValue {
    fn from(v: f64) -> Self {
        Self::Float(v)
    }
}

impl From<&str> for ProbeValue {
    fn from(v: &str) -> Self {
        Self::Text(v.to_string())
    }
}

impl From<String> for ProbeValue {
    fn from(v: String) -> Self {
        Self::Text(v)
    }
}

/// 探针：从权威 `World` 读取一个类型化字段。
pub type Probe = Box<dyn Fn(&World) -> ProbeValue>;

/// 探针集合：按稳定字段名索引。
#[derive(Default)]
pub struct Inspectors {
    probes: BTreeMap<String, Probe>,
}

impl Inspectors {
    /// 新建空探针集合。
    pub fn new() -> Self {
        Self::default()
    }

    /// 注册或替换探针。
    pub fn insert(&mut self, name: impl Into<String>, probe: impl Fn(&World) -> ProbeValue + 'static) {
        self.probes.insert(name.into(), Box::new(probe));
    }

    /// 移除探针。
    pub fn remove(&mut self, name: &str) -> bool {
        self.probes.remove(name).is_some()
    }

    /// 是否已注册该探针。
    pub fn contains(&self, name: &str) -> bool {
        self.probes.contains_key(name)
    }

    /// 已注册字段名（有序）。
    pub fn names(&self) -> Vec<&str> {
        self.probes.keys().map(String::as_str).collect()
    }

    /// 读取单个字段；未注册返回 `None`（不用空值冒充）。
    pub fn evaluate(&self, name: &str, world: &World) -> Option<ProbeValue> {
        self.probes.get(name).map(|probe| probe(world))
    }

    /// 读取全部字段快照。
    pub fn snapshot(&self, world: &World) -> BTreeMap<String, ProbeValue> {
        self.probes.iter().map(|(name, probe)| (name.clone(), probe(world))).collect()
    }
}

/// 帧级权威状态快照：把视觉帧号、已提交逻辑步数与探针字段绑定在一起。
///
/// 离屏二维与三维捕获都在渲染前后各取一次快照；前后摘要不一致说明渲染期间
/// 权威世界发生了变化，该帧不能作为该帧状态的可信截图。
#[derive(Debug, Clone, PartialEq)]
pub struct AuthoritativeSnapshot {
    /// 视觉帧号（1 起始）。
    pub frame: u64,
    /// 该帧完成时的已提交逻辑步数。
    pub committed_step: u64,
    /// 探针字段快照（按字段名有序）。
    pub fields: BTreeMap<String, ProbeValue>,
    /// 与帧号、步数和全部字段绑定的 64 位 FNV-1a 摘要。
    pub digest: u64,
}

impl AuthoritativeSnapshot {
    /// 从帧号、已提交步数与探针字段构造稳定快照。
    pub fn capture(frame: u64, committed_step: u64, fields: BTreeMap<String, ProbeValue>) -> Self {
        let mut hash = 0xcbf29ce484222325u64;
        let mut feed = |bytes: &[u8]| {
            for byte in bytes {
                hash ^= u64::from(*byte);
                hash = hash.wrapping_mul(0x100000001b3);
            }
        };
        feed(&frame.to_le_bytes());
        feed(&committed_step.to_le_bytes());
        for (name, value) in &fields {
            feed(name.as_bytes());
            feed(&[0xff]);
            feed(value.to_json().as_bytes());
            feed(&[0xfe]);
        }
        Self { frame, committed_step, fields, digest: hash }
    }

    /// 导出为紧凑 JSON；字段快照按字段名有序。
    pub fn to_json(&self) -> String {
        let fields =
            self.fields.iter().map(|(name, value)| format!("{}:{}", json::escape(name), value.to_json())).collect::<Vec<_>>().join(",");
        format!(
            "{{\"frame\":{},\"committed_step\":{},\"digest\":\"{:016x}\",\"fields\":{{{fields}}}}}",
            self.frame, self.committed_step, self.digest
        )
    }
}

/// 单个相位的只读观测记录。
#[derive(Debug, Clone, PartialEq)]
pub struct Observation {
    /// 视觉帧序号。
    pub frame: u64,
    /// 相关逻辑步。
    pub step: Option<u64>,
    /// 观测相位。
    pub phase: Phase,
    /// 记录时已提交逻辑步数。
    pub committed_step: u64,
    /// 探针字段快照。
    pub fields: BTreeMap<String, ProbeValue>,
    /// 本步按下沿。
    pub pressed: Vec<KeyCode>,
    /// 本步释放沿。
    pub released: Vec<KeyCode>,
    /// 本相位处理的脚本事件名。
    pub script_events: Vec<String>,
    /// 本相位提交的命令标签。
    pub commands: Vec<String>,
    /// 帧末累计执行次数。
    pub frame_end_runs: u64,
    /// 帧末累计脚本查询刷新次数。
    pub script_query_refreshes: u64,
}

/// 从 JSON 值恢复探针值；文本 `"NaN"`、`"Infinity"`、`"-Infinity"` 恢复为浮点特殊值。
pub(crate) fn probe_value_from_json(value: &json::Value) -> Result<ProbeValue, String> {
    match value {
        json::Value::Null => Ok(ProbeValue::Null),
        json::Value::Bool(raw) => Ok(ProbeValue::Bool(*raw)),
        json::Value::String(raw) => match raw.as_str() {
            "NaN" => Ok(ProbeValue::Float(f64::NAN)),
            "Infinity" => Ok(ProbeValue::Float(f64::INFINITY)),
            "-Infinity" => Ok(ProbeValue::Float(f64::NEG_INFINITY)),
            _ => Ok(ProbeValue::Text(raw.clone())),
        },
        json::Value::Number(raw) => {
            if raw.contains(|ch: char| matches!(ch, '.' | 'e' | 'E')) {
                raw.parse::<f64>().map(ProbeValue::Float).map_err(|_| format!("invalid float `{raw}`"))
            }
            else if let Ok(int) = raw.parse::<i64>() {
                Ok(ProbeValue::Int(int))
            }
            else {
                raw.parse::<f64>().map(ProbeValue::Float).map_err(|_| format!("invalid number `{raw}`"))
            }
        }
        _ => Err("probe value must be null, boolean, number, string or special float".to_string()),
    }
}

fn phase_from_name(name: &str) -> Option<Phase> {
    match name {
        "input" => Some(Phase::Input),
        "systems" => Some(Phase::Systems),
        "script_events" => Some(Phase::ScriptEvents),
        "command_commit" => Some(Phase::CommandCommit),
        "frame_end" => Some(Phase::FrameEnd),
        "draw_prepare" => Some(Phase::DrawPrepare),
        _ => None,
    }
}

fn u64_array_json(items: &[KeyCode]) -> String {
    let inner = items.iter().map(ToString::to_string).collect::<Vec<_>>().join(",");
    format!("[{inner}]")
}

impl Observation {
    /// 导出为紧凑 JSON；字段快照按字段名有序。
    pub fn to_json(&self) -> String {
        let fields =
            self.fields.iter().map(|(name, value)| format!("{}:{}", json::escape(name), value.to_json())).collect::<Vec<_>>().join(",");
        format!(
            "{{\"frame\":{},\"step\":{},\"phase\":{},\"committed_step\":{},\"fields\":{{{fields}}},\"pressed\":{},\"released\":{},\"script_events\":{},\"commands\":{},\"frame_end_runs\":{},\"script_query_refreshes\":{}}}",
            self.frame,
            json::opt_u64(self.step),
            json::escape(self.phase.as_str()),
            self.committed_step,
            u64_array_json(&self.pressed),
            u64_array_json(&self.released),
            json::string_array(&self.script_events),
            json::string_array(&self.commands),
            self.frame_end_runs,
            self.script_query_refreshes
        )
    }

    /// 从 JSON 值恢复观测记录。
    pub(crate) fn from_value(value: &json::Value) -> Result<Self, String> {
        let object = value.as_object().ok_or_else(|| "observation must be an object".to_string())?;
        let u64_field = |key: &str| -> Result<u64, String> {
            object.get(key).and_then(json::Value::as_u64).ok_or_else(|| format!("observation field `{key}` must be an unsigned integer"))
        };
        let frame = u64_field("frame")?;
        let step = match object.get("step") {
            None | Some(json::Value::Null) => None,
            Some(value) => Some(value.as_u64().ok_or_else(|| "observation field `step` must be an unsigned integer or null".to_string())?),
        };
        let phase_name =
            object.get("phase").and_then(json::Value::as_str).ok_or_else(|| "observation field `phase` must be a string".to_string())?;
        let phase = phase_from_name(phase_name).ok_or_else(|| format!("unknown observation phase `{phase_name}`"))?;
        let committed_step = u64_field("committed_step")?;
        let fields_object =
            object.get("fields").and_then(json::Value::as_object).ok_or_else(|| "observation field `fields` must be an object".to_string())?;
        let mut fields = BTreeMap::new();
        for (name, raw) in fields_object {
            fields.insert(name.clone(), probe_value_from_json(raw).map_err(|err| format!("observation field `{name}`: {err}"))?);
        }
        let key_array = |key: &str| -> Result<Vec<KeyCode>, String> {
            object
                .get(key)
                .and_then(json::Value::as_array)
                .ok_or_else(|| format!("observation field `{key}` must be an array"))?
                .iter()
                .map(|item| {
                    item.as_u64()
                        .and_then(|code| KeyCode::try_from(code).ok())
                        .ok_or_else(|| format!("observation field `{key}` entries must be key codes"))
                })
                .collect()
        };
        let string_array = |key: &str| -> Result<Vec<String>, String> {
            object
                .get(key)
                .and_then(json::Value::as_array)
                .ok_or_else(|| format!("observation field `{key}` must be an array"))?
                .iter()
                .map(|item| item.as_str().map(str::to_string).ok_or_else(|| format!("observation field `{key}` entries must be strings")))
                .collect()
        };
        Ok(Self {
            frame,
            step,
            phase,
            committed_step,
            fields,
            pressed: key_array("pressed")?,
            released: key_array("released")?,
            script_events: string_array("script_events")?,
            commands: string_array("commands")?,
            frame_end_runs: u64_field("frame_end_runs")?,
            script_query_refreshes: u64_field("script_query_refreshes")?,
        })
    }

    /// 单行摘要，用于失败包时间线尾部。
    pub fn summary_line(&self) -> String {
        let step = match (self.step, self.phase) {
            (Some(s), _) => format!("step {s}"),
            (None, _) => "frame boundary".to_string(),
        };
        format!(
            "frame {} {} {} committed={} fields={}",
            self.frame,
            step,
            self.phase.as_str(),
            self.committed_step,
            format_fields(&self.fields)
        )
    }
}

/// 字段快照的可读文本，按字段名排序。
pub fn format_fields(fields: &BTreeMap<String, ProbeValue>) -> String {
    let mut parts = Vec::with_capacity(fields.len());
    for (name, value) in fields {
        parts.push(format!("{name}={value}"));
    }
    format!("{{{}}}", parts.join(", "))
}
