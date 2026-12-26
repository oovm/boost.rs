use std::collections::{BTreeMap, BTreeSet};

use crate::{ConnectionRecord, FbxError, FbxErrorCode, FbxNode, FbxValue, MeshRecord};

/// One sparse control-point offset in an FBX shape target.
#[derive(Debug, Clone, PartialEq)]
pub struct ShapeOffset {
    /// Index into the base mesh control-point array.
    pub vertex: u32,
    /// Position delta in the mesh's local source coordinates.
    pub position: [f64; 3],
    /// Optional authored normal delta in the same local axes.
    pub normal: Option<[f64; 3]>,
}

/// One source shape and its authored activation threshold.
#[derive(Debug, Clone, PartialEq)]
pub struct ShapeTarget {
    /// FBX geometry object identifier.
    pub source_id: i64,
    /// Authored full-weight percentage.
    pub full_weight: f64,
    /// Sparse deltas on the base mesh.
    pub offsets: Vec<ShapeOffset>,
}

/// A BlendShapeChannel wired to the original mesh geometry.
#[derive(Debug, Clone, PartialEq)]
pub struct ShapeChannel {
    /// FBX deformer channel identifier.
    pub source_id: i64,
    /// Source authoring name.
    pub name: String,
    /// Owning mesh geometry identifier.
    pub geometry_id: i64,
    /// Authored default activation in percent.
    pub deform_percent: f64,
    /// Targets in FBX connection order.
    pub targets: Vec<ShapeTarget>,
}

pub(crate) fn extract(objects: &[&FbxNode], edges: &[ConnectionRecord], meshes: &[MeshRecord]) -> Result<Vec<ShapeChannel>, FbxError> {
    use crate::pipeline::{object_id, object_name, p_record, p_value, scalar, subtype};
    let ids = |class: &'static str, kind: &'static str| objects.iter().copied().filter(move |n| n.name == class && subtype(n) == kind);
    let blends: BTreeSet<_> = ids("Deformer", "BlendShape").map(object_id).collect();
    let shapes: BTreeMap<_, _> = ids("Geometry", "Shape").map(|node| (object_id(node), node)).collect();
    let mesh_sizes: BTreeMap<_, _> = meshes.iter().map(|mesh| (mesh.source_id, mesh.vertices.len())).collect();
    let bad = |id, message: &str| FbxError::fatal(FbxErrorCode::MalformedSegment, message).at_segment("blendShape").at_index(id);
    let mut incoming: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    let mut outgoing: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    for e in edges.iter().filter(|e| e.link_type == "OO") {
        incoming.entry(e.destination).or_default().push(e.source);
        outgoing.entry(e.source).or_default().push(e.destination);
    }
    let one = |source, valid: &dyn Fn(i64) -> bool| {
        let mut links = outgoing.get(&source).into_iter().flatten().copied().filter(|&id| valid(id));
        match (links.next(), links.next()) {
            (Some(id), None) => Ok(id),
            _ => Err(bad(source, "shape link is missing or ambiguous")),
        }
    };
    let mut channels = Vec::new();
    let mut used = BTreeSet::new();
    for channel in ids("Deformer", "BlendShapeChannel") {
        let id = object_id(channel);
        let blend = one(id, &|id| blends.contains(&id))?;
        let geometry_id = one(blend, &|id| mesh_sizes.contains_key(&id))?;
        let numbers = |node: &FbxNode, field| node.child(field)?.properties.first()?.as_array_num();
        let deform_percent = p_record(channel, "DeformPercent")
            .and_then(p_value)
            .as_ref()
            .and_then(scalar)
            .or_else(|| channel.child("DeformPercent").and_then(|node| scalar(node.properties.first()?)))
            .unwrap_or(0.0);
        let mut weights = numbers(channel, "FullWeights").unwrap_or_default();
        let targets: Vec<_> = incoming.get(&id).into_iter().flatten().filter_map(|source| shapes.get(source).copied()).collect();
        if targets.is_empty() || !deform_percent.is_finite() || weights.iter().any(|p| !p.is_finite() || *p <= 0.0) {
            return Err(bad(id, "missing shape targets or invalid weights"));
        }
        // A known exporter writes one 100 per sparse vertex on single-target channels.
        if targets.len() == 1 && (weights.is_empty() || weights.iter().all(|w| *w == 100.0)) {
            weights = vec![100.0];
        }
        if weights.len() != targets.len() {
            return Err(bad(id, "shape target and full weight counts differ"));
        }
        let targets = targets
            .into_iter()
            .zip(weights)
            .map(|(target, full_weight)| {
                let id = object_id(target);
                if !used.insert(id) {
                    return Err(bad(id, "shape target is connected more than once"));
                }
                let indices = target
                    .child("Indexes")
                    .and_then(|node| node.properties.first())
                    .and_then(FbxValue::as_array_i)
                    .ok_or_else(|| bad(id, "shape has no index array"))?;
                let positions = numbers(target, "Vertices").ok_or_else(|| bad(id, "shape has no position deltas"))?;
                let normals = target
                    .child("Normals")
                    .map(|_| numbers(target, "Normals").ok_or_else(|| bad(id, "shape has invalid normal deltas")))
                    .transpose()?;
                let normals = normals.filter(|values| !values.is_empty());
                if indices.len().checked_mul(3) != Some(positions.len())
                    || normals.as_ref().is_some_and(|n| n.len() != positions.len())
                    || positions.iter().chain(normals.iter().flatten()).any(|v| !v.is_finite())
                {
                    return Err(bad(id, "shape delta sizes or values are invalid"));
                }
                let mut seen = BTreeSet::new();
                let offsets = indices
                    .iter()
                    .zip(positions.chunks_exact(3))
                    .enumerate()
                    .map(|(i, (&vertex, v))| {
                        if vertex < 0 || vertex as usize >= mesh_sizes[&geometry_id] || !seen.insert(vertex) {
                            return Err(bad(id, "shape control-point index is out of range or duplicated"));
                        }
                        let normal = normals.as_ref().map(|n| [n[3 * i], n[3 * i + 1], n[3 * i + 2]]);
                        Ok(ShapeOffset { vertex: vertex as u32, position: [v[0], v[1], v[2]], normal })
                    })
                    .collect::<Result<_, _>>()?;
                Ok(ShapeTarget { source_id: id, full_weight, offsets })
            })
            .collect::<Result<_, _>>()?;
        channels.push(ShapeChannel { source_id: id, name: object_name(channel), geometry_id, deform_percent, targets });
    }
    Ok(channels)
}
