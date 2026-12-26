//! Bounded Maya FOR8 scene carrier, for the saved DMSH mesh representation.

use crate::{MayaDocument, MayaKind, MayaMeshRecord, MayaNode, MayaTransform};
use data_binary_asset::{AssetCode, AssetError, AxisFrame, BuildMode, LossEntry, LossReport, SourceMapping, UnevaluatedSection};

const LIMIT: usize = 512 * 1024 * 1024;
fn invalid(s: &str) -> AssetError {
    AssetError::fatal("maya", AssetCode::MalformedSegment, s).at_segment("FOR8")
}
fn unsupported(s: &str) -> AssetError {
    AssetError::fatal("maya", AssetCode::UnsupportedVersion, s).at_segment("FOR8")
}

struct Bytes<'a>(&'a [u8]);
impl<'a> Bytes<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], AssetError> {
        let (r, next) = self.0.split_at_checked(n).ok_or_else(|| invalid("truncated FOR8 payload"))?;
        self.0 = next;
        Ok(r)
    }
    fn u32(&mut self) -> Result<u32, AssetError> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn string(&mut self) -> Result<&'a [u8], AssetError> {
        let n = self.0.iter().position(|&b| b == 0).ok_or_else(|| invalid("unterminated FOR8 string"))?;
        Ok(&self.take(n + 1)?[..n])
    }
    fn array(&mut self, width: usize) -> Result<&'a [u8], AssetError> {
        let n = self.u32()? as usize;
        self.take(n.checked_mul(width).ok_or_else(|| invalid("FOR8 array overflow"))?)
    }
    fn chunk(&mut self, alignment: usize) -> Result<(&'a [u8], &'a [u8]), AssetError> {
        let header = self.take(16)?;
        let n = u64::from_be_bytes(header[8..].try_into().unwrap());
        let n = usize::try_from(n).ok().filter(|n| *n <= LIMIT).ok_or_else(|| invalid("FOR8 chunk exceeds budget"))?;
        let raw = self.take(n)?;
        self.take((alignment - n % alignment) % alignment)?;
        Ok((&header[..4], raw))
    }
}
fn word(d: &[u8]) -> u32 {
    u32::from_be_bytes(d.try_into().unwrap())
}
fn f64_word(d: &[u8]) -> f32 {
    f64::from_be_bytes(d.try_into().unwrap()) as f32
}
fn name(s: &[u8]) -> Result<String, AssetError> {
    std::str::from_utf8(s)
        .ok()
        .map(str::to_owned)
        .or_else(|| encoding_rs::GBK.decode_without_bom_handling_and_without_replacement(s).map(|s| s.into_owned()))
        .ok_or_else(|| invalid("unsupported Maya binary node name encoding"))
}

