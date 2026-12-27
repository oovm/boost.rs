//! Native reader for Live2D public JSON formats (Cubism 3/4/5 sidecars):
//! `model3.json`, `motion3.json`, `exp3.json`, `physics3.json`, `pose3.json`, `cdi3.json`,
//! `userdata3.json`, `motionsync3.json`.
//!
//! Also provides content-based JSON classification (`classify_live2d_json`) so callers can
//! identify sidecars without relying on compound extensions like `.motion3.json`.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub struct Live2dError(pub String);

impl fmt::Display for Live2dError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Live2D JSON error: {}", self.0)
    }
}

impl std::error::Error for Live2dError {}

impl From<serde_json::Error> for Live2dError {
    fn from(e: serde_json::Error) -> Self {
        Self(e.to_string())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MotionSegmentKind {
    Linear,
    Bezier,
    Stepped,
    InverseStepped,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MotionSegment {
    pub kind: MotionSegmentKind,
    /// Start point followed by explicit segment points:
    /// - Linear/Stepped/InverseStepped: `[start, end]` (2 points)
    /// - Bezier: `[start, p1, p2, end]` (4 points)
    pub points: Vec<(f64, f64)>,
}

impl MotionSegment {
    pub fn end_time(&self) -> f64 {
        self.points.last().map(|p| p.0).unwrap_or(0.0)
    }

    pub fn end_value(&self) -> f64 {
        self.points.last().map(|p| p.1).unwrap_or(0.0)
    }

    pub fn evaluate(&self, t: f64) -> f64 {
        if self.points.len() < 2 {
            return self.points.first().map(|p| p.1).unwrap_or(0.0);
        }
        let (t0, v0) = self.points[0];
        let (t1, v1) = *self.points.last().unwrap();
        if t <= t0 {
            return v0;
        }
        match self.kind {
            MotionSegmentKind::Linear => {
                if (t1 - t0).abs() < 1e-12 {
                    return v1;
                }
                let p = ((t - t0) / (t1 - t0)).clamp(0.0, 1.0);
                v0 + (v1 - v0) * p
            }
            MotionSegmentKind::Stepped => v0,
            MotionSegmentKind::InverseStepped => v1,
            MotionSegmentKind::Bezier => {
                if self.points.len() < 4 {
                    return v1;
                }
                let (x1, y1) = self.points[1];
                let (x2, y2) = self.points[2];
                // Solve cubic Bezier x(u) = t for u in [0, 1] via bisection.
                let mut lo = 0.0_f64;
                let mut hi = 1.0_f64;
                for _ in 0..32 {
                    let u = 0.5 * (lo + hi);
                    let bx = cubic(u, t0, x1, x2, t1);
                    if (bx - t).abs() < 1e-10 {
                        break;
                    }
                    if bx < t {
                        lo = u;
                    } else {
                        hi = u;
                    }
                }
                let u = 0.5 * (lo + hi);
                cubic(u, v0, y1, y2, v1)
            }
        }
    }
}

#[inline]
fn cubic(u: f64, p0: f64, p1: f64, p2: f64, p3: f64) -> f64 {
    let s = 1.0 - u;
    s * s * s * p0 + 3.0 * s * s * u * p1 + 3.0 * s * u * u * p2 + u * u * u * p3
}

#[derive(Debug, Clone, PartialEq)]
pub struct MotionCurve {
    pub target: String,
    pub id: String,
    pub start_time: f64,
    pub start_value: f64,
    pub segments: Vec<MotionSegment>,
}

impl MotionCurve {
    pub fn end_time(&self) -> f64 {
        self.segments.last().map(MotionSegment::end_time).unwrap_or(self.start_time)
    }

    pub fn evaluate(&self, t: f64) -> f64 {
        if t <= self.start_time || self.segments.is_empty() {
            return self.start_value;
        }
        for seg in &self.segments {
            if t < seg.end_time() {
                return seg.evaluate(t);
            }
        }
        self.segments.last().map(MotionSegment::end_value).unwrap_or(self.start_value)
    }

    pub fn sample(&self, times: &[f64]) -> Vec<f64> {
        times.iter().map(|&t| self.evaluate(t)).collect()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Motion3 {
    pub version: i64,
    pub duration: f64,
    pub fps: f64,
    pub loop_flag: bool,
    pub curves: Vec<MotionCurve>,
}

#[derive(Deserialize)]
struct RawMotion3 {
    #[serde(rename = "Version", default)]
    version: i64,
    #[serde(rename = "Meta", default)]
    meta: Value,
    #[serde(rename = "Curves", default)]
    curves: Vec<RawMotionCurve>,
}

#[derive(Deserialize)]
struct RawMotionCurve {
    #[serde(rename = "Target", default)]
    target: String,
    #[serde(rename = "Id", default)]
    id: String,
    #[serde(rename = "Segments", default)]
    segments: Vec<Value>,
}

pub fn parse_motion3(text: &str) -> Result<Motion3, Live2dError> {
    let raw: RawMotion3 = serde_json::from_str(text)?;
    let duration = raw.meta.get("Duration").and_then(Value::as_f64).unwrap_or(0.0);
    let fps = raw.meta.get("Fps").and_then(Value::as_f64).unwrap_or(30.0);
    let loop_flag = raw.meta.get("Loop").and_then(Value::as_bool).unwrap_or(false);
    let mut curves = Vec::with_capacity(raw.curves.len());
    for c in raw.curves {
        if c.segments.len() < 2 {
            return Err(Live2dError(format!("motion3 curve `{}` has fewer than 2 start values", c.id)));
        }
        let st = c.segments[0].as_f64().ok_or_else(|| Live2dError("Segments[0] must be number".into()))?;
        let sv = c.segments[1].as_f64().ok_or_else(|| Live2dError("Segments[1] must be number".into()))?;
        let mut segments: Vec<MotionSegment> = Vec::new();
        let mut i = 2usize;
        while i < c.segments.len() {
            let tag = c.segments[i]
                .as_f64()
                .ok_or_else(|| Live2dError(format!("Segments[{i}] segment tag must be number")))?
                as i64;
            let (kind, pair_count) = match tag {
                0 => (MotionSegmentKind::Linear, 1usize),
                1 => (MotionSegmentKind::Bezier, 3usize),
                2 => (MotionSegmentKind::Stepped, 1usize),
                3 => (MotionSegmentKind::InverseStepped, 1usize),
                other => return Err(Live2dError(format!("unknown motion3 segment type {other}"))),
            };
            let need = pair_count * 2;
            if i + 1 + need > c.segments.len() {
                return Err(Live2dError(format!("motion3 segment at index {i} truncated")));
            }
            let start_pt = match segments.last() {
                Some(prev) => (prev.end_time(), prev.end_value()),
                None => (st, sv),
            };
            let mut points = vec![start_pt];
            for k in 0..pair_count {
                let pt = i + 1 + k * 2;
                let t = c.segments[pt].as_f64().ok_or_else(|| Live2dError("segment time must be number".into()))?;
                let v = c.segments[pt + 1].as_f64().ok_or_else(|| Live2dError("segment value must be number".into()))?;
                points.push((t, v));
            }
            segments.push(MotionSegment { kind, points });
            i += 1 + need;
        }
        curves.push(MotionCurve { target: c.target, id: c.id, start_time: st, start_value: sv, segments });
    }
    Ok(Motion3 { version: raw.version, duration, fps, loop_flag, curves })
}

// Keep type inference simple for segment accumulation above.
#[allow(dead_code)]
fn _seg_type_hint(_: &MotionSegment) {}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FileReferences {
    #[serde(rename = "Moc", default)]
    pub moc: Option<String>,
    #[serde(rename = "Textures", default)]
    pub textures: Vec<String>,
    #[serde(rename = "Physics", default)]
    pub physics: Option<String>,
    #[serde(rename = "Pose", default)]
    pub pose: Option<String>,
    #[serde(rename = "DisplayInfo", default)]
    pub display_info: Option<String>,
    #[serde(rename = "Expressions", default)]
    pub expressions: Vec<ExpressionRef>,
    #[serde(rename = "Motions", default)]
    pub motions: std::collections::BTreeMap<String, Vec<MotionRef>>,
    #[serde(rename = "UserData", default)]
    pub user_data: Option<String>,
    #[serde(rename = "Motionsync", default)]
    pub motionsync: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ExpressionRef {
    #[serde(rename = "Name", default)]
    pub name: String,
    #[serde(rename = "File", default)]
    pub file: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MotionRef {
    #[serde(rename = "File", default)]
    pub file: String,
    #[serde(rename = "FadeInTime", default)]
    pub fade_in_time: Option<f64>,
    #[serde(rename = "FadeOutTime", default)]
    pub fade_out_time: Option<f64>,
    #[serde(rename = "Sound", default)]
    pub sound: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Model3 {
    #[serde(rename = "Version", default)]
    pub version: i64,
    #[serde(rename = "FileReferences")]
    pub file_references: FileReferences,
    #[serde(flatten)]
    pub extra: std::collections::BTreeMap<String, Value>,
}

impl Model3 {
    /// Lists all relative dependency paths referenced by `model3.json` (`(kind, path)`).
    pub fn dependencies(&self) -> Vec<(String, String)> {
        let fr = &self.file_references;
        let mut out = Vec::new();
        if let Some(m) = &fr.moc {
            out.push(("moc3".into(), m.clone()));
        }
        for t in &fr.textures {
            out.push(("texture".into(), t.clone()));
        }
        if let Some(p) = &fr.physics {
            out.push(("physics3".into(), p.clone()));
        }
        if let Some(p) = &fr.pose {
            out.push(("pose3".into(), p.clone()));
        }
        if let Some(p) = &fr.display_info {
            out.push(("cdi3".into(), p.clone()));
        }
        for e in &fr.expressions {
            out.push(("exp3".into(), e.file.clone()));
        }
        for (group, motions) in &fr.motions {
            for m in motions {
                let kind = format!("motion3:{group}");
                out.push((kind, m.file.clone()));
                if let Some(s) = &m.sound {
                    out.push(("sound".into(), s.clone()));
                }
            }
        }
        if let Some(u) = &fr.user_data {
            out.push(("userdata3".into(), u.clone()));
        }
        if let Some(ms) = &fr.motionsync {
            out.push(("motionsync3".into(), ms.clone()));
        }
        out
    }

    pub fn animation_names(&self) -> Vec<String> {
        self.file_references.motions.keys().cloned().collect()
    }
}

pub fn parse_model3(text: &str) -> Result<Model3, Live2dError> {
    Ok(serde_json::from_str(text)?)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Expression3 {
    #[serde(rename = "Type", default)]
    pub kind_type: String,
    #[serde(rename = "Parameters", default)]
    pub parameters: Vec<ExpressionParameter>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ExpressionParameter {
    #[serde(rename = "Id")]
    pub id: String,
    #[serde(rename = "Value")]
    pub value: f64,
    #[serde(rename = "Blend", default = "default_blend")]
    pub blend: String,
}

fn default_blend() -> String {
    "Add".to_owned()
}

pub fn parse_exp3(text: &str) -> Result<Expression3, Live2dError> {
    Ok(serde_json::from_str(text)?)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Cdi3 {
    #[serde(rename = "Version", default)]
    pub version: i64,
    #[serde(rename = "Parameters", default)]
    pub parameters: Vec<CdiParameter>,
    #[serde(rename = "ParameterGroups", default)]
    pub parameter_groups: Vec<CdiParameter>,
    #[serde(rename = "Parts", default)]
    pub parts: Vec<CdiParameter>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CdiParameter {
    #[serde(rename = "Id")]
    pub id: String,
    #[serde(rename = "GroupId", default)]
    pub group_id: String,
    #[serde(rename = "Name", default)]
    pub name: String,
}

pub fn parse_cdi3(text: &str) -> Result<Cdi3, Live2dError> {
    Ok(serde_json::from_str(text)?)
}

fn parse_object_value(text: &str, kind: &str) -> Result<Value, Live2dError> {
    let v: Value = serde_json::from_str(text)?;
    if !v.is_object() {
        return Err(Live2dError(format!("{kind} root must be a JSON object")));
    }
    Ok(v)
}

pub fn parse_physics3(text: &str) -> Result<Value, Live2dError> {
    parse_object_value(text, "physics3")
}

pub fn parse_pose3(text: &str) -> Result<Value, Live2dError> {
    parse_object_value(text, "pose3")
}

pub fn parse_userdata3(text: &str) -> Result<Value, Live2dError> {
    parse_object_value(text, "userdata3")
}

pub fn parse_motionsync3(text: &str) -> Result<Value, Live2dError> {
    parse_object_value(text, "motionsync3")
}

/// Content-based classification of Live2D JSON payloads (does not inspect file name).
pub fn classify_live2d_json(value: &Value) -> Option<&'static str> {
    let obj = value.as_object()?;
    if obj.get("FileReferences").map(Value::is_object).unwrap_or(false) {
        return Some("model3");
    }
    if obj.get("Curves").map(Value::is_array).unwrap_or(false)
        && obj.get("Meta").map(|m| m.get("Duration").is_some()).unwrap_or(false)
    {
        return Some("motion3");
    }
    if obj.get("Type").and_then(Value::as_str) == Some("Live2D Expression") {
        return Some("exp3");
    }
    if obj.get("PhysicsSettings").map(Value::is_array).unwrap_or(false) {
        return Some("physics3");
    }
    if let Some(groups) = obj.get("Groups").and_then(Value::as_array) {
        if groups.is_empty() || groups[0].is_array() {
            return Some("pose3");
        }
    }
    if let Some(params) = obj.get("Parameters").and_then(Value::as_array) {
        if params.iter().any(|p| p.get("Blend").is_some() && p.get("Value").is_some()) {
            return Some("exp3");
        }
        if obj.get("Parts").is_some() || obj.get("ParameterGroups").is_some() {
            return Some("cdi3");
        }
    }
    if obj.get("Settings").map(Value::is_array).unwrap_or(false) {
        let settings_str = obj.get("Settings").unwrap().to_string();
        if settings_str.contains("SampleRate") || settings_str.contains("Audio") {
            return Some("motionsync3");
        }
    }
    if obj.get("UserData").map(Value::is_array).unwrap_or(false) {
        return Some("userdata3");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn motion3_evaluates_all_four_segment_types() {
        // Segments: start (0, 0)
        // linear to (1, 10): 0, 1, 10
        // bezier P1(2,20) P2(3,30) P3(4,40): 1, 2,20, 3,30, 4,40
        // stepped to (5, 50): 2, 5, 50 -> holds previous bezier end 40 until t=5
        // inverse-stepped to (6, 60): 3, 6, 60 -> takes 60 across (5,6)
        let json = r#"{
          "Version": 3,
          "Meta": { "Duration": 6.0, "Fps": 30, "CurveCount": 1, "Loop": false },
          "Curves": [
            { "Target": "Parameter", "Id": "ParamAngleX", "Segments": [0, 0, 0, 1, 10, 1, 2, 20, 3, 30, 4, 40, 2, 5, 50, 3, 6, 60] }
          ]
        }"#;
        let m = parse_motion3(json).unwrap();
        assert!((m.duration - 6.0).abs() < 1e-9);
        let c = &m.curves[0];
        assert_eq!(c.segments.len(), 4);
        assert_eq!(c.segments[1].kind, MotionSegmentKind::Bezier);
        assert_eq!(c.segments[2].kind, MotionSegmentKind::Stepped);
        assert_eq!(c.segments[3].kind, MotionSegmentKind::InverseStepped);
        assert!((c.evaluate(0.5) - 5.0).abs() < 1e-6, "linear 0.5 -> {}", c.evaluate(0.5));
        assert!((c.evaluate(1.0) - 10.0).abs() < 1e-6);
        // Symmetric bezier midpoint at u=0.5 (t=2.5): y = 0.125*10 + 0.375*20 + 0.375*30 + 0.125*40 = 25.0
        assert!((c.evaluate(2.5) - 25.0).abs() < 1e-6, "bezier mid {}", c.evaluate(2.5));
        // Stepped holds segment start value (bezier end = 40) until 5.0
        assert!((c.evaluate(4.5) - 40.0).abs() < 1e-6, "stepped 4.5 -> {}", c.evaluate(4.5));
        // Inverse-stepped uses end value (60) inside (5, 6)
        assert!((c.evaluate(5.5) - 60.0).abs() < 1e-6, "inv-stepped 5.5 -> {}", c.evaluate(5.5));
        assert!((c.evaluate(10.0) - 60.0).abs() < 1e-9, "beyond end holds last value");
        // Truncated segment is an error
        assert!(parse_motion3(r#"{"Meta":{"Duration":1},"Curves":[{"Target":"Parameter","Id":"x","Segments":[0,0,1,1,2]}]}"#).is_err());
    }

    #[test]
    fn model3_exp3_cdi3_and_classifier() {
        let model_text = r#"{
          "Version": 3,
          "FileReferences": {
            "Moc": "live2d.moc3",
            "Textures": ["tex/texture_00.png"],
            "Physics": "live2d.physics3.json",
            "Pose": "live2d.pose3.json",
            "DisplayInfo": "live2d.cdi3.json",
            "Expressions": [{ "Name": "smile", "File": "exp/smile.exp3.json" }],
            "Motions": {
              "Idle": [{ "File": "motions/idle.motion3.json", "FadeInTime": 0.5, "Sound": "audio/idle.wav" }]
            }
          }
        }"#;
        let v: Value = serde_json::from_str(model_text).unwrap();
        assert_eq!(classify_live2d_json(&v), Some("model3"));
        let m = parse_model3(model_text).unwrap();
        assert_eq!(m.file_references.moc.as_deref(), Some("live2d.moc3"));
        assert_eq!(m.animation_names(), vec!["Idle"]);
        let deps = m.dependencies();
        assert!(deps.iter().any(|(k, p)| k == "moc3" && p == "live2d.moc3"));
        assert!(deps.iter().any(|(k, p)| k == "motion3:Idle" && p == "motions/idle.motion3.json"));
        assert!(deps.iter().any(|(k, p)| k == "sound" && p == "audio/idle.wav"));

        let exp = r#"{"Type":"Live2D Expression","Parameters":[{"Id":"ParamMouthOpenY","Value":1.0,"Blend":"Add"}]}"#;
        let ev: Value = serde_json::from_str(exp).unwrap();
        assert_eq!(classify_live2d_json(&ev), Some("exp3"));
        assert_eq!(parse_exp3(exp).unwrap().parameters[0].value, 1.0);

        let cdi = r#"{"Version":3,"Parameters":[{"Id":"ParamAngleX","GroupId":"G","Name":"角度X"}],"Parts":[{"Id":"Part01","Name":"身体"}]}"#;
        let cv: Value = serde_json::from_str(cdi).unwrap();
        assert_eq!(classify_live2d_json(&cv), Some("cdi3"));
        assert_eq!(parse_cdi3(cdi).unwrap().parameters[0].id, "ParamAngleX");

        let pose: Value = serde_json::from_str(r#"{"Groups":[["PartA","PartB"]]}"#).unwrap();
        assert_eq!(classify_live2d_json(&pose), Some("pose3"));
        let phys: Value = serde_json::from_str(r#"{"Version":3,"PhysicsSettings":[{"Id":"ps1"}]}"#).unwrap();
        assert_eq!(classify_live2d_json(&phys), Some("physics3"));
        assert!(classify_live2d_json(&serde_json::json!({"hello": 1})).is_none());
    }
}
