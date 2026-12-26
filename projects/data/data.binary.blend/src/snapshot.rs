use std::collections::{BTreeMap, BTreeSet};

use data_binary_asset::{AssetCode, AssetError};

use crate::{
    BlendMaterialRecord, BlendMeshRecord, BlendObjectRecord, BlendTextureRecord, BlockRecord, Endian,
    sdna::{Sdna, StructDef},
};

pub(crate) struct Snapshot<'a> {
    pub bytes: &'a [u8],
    pub blocks: &'a [BlockRecord],
    pub dna: &'a Sdna,
    pub addresses: BTreeMap<u64, usize>,
    pub width: usize,
    pub endian: Endian,
}

#[derive(Clone, Copy)]
struct Row<'a> {
    data: &'a [u8],
    def: &'a StructDef,
    s: &'a Snapshot<'a>,
}

fn error(code: AssetCode, msg: impl Into<String>) -> AssetError {
    AssetError::fatal("blend", code, msg)
}

impl<'a> Row<'a> {
    fn field(self, name: &str) -> Option<(&'a [u8], u16)> {
        let (off, len, ty) = self.s.dna.layout_field(self.def, name, self.s.width)?;
        Some((self.data.get(off..off.checked_add(len)?)?, ty))
    }
    fn nested(self, name: &str) -> Option<Self> {
        let (data, ty) = self.field(name)?;
        Some(Self { data, def: self.s.dna.by_type(ty)?, ..self })
    }
    fn ptr(self, name: &str) -> Option<u64> {
        let value = self.s.ptr(self.field(name)?.0)?;
        (value != 0).then_some(value)
    }
    fn i(self, name: &str) -> Option<i32> {
        let (v, _) = self.field(name)?;
        match v.len() {
            1 => Some(v[0] as i32),
            2 => Some(self.s.i16(v)? as i32),
            4 => self.s.i32(v),
            _ => None,
        }
    }
    fn floats<const N: usize>(self, name: &str) -> Option<[f32; N]> {
        self.s.floats(self.field(name)?.0)
    }
    fn string(self, name: &str) -> Option<String> {
        let (v, _) = self.field(name)?;
        Some(String::from_utf8_lossy(v.split(|&b| b == 0).next()?).into_owned())
    }
    fn id(self) -> String {
        if let Some(name) = self.nested("id").and_then(|id| id.string("name")) {
            return name.get(2..).unwrap_or(&name).to_owned();
        }
        self.string("name").unwrap_or_default()
    }
    fn count(self, name: &str) -> Result<usize, AssetError> {
        self.i(name).unwrap_or(0).try_into().map_err(|_| error(AssetCode::MalformedSegment, format!("negative {name}")))
    }
}

