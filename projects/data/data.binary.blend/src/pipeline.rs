//! `.blend` header probe and BHead block directory walk.
//!
//! The stage reads the 12-byte signature/version header, then walks the block
//! stream generically: code, declared length, SDNA number, element count and
//! data offset are bounds-checked and retained. Field-level interpretation that
//! needs the SDNA type layout is deferred and listed in the loss report.

use data_binary_asset::{AssetCode, AssetError, AxisFrame, BuildMode, LossReport, SourceMapping, UnevaluatedSection};

use crate::model::{BlockClass, BlockRecord, BlendDocument, Endian, Probe, classify};

const PREFIX: &str = "blend";
const MAGIC: &[u8; 7] = b"BLENDER";
const HEADER_LEN: usize = 12;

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
        let sdna_nr = read_i32(bytes, cursor + 4 + 4 + width, probe.endian)
            .ok_or_else(|| AssetError::fatal(PREFIX, AssetCode::OffsetOutOfRange, "block SDNA number field is out of range").at_offset(cursor as u64))?;
        let count = read_i32(bytes, cursor + 4 + 4 + width + 4, probe.endian)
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
        blocks.push(BlockRecord { index: blocks.len(), code: code.clone(), len: len as u32, sdna_nr, count, data_offset: data_offset as u64 });
        cursor = end;
    }

    let mut meshes = Vec::new();
    let mut materials = Vec::new();
    let mut textures = Vec::new();
    let mut objects = Vec::new();
    let mut counts: std::collections::BTreeMap<BlockClass, i64> = std::collections::BTreeMap::new();
    for block in &blocks {
        let class = classify(&block.code);
        *counts.entry(class).or_default() += 1;
        match class {
            BlockClass::Mesh => meshes.push(block.index as i64),
            BlockClass::Material => materials.push(block.index as i64),
            BlockClass::Texture => textures.push(block.index as i64),
            BlockClass::Object => objects.push(block.index as i64),
            _ => {}
        }
    }

    let unevaluated = vec![
        UnevaluatedSection {
            name: "mesh".to_string(),
            declared_count: counts.get(&BlockClass::Mesh).copied().unwrap_or(0),
            reason: "vertices, faces, UV and normal field extraction needs the SDNA type-layout interpretation; this stage registers the block directory and code only".to_string(),
        },
        UnevaluatedSection {
            name: "material".to_string(),
            declared_count: counts.get(&BlockClass::Material).copied().unwrap_or(0),
            reason: "material color factors and shading connections need SDNA field interpretation; deferred to a later stage".to_string(),
        },
        UnevaluatedSection {
            name: "texture".to_string(),
            declared_count: counts.get(&BlockClass::Texture).copied().unwrap_or(0),
            reason: "texture image paths and image blocks need SDNA field interpretation; deferred to a later stage".to_string(),
        },
        UnevaluatedSection {
            name: "object".to_string(),
            declared_count: counts.get(&BlockClass::Object).copied().unwrap_or(0),
            reason: "object transforms and parenting need SDNA field interpretation; deferred to a later stage".to_string(),
        },
        UnevaluatedSection {
            name: "skeleton-animation".to_string(),
            declared_count: -1,
            reason: "armature bones, skin weights, pose and animation takes are not evaluated in this static block-directory stage".to_string(),
        },
    ];

    let losses = LossReport {
        soft_entries: Vec::new(),
        fatal_entries: Vec::new(),
        unevaluated,
        undecodable_formats: Vec::new(),
    };

    if mode == BuildMode::Strict && !dna_present {
        return Err(AssetError::fatal(PREFIX, AssetCode::StrictRejected, "strict mode rejects a blend file without a DNA1 SDNA block"));
    }

    let mapping = SourceMapping { objects, meshes, materials, textures, bones: Vec::new() };

    Ok(BlendDocument {
        probe,
        blocks,
        dna_present,
        mapping,
        axis: AxisFrame {
            source_note: "单位、坐标轴、手性与绕序存于场景/对象块；本阶段未做字段级读取，不做任何二次换算".to_string(),
            ..AxisFrame::default()
        },
        losses,
    })
}

