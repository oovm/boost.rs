//! `.blend` header probe, BHead directory walk and SDNA field-level extraction.
//!
//! The stage reads the 12-byte signature/version header, walks the block
//! stream generically, parses the `DNA1` SDNA directory, and extracts mesh /
//! material / texture / object fields whose names match the declared struct
//! layout. Unknown struct numbers, truncated tables, out-of-range indices and
//! trailing arrays past the payload are deterministic fatal failures; the
//! document is assembled only after every block has been validated.

use std::collections::BTreeMap;

use data_binary_asset::{AssetCode, AssetError, AxisFrame, BuildMode, LossEntry, LossReport, SourceMapping, UnevaluatedSection};

use crate::{
    model::{BlendDocument, BlockClass, BlockRecord, Endian, Probe, classify},
    sdna::Sdna,
    snapshot::Snapshot,
};

const PREFIX: &str = "blend";
const MAGIC: &[u8; 7] = b"BLENDER";
const HEADER_LEN: usize = 12;

/// Per-block read context derived from the header.

/// Probe the header without walking the block stream.
pub fn probe(bytes: &[u8]) -> Result<Probe, AssetError> {
    if bytes.len() < HEADER_LEN {
        return Err(AssetError::fatal(PREFIX, AssetCode::Truncated, "source is shorter than the blend header").at_offset(0));
    }
    if &bytes[..7] != MAGIC {
        return Err(AssetError::fatal(PREFIX, AssetCode::MagicMismatch, "leading bytes are not the BLENDER signature").at_offset(0));
    }

    let psize = match bytes[7] {
        b'_' => 1,
        b'-' => 2,
        _ => return Err(AssetError::fatal(PREFIX, AssetCode::MalformedSegment, "invalid Blender pointer-size marker").at_offset(7)),
    };
    let endian = match bytes[8] {
        b'v' => Endian::Little,
        b'V' => Endian::Big,
        other => {
            return Err(
                AssetError::fatal(PREFIX, AssetCode::MalformedSegment, format!("unrecognized endian code `{}`", other as char)).at_offset(8)
            );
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
    const LIMIT: usize = 512 * 1024 * 1024;
    use data_compression::{CodecLimits, gzip::Gzip};
    if bytes.len() > LIMIT {
        return Err(AssetError::fatal(PREFIX, AssetCode::BudgetExceeded, "Blender input exceeds 512 MiB"));
    }
    let decoded;
    let bytes = if bytes.starts_with(&[0x1f, 0x8b]) {
        let facts = Gzip::decode(bytes, CodecLimits::new().with_max_output_bytes(LIMIT as u64))
            .map_err(|e| AssetError::fatal(PREFIX, AssetCode::MalformedSegment, format!("gzip: {e}")))?;
        if !facts.fully_consumed(bytes.len()) {
            return Err(AssetError::fatal(PREFIX, AssetCode::MalformedSegment, "gzip trailing data"));
        }
        decoded = facts.value;
        decoded.as_slice()
    }
    else if bytes.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        decoded = data_compression::zstd::decode_frames(bytes, LIMIT)
            .map_err(|e| AssetError::fatal(PREFIX, AssetCode::MalformedSegment, format!("Zstandard: {e:?}")))?;
        decoded.as_slice()
    }
    else {
        bytes
    };
    let probe = probe(bytes)?;
    let width = old_addr_width(probe.psize);
    let fixed_header = 4 + 4 + width + 4 + 4;

    let mut blocks: Vec<BlockRecord> = Vec::new();
    let mut dna_present = false;
    let mut cursor = HEADER_LEN;

    loop {
        if cursor >= bytes.len() {
            return Err(AssetError::fatal(PREFIX, AssetCode::Truncated, "missing ENDB block"));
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

        let len = read_i32(bytes, cursor + 4, probe.endian).ok_or_else(|| {
            AssetError::fatal(PREFIX, AssetCode::OffsetOutOfRange, "block length field is out of range").at_offset(cursor as u64)
        })?;
        let address = read_ptr(bytes, cursor + 8, width, probe.endian).ok_or_else(|| {
            AssetError::fatal(PREFIX, AssetCode::OffsetOutOfRange, "block address field is out of range").at_offset(cursor as u64)
        })?;
        let sdna_nr = read_i32(bytes, cursor + 8 + width, probe.endian).ok_or_else(|| {
            AssetError::fatal(PREFIX, AssetCode::OffsetOutOfRange, "block SDNA number field is out of range").at_offset(cursor as u64)
        })?;
        let count = read_i32(bytes, cursor + 8 + width + 4, probe.endian).ok_or_else(|| {
            AssetError::fatal(PREFIX, AssetCode::OffsetOutOfRange, "block count field is out of range").at_offset(cursor as u64)
        })?;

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

    let mut unit_scale = 1.0;
    if let Some(dna) = sdna.as_ref() {
        let snapshot = Snapshot {
            bytes,
            blocks: &blocks,
            dna,
            width,
            endian: probe.endian,
            addresses: blocks.iter().filter(|b| b.address != 0).map(|b| (b.address, b.index)).collect::<BTreeMap<_, _>>(),
        };
        unit_scale = snapshot.unit_scale();
        for block in &blocks {
            let result = match (&*block.code, classify(&block.code)) {
                (_, BlockClass::Mesh) => snapshot.mesh(block).map(|m| meshes.push(m)),
                (_, BlockClass::Material) => snapshot.material(block).map(|m| materials.push(m)),
                ("IM", BlockClass::Texture) => snapshot.texture(block).map(|t| textures.push(t)),
                (_, BlockClass::Object) => snapshot.object(block).map(|o| objects.push(o)),
                _ => continue,
            };
            if let Err(error) = result {
                let error = error.at_index(block.index as i64);
                if mode == BuildMode::Strict {
                    return Err(error);
                }
                soft.push(LossEntry {
                    code: error.wire_code(),
                    message: error.message,
                    segment: Some(format!("{} block {}", block.code, block.index)),
                    resource_uri: None,
                    soft: true,
                });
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
        reason: "Secondary UV layers, custom normals, tangents, sharp edges and subdivision are not evaluated".to_string(),
    });
    unevaluated.push(UnevaluatedSection {
        name: "skeleton-animation".to_string(),
        declared_count: -1,
        reason: "armature bones, skin weights, pose and animation takes are not evaluated in this static stage".to_string(),
    });
    unevaluated.push(UnevaluatedSection {
        name: "material-shading".to_string(),
        declared_count: materials.len() as i64,
        reason: "Only direct Principled Base Color image links are projected; other shader graph and legacy slots are unevaluated".to_string(),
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
        unit_scale,
        losses,
    })
}