pub(crate) fn import(bytes: &[u8], mode: BuildMode) -> Result<MayaDocument, AssetError> {
    if bytes.len() > LIMIT {
        return Err(AssetError::fatal("maya", AssetCode::BudgetExceeded, "FOR8 input exceeds 512 MiB"));
    }
    if !bytes.starts_with(b"FOR8") {
        return Err(unsupported("this Maya binary carrier is not FOR8"));
    }
    if bytes.get(16..20) != Some(b"Maya") {
        return Err(invalid("expected FOR8 Maya container"));
    }
    let declared = u64::from_be_bytes(bytes[8..16].try_into().unwrap());
    if declared.checked_add(16) != Some(bytes.len() as u64) {
        return Err(invalid("FOR8 Maya size does not match input"));
    }
    let mut scene = Bytes(&bytes[20..]);
    let mut nodes = Vec::new();
    let mut losses = Vec::new();
    let mut version = String::new();
    while !scene.0.is_empty() {
        let (tag, p) = scene.chunk(4)?;
        if tag != b"FOR8" {
            continue;
        }
        let (kind, body) = p.split_at_checked(4).ok_or_else(|| invalid("missing FOR8 group kind"))?;
        if kind == b"HEAD" {
            let mut head = Bytes(body);
            while head.0.len() >= 16 {
                let (tag, data) = head.chunk(8)?;
                if tag == b"VERS" {
                    version = name(data)?.trim_end_matches('\0').to_owned();
                    break;
                }
            }
            continue;
        }
        if !matches!(kind, b"DMSH" | b"XFRM" | b"JOIN") {
            continue;
        }
        match node(kind, body, nodes.len() as i64) {
            Ok(Some(n)) => nodes.push(n),
            Ok(None) => {}
            Err(e) if mode == BuildMode::Soft => losses.push(LossEntry {
                code: e.wire_code(),
                message: e.message,
                segment: Some("FOR8 node".into()),
                resource_uri: None,
                soft: true,
            }),
            Err(e) => return Err(e),
        }
    }
    if !matches!(version.as_str(), "2022" | "2023") {
        return Err(unsupported(&format!("unverified FOR8 Maya version {version:?}")));
    }
    let mapping = SourceMapping {
        objects: nodes.iter().map(|n| n.index).collect(),
        meshes: nodes.iter().filter(|n| n.mesh.is_some()).map(|n| n.index).collect(),
        ..SourceMapping::default()
    };
    let unevaluated = vec![
        UnevaluatedSection {
            name: "scene-history".into(),
            declared_count: -1,
            reason: "Construction history, joints, pivots, constraints, visibility collections, animation and shaders not evaluated".into(),
        },
        UnevaluatedSection {
            name: "scene-settings".into(),
            declared_count: -1,
            reason: "FOR8 preview assumes Y up and Maya internal centimetres; scene display unit settings are not applied".into(),
        },
        UnevaluatedSection {
            name: "custom-mesh-data".into(),
            declared_count: -1,
            reason: "Only primary UVs are projected; normals, secondary UV layers, edge crease and polygon hole data are not evaluated".into(),
        },
    ];
    Ok(MayaDocument {
        kind: MayaKind::Binary,
        version,
        nodes,
        textures: Vec::new(),
        connections: Vec::new(),
        mapping,
        axis: AxisFrame::default(),
        losses: LossReport { soft_entries: losses, fatal_entries: Vec::new(), unevaluated, undecodable_formats: Vec::new() },
        millimetres: 10.,
        z_up: false,
        attr_links: Vec::new(),
        anim_curves: Vec::new(),
        frames_per_second: 24.0,
    })
}

fn node(kind: &[u8], body: &[u8], index: i64) -> Result<Option<MayaNode>, AssetError> {
    let mut data = Bytes(body);
    let (tag, creation) = data.chunk(8)?;
    if tag != b"CREA" {
        return Ok(None);
    }
    let mut c = Bytes(creation);
    let mode = c.take(1)?[0];
    let n = name(c.string()?)?;
    let parent = if mode & 0x80 == 0 && c.0.len() > 16 {
        let p = name(c.string()?)?;
        (!p.is_empty()).then_some(p)
    }
    else {
        None
    };
    let ty = match kind {
        b"DMSH" => "mesh",
        b"JOIN" => "joint",
        _ => "transform",
    };
    let mut node = MayaNode { index, kind: ty.into(), name: n, parent, ..MayaNode::default() };
    while !data.0.is_empty() {
        let (tag, p) = data.chunk(8)?;
        if !matches!(tag, b"MESH" | b"DBL3" | b"DBLE") {
            continue;
        }
        let mut d = Bytes(p);
        let attr = d.string()?;
        d.take(1)?;
        if tag == b"MESH" && attr == b"o" && ty == "mesh" {
            node.mesh = Some(mesh(d)?);
        }
        else if tag == b"DBL3" && matches!(attr, b"t" | b"r" | b"s") {
            let v = d.take(24)?;
            let p = [f64_word(&v[..8]), f64_word(&v[8..16]), f64_word(&v[16..])];
            if !p.iter().all(|v| v.is_finite()) {
                return Err(invalid("non-finite FOR8 transform"));
            }
            let t = node.transform.get_or_insert_with(MayaTransform::default);
            match attr {
                b"t" => t.translation = Some(p),
                b"r" => t.rotation = Some(p.map(f32::to_degrees)),
                _ => t.scale = Some(p),
            }
        }
        else if tag == b"DBLE" && matches!(attr, b"io" | b"v") {
            let v = f64_word(d.take(8)?) != 0.;
            if attr == b"io" {
                node.intermediate = v;
            }
            else {
                node.visible = Some(v);
            }
        }
    }
    Ok(Some(node))
}

