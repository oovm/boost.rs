//! Source-space evaluation for FBX animation curves and node transforms.
use crate::{AnimationTrackRecord, FbxError, FbxErrorCode, ImportedDocument, ModelRecord};
use geometry_types::{Affine3, Quat, Vec3};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

fn malformed(message: &str) -> FbxError {
    FbxError::fatal(FbxErrorCode::MalformedSegment, message).at_segment("animation")
}
fn unsupported(message: &str) -> FbxError {
    FbxError::fatal(FbxErrorCode::UnsupportedFormat, message).at_segment("animation")
}

/// Interpolation of one segment, from this key to the next.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum Segment {
    /// Keep the left key's value until the next key.
    Hold,
    /// Immediately adopt the right key's value after the left key.
    HoldNext,
    /// Linear interpolation in source time.
    Linear,
    /// Unweighted Hermite tangents in source values per second.
    Cubic {
        /// Derivative at the left endpoint.
        outgoing: f64,
        /// Derivative at the right endpoint.
        incoming: f64,
    },
}

/// A prepared scalar channel and its source-time segments.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Curve {
    /// Seconds, strictly ascending.
    pub times: Vec<f64>,
    /// One authored scalar per time.
    pub values: Vec<f64>,
    /// Outgoing segment for each key except the last.
    pub segments: Vec<Segment>,
    /// Constant property default if the source contains no keys.
    pub default: Option<f64>,
}

impl Curve {
    /// Expands the native attribute runs. Unsupported weighted and velocity
    /// tangents fail explicitly. Time-independent automatic tangents take the
    /// secant of neighbouring keys; user tangents retain the authored slopes.
    pub fn from_track(track: &AnimationTrackRecord) -> Result<Self, FbxError> {
        let n = track.times.len();
        if track.values.len() != n
            || track.times.iter().chain(&track.values).any(|v| !v.is_finite())
            || track.times.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(malformed("invalid FBX key times or values"));
        }
        let mut segments = Vec::with_capacity(n.saturating_sub(1));
        if track.key_flags.is_empty() {
            if n > 1 {
                let segment = match track.interpolation {
                    Some(0) => Segment::Hold,
                    Some(1) => Segment::Linear,
                    _ => return Err(unsupported("curve has no native tangent records")),
                };
                segments.resize(n - 1, segment);
            }
        }
        else {
            if track.key_flag_runs.len() != track.key_flags.len() || track.key_attr_data.len() != 4 * track.key_flags.len() {
                return Err(malformed("animation key attribute and run counts differ"));
            }
            let mut metadata = Vec::with_capacity(n);
            for ((&flags, &length), data) in track.key_flags.iter().zip(&track.key_flag_runs).zip(track.key_attr_data.chunks_exact(4)) {
                let count = usize::try_from(length).map_err(|_| malformed("invalid animation attribute run length"))?;
                if count == 0 || count > n.saturating_sub(metadata.len()) {
                    return Err(malformed("invalid animation attribute run length"));
                }
                metadata.extend(std::iter::repeat_n((flags, data), count));
            }
            if metadata.len() != n {
                return Err(malformed("animation attribute runs do not cover the keys"));
            }
            let slope = |from: usize, to: usize| (track.values[to] - track.values[from]) / (track.times[to] - track.times[from]);
            let mut incoming = 0.0;
            for (i, (flags, data)) in metadata.into_iter().enumerate() {
                let last = i + 1 == n;
                let (segment, left, next_left) = match flags & 0x0e {
                    2 => (if flags & 0x100 != 0 { Segment::HoldNext } else { Segment::Hold }, incoming, 0.0),
                    4 => (Segment::Linear, incoming, if last { 0.0 } else { slope(i, i + 1) }),
                    8 => {
                        let (left, right) = match flags {
                            0x408 | 0xc08 => (incoming, data[0]),
                            // Time independent auto: use the secant across the neighbours,
                            // and the adjacent secant at an edge. No tangent bias applies.
                            0x2108 => {
                                let first = i.saturating_sub(1);
                                let end = (i + 1).min(n - 1);
                                let auto = if first == end { 0.0 } else { slope(first, end) };
                                (auto, auto)
                            }
                            _ => return Err(unsupported("unsupported FBX cubic tangent mode")),
                        };
                        if ![left, right, data[1]].into_iter().all(f64::is_finite) {
                            return Err(malformed("non-finite FBX tangent"));
                        }
                        (Segment::Cubic { outgoing: right, incoming: data[1] }, left, data[1])
                    }
                    _ => return Err(unsupported("unknown FBX interpolation flags")),
                };
                if let Some(Segment::Cubic { incoming, .. }) = segments.last_mut() {
                    *incoming = left;
                }
                if !last {
                    segments.push(segment);
                }
                incoming = next_left;
            }
        }
        if n == 0 && !track.default_value.is_some_and(f64::is_finite) {
            return Err(malformed("curve has neither keys nor a finite default"));
        }
        Ok(Self { times: track.times.clone(), values: track.values.clone(), segments, default: track.default_value })
    }

    /// Validates a curve restored from a portable clip.
    pub fn validate(&self) -> Result<(), FbxError> {
        if self.times.len() != self.values.len()
            || self.segments.len() != self.times.len().saturating_sub(1)
            || self.times.iter().chain(&self.values).any(|v| !v.is_finite())
            || self.times.windows(2).any(|p| p[0] >= p[1])
            || self.default.is_some_and(|v| !v.is_finite())
            || (self.times.is_empty() && self.default.is_none())
            || self
                .segments
                .iter()
                .any(|s| matches!(s, Segment::Cubic { outgoing, incoming } if !(outgoing.is_finite() && incoming.is_finite())))
        {
            return Err(malformed("invalid stored FBX curve"));
        }
        Ok(())
    }

    /// Samples a prepared curve with endpoint hold.
    #[must_use]
    pub fn sample(&self, time: f64) -> Option<f64> {
        if !time.is_finite() {
            return None;
        }
        if self.times.is_empty() {
            return self.default;
        }
        let next = self.times.partition_point(|key| *key <= time);
        if next == 0 {
            return self.values.first().copied();
        }
        let first = next - 1;
        let a = *self.values.get(first)?;
        if next == self.times.len() || time == self.times[first] {
            return Some(a);
        }
        let b = *self.values.get(next)?;
        let dt = self.times[next] - self.times[first];
        let u = (time - self.times[first]) / dt;
        Some(match *self.segments.get(first)? {
            Segment::Hold => a,
            Segment::HoldNext => b,
            Segment::Linear => a + u * (b - a),
            Segment::Cubic { outgoing, incoming } => {
                let v = 1.0 - u;
                a * v * v * (1.0 + 2.0 * u) + b * u * u * (3.0 - 2.0 * u) + dt * u * v * (v * outgoing - u * incoming)
            }
        })
    }
}

