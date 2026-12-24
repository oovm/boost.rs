//! `.blend` header probe, BHead directory walk and SDNA field-level extraction.
//!
//! The stage reads the 12-byte signature/version header, walks the block
//! stream generically, parses the `DNA1` SDNA directory, and extracts mesh /
//! material / texture / object fields whose names match the declared struct
//! layout. Unknown struct numbers, truncated tables, out-of-range indices and
//! trailing arrays past the payload are deterministic fatal failures; the
//! document is assembled only after every block has been validated.

use std::collections::BTreeMap;

use data_binary_asset::{
    AssetCode, AssetError, AxisFrame, BuildMode, LossEntry, LossReport, SourceMapping, UnevaluatedSection,
    normalize_uri,
};

use crate::model::{BlockClass, BlockRecord, BlendDocument, BlendMaterialRecord, BlendMeshRecord, BlendObjectRecord, BlendTextureRecord, Endian, Probe, classify};
use crate::sdna::Sdna;

const PREFIX: &str = "blend";
const MAGIC: &[u8; 7] = b"BLENDER";
const HEADER_LEN: usize = 12;

/// Per-block read context derived from the header.
struct ReadCtx {
    width: usize,
    endian: Endian,
}


/// Probe the header without walking the block stream.
pub fn probe(bytes: &[u8]) -> Result<Probe, AssetError> {
    if bytes.len() < HEADER_LEN {
        return Err(AssetError::fatal(PREFIX, AssetCode::Truncated, "source is shorter than the blend header").at_offset(0));
    }
    if &bytes[..7] != MAGIC {
        return Err(AssetError::fatal(PREFIX, AssetCode::MagicMismatch, "leading bytes are not the BLENDER signature").at_offset(0));
    }

    let psize = bytes[7].wrapping_sub(b'0');
    if psize != 1 && psize != 2 {
        return Err(AssetError::fatal(PREFIX, AssetCode::MalformedSegment, format!("unrecognized pointer-size code `{}`", bytes[7]))
            .at_offset(7));
    }
    let endian = match bytes[8] {
        b'v' => Endian::Little,
        b'V' => Endian::Big,
        other => {
            return Err(AssetError::fatal(PREFIX, AssetCode::MalformedSegment, format!("unrecognized endian code `{}`", other as char))
                .at_offset(8));
        }
    };
    let version = String::from_utf8_lossy(&bytes[9..HEADER_LEN]).into_owned();
    if !version.bytes().all(|b| b.is_ascii_digit()) {
        return Err(AssetError::fatal(PREFIX, AssetCode::MalformedSegment, "header version is not three ASCII digits").at_offset(9));
    }

    Ok(Probe {
        psize,
        endian,
        version: version.clone(),
        version_partial: true,
        header_note: format!("Blender blend {version} ({}-bit, {})", if psize == 1 { 32 } else { 64 }, endian.code()),
    })
}

fn old_addr_width(psize: u8) -> usize {
    if psize == 1 { 4 } else { 8 }
}

fn read_i32(bytes: &[u8], offset: usize, endian: Endian) -> Option<i32> {
    let raw: [u8; 4] = bytes.get(offset..offset + 4)?.try_into().ok()?;
    Some(match endian {
        Endian::Little => i32::from_le_bytes(raw),
        Endian::Big => i32::from_be_bytes(raw),
    })
}

fn read_f32(bytes: &[u8], offset: usize, endian: Endian) -> Option<f32> {
    let raw: [u8; 4] = bytes.get(offset..offset + 4)?.try_into().ok()?;
    Some(match endian {
        Endian::Little => f32::from_le_bytes(raw),
        Endian::Big => f32::from_be_bytes(raw),
    })
}

fn read_ptr(bytes: &[u8], offset: usize, width: usize, endian: Endian) -> Option<u64> {
    let raw = bytes.get(offset..offset + width)?;
    Some(match endian {
        Endian::Little if width == 8 => u64::from_le_bytes(raw.try_into().ok()?),
        Endian::Big if width == 8 => u64::from_be_bytes(raw.try_into().ok()?),
        Endian::Little => u32::from_le_bytes(raw.try_into().ok()?) as u64,
        Endian::Big => u32::from_be_bytes(raw.try_into().ok()?) as u64,
    })
}