fn mesh(mut data: Bytes<'_>) -> Result<MayaMeshRecord, AssetError> {
    let p = data.array(4)?;
    if p.len() % 12 != 0 {
        return Err(invalid("FOR8 position table not xyz"));
    }
    let vertices = p
        .chunks_exact(12)
        .map(|p| [f32::from_bits(word(&p[..4])), f32::from_bits(word(&p[4..8])), f32::from_bits(word(&p[8..]))])
        .collect::<Vec<_>>();
    if vertices.iter().flatten().any(|x| !x.is_finite()) {
        return Err(invalid("non-finite FOR8 vertex"));
    }
    let e = data.array(4)?;
    if e.len() % 8 != 0 {
        return Err(invalid("FOR8 edge table not endpoint pairs"));
    }
    let edges = e.chunks_exact(8).map(|p| [word(&p[..4]) & 0x7fffffff, word(&p[4..]) & 0x7fffffff]).collect::<Vec<_>>();
    if edges.iter().flatten().any(|&v| v as usize >= vertices.len()) {
        return Err(invalid("FOR8 vertex index out of range"));
    }
    let mut faces = Vec::new();
    let mut face = Vec::<i64>::new();
    let mut next = None;
    let refs = data.array(4)?;
    for p in refs.chunks_exact(4) {
        let v = word(p);
        let mut endpoints = *edges.get((v & 0x1fffffff) as usize).ok_or_else(|| invalid("FOR8 edge index out of range"))?;
        if v & 0x80000000 != 0 {
            endpoints.swap(0, 1);
        }
        if next.is_some_and(|x| x != endpoints[0]) {
            return Err(invalid("discontinuous FOR8 polygon"));
        }
        face.push(endpoints[0] as i64);
        next = Some(endpoints[1]);
        if v & 0x40000000 != 0 {
            if face.len() < 3 || face[0] != endpoints[1] as i64 {
                return Err(invalid("unclosed FOR8 polygon"));
            }
            faces.push(std::mem::take(&mut face));
            next = None;
        }
    }
    if next.is_some() {
        return Err(invalid("unterminated FOR8 polygon"));
    }
    let uvs = primary_uv(data, refs.len() / 4, &faces).unwrap_or_default();
    Ok(MayaMeshRecord { vertices, faces, uvs })
}
fn primary_uv(mut data: Bytes<'_>, corners: usize, faces: &[Vec<i64>]) -> Result<Vec<Vec<[f32; 2]>>, AssetError> {
    // Vertex corner normal float payload, then UV sets by integer key and name.
    data.array(4)?;
    if data.u32()? == 0 {
        return Ok(Vec::new());
    }
    data.u32()?;
    data.string()?;
    let pairs = data.array(8)?;
    let uv = pairs.chunks_exact(8).map(|p| [f32::from_bits(word(&p[..4])), f32::from_bits(word(&p[4..]))]).collect::<Vec<_>>();
    let rows = data.array(4)?;
    if rows.len() / 4 != corners || uv.iter().flatten().any(|v| !v.is_finite()) {
        return Ok(Vec::new());
    }
    let mut rows = rows.chunks_exact(4).map(word);
    faces
        .iter()
        .map(|f| {
            rows.by_ref().take(f.len()).map(|k| uv.get(k as usize).copied().ok_or_else(|| invalid("FOR8 UV index out of range"))).collect()
        })
        .collect()
}