fn vector(value: Option<[f64; 3]>, fallback: Vec3) -> Vec3 {
    value.map_or(fallback, |v| v.map(|v| v as f32))
}

fn euler(angles: Vec3, order: i64) -> Result<Affine3, FbxError> {
    let sequence = match order {
        0 => [0, 1, 2],
        1 => [0, 2, 1],
        2 => [1, 2, 0],
        3 => [1, 0, 2],
        4 => [2, 0, 1],
        5 => [2, 1, 0],
        _ => return Err(unsupported("spherical or unknown FBX rotation order")),
    };
    let mut q = Quat::IDENTITY;
    for i in sequence {
        let mut axis = [0.0; 3];
        axis[i] = 1.0;
        q = Quat::from_axis_angle(axis, angles[i]).ok_or_else(|| malformed("invalid rotation"))?.mul(&q);
    }
    Ok(Affine3::from_quat(q))
}

/// Source-space transform of an FBX node; geometry transforms are separate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Transform {
    /// Translation, Euler rotation in degrees, then scale.
    pub trs: [Vec3; 3],
    /// Source rotations on either side of the Euler channel.
    pub pre_rotation: Vec3,
    /// Post-rotation, applied as its inverse.
    pub post_rotation: Vec3,
    /// Rotation order of the animated Euler channel.
    pub rotation_order: i64,
    /// Rotation pivot and its offset.
    pub rotation_pivot: Vec3,
    /// Rotation offset.
    pub rotation_offset: Vec3,
    /// Scaling pivot and its offset.
    pub scaling_pivot: Vec3,
    /// Scaling offset.
    pub scaling_offset: Vec3,
    /// Source inheritance rule.
    pub inherit: i64,
}