/// Import the whole block directory from in-memory bytes.
pub fn import_blend(bytes: &[u8], mode: BuildMode) -> Result<BlendDocument, AssetError> {
    let probe = probe(bytes)?;
    let width = old_addr_width(probe.psize);
    let fixed_header = 4 + 4 + width + 4 + 4;

    let mut blocks: Vec<BlockRecord> = Vec::new();
    let mut dna_present = false;
    let mut cursor = HEADER_LEN;

    loop {
        if cursor >= bytes.len() {
            break;
        }
        if bytes.len() - cursor < 4 {
            return Err(AssetError::fatal(PREFIX, AssetCode::Truncated, "block code is truncated").at_offset(cursor as u64));
        }
        let raw_code = &bytes[cursor..cursor + 4];
        let code = String::from_utf8_lossy(raw_code).trim_matches(|c: char| c == '\0' || c.is_whitespace()).to_string();
        if code == "ENDB" {
            break;
        }
        if bytes.len() - cursor < fixed_header {
            return Err(AssetError::fatal(PREFIX, AssetCode::Truncated, "block header is truncated").at_offset(cursor as u64));
        }

        let len = read_i32(bytes, cursor + 4, probe.endian)
            .ok_or_else(|| AssetError::fatal(PREFIX, AssetCode::OffsetOutOfRange, "block length field is out of range").at_offset(cursor as u64))?;
        let address = read_ptr(bytes, cursor + 8, width, probe.endian)
            .ok_or_else(|| AssetError::fatal(PREFIX, AssetCode::OffsetOutOfRange, "block address field is out of range").at_offset(cursor as u64))?;
        let sdna_nr = read_i32(bytes, cursor + 8 + width, probe.endian)
            .ok_or_else(|| AssetError::fatal(PREFIX, AssetCode::OffsetOutOfRange, "block SDNA number field is out of range").at_offset(cursor as u64))?;
        let count = read_i32(bytes, cursor + 8 + width + 4, probe.endian)
            .ok_or_else(|| AssetError::fatal(PREFIX, AssetCode::OffsetOutOfRange, "block count field is out of range").at_offset(cursor as u64))?;

        if len < 0 {
            return Err(AssetError::fatal(PREFIX, AssetCode::MalformedSegment, format!("block `{code}` declares a negative length {len}"))
                .at_offset(cursor as u64));
        }
        let data_offset = cursor + fixed_header;
        let end = data_offset.checked_add(len as usize).ok_or_else(|| {
            AssetError::fatal(PREFIX, AssetCode::OffsetOutOfRange, "block length overflows the source snapshot").at_offset(cursor as u64)
        })?;
        if end > bytes.len() {
            return Err(AssetError::fatal(PREFIX, AssetCode::OffsetOutOfRange, format!("block `{code}` data extends past the source"))
                .at_offset(data_offset as u64)
                .with_context("declared_len", len.to_string()));
        }

        if code == "DNA1" {
            dna_present = true;
        }
        blocks.push(BlockRecord {
            index: blocks.len(),
            code: code.clone(),
            len: len as u32,
            sdna_nr,
            count,
            address,
            data_offset: data_offset as u64,
        });
        cursor = end;
    }

    let mut meshes = Vec::new();
    let mut materials = Vec::new();
    let mut textures = Vec::new();
    let mut objects = Vec::new();
    let mut soft: Vec<LossEntry> = Vec::new();

    let sdna = match blocks.iter().find(|b| b.code == "DNA1") {
        Some(dna) => {
            let payload = &bytes[dna.data_offset as usize..dna.data_offset as usize + dna.len as usize];
            Some(Sdna::parse(payload, probe.endian)?)
        }
        None => None,
    };

    if let Some(sdna) = sdna.as_ref() {
        let address_map: BTreeMap<u64, usize> = blocks
            .iter()
            .filter(|b| b.address != 0)
            .map(|b| (b.address, b.index))
            .collect();
        let ctx = ReadCtx { width, endian: probe.endian };

        for block in &blocks {
            if block.code == "DNA1" || block.code == "ENDB" {
                continue;
            }
            let payload = &bytes[block.data_offset as usize..block.data_offset as usize + block.len as usize];
            match classify(&block.code) {
                BlockClass::Mesh => meshes.push(extract_mesh(&ctx, block, payload, sdna, &address_map, &mut soft)?),
                BlockClass::Material => materials.push(extract_material(&ctx, block, payload, sdna, &address_map, &mut soft)?),
                BlockClass::Texture => textures.push(extract_texture(block, payload, sdna, &mut soft)?),
                BlockClass::Object => objects.push(extract_object(&ctx, block, payload, sdna, &address_map, &mut soft)?),
                BlockClass::Scene | BlockClass::Other => {}
            }
        }
    }

    let mut unevaluated = Vec::new();
    if sdna.is_none() {
        unevaluated.push(UnevaluatedSection {
            name: "sdna".to_string(),
            declared_count: 0,
            reason: "no DNA1 SDNA block was present; only the block directory and code classification are retained".to_string(),
        });
    }
    unevaluated.push(UnevaluatedSection {
        name: "mesh-uv-normal".to_string(),
        declared_count: meshes.len() as i64,
        reason: "UV layers, normals, tangents, sharp edges and subdivision are not evaluated in this stage".to_string(),
    });
    unevaluated.push(UnevaluatedSection {
        name: "skeleton-animation".to_string(),
        declared_count: -1,
        reason: "armature bones, skin weights, pose and animation takes are not evaluated in this static stage".to_string(),
    });
    unevaluated.push(UnevaluatedSection {
        name: "material-shading".to_string(),
        declared_count: materials.len() as i64,
        reason: "shader nodes, texture slot mixes and node trees are not evaluated in this stage".to_string(),
    });

    let losses = LossReport { soft_entries: soft, fatal_entries: Vec::new(), unevaluated, undecodable_formats: Vec::new() };

    if mode == BuildMode::Strict && !dna_present {
        return Err(AssetError::fatal(PREFIX, AssetCode::StrictRejected, "strict mode rejects a blend file without a DNA1 SDNA block"));
    }

    let mapping = SourceMapping {
        objects: objects.iter().map(|o| o.source_index).collect(),
        meshes: meshes.iter().map(|m| m.source_index).collect(),
        materials: materials.iter().map(|m| m.source_index).collect(),
        textures: textures.iter().map(|t| t.source_index).collect(),
        bones: Vec::new(),
    };

    Ok(BlendDocument {
        probe,
        blocks,
        dna_present,
        meshes,
        materials,
        textures,
        objects,
        mapping,
        axis: AxisFrame {
            source_note: "单位、坐标轴、手性与绕序存于场景/对象块；本阶段记录来源注记，不做二次换算".to_string(),
            ..AxisFrame::default()
        },
        losses,
    })
}

