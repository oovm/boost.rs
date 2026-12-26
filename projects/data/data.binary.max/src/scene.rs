use data_binary_asset::{AssetCode, AssetError, BuildMode};
use data_binary_cfb::CompoundFile;
use std::collections::BTreeMap;

/// A saved editable base mesh, keyed by the scene reference index.
#[derive(Debug)]
pub struct MaxMesh {
    /// Scene record index.
    pub index: usize,
    /// Local positions, in Max system units.
    pub positions: Vec<[f32; 3]>,
    /// Ordered polygon corners.
    pub faces: Vec<Vec<u32>>,
    /// Face material IDs.
    pub materials: Vec<u16>,
    /// Channel 1 face-corner UVs, when present.
    pub uvs: Vec<Vec<[f32; 2]>>,
}
/// A referenced scene node and the static transform values we could read.
#[derive(Debug)]
pub struct MaxNode {
    /// Scene record index.
    pub index: usize,
    /// Authored UTF-16 node name.
    pub name: String,
    /// Parent scene node index.
    pub parent: Option<usize>,
    /// Direct or uniquely resolved base mesh.
    pub mesh: Option<usize>,
    /// Whether a modifier wrapper had to be traversed without evaluation.
    pub base_only: bool,
    /// Position, Euler XYZ in radians, and scale.
    pub trs: Option<[[f32; 3]; 3]>,
    /// Object offset position, quaternion (x,y,z,w), and scale.
    pub offset: ([f32; 3], [f32; 4], [f32; 3]),
    /// Authored wire colour, when present.
    pub wire_color: Option<[u8; 3]>,
}
/// Native read of the class directory and saved scene records.
#[derive(Debug)]
pub struct MaxScene {
    /// Scene root record tag.
    pub version_tag: u16,
    /// Editable base meshes.
    pub meshes: Vec<MaxMesh>,
    /// Scene node references and their source indices.
    pub nodes: Vec<MaxNode>,
    /// Partial-read diagnostics.
    pub warnings: Vec<String>,
}
fn bad(s: impl Into<String>) -> AssetError {
    AssetError::fatal("max", AssetCode::MalformedSegment, s)
}
fn unsupported(s: impl Into<String>) -> AssetError {
    AssetError::fatal("max", AssetCode::UnsupportedVersion, s)
}
struct Slice<'a>(&'a [u8]);
impl<'a> Slice<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], AssetError> {
        let (a, b) = self.0.split_at_checked(n).ok_or_else(|| bad("truncated Max scene record"))?;
        self.0 = b;
        Ok(a)
    }
    fn u32(&mut self) -> Result<u32, AssetError> {
        Ok(word(self.take(4)?))
    }
    fn u16(&mut self) -> Result<u16, AssetError> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn array(&mut self, n: usize, w: usize) -> Result<&'a [u8], AssetError> {
        self.take(n.checked_mul(w).ok_or_else(|| bad("Max array overflow"))?)
    }
    fn next(&mut self) -> Result<Chunk<'a>, AssetError> {
        let tag = self.u16()?;
        let raw = self.u32()?;
        let (n, container) = if raw == 0 {
            let x = u64::from_le_bytes(self.take(8)?.try_into().unwrap());
            (
                usize::try_from((x & 0x7fff_ffff_ffff_ffff).checked_sub(14).ok_or_else(|| bad("short Max chunk"))?)
                    .map_err(|_| bad("Max chunk too large"))?,
                x >> 63 != 0,
            )
        }
        else {
            (((raw & 0x7fff_ffff).checked_sub(6).ok_or_else(|| bad("short Max chunk"))?) as usize, raw >> 31 != 0)
        };
        Ok(Chunk { tag, container, data: self.take(n)? })
    }
}
#[derive(Clone, Copy)]
struct Chunk<'a> {
    tag: u16,
    container: bool,
    data: &'a [u8],
}
fn fields(mut s: Slice<'_>) -> Result<Vec<Chunk<'_>>, AssetError> {
    let mut out = Vec::new();
    while !s.0.is_empty() {
        if out.len() >= 1_000_000 {
            return Err(bad("Max chunk count exceeds budget"));
        }
        out.push(s.next()?);
    }
    Ok(out)
}
fn field<'a>(a: &[Chunk<'a>], id: u16) -> Option<&'a [u8]> {
    a.iter().find(|x| x.tag == id).map(|x| x.data)
}
fn word(a: &[u8]) -> u32 {
    u32::from_le_bytes(a[..4].try_into().unwrap())
}
fn one(a: &[u8]) -> Option<u32> {
    Some(word(a.get(..4)?))
}
fn floats<const N: usize>(a: &[u8]) -> Option<[f32; N]> {
    let mut out = [0.0; N];
    for (i, x) in out.iter_mut().enumerate() {
        *x = f32::from_bits(word(a.get(i * 4..i * 4 + 4)?));
        if !x.is_finite() {
            return None;
        }
    }
    Some(out)
}
fn text(a: &[u8]) -> String {
    String::from_utf16_lossy(&a.chunks_exact(2).map(|x| u16::from_le_bytes([x[0], x[1]])).collect::<Vec<_>>()).trim_end_matches('\0').into()
}
type Class = [u32; 3];
const EDIT_MESH: Class = [0xe44f10b3, 0, 0x10];
const EDIT_POLY: Class = [0x1bf8338d, 0x192f6098, 0x10];
const NODE: Class = [1, 0, 1];
const PRS: Class = [0x2005, 0, 0x9008];
const POS_XYZ: Class = [0x118f7e02, 0xffee238a, 0x900b];
const EULER_XYZ: Class = [0x2012, 0, 0x900c];
const BEZIER_SCALE: Class = [0x2010, 0, 0x900d];
const BEZIER_FLOAT: Class = [0x2007, 0, 0x9003];
struct Record<'a> {
    tag: u16,
    class: Class,
    f: Vec<Chunk<'a>>,
}
impl Record<'_> {
    fn seq(&self) -> Vec<usize> {
        field(&self.f, 0x2034).unwrap_or_default().chunks_exact(4).map(|d| word(d) as usize).collect()
    }
    fn refs(&self) -> BTreeMap<u32, usize> {
        field(&self.f, 0x2035).and_then(|p| p.get(4..)).unwrap_or_default().chunks_exact(8).map(|p| (word(p), word(&p[4..]) as usize)).collect()
    }
}
/// Read geometry from ClassDirectory3 and Scene streams of a Max compound file.
pub fn import_scene(bytes: &[u8], mode: BuildMode) -> Result<MaxScene, AssetError> {
    const LIMIT: usize = 512 * 1024 * 1024;
    if bytes.len() > LIMIT {
        return Err(AssetError::fatal("max", AssetCode::BudgetExceeded, "Max input exceeds 512 MiB"));
    }
    let o = CompoundFile::open_with_limit(bytes.to_vec(), LIMIT as u64).map_err(|e| bad(format!("compound file: {e}")))?;
    let class_bytes = o.read_stream("ClassDirectory3").map_err(|_| unsupported("ClassDirectory3 stream required"))?;
    let scene_bytes = o.read_stream("Scene").map_err(|_| unsupported("Scene stream required"))?;
    drop(o);
    let mut classes = Vec::new();
    for c in fields(Slice(&class_bytes))? {
        if c.tag != 0x2040 || !c.container {
            return Err(unsupported("unknown ClassDirectory3 entry"));
        }
        let f = fields(Slice(c.data))?;
        let b = field(&f, 0x2060).filter(|x| x.len() == 16).ok_or_else(|| bad("invalid ClassDirectory3 identity"))?;
        classes.push([word(&b[4..8]), word(&b[8..12]), word(&b[12..])]);
    }
    let mut scene = Slice(&scene_bytes);
    let top = scene.next()?;
    if !top.container || !(0x2000..=0x202f).contains(&top.tag) || !scene.0.is_empty() {
        return Err(unsupported("unknown Max Scene root layout"));
    }
    let mut records = Vec::new();
    for c in fields(Slice(top.data))? {
        let class = classes.get(c.tag as usize).copied().unwrap_or([0; 3]);
        records.push(Record { tag: c.tag, class, f: if c.container { fields(Slice(c.data))? } else { Vec::new() } });
    }
    let mut warnings = Vec::new();
    let mut mesh = Vec::new();
    let mut nodes = Vec::new();
    for (i, r) in records.iter().enumerate() {
        if matches!(r.class, EDIT_MESH | EDIT_POLY) {
            let result = geometry(r, i);
            match result {
                Ok(g) if !g.faces.is_empty() => mesh.push(g),
                Ok(_) => {}
                Err(e) if mode == BuildMode::Soft => warnings.push(format!("Max mesh {i}: {}", e.message)),
                Err(e) => return Err(e.at_index(i as i64)),
            }
        }
        if r.class != NODE {
            continue;
        }
        let refs = r.refs();
        let fallback = r.seq();
        let body = refs.get(&1).copied().or_else(|| fallback.get(1).copied());
        let direct = body.and_then(|j| records.get(j)).is_some_and(|r| matches!(r.class, EDIT_POLY | EDIT_MESH));
        let base = if direct {
            body
        }
        else if let Some(body) = body {
            // DerivedObject stores its base reference last. Require the derived object class so an arbitrary editor node cannot contribute geometry.
            derived_mesh(&records, body)
        }
        else {
            None
        };
        let prs = refs.get(&0).copied().or_else(|| fallback.first().copied()).and_then(|j| transform(&records, j));
        let parent =
            field(&r.f, 0x960).and_then(one).map(|x| x as usize).filter(|&x| x != i && records.get(x).is_some_and(|r| r.class == NODE));
        let name = field(&r.f, 0x962).map(text).unwrap_or_default();
        let offset = (
            field(&r.f, 0x96a).and_then(floats).unwrap_or([0.; 3]),
            field(&r.f, 0x96b).and_then(floats).unwrap_or([0., 0., 0., 1.]),
            field(&r.f, 0x96c).and_then(floats).unwrap_or([1.; 3]),
        );
        let wire_color = field(&r.f, 0x974).and_then(|a| a.get(..3)?.try_into().ok());
        nodes.push(MaxNode { index: i, name, parent, mesh: base, base_only: base.is_some() && !direct, trs: prs, offset, wire_color });
    }
    if mesh.is_empty() {
        return Err(unsupported(format!(
            "no supported Editable Mesh or Poly records; {}",
            warnings.iter().take(2).cloned().collect::<Vec<_>>().join("; ")
        )));
    }
    Ok(MaxScene { version_tag: top.tag, meshes: mesh, nodes, warnings })
}
fn derived_mesh(rs: &[Record<'_>], mut j: usize) -> Option<usize> {
    for _ in 0..32 {
        let r = rs.get(j)?;
        if matches!(r.class, EDIT_MESH | EDIT_POLY) {
            return Some(j);
        }
        if r.tag != 0x2032 || r.class != [0; 3] {
            return None;
        }
        j = *r.seq().last()?;
    }
    None
}
fn transform(records: &[Record<'_>], j: usize) -> Option<[[f32; 3]; 3]> {
    let r = records.get(j)?;
    if r.class != PRS {
        return None;
    }
    let seq = r.seq();
    let refs = r.refs();
    let at = |i: usize| records.get(seq.get(i).copied().or_else(|| refs.get(&(i as u32)).copied())?);
    let vector = |r: &Record<'_>, class: Class| {
        if r.class != class || (class == EULER_XYZ && field(&r.f, 0x1003).and_then(one).unwrap_or(0) != 0) {
            return None;
        }
        let a = r.seq();
        let mut out = [0.; 3];
        for i in 0..3 {
            let v = records.get(*a.get(i)?)?;
            if v.class != BEZIER_FLOAT {
                return None;
            }
            out[i] = if let Some(data) = field(&v.f, 0x2501) {
                floats::<1>(data)?[0]
            }
            else {
                let chunks = fields(Slice(field(&v.f, 0x7127)?)).ok()?;
                floats::<1>(field(&chunks, 0x2501)?)?[0]
            };
        }
        Some(out)
    };
    let scale = at(2)?;
    if scale.class == [0x118f7c01, 0xfeee238b, 0x900d] {
        return Some([vector(at(0)?, POS_XYZ)?, vector(at(1)?, EULER_XYZ)?, vector(scale, scale.class)?]);
    }
    if scale.class != BEZIER_SCALE {
        return None;
    }
    let b = field(&scale.f, 0x2505)?;
    let f = floats::<7>(b)?;
    if f[3..6].iter().any(|x| x.abs() > 0.00001) {
        return None;
    }
    Some([vector(at(0)?, POS_XYZ)?, vector(at(1)?, EULER_XYZ)?, [f[0], f[1], f[2]]])
}
fn geometry(r: &Record<'_>, index: usize) -> Result<MaxMesh, AssetError> {
    let g = fields(Slice(field(&r.f, 0x8fe).ok_or_else(|| bad("missing mesh data chunk"))?))?;
    let poly = r.class == EDIT_POLY;
    let mut vp = Slice(field(&g, if poly { 0x100 } else { 0x914 }).ok_or_else(|| bad("missing mesh position table"))?);
    let nv = vp.u32()? as usize;
    let positions = vp
        .array(nv, if poly { 16 } else { 12 })?
        .chunks_exact(if poly { 16 } else { 12 })
        .map(|v| floats::<3>(if poly { &v[4..] } else { v }).ok_or_else(|| bad("nonfinite mesh position")))
        .collect::<Result<Vec<_>, _>>()?;
    if !vp.0.is_empty() {
        return Err(bad("unexpected data after position table"));
    }
    let mut fp = Slice(field(&g, if poly { 0x11a } else { 0x912 }).ok_or_else(|| bad("missing mesh face table"))?);
    let nf = fp.u32()? as usize;
    if nf > fp.0.len() / 12 {
        return Err(bad("face count exceeds source bytes"));
    }
    let mut faces = Vec::new();
    let mut materials = Vec::new();
    for _ in 0..nf {
        let degree = if poly { fp.u32()? as usize } else { 3 };
        if !(3..=65536).contains(&degree) {
            return Err(bad("bad editable face degree"));
        }
        let indices = fp.array(degree, 4)?.chunks_exact(4).map(word).collect::<Vec<_>>();
        if indices.iter().any(|&p| p as usize >= nv) {
            return Err(bad("editable face vertex out of range"));
        }
        let material = if poly {
            let flags = fp.u16()?;
            if flags & !0x39 != 0 {
                return Err(unsupported(format!("unknown Editable Poly face flags {flags:#x}")));
            }
            if flags & 1 != 0 {
                fp.u32()?;
            }
            let mat = if flags & 8 != 0 { fp.u16()? } else { 0 };
            if flags & 16 != 0 {
                fp.u32()?;
            }
            fp.array(degree - 3, 8)?;
            mat
        }
        else {
            fp.u32()?;
            (fp.u32()? >> 16) as u16
        };
        faces.push(indices);
        materials.push(material);
    }
    if !fp.0.is_empty() {
        return Err(bad("unexpected data after face table"));
    }
    let uvs = read_uv(&g, poly, &faces).unwrap_or_default();
    Ok(MaxMesh { index, positions, faces, materials, uvs })
}
fn read_uv(g: &[Chunk<'_>], poly: bool, faces: &[Vec<u32>]) -> Option<Vec<Vec<[f32; 2]>>> {
    let (v, f) = if poly {
        let group = g.iter().position(|c| c.tag == 0x124 && one(c.data) == Some(1))?;
        let scope = &g[group + 1..];
        (field(scope, 0x128)?, field(scope, 0x12b)?)
    }
    else if one(field(g, 0x2398)?) == Some(1) {
        (field(g, 0x2394)?, field(g, 0x2396)?)
    }
    else {
        return None;
    };
    let mut v = Slice(v);
    let n = v.u32().ok()? as usize;
    let table = v.array(n, 12).ok()?.chunks_exact(12).map(floats::<2>).collect::<Option<Vec<_>>>()?;
    let mut f = Slice(f);
    if !poly && f.u32().ok()? as usize != faces.len() {
        return None;
    }
    let faces = faces
        .iter()
        .map(|p| {
            if poly && f.u32().ok()? as usize != p.len() {
                return None;
            }
            f.array(p.len(), 4).ok()?.chunks_exact(4).map(|v| table.get(word(v) as usize).copied()).collect()
        })
        .collect::<Option<Vec<_>>>()?;
    f.0.is_empty().then_some(faces)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn chunk(tag: u16, body: &[u8]) -> Vec<u8> {
        let mut v = tag.to_le_bytes().to_vec();
        v.extend(((6 + body.len()) as u32).to_le_bytes());
        v.extend(body);
        v
    }
    #[test]
    fn reads_a_saved_editable_triangle_and_its_material_id() {
        let mut vertices = 3u32.to_le_bytes().to_vec();
        for v in [0.0f32, 0., 0., 1., 0., 0., 0., 1., 0.] {
            vertices.extend(v.to_le_bytes());
        }
        let encoded = |last| [1u32, 0, 1, last, 0, 3 << 16].into_iter().flat_map(u32::to_le_bytes).collect::<Vec<_>>();
        let face = |last| [chunk(0x914, &vertices), chunk(0x912, &encoded(last))].concat();
        for last in [2, 3] {
            let data = face(last);
            let r = Record { tag: 0, class: EDIT_MESH, f: vec![Chunk { tag: 0x8fe, container: true, data: &data }] };
            match last {
                2 => {
                    let m = geometry(&r, 7).unwrap();
                    assert_eq!(m.faces, [vec![0, 1, 2]]);
                    assert_eq!(m.materials, [3]);
                }
                _ => assert!(geometry(&r, 7).is_err()),
            }
        }
    }
}