impl Transform {
    /// Prepares a node's transform properties, including the source rotation-activation rule.
    #[must_use]
    pub fn from_model(model: &ModelRecord) -> Self {
        let rot = model.rotation_active.unwrap_or(true);
        Self {
            trs: [vector(model.translation, [0.; 3]), vector(model.rotation, [0.; 3]), vector(model.scaling, [1.; 3])],
            pre_rotation: if rot { vector(model.pre_rotation, [0.; 3]) } else { [0.; 3] },
            post_rotation: if rot { vector(model.post_rotation, [0.; 3]) } else { [0.; 3] },
            rotation_order: if rot { model.rotation_order.unwrap_or(0) } else { 0 },
            rotation_pivot: vector(model.rotation_pivot, [0.; 3]),
            rotation_offset: vector(model.rotation_offset, [0.; 3]),
            scaling_pivot: vector(model.scaling_pivot, [0.; 3]),
            scaling_offset: vector(model.scaling_offset, [0.; 3]),
            inherit: model.inherit_type.unwrap_or(0),
        }
    }

    /// Composes the complete local pivot stack.
    pub fn local(&self, [t, r, s]: [Vec3; 3]) -> Result<Affine3, FbxError> {
        if [t, r, s, self.pre_rotation, self.post_rotation, self.rotation_pivot, self.rotation_offset, self.scaling_pivot, self.scaling_offset]
            .into_iter()
            .flatten()
            .any(|v| !v.is_finite())
        {
            return Err(malformed("non-finite FBX transform"));
        }
        if s.contains(&0.0) {
            return Err(unsupported("singular FBX node scale"));
        }
        let rotation = euler(self.pre_rotation, 0)?
            .then(&euler(r, self.rotation_order)?)
            .then(&euler(self.post_rotation, 0)?.inverse().ok_or_else(|| malformed("invalid post-rotation"))?);
        Ok(Affine3::translate(t)
            .then(&Affine3::translate(self.rotation_offset))
            .then(&Affine3::around_pivot(self.rotation_pivot, &rotation))
            .then(&Affine3::translate(self.scaling_offset))
            .then(&Affine3::around_pivot(self.scaling_pivot, &Affine3::scale(s))))
    }
}

/// Compiled model channels for a single FBX stack.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AnimatedNode {
    /// Source model identifier.
    pub id: i64,
    /// Source name.
    pub name: String,
    /// Parent's compiled node index, ordered before the child.
    pub parent: Option<usize>,
    /// Source transform.
    pub transform: Transform,
    /// X/Y/Z scalar channels for translation, rotation and scale.
    pub channels: [[Option<Curve>; 3]; 3],
}

/// Compiles one full-weight base layer into source transforms and scalar channels.
/// The optional stack is omitted to compile rest transforms only.
pub fn compile(document: &ImportedDocument, stack: Option<i64>) -> Result<Vec<AnimatedNode>, FbxError> {
    if let Some(stack) = stack {
        if !document.animation_stacks.iter().any(|s| s.source_id == stack && s.single_base_layer) {
            return Err(unsupported("only one full-weight FBX base layer can be evaluated"));
        }
    }
    let mut children: BTreeMap<i64, Vec<&ModelRecord>> = BTreeMap::new();
    for model in &document.models {
        children.entry(model.parent_model).or_default().push(model);
    }
    let mut queue = children.remove(&-1).unwrap_or_default();
    let mut nodes = Vec::with_capacity(document.models.len());
    let mut indices = BTreeMap::new();
    let mut i = 0;
    while let Some(&model) = queue.get(i) {
        if let Some(kids) = children.remove(&model.source_id) {
            queue.extend(kids);
        }
        let parent = indices.get(&model.parent_model).copied();
        let transform = Transform::from_model(model);
        indices.insert(model.source_id, i);
        nodes.push(AnimatedNode { id: model.source_id, name: model.name.clone(), parent, transform, channels: Default::default() });
        i += 1;
    }
    if nodes.len() != document.models.len() || indices.len() != nodes.len() {
        return Err(malformed("unresolved FBX model hierarchy"));
    }
    if let Some(stack) = stack {
        for track in document.animation_tracks.iter().filter(|track| track.stack_id == stack) {
            let usage = match track.property.as_str() {
                "Lcl Translation" => 0,
                "Lcl Rotation" => 1,
                "Lcl Scaling" => 2,
                _ => return Err(unsupported("unresolved or unsupported FBX animation property")),
            };
            let axis = match track.component.as_deref() {
                Some("d|X") => 0,
                Some("d|Y") => 1,
                Some("d|Z") => 2,
                _ => return Err(unsupported("unresolved FBX curve component")),
            };
            let index = *indices.get(&track.node_id).ok_or_else(|| malformed("curve target does not exist"))?;
            let slot = &mut nodes[index].channels[usage][axis];
            if slot.is_some() {
                return Err(malformed("duplicate FBX transform component"));
            }
            *slot = Some(Curve::from_track(track)?);
        }
    }
    validate(&nodes)?;
    Ok(nodes)
}