fn struct_size(sdna: &Sdna, def: &crate::sdna::StructDef) -> Result<usize, AssetError> {
    let mut size = 0;
    for field in &def.fields {
        size += sdna.type_size(field.type_idx)?;
    }
    Ok(size)
}

fn read_string(payload: &[u8], offset: usize, len: usize) -> String {
    let slice = payload.get(offset..offset + len).unwrap_or_default();
    let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
    String::from_utf8_lossy(&slice[..end]).into_owned()
}

fn resolve(address: u64, map: &BTreeMap<u64, usize>) -> Option<i64> {
    if address == 0 { None } else { map.get(&address).map(|&idx| idx as i64) }
}

fn extract_mesh(
    ctx: &ReadCtx,
    block: &BlockRecord,
    payload: &[u8],
    sdna: &Sdna,
    map: &BTreeMap<u64, usize>,
    soft: &mut Vec<LossEntry>,
) -> Result<BlendMeshRecord, AssetError> {
    let def = sdna.struct_def(block.sdna_nr)?;
    let struct_size = struct_size(sdna, def)?;

    let totvert = int_field(ctx, payload, sdna, def, "totvert", block.index)?;
    let totface = int_field(ctx, payload, sdna, def, "totface", block.index)?;
    let mat_ptr = ptr_field(ctx, payload, sdna, def, "mat", block.index)?;
    let material_refs: Vec<i64> = mat_ptr.and_then(|addr| resolve(addr, map)).into_iter().collect();

    let trailing = payload.get(struct_size..).ok_or_else(|| {
        AssetError::fatal(PREFIX, AssetCode::OffsetOutOfRange, "mesh trailing arrays are past the block payload")
            .at_offset(block.data_offset + struct_size as u64)
            .at_index(block.index as i64)
    })?;

    if totvert < 0 || totface < 0 {
        return Err(AssetError::fatal(PREFIX, AssetCode::MalformedSegment, "mesh declares a negative vertex/face count").at_index(block.index as i64));
    }
    let verts = read_vertices(ctx, trailing, totvert, block.index)?;
    let faces = read_faces(ctx, trailing, verts.len(), totface, block.index)?;

    let name = sdna_field_string(payload, sdna, def, "name", block.index)?;
    if material_refs.is_empty() {
        soft.push(LossEntry {
            code: AssetCode::UnknownSegment.tail().to_string(),
            message: format!("mesh block {} has no resolved material reference", block.index),
            segment: Some("mesh".to_string()),
            resource_uri: None,
            soft: true,
        });
    }

    Ok(BlendMeshRecord { source_index: block.index as i64, name, vertices: verts, faces, material_refs })
}

