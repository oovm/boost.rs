//! Package expansion pipeline: archive detection, member grouping by GUID,
//! GUID ↔ pathname mapping and internal asset classification.
//!
//! The package is a container. This stage indexes the tar members and retains
//! the payload bytes; internal model geometry, skin and animation are read by
//! the existing native importer and are listed as unevaluated here.

use std::collections::BTreeMap;

use data_binary_asset::{AssetCode, AssetError, AxisFrame, BuildMode, LossEntry, LossReport, SourceMapping, UnevaluatedSection, normalize_uri};
use data_binary_tar::{TarArchive, TarEntry, TarGz, TarGzError, TarIndexError, index_tar_bytes};
use data_compression::CodecLimits;

use crate::model::{AssetKind, PackageAsset, UnityPackage};

const PREFIX: &str = "unitypackage";

/// Model extensions routed to the existing native importer.
const MODEL_EXTS: [&str; 20] = [
    "fbx", "glb", "gltf", "obj", "pmx", "pmd", "vrm", "blend", "ma", "mb", "max", "c4d", "dae", "mesh", "stl", "mqo", "vmd", "vpd", "skp",
    "3ds",
];

/// Image/texture extensions recognized by the shared image stage.
const TEXTURE_EXTS: [&str; 12] = ["png", "jpg", "jpeg", "tga", "bmp", "dds", "psd", "exr", "tiff", "tif", "gif", "webp"];

