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

impl Observation {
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