/// Validates a prepared hierarchy and any channels restored from storage.
pub fn validate(nodes: &[AnimatedNode]) -> Result<(), FbxError> {
    let mut ids = std::collections::BTreeSet::new();
    for (i, node) in nodes.iter().enumerate() {
        if !ids.insert(node.id) || node.parent.is_some_and(|p| p >= i) {
            return Err(malformed("invalid stored FBX hierarchy"));
        }
        if node.parent.is_some() && node.transform.inherit != 1 {
            return Err(unsupported("FBX scale inheritance other than RSrs"));
        }
        node.transform.local(node.transform.trs)?;
        for channel in node.channels.iter().flatten().flatten() {
            channel.validate()?;
        }
    }
    Ok(())
}

/// Evaluates the compiled graph in source space with no implicit axis or unit conversion.
pub fn world(nodes: &[AnimatedNode], time: f64) -> Result<Vec<Affine3>, FbxError> {
    if !time.is_finite() {
        return Err(malformed("non-finite sample time"));
    }
    let mut out: Vec<Affine3> = Vec::with_capacity(nodes.len());
    for node in nodes {
        let mut trs = node.transform.trs;
        for (v, channels) in trs.iter_mut().zip(&node.channels) {
            for (coordinate, channel) in v.iter_mut().zip(channels) {
                if let Some(channel) = channel {
                    *coordinate = channel.sample(time).ok_or_else(|| malformed("invalid curve"))? as f32;
                }
            }
        }
        let local = node.transform.local(trs)?;
        let frame = if let Some(parent) = node.parent {
            let p = out.get(parent).ok_or_else(|| malformed("parent is not ordered before child"))?;
            if node.transform.inherit != 1 {
                return Err(unsupported("FBX scale inheritance other than RSrs"));
            }
            p.then(&local)
        }
        else {
            local
        };
        out.push(frame);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(flags: Vec<i32>, data: Vec<f64>, runs: Vec<i32>) -> AnimationTrackRecord {
        AnimationTrackRecord {
            stack_id: 1,
            stack_name: "action".into(),
            layer_name: "base".into(),
            node_id: 2,
            property: "Lcl Translation".into(),
            component: Some("d|X".into()),
            times: vec![0.0, 1.0, 3.0],
            values: vec![0.0, 3.0, 6.0],
            interpolation: None,
            key_flags: flags,
            key_attr_data: data,
            key_flag_runs: runs,
            default_value: None,
        }
    }

    #[test]
    fn time_independent_auto_uses_neighbouring_key_times_and_ignores_bias() {
        let curve = Curve::from_track(&track(vec![0x2108], vec![90.0, 20.0, 0.0, 0.0], vec![3])).unwrap();
        assert_eq!(curve.sample(0.5), Some(1.625));
        assert_eq!(curve.sample(2.0), Some(4.625));
        assert_eq!(curve.sample(4.0), Some(6.0));
        assert!(Curve::from_track(&track(vec![0x1002108], vec![0.0; 4], vec![3])).is_err());
        assert!(Curve::from_track(&track(vec![0x2108], vec![0.0; 4], vec![2])).is_err());
    }

    #[test]
    fn rsrs_keeps_reflected_scale_in_the_animated_child_world_frame() {
        let t = |trs, inherit| Transform {
            trs,
            inherit,
            pre_rotation: [0.; 3],
            post_rotation: [0.; 3],
            rotation_order: 0,
            rotation_pivot: [0.; 3],
            rotation_offset: [0.; 3],
            scaling_pivot: [0.; 3],
            scaling_offset: [0.; 3],
        };
        let mut nodes = vec![
            AnimatedNode {
                id: 2,
                name: "root".into(),
                parent: None,
                transform: t([[8., 0., 0.], [0.; 3], [-2., 3., 1.]], 1),
                channels: Default::default(),
            },
            AnimatedNode {
                id: 3,
                name: "child".into(),
                parent: Some(0),
                transform: t([[2., 0., 0.], [0., 0., 90.], [1.; 3]], 1),
                channels: Default::default(),
            },
        ];
        let world = world(&nodes, 0.0).unwrap();
        assert_eq!(world[1].t, [4., 0., 0.]);
        assert!(world[1].m.x[0].abs() < 1e-5 && (world[1].m.x[1] - 3.0).abs() < 1e-5);
        assert!((world[1].m.determinant() + 6.0).abs() < 1e-5);
        nodes[1].transform.inherit = 0;
        assert!(validate(&nodes).is_err());
    }
}