/// Probe and expand one `.unitypackage` payload.
///
/// Accepts either a gzip-compressed tar (modern `.unitypackage`) or a plain tar
/// (legacy). Returns the expanded package; any failure publishes no partial
/// document.
pub fn import_package(bytes: &[u8], mode: BuildMode) -> Result<UnityPackage, AssetError> {
    if bytes.len() > 512 * 1024 * 1024 {
        return Err(AssetError::fatal(PREFIX, AssetCode::BudgetExceeded, "package input exceeds 512 MiB"));
    }
    let (compressed, archive, tar_bytes) = decode_container(bytes)?;

    let mut groups: BTreeMap<String, Group> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    for entry in &archive.entries {
        let member = member_name(entry);
        let (guid, suffix) = split_member(&member);
        if guid.is_empty() {
            continue;
        }
        if !groups.contains_key(&guid) {
            order.push(guid.clone());
        }
        let group = groups.entry(guid.clone()).or_default();
        let payload = entry_payload(&tar_bytes, entry);
        let duplicate = match suffix.as_str() {
            "pathname" => group.pathname.is_some(),
            "asset" => group.asset.is_some(),
            "asset.meta" => group.meta.is_some(),
            _ => false,
        };
        if duplicate {
            return Err(AssetError::fatal(PREFIX, AssetCode::AmbiguousResource, format!("duplicate archive member {member}")));
        }
        match suffix.as_str() {
            "pathname" => {
                group.pathname = Some(String::from_utf8_lossy(payload).trim_matches(|c: char| c == '\0' || c.is_whitespace()).to_string())
            }
            "asset" => group.asset = Some((member.clone(), payload.to_vec())),
            "asset.meta" => group.meta = Some((member.clone(), payload.to_vec())),
            _ => group.other.push(member.clone()),
        }
    }

    let mut assets: Vec<PackageAsset> = Vec::new();
    let mut soft: Vec<LossEntry> = Vec::new();
    let mut undecodable: Vec<String> = Vec::new();
    let mut seen_pathnames: BTreeMap<String, String> = BTreeMap::new();

    for guid in &order {
        let Some(group) = groups.remove(guid)
        else {
            continue;
        };
        let Some((asset_member, asset_bytes)) = group.asset
        else {
            soft.push(LossEntry {
                code: AssetCode::UnknownSegment.tail().to_string(),
                message: format!("GUID `{guid}` has no `asset` member; orphan metadata or preview only"),
                segment: Some("package".to_string()),
                resource_uri: Some(guid.clone()),
                soft: true,
            });
            continue;
        };

        let Some(pathname_raw) = group.pathname
        else {
            soft.push(LossEntry {
                code: AssetCode::UnknownSegment.tail().to_string(),
                message: format!("GUID `{guid}` has no `pathname` member; destination path unknown"),
                segment: Some("package".to_string()),
                resource_uri: Some(guid.clone()),
                soft: true,
            });
            continue;
        };

        let pathname = match normalize_uri(PREFIX, &pathname_raw) {
            Ok(uri) => uri,
            Err(error) => {
                soft.push(LossEntry {
                    code: error.code.tail().to_string(),
                    message: error.message.clone(),
                    segment: Some("pathname".to_string()),
                    resource_uri: Some(pathname_raw.clone()),
                    soft: true,
                });
                continue;
            }
        };

        if let Some(previous) = seen_pathnames.get(&pathname) {
            soft.push(LossEntry {
                code: AssetCode::AmbiguousResource.tail().to_string(),
                message: format!("two GUIDs map to pathname `{pathname}` (`{previous}` and `{guid}`); resolve by full path"),
                segment: Some("pathname".to_string()),
                resource_uri: Some(pathname.clone()),
                soft: true,
            });
        }
        else {
            seen_pathnames.insert(pathname.clone(), guid.clone());
        }

        let (kind, format_hint) = classify(&pathname);
        let (meta_member, meta_bytes) = match group.meta {
            Some((member, bytes)) => (Some(member), Some(bytes)),
            None => (None, None),
        };

        if matches!(kind, AssetKind::Other) {
            undecodable.push(format!("{pathname}:{format_hint}"));
        }

        assets.push(PackageAsset { guid: guid.clone(), pathname, asset_member, meta_member, kind, format_hint, asset_bytes, meta_bytes });
    }

    let mut models = Vec::new();
    let mut textures = Vec::new();
    for (index, asset) in assets.iter().enumerate() {
        match asset.kind {
            AssetKind::Model => models.push(index as i64),
            AssetKind::Texture => textures.push(index as i64),
            _ => {}
        }
    }

    let losses = LossReport {
        soft_entries: soft,
        fatal_entries: Vec::new(),
        unevaluated: vec![UnevaluatedSection {
            name: "internal-model".to_string(),
            declared_count: models.len() as i64,
            reason: "the package only expands and maps GUID/pathname; model geometry, skin weights, morphs and animation are read by the existing native importer".to_string(),
        }],
        undecodable_formats: undecodable,
    };

    if mode == BuildMode::Strict && !losses.soft_entries.is_empty() {
        return Err(AssetError::fatal(PREFIX, AssetCode::StrictRejected, "strict mode rejects a package with orphan or ambiguous entries"));
    }

    let mapping = SourceMapping { objects: Vec::new(), meshes: models, materials: Vec::new(), textures, bones: Vec::new() };

    Ok(UnityPackage {
        compressed,
        member_count: archive.entries.len(),
        assets,
        mapping,
        axis: AxisFrame {
            source_note: ".unitypackage 为归档容器，不含场景轴/单位/手性/绕序；坐标系与单位由内部模型自身声明".to_string(),
            ..AxisFrame::default()
        },
        losses,
    })
}

/// Decide the internal kind and container hint from the destination pathname.
fn classify(pathname: &str) -> (AssetKind, String) {
    let ext = extension(pathname);
    if MODEL_EXTS.contains(&ext.as_str()) {
        (AssetKind::Model, ext)
    }
    else if TEXTURE_EXTS.contains(&ext.as_str()) {
        (AssetKind::Texture, ext)
    }
    else if ext == "meta" {
        (AssetKind::Meta, ext)
    }
    else {
        (AssetKind::Other, if ext.is_empty() { "unknown".to_string() } else { ext })
    }
}