fn read_vertices(ctx: &ReadCtx, trailing: &[u8], totvert: i32, block: usize) -> Result<Vec<[f32; 3]>, AssetError> {
    let need = (totvert as usize).checked_mul(12).ok_or_else(|| {
        AssetError::fatal(PREFIX, AssetCode::BudgetExceeded, "vertex count overflows the trailing buffer").at_index(block as i64)
    })?;
    if trailing.len() < need {
        return Err(AssetError::fatal(PREFIX, AssetCode::OffsetOutOfRange, "vertex array extends past the block payload")
            .at_index(block as i64)
            .with_context("needed", need.to_string()));
    }
    let mut verts = Vec::with_capacity(totvert as usize);
    for i in 0..totvert as usize {
        let base = i * 12;
        let x = read_f32(trailing, base, ctx.endian).unwrap_or(0.0);
        let y = read_f32(trailing, base + 4, ctx.endian).unwrap_or(0.0);
        let z = read_f32(trailing, base + 8, ctx.endian).unwrap_or(0.0);
        verts.push([x, y, z]);
    }
    Ok(verts)
}

fn read_faces(ctx: &ReadCtx, trailing: &[u8], vertex_count: usize, totface: i32, block: usize) -> Result<Vec<Vec<i64>>, AssetError> {
    let verts_bytes = vertex_count * 12;
    let face_region = trailing.get(verts_bytes..).unwrap_or_default();
    let mut faces = Vec::with_capacity(totface as usize);
    for i in 0..totface as usize {
        let base = i * 16;
        if base + 16 > face_region.len() {
            return Err(AssetError::fatal(PREFIX, AssetCode::OffsetOutOfRange, "face array extends past the block payload")
                .at_index(block as i64)
                .with_context("face", i.to_string()));
        }
        let mut face = Vec::with_capacity(4);
        for slot in 0..4 {
            let idx = read_i32(face_region, base + slot * 4, ctx.endian).unwrap_or(-1);
            if idx < 0 || idx as usize >= vertex_count {
                return Err(AssetError::fatal(PREFIX, AssetCode::IndexOutOfRange, format!("face {i} vertex index {idx} is outside the vertex table"))
                    .at_index(block as i64)
                    .with_context("face", i.to_string()));
            }
            face.push(idx as i64);
        }
        faces.push(face);
    }
    Ok(faces)
}

fn extract_material(
    ctx: &ReadCtx,
    block: &BlockRecord,
    payload: &[u8],
    sdna: &Sdna,
    map: &BTreeMap<u64, usize>,
    soft: &mut Vec<LossEntry>,
) -> Result<BlendMaterialRecord, AssetError> {
    let def = sdna.struct_def(block.sdna_nr)?;
    let r = float_field(ctx, payload, sdna, def, "r", block.index)?;
    let g = float_field(ctx, payload, sdna, def, "g", block.index)?;
    let b = float_field(ctx, payload, sdna, def, "b", block.index)?;
    let tex_ptr = ptr_field(ctx, payload, sdna, def, "tex", block.index)?;
    let texture_refs: Vec<i64> = tex_ptr.and_then(|addr| resolve(addr, map)).into_iter().collect();
    let name = sdna_field_string(payload, sdna, def, "name", block.index)?;

    if texture_refs.is_empty() {
        soft.push(LossEntry {
            code: AssetCode::UnknownSegment.tail().to_string(),
            message: format!("material block {} has no resolved texture reference", block.index),
            segment: Some("material".to_string()),
            resource_uri: None,
            soft: true,
        });
    }
    Ok(BlendMaterialRecord { source_index: block.index as i64, name, color: Some([r, g, b]), texture_refs })
}

fn extract_texture(
    block: &BlockRecord,
    payload: &[u8],
    sdna: &Sdna,
    soft: &mut Vec<LossEntry>,
) -> Result<BlendTextureRecord, AssetError> {
    let def = sdna.struct_def(block.sdna_nr)?;
    let name = sdna_field_string(payload, sdna, def, "name", block.index)?;
    let raw_path = sdna_field_string(payload, sdna, def, "filepath", block.index)?;
    let path = match normalize_uri(PREFIX, &raw_path) {
        Ok(uri) => uri,
        Err(error) => {
            soft.push(LossEntry {
                code: error.code.tail().to_string(),
                message: error.message.clone(),
                segment: Some("texture".to_string()),
                resource_uri: Some(raw_path.clone()),
                soft: true,
            });
            raw_path
        }
    };
    Ok(BlendTextureRecord { source_index: block.index as i64, name, path })
}