impl<'a> Snapshot<'a> {
    fn i16(&self, data: &[u8]) -> Option<i16> {
        let data = data.get(..2)?.try_into().ok()?;
        Some(match self.endian {
            Endian::Little => i16::from_le_bytes(data),
            Endian::Big => i16::from_be_bytes(data),
        })
    }
    fn i32(&self, data: &[u8]) -> Option<i32> {
        let data = data.get(..4)?.try_into().ok()?;
        Some(match self.endian {
            Endian::Little => i32::from_le_bytes(data),
            Endian::Big => i32::from_be_bytes(data),
        })
    }
    fn floats<const N: usize>(&self, data: &[u8]) -> Option<[f32; N]> {
        let mut v = [0.0; N];
        for (i, x) in v.iter_mut().enumerate() {
            *x = f32::from_bits(self.i32(data.get(i * 4..)?)? as u32);
            if !x.is_finite() {
                return None;
            }
        }
        Some(v)
    }
    fn ptr(&self, data: &[u8]) -> Option<u64> {
        if self.width == 4 {
            return Some(self.i32(data)? as u32 as u64);
        }
        let data = data.get(..8)?.try_into().ok()?;
        Some(match self.endian {
            Endian::Little => u64::from_le_bytes(data),
            Endian::Big => u64::from_be_bytes(data),
        })
    }
    fn payload(&self, b: &BlockRecord) -> &'a [u8] {
        &self.bytes[b.data_offset as usize..b.data_offset as usize + b.len as usize]
    }
    fn block(&self, address: u64) -> Option<&BlockRecord> {
        self.blocks.get(*self.addresses.get(&address)?)
    }
    fn at(&self, b: &BlockRecord) -> Option<Row<'_>> {
        let def = self.dna.struct_def(b.sdna_nr).ok()?;
        let size = self.dna.type_size(def.type_idx).ok()?;
        Some(Row { data: self.payload(b).get(..size)?, def, s: self })
    }
    fn row(&self, address: u64, name: &str) -> Option<Row<'_>> {
        let row = self.at(self.block(address)?)?;
        (self.dna.type_name(row.def.type_idx)? == name).then_some(row)
    }
    fn list<'b>(&'b self, parent: Row<'b>, list: &str, kind: &'b str) -> impl Iterator<Item = (u64, Row<'b>)> + 'b {
        let mut next = parent.nested(list).and_then(|r| r.ptr("first"));
        let mut visited = BTreeSet::new();
        std::iter::from_fn(move || {
            let a = next?;
            if !visited.insert(a) {
                return None;
            }
            let row = self.row(a, kind)?;
            next = row.ptr("next");
            Some((a, row))
        })
    }
    fn array(&self, address: u64, stride: usize, count: usize) -> Result<&'a [u8], AssetError> {
        let n = stride.checked_mul(count).ok_or_else(|| error(AssetCode::BudgetExceeded, "array byte count overflows"))?;
        self.block(address)
            .and_then(|b| self.payload(b).get(..n))
            .ok_or_else(|| error(AssetCode::OffsetOutOfRange, format!("array pointer {address:#x} has fewer than {n} bytes")))
    }
    fn records(&self, address: u64, kind: &str, count: usize) -> Result<impl Iterator<Item = Row<'_>>, AssetError> {
        let def = self.dna.named(kind).ok_or_else(|| error(AssetCode::UnknownSegment, format!("SDNA lacks {kind}")))?;
        let stride = self.dna.type_size(def.type_idx)?;
        if stride == 0 {
            return Err(error(AssetCode::MalformedSegment, "zero struct size"));
        }
        Ok(self.array(address, stride, count)?.chunks_exact(stride).map(move |data| Row { data, def, s: self }))
    }
    fn slots(&self, row: Row<'_>) -> Result<Vec<i64>, AssetError> {
        let n = row.count("totcol")?;
        if n == 0 {
            return Ok(Vec::new());
        }
        let Some(a) = row.ptr("mat")
        else {
            return Ok(vec![-1; n.min(65536)]);
        };
        Ok(self
            .array(a, self.width, n)?
            .chunks_exact(self.width)
            .map(|b| self.ptr(b).and_then(|a| self.block(a)).filter(|b| b.code == "MA").map_or(-1, |b| b.index as i64))
            .collect())
    }
    fn layer(&self, row: Row<'_>, domain: &str, select: impl Fn(&str, i32) -> bool) -> Option<(u64, i32)> {
        let custom = row.nested(domain)?;
        let mut layers = self.records(custom.ptr("layers")?, "CustomDataLayer", custom.count("totlayer").ok()?).ok()?;
        layers.find_map(|r| {
            let t = r.i("type")?;
            if !select(&r.string("name")?, t) {
                return None;
            }
            Some((r.ptr("data")?, t))
        })
    }
    fn required_row(&self, b: &BlockRecord, kind: &str) -> Result<Row<'_>, AssetError> {
        self.row(b.address, kind).ok_or_else(|| error(AssetCode::MalformedSegment, format!("invalid {kind} block {}", b.index)))
    }
    pub fn mesh(&self, b: &BlockRecord) -> Result<BlendMeshRecord, AssetError> {
        let row = self.required_row(b, "Mesh")?;
        let nv = row.count("totvert")?;
        let nf = row.count("totpoly")?;
        let nc = row.count("totloop")?;
        let mut mesh = BlendMeshRecord {
            source_index: b.index as i64,
            name: row.id(),
            vertices: Vec::new(),
            faces: Vec::new(),
            material_refs: self.slots(row)?,
            slots: Vec::new(),
            uvs: Vec::new(),
        };
        if nv == 0 {
            return Ok(mesh);
        }
        let invalid = || error(AssetCode::MalformedSegment, format!("mesh {} has invalid coordinates or face ranges", b.index));
        mesh.vertices = if let Some((p, _)) = self.layer(row, "vdata", |n, t| n == "position" && t == 48) {
            self.array(p, 12, nv)?.chunks_exact(12).map(|v| self.floats(v).ok_or_else(invalid)).collect::<Result<_, _>>()?
        }
        else if let Some(p) = row.ptr("mvert").or_else(|| self.layer(row, "vdata", |_, t| t == 0).map(|p| p.0)) {
            self.records(p, "MVert", nv)?.map(|r| r.floats("co").ok_or_else(invalid)).collect::<Result<_, _>>()?
        }
        else {
            return Err(error(AssetCode::UnknownSegment, format!("mesh {} has no supported position array", b.index)));
        };
        let corners: Vec<i32> = if nc == 0 {
            Vec::new()
        }
        else if let Some((p, _)) = self.layer(row, "ldata", |n, t| n == ".corner_vert" && t == 11) {
            self.array(p, 4, nc)?.chunks_exact(4).map(|v| self.i32(v).unwrap_or(-1)).collect()
        }
        else if let Some(p) = row.ptr("mloop").or_else(|| self.layer(row, "ldata", |_, t| t == 26).map(|p| p.0)) {
            self.records(p, "MLoop", nc)?.map(|r| r.i("v").unwrap_or(-1)).collect()
        }
        else {
            return Err(error(AssetCode::UnknownSegment, format!("mesh {} has no supported corner array", b.index)));
        };
        let uv = if let Some(p) = row.ptr("mloopuv").or_else(|| self.layer(row, "ldata", |_, t| t == 16).map(|p| p.0)) {
            self.records(p, "MLoopUV", nc)?.map(|r| r.floats("uv").ok_or_else(invalid)).collect::<Result<Vec<_>, _>>()?
        }
        else if let Some((p, _)) = self.layer(row, "ldata", |name, t| t == 49 && !name.starts_with('.')) {
            self.array(p, 8, nc)?.chunks_exact(8).map(|v| self.floats(v).ok_or_else(invalid)).collect::<Result<Vec<_>, _>>()?
        }
        else {
            Vec::new()
        };
        let mut append = |indices: &[i32], slot: i32, tex: &[[f32; 2]]| -> Result<(), AssetError> {
            if indices.len() < 3 || indices.iter().any(|&i| i < 0 || i as usize >= nv) {
                return Err(error(AssetCode::IndexOutOfRange, format!("mesh {} has invalid polygon vertex indices", b.index)));
            }
            mesh.faces.push(indices.iter().map(|&i| i as i64).collect());
            mesh.slots.push(slot.max(0) as usize);
            mesh.uvs.push(tex.to_vec());
            Ok(())
        };
        let mut region = |start: i32, end: i32, slot: i32| -> Result<(), AssetError> {
            let range = usize::try_from(start).map_err(|_| invalid())?..usize::try_from(end).map_err(|_| invalid())?;
            append(corners.get(range.clone()).ok_or_else(invalid)?, slot, uv.get(range).unwrap_or_default())
        };
        if nf == 0 {
            let old = row.count("totface")?;
            if let Some(p) = row.ptr("mface") {
                for f in self.records(p, "MFace", old)? {
                    let v = [f.i("v1").unwrap_or(-1), f.i("v2").unwrap_or(-1), f.i("v3").unwrap_or(-1), f.i("v4").unwrap_or(0)];
                    append(&v[..if v[3] == 0 { 3 } else { 4 }], f.i("mat_nr").unwrap_or(0), &[])?;
                }
            }
        }
        else if let Some(p) = row.ptr("poly_offset_indices").or_else(|| row.ptr("face_offset_indices")) {
            let ids = self.array(p, 4, nf.checked_add(1).ok_or_else(invalid)?)?;
            let mats = self.layer(row, "pdata", |n, t| n == "material_index" && t == 11).map(|(p, _)| self.array(p, 4, nf)).transpose()?;
            if self.i32(ids) != Some(0) || self.i32(&ids[nf * 4..]) != Some(nc as i32) {
                return Err(invalid());
            }
            for i in 0..nf {
                region(
                    self.i32(&ids[i * 4..]).unwrap_or(-1),
                    self.i32(&ids[(i + 1) * 4..]).unwrap_or(-1),
                    mats.and_then(|a| self.i32(&a[i * 4..])).unwrap_or(0),
                )?;
            }
        }
        else if let Some(p) = row.ptr("mpoly").or_else(|| self.layer(row, "pdata", |_, t| t == 25).map(|p| p.0)) {
            let mut cursor = 0;
            for poly in self.records(p, "MPoly", nf)? {
                let start = poly.i("loopstart").ok_or_else(invalid)?;
                let end = start.checked_add(poly.i("totloop").ok_or_else(invalid)?).ok_or_else(invalid)?;
                if start != cursor {
                    return Err(invalid());
                }
                region(start, end, poly.i("mat_nr").unwrap_or(0))?;
                cursor = end;
            }
            if cursor != nc as i32 {
                return Err(invalid());
            }
        }
        else {
            return Err(error(AssetCode::UnknownSegment, format!("mesh {} has no supported polygon array", b.index)));
        }
        Ok(mesh)
    }
    pub fn object(&self, b: &BlockRecord) -> Result<BlendObjectRecord, AssetError> {
        let r = self.required_row(b, "Object")?;
        let mat = self.slots(r)?;
        let bits = r.ptr("matbits").map(|p| self.array(p, 1, mat.len())).transpose()?;
        let mode = r.i("rotmode").unwrap_or(1) as i16;
        let alt = if mode < 0 {
            let [x, y, z] = r.floats("rotAxis").unwrap_or([0., 1., 0.]);
            [x, y, z, r.floats::<1>("rotAngle").unwrap_or([0.])[0]]
        }
        else {
            r.floats("quat").unwrap_or([1., 0., 0., 0.])
        };
        Ok(BlendObjectRecord {
            source_index: b.index as i64,
            name: r.id(),
            loc: r.floats("loc"),
            rot: r.floats("rot"),
            scale: r.floats("scale").or_else(|| r.floats("size")),
            parent_ref: r.ptr("parent").and_then(|p| self.block(p)).filter(|b| b.code == "OB").map(|b| b.index as i64),
            mesh_ref: r.ptr("data").and_then(|p| self.block(p)).filter(|b| b.code == "ME").map(|b| b.index as i64),
            world: r.floats("object_to_world").or_else(|| r.floats("obmat")).filter(|m: &[f32; 16]| m[15] == 1.0),
            parent_inverse: r.floats("parentinv").filter(|m: &[f32; 16]| m[15] == 1.0),
            rotmode: mode,
            alternate_rotation: alt,
            materials: mat.into_iter().enumerate().map(|(i, m)| if bits.is_some_and(|v| v[i] != 0) { m } else { -1 }).collect(),
            hidden: r.i("restrictflag").unwrap_or(0) & 4 != 0,
        })
    }
    pub fn material(&self, b: &BlockRecord) -> Result<BlendMaterialRecord, AssetError> {
        let r = self.required_row(b, "Material")?;
        let mut color = Some(["r", "g", "b"].map(|n| r.floats::<1>(n).unwrap_or([0.8])[0]));
        let mut texture_refs = Vec::new();
        if let Some(tree) = r.ptr("nodetree").and_then(|a| self.row(a, "bNodeTree")) {
            for (target, node) in
                self.list(tree, "nodes", "bNode").filter(|(_, n)| n.string("idname").as_deref() == Some("ShaderNodeBsdfPrincipled"))
            {
                if let Some((socket, s)) =
                    self.list(node, "inputs", "bNodeSocket").find(|(_, n)| n.string("identifier").as_deref() == Some("Base Color"))
                {
                    if let Some(value) =
                        s.ptr("default_value").and_then(|p| self.row(p, "bNodeSocketValueRGBA")).and_then(|v| v.floats::<4>("value"))
                    {
                        color = Some([value[0], value[1], value[2]]);
                    }
                    for (_, l) in self.list(tree, "links", "bNodeLink") {
                        if l.ptr("tonode") == Some(target) && l.ptr("tosock") == Some(socket) {
                            if let Some(im) = l
                                .ptr("fromnode")
                                .and_then(|p| self.row(p, "bNode"))
                                .filter(|n| n.string("idname").as_deref() == Some("ShaderNodeTexImage"))
                                .and_then(|n| n.ptr("id"))
                                .and_then(|p| self.block(p))
                                .filter(|b| b.code == "IM")
                            {
                                texture_refs.push(im.index as i64);
                            }
                        }
                    }
                }
            }
        }
        texture_refs.sort_unstable();
        texture_refs.dedup();
        Ok(BlendMaterialRecord { source_index: b.index as i64, name: r.id(), color, texture_refs })
    }
    pub fn texture(&self, b: &BlockRecord) -> Result<BlendTextureRecord, AssetError> {
        let r = self.required_row(b, "Image")?;
        let path = r.string("filepath").or_else(|| r.string("name")).unwrap_or_default();
        let packed = r
            .ptr("packedfile")
            .or_else(|| self.list(r, "packedfiles", "ImagePackedFile").next().and_then(|(_, v)| v.ptr("packedfile")))
            .and_then(|p| self.row(p, "PackedFile"))
            .map(|v| {
                let n = v.count("size")?;
                Ok::<_, AssetError>(self.array(v.ptr("data").unwrap_or(0), 1, n)?.to_vec())
            })
            .transpose()?;
        Ok(BlendTextureRecord { source_index: b.index as i64, name: r.id(), path, packed })
    }
    pub fn unit_scale(&self) -> f32 {
        self.blocks
            .iter()
            .find(|b| b.code == "SC")
            .and_then(|b| self.at(b))
            .and_then(|r| r.nested("unit"))
            .and_then(|r| r.floats::<1>("scale_length"))
            .map(|v| v[0])
            .filter(|&v| v > 0.)
            .unwrap_or(1.)
    }
}