/// Lower-case path extension, empty when there is none.
fn extension(pathname: &str) -> String {
    pathname.rsplit('.').next().unwrap_or_default().to_ascii_lowercase()
}

/// Split an archive member into GUID and suffix.
fn split_member(member: &str) -> (String, String) {
    let normalized = member.replace('\\', "/");
    let mut parts = normalized.split('/').filter(|part| !part.is_empty());
    let guid = parts.next().unwrap_or_default().to_string();
    let suffix = parts.collect::<Vec<_>>().join("/");
    (guid, suffix)
}

/// Read the payload bytes of one member from the tar byte space.
fn entry_payload<'a>(tar_bytes: &'a [u8], entry: &TarEntry) -> &'a [u8] {
    let start = entry.data_range.start as usize;
    let end = start.saturating_add(entry.data_range.len as usize);
    tar_bytes.get(start..end).unwrap_or_default()
}

/// Member path as UTF-8 lossy string.
fn member_name(entry: &TarEntry) -> String {
    String::from_utf8_lossy(&entry.path).into_owned()
}

/// Decode gzip or plain tar, returning the compressed flag, index and tar bytes.
fn decode_container(bytes: &[u8]) -> Result<(bool, TarArchive, Vec<u8>), AssetError> {
    if bytes.len() < 2 {
        return Err(AssetError::fatal(PREFIX, AssetCode::Truncated, "payload is shorter than any archive header").at_offset(0));
    }
    if bytes[0] == 0x1f && bytes[1] == 0x8b {
        let archive = TarGz::decode(
            "unitypackage",
            bytes,
            CodecLimits::new().with_max_input_bytes(512 * 1024 * 1024).with_max_output_bytes(512 * 1024 * 1024),
        )
        .map_err(map_targz)?;
        let tar_bytes = archive.tar_bytes().to_vec();
        Ok((true, archive.archive().clone(), tar_bytes))
    }
    else {
        let archive = index_tar_bytes("unitypackage", bytes.to_vec()).map_err(map_tar_index)?;
        Ok((false, archive, bytes.to_vec()))
    }
}

fn map_targz(error: TarGzError) -> AssetError {
    match error {
        TarGzError::Codec(_) => AssetError::fatal(PREFIX, AssetCode::MalformedSegment, "gzip envelope decode failed"),
        TarGzError::TrailingInput { bytes } => {
            AssetError::fatal(PREFIX, AssetCode::MalformedSegment, format!("{bytes} trailing bytes after the gzip member"))
        }
        TarGzError::Tar(inner) => map_tar_index(inner),
    }
}

fn map_tar_index(error: TarIndexError) -> AssetError {
    match error {
        TarIndexError::Truncated { offset } => {
            AssetError::fatal(PREFIX, AssetCode::Truncated, "tar archive ends before a declared member").at_offset(offset)
        }
        TarIndexError::MissingEndOfArchive { offset } => {
            AssetError::fatal(PREFIX, AssetCode::Truncated, "tar archive ends without an end-of-archive block").at_offset(offset)
        }
        TarIndexError::MetadataTooLarge { offset, size } => {
            AssetError::fatal(PREFIX, AssetCode::BudgetExceeded, format!("metadata member declares {size} bytes")).at_offset(offset)
        }
        TarIndexError::Budget(_) => AssetError::fatal(PREFIX, AssetCode::BudgetExceeded, "tar member budget exhausted"),
        TarIndexError::Source(message) => AssetError::fatal(PREFIX, AssetCode::MalformedSegment, message),
        other => AssetError::fatal(PREFIX, AssetCode::MagicMismatch, format!("not a recognizable tar archive: {other}")),
    }
}

#[derive(Default)]
struct Group {
    pathname: Option<String>,
    asset: Option<(String, Vec<u8>)>,
    meta: Option<(String, Vec<u8>)>,
    other: Vec<String>,
}