fn extract_object(
    ctx: &ReadCtx,
    block: &BlockRecord,
    payload: &[u8],
    sdna: &Sdna,
    map: &BTreeMap<u64, usize>,
    _soft: &mut Vec<LossEntry>,
) -> Result<BlendObjectRecord, AssetError> {
    let def = sdna.struct_def(block.sdna_nr)?;
    let name = sdna_field_string(payload, sdna, def, "name", block.index)?;
    let loc = vec3_field(ctx, payload, sdna, def, "loc", block.index)?;
    let rot = vec3_field(ctx, payload, sdna, def, "rot", block.index)?;
    let scale = vec3_field(ctx, payload, sdna, def, "scale", block.index)?;
    let parent_ptr = ptr_field(ctx, payload, sdna, def, "parent", block.index)?;
    let data_ptr = ptr_field(ctx, payload, sdna, def, "data", block.index)?;
    let parent_ref = parent_ptr.and_then(|addr| resolve(addr, map));
    let mesh_ref = data_ptr.and_then(|addr| resolve(addr, map));
    Ok(BlendObjectRecord { source_index: block.index as i64, name, loc, rot, scale, parent_ref, mesh_ref })
}

fn field_offset(sdna: &Sdna, def: &crate::sdna::StructDef, name: &str, block: usize) -> Result<Option<usize>, AssetError> {
    match sdna.field_by_name(def, name).map_err(|error| {
        error.at_index(block as i64).with_context("field", name)
    })? {
        Some((_, offset, _)) => Ok(Some(offset)),
        None => Ok(None),
    }
}

fn int_field(ctx: &ReadCtx, payload: &[u8], sdna: &Sdna, def: &crate::sdna::StructDef, name: &str, block: usize) -> Result<i32, AssetError> {
    let Some(offset) = field_offset(sdna, def, name, block)? else {
        return Ok(0);
    };
    read_i32(payload, offset, ctx.endian).ok_or_else(|| {
        AssetError::fatal(PREFIX, AssetCode::OffsetOutOfRange, format!("integer field `{name}` is out of range")).at_index(block as i64)
    })
}

fn float_field(ctx: &ReadCtx, payload: &[u8], sdna: &Sdna, def: &crate::sdna::StructDef, name: &str, block: usize) -> Result<f32, AssetError> {
    let Some(offset) = field_offset(sdna, def, name, block)? else {
        return Ok(0.0);
    };
    read_f32(payload, offset, ctx.endian).ok_or_else(|| {
        AssetError::fatal(PREFIX, AssetCode::OffsetOutOfRange, format!("float field `{name}` is out of range")).at_index(block as i64)
    })
}

fn vec3_field(ctx: &ReadCtx, payload: &[u8], sdna: &Sdna, def: &crate::sdna::StructDef, name: &str, block: usize) -> Result<Option<[f32; 3]>, AssetError> {
    let Some(offset) = field_offset(sdna, def, name, block)? else {
        return Ok(None);
    };
    let x = read_f32(payload, offset, ctx.endian).ok_or_else(|| {
        AssetError::fatal(PREFIX, AssetCode::OffsetOutOfRange, format!("vector field `{name}` x is out of range")).at_index(block as i64)
    })?;
    let y = read_f32(payload, offset + 4, ctx.endian).ok_or_else(|| {
        AssetError::fatal(PREFIX, AssetCode::OffsetOutOfRange, format!("vector field `{name}` y is out of range")).at_index(block as i64)
    })?;
    let z = read_f32(payload, offset + 8, ctx.endian).ok_or_else(|| {
        AssetError::fatal(PREFIX, AssetCode::OffsetOutOfRange, format!("vector field `{name}` z is out of range")).at_index(block as i64)
    })?;
    Ok(Some([x, y, z]))
}

fn ptr_field(ctx: &ReadCtx, payload: &[u8], sdna: &Sdna, def: &crate::sdna::StructDef, name: &str, block: usize) -> Result<Option<u64>, AssetError> {
    let Some(offset) = field_offset(sdna, def, name, block)? else {
        return Ok(None);
    };
    read_ptr(payload, offset, ctx.width, ctx.endian).ok_or_else(|| {
        AssetError::fatal(PREFIX, AssetCode::OffsetOutOfRange, format!("pointer field `{name}` is out of range")).at_index(block as i64)
    }).map(Some)
}

fn sdna_field_string(payload: &[u8], sdna: &Sdna, def: &crate::sdna::StructDef, name: &str, block: usize) -> Result<String, AssetError> {
    let Some((_, offset, field)) = sdna.field_by_name(def, name).map_err(|error| error.at_index(block as i64))? else {
        return Ok(String::new());
    };
    let len = sdna.type_size(field.type_idx)?;
    Ok(read_string(payload, offset, len))
}
