//! Extracts the supported fields from Unity's text-serialized importer,
//! material and animation records. The indentation and Unity document class
//! are part of this subset; unrelated fields are never interpreted as bindings.

use std::{borrow::Cow, collections::BTreeMap};

use data_binary_asset::{AssetCode, AssetError};

fn bad(message: impl Into<String>) -> AssetError {
    AssetError::fatal("unitypackage", AssetCode::MalformedSegment, message.into())
}

fn text(bytes: &[u8]) -> Result<&str, AssetError> {
    Ok(std::str::from_utf8(bytes).map_err(|_| bad("Unity text record is not UTF-8"))?.trim_start_matches('\u{feff}'))
}

fn scalar(s: &str) -> Result<Cow<'_, str>, AssetError> {
    if let Some(s) = s.strip_prefix('\'') {
        let end = s.strip_suffix('\'').ok_or_else(|| bad("unclosed Unity quoted scalar"))?;
        return Ok(Cow::Owned(end.replace("''", "'")));
    }
    let Some(s) = s.strip_prefix('"')
    else {
        return Ok(Cow::Borrowed(s));
    };
    let s = s.strip_suffix('"').ok_or_else(|| bad("unclosed Unity quoted scalar"))?;
    if !s.contains('\\') {
        return Ok(Cow::Borrowed(s));
    }
    let mut result = String::new();
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            result.push(ch);
            continue;
        }
        let ch = match chars.next() {
            Some('"') => '"',
            Some('\\') => '\\',
            Some('/') => '/',
            Some('n') => '\n',
            Some('r') => '\r',
            Some('t') => '\t',
            Some(kind @ ('x' | 'u' | 'U')) => {
                let length = match kind {
                    'x' => 2,
                    'u' => 4,
                    _ => 8,
                };
                let mut code = 0;
                for _ in 0..length {
                    code = code * 16 + chars.next().and_then(|c| c.to_digit(16)).ok_or_else(|| bad("invalid Unity Unicode escape"))?;
                }
                char::from_u32(code).ok_or_else(|| bad("invalid Unity Unicode scalar"))?
            }
            _ => return Err(bad("unsupported Unity scalar escape")),
        };
        result.push(ch);
    }
    Ok(Cow::Owned(result))
}

fn block<'a>(source: &'a str, key: &str, indent: usize) -> Option<&'a str> {
    let mut offset = 0;
    let mut start = None;
    for line in source.split_inclusive('\n') {
        let body = line.trim();
        let level = line.len() - line.trim_start_matches(' ').len();
        if start.is_none() {
            if level == indent && body.strip_prefix(key).is_some_and(|rest| rest.trim().is_empty()) {
                start = Some(offset + line.len());
            }
        }
        else if !body.is_empty() && (level < indent || level == indent && !body.starts_with("- ")) {
            return start.map(|start| &source[start..offset]);
        }
        offset += line.len();
    }
    start.map(|start| &source[start..])
}

fn field<'a>(source: &'a str, key: &str, indent: usize) -> Option<&'a str> {
    source.lines().find_map(|line| {
        let s = line.trim_start_matches(' ');
        (line.len() - s.len() == indent).then_some(s)?.strip_prefix(key).map(str::trim)
    })
}

fn entries<'a>(source: &'a str, prefix: &str) -> Vec<&'a str> {
    let mut offsets = Vec::new();
    let mut offset = 0;
    for line in source.split_inclusive('\n') {
        if line.starts_with(prefix) {
            offsets.push(offset + prefix.len());
        }
        offset += line.len();
    }
    offsets
        .iter()
        .enumerate()
        .map(|(i, &start)| {
            let end = offsets.get(i + 1).map_or(source.len(), |next| next - prefix.len());
            &source[start..end]
        })
        .collect()
}

fn record<'a>(bytes: &'a [u8], class: &str, name: &str) -> Result<&'a str, AssetError> {
    let src = text(bytes)?;
    let mut docs = src.split("\n--- ");
    let _ = docs.next();
    let body = docs.next().ok_or_else(|| bad(format!("expected Unity {name} document")))?;
    let (tag, body) = body.split_once('\n').ok_or_else(|| bad("missing Unity document body"))?;
    if !tag.starts_with(class) || body.lines().next() != Some(name) || docs.next().is_some() {
        return Err(bad(format!("expected one Unity {name} document")));
    }
    Ok(body)
}

fn values(s: &str) -> impl Iterator<Item = (&str, &str)> {
    s.strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
        .unwrap_or_default()
        .split(',')
        .filter_map(|pair| pair.split_once(':'))
        .map(|(k, v)| (k.trim(), v.trim()))
}

fn guid(s: &str) -> Result<Option<&str>, AssetError> {
    let file_id = values(s).find_map(|(key, value)| (key == "fileID").then_some(value));
    match file_id.and_then(|value| value.parse::<i64>().ok()) {
        Some(0) if values(s).all(|(key, _)| key != "guid") => return Ok(None),
        Some(n) if n != 0 => {}
        _ => return Err(bad("invalid Unity asset fileID")),
    }
    let value = values(s).find_map(|(key, value)| (key == "guid").then_some(value));
    value
        .filter(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(Some)
        .ok_or_else(|| bad("invalid or absent Unity asset GUID"))
}

/// Direct SkinnedMeshRenderer on an expanded (non-nested) prefab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrefabRenderer<'a> {
    /// Serialized GameObject name.
    pub object: Cow<'a, str>,
    /// GUID of the renderer's model asset.
    pub model_guid: &'a str,
    /// Mesh local identifier in that asset.
    pub mesh_id: i64,
    /// Ordered renderer submesh material references, including explicit nulls.
    pub materials: Vec<Option<&'a str>>,
}

fn reference_id(s: &str) -> Result<i64, AssetError> {
    values(s)
        .find_map(|(key, value)| (key == "fileID").then_some(value))
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| bad("invalid Unity reference fileID"))
}

/// Reads direct renderer bindings without interpreting prefab transforms or scripts.
/// Nested/stripped prefab objects are refused to avoid reading a partial override table.
pub fn prefab_renderers(bytes: &[u8]) -> Result<Vec<PrefabRenderer<'_>>, AssetError> {
    let mut objects = BTreeMap::new();
    let mut renderers = Vec::new();
    for doc in text(bytes)?.split("\n--- ").skip(1) {
        let (tag, body) = doc.split_once('\n').ok_or_else(|| bad("missing prefab object body"))?;
        let tag = tag.trim_end();
        if tag.ends_with(" stripped") || tag.starts_with("!u!1001 ") {
            return Err(bad("nested or stripped prefab instances are not supported"));
        }
        if let Some(id) = tag.strip_prefix("!u!1 &") {
            let id = id.parse::<i64>().map_err(|_| bad("invalid prefab GameObject fileID"))?;
            let name = scalar(field(body, "m_Name:", 2).ok_or_else(|| bad("prefab GameObject has no name"))?)?;
            if objects.insert(id, name).is_some() {
                return Err(bad("duplicate prefab GameObject fileID"));
            }
        }
        else if tag.starts_with("!u!137 &") {
            let own = reference_id(field(body, "m_GameObject:", 2).ok_or_else(|| bad("renderer has no GameObject"))?)?;
            let mesh = field(body, "m_Mesh:", 2).ok_or_else(|| bad("renderer has no mesh"))?;
            let model_guid = guid(mesh)?.ok_or_else(|| bad("renderer has no external mesh"))?;
            let mesh_id = reference_id(mesh)?;
            let list = block(body, "m_Materials:", 2).ok_or_else(|| bad("renderer has no ordered material table"))?;
            let materials: Vec<_> = list.lines().filter_map(|s| s.strip_prefix("  - ")).map(guid).collect::<Result<_, _>>()?;
            renderers.push((own, model_guid, mesh_id, materials));
        }
        else if tag.starts_with("!u!23 &") {
            return Err(bad("MeshRenderer/MeshFilter prefab bindings are not supported"));
        }
    }
    let mut seen_objects = BTreeMap::new();
    let result: Vec<_> = renderers
        .into_iter()
        .map(|(own, model_guid, mesh_id, materials)| {
            let object = objects.get(&own).ok_or_else(|| bad("renderer references an absent prefab GameObject"))?;
            if seen_objects.insert(own, ()).is_some() {
                return Err(bad("GameObject contains more than one SkinnedMeshRenderer"));
            }
            Ok(PrefabRenderer { object: object.clone(), model_guid, mesh_id, materials })
        })
        .collect::<Result<_, _>>()?;
    if result.is_empty() {
        return Err(bad("prefab contains no supported SkinnedMeshRenderer"));
    }
    Ok(result)
}

/// One exact FBX material name to external Unity material GUID mapping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaterialRemap<'a> {
    /// FBX source material name, as serialized by ModelImporter.
    pub source: &'a str,
    /// External material asset identity.
    pub guid: &'a str,
}

/// Reads material entries from the top-level ModelImporter external objects.
pub fn material_remaps(bytes: &[u8]) -> Result<Vec<MaterialRemap<'_>>, AssetError> {
    let src = text(bytes)?;
    let Some(model) = block(src, "ModelImporter:", 0)
    else {
        return Ok(Vec::new());
    };
    let Some(entries) = block(model, "externalObjects:", 2)
    else {
        return Ok(Vec::new());
    };
    let mut result = Vec::new();
    for entry in self::entries(entries, "  - first:") {
        if field(entry, "type:", 6) != Some("UnityEngine:Material") {
            continue;
        }
        let source = field(entry, "name:", 6).filter(|s| !s.is_empty()).ok_or_else(|| bad("missing remapped material name"))?;
        let target = field(entry, "second:", 4).ok_or_else(|| bad("missing remapped material reference"))?;
        let guid = guid(target)?.ok_or_else(|| bad("null remapped material GUID"))?;
        if result.iter().any(|r: &MaterialRemap<'_>| r.source == source) {
            return Err(bad(format!("duplicate material remap {source}")));
        }
        result.push(MaterialRemap { source, guid });
    }
    Ok(result)
}

/// Saved material texture and its own affine UV parameters.
#[derive(Debug, Clone, PartialEq)]
pub struct MaterialTexture<'a> {
    /// Package texture GUID.
    pub guid: &'a str,
    /// UV tiling.
    pub scale: [f32; 2],
    /// UV offset.
    pub offset: [f32; 2],
}

/// Retained material fields. Shader code is never executed.
#[derive(Debug, Clone, PartialEq)]
pub struct UnityMaterial<'a> {
    /// Shader asset GUID if present.
    pub shader: Option<&'a str>,
    /// Authored RenderType override if present.
    pub render_type: Option<&'a str>,
    /// Assigned texture properties, including ones without an Open3D equivalent.
    pub textures: BTreeMap<&'a str, MaterialTexture<'a>>,
    /// Serialized float/int properties.
    pub numbers: BTreeMap<&'a str, f32>,
    /// Serialized color properties, in source encoding.
    pub colors: BTreeMap<&'a str, [f32; 4]>,
}

fn vector<const N: usize>(value: &str, keys: [&str; N]) -> Result<[f32; N], AssetError> {
    let mut result = [0.0; N];
    for (i, name) in keys.into_iter().enumerate() {
        result[i] = values(value)
            .find_map(|(k, v)| (k == name).then_some(v))
            .and_then(|v| v.parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .ok_or_else(|| bad(format!("invalid material component {name}")))?;
    }
    Ok(result)
}

/// Reads the supported Unity Material document fields.
pub fn material(bytes: &[u8]) -> Result<UnityMaterial<'_>, AssetError> {
    let source = record(bytes, "!u!21 &", "Material:")?;
    let shader = field(source, "m_Shader:", 2).map(guid).transpose()?.flatten();
    let render_type = block(source, "stringTagMap:", 2).and_then(|block| field(block, "RenderType:", 4));
    let mut output = UnityMaterial { shader, render_type, textures: BTreeMap::new(), numbers: BTreeMap::new(), colors: BTreeMap::new() };
    let Some(saved) = block(source, "m_SavedProperties:", 2)
    else {
        return Ok(output);
    };
    if let Some(tex) = block(saved, "m_TexEnvs:", 4) {
        for entry in entries(tex, "    - ") {
            let key = entry.lines().next().and_then(|s| s.trim().strip_suffix(':')).ok_or_else(|| bad("invalid material texture property"))?;
            let reference = field(entry, "m_Texture:", 8).ok_or_else(|| bad("missing material texture reference"))?;
            let Some(guid) = guid(reference)?
            else {
                continue;
            };
            let scale = field(entry, "m_Scale:", 8).map(|v| vector(v, ["x", "y"])).transpose()?.unwrap_or([1.0; 2]);
            let offset = field(entry, "m_Offset:", 8).map(|v| vector(v, ["x", "y"])).transpose()?.unwrap_or([0.0; 2]);
            if output.textures.insert(key, MaterialTexture { guid, scale, offset }).is_some() {
                return Err(bad(format!("duplicate material texture {key}")));
            }
        }
    }
    for section in ["m_Floats:", "m_Ints:", "m_Colors:"] {
        let Some(entries) = block(saved, section, 4)
        else {
            continue;
        };
        for entry in entries.lines().filter_map(|s| s.strip_prefix("    - ")) {
            let (key, value) = entry.split_once(':').ok_or_else(|| bad("invalid material property"))?;
            let duplicate = if section == "m_Colors:" {
                output.colors.insert(key, vector(value.trim(), ["r", "g", "b", "a"])?).is_some()
            }
            else {
                let parsed =
                    value.trim().parse::<f32>().ok().filter(|v| v.is_finite()).ok_or_else(|| bad(format!("invalid material number {key}")))?;
                output.numbers.insert(key, parsed).is_some()
            };
            if duplicate {
                return Err(bad(format!("duplicate material property {key}")));
            }
        }
    }
    Ok(output)
}

/// A Unity single-sample blend shape binding.
#[derive(Debug, Clone, PartialEq)]
pub struct PoseBinding<'a> {
    /// Path relative to the Animator root.
    pub path: Cow<'a, str>,
    /// Exact source blend shape name.
    pub morph: Cow<'a, str>,
    /// Source weight as a percentage.
    pub percent: f32,
}

/// A zero-duration facial pose exported as an AnimationClip.
#[derive(Debug, Clone, PartialEq)]
pub struct FacialPose<'a> {
    /// Serialized clip name.
    pub name: Cow<'a, str>,
    /// Artist's exact shape weights, including explicit zeroes.
    pub bindings: Vec<PoseBinding<'a>>,
}

/// Reads a Unity facial pose. Returns None for other AnimationClip kinds,
/// including time-varying keys, skeletal, object, and mixed clips.
pub fn facial_pose(bytes: &[u8]) -> Result<Option<FacialPose<'_>>, AssetError> {
    let src = record(bytes, "!u!74 &", "AnimationClip:")?;
    let name = scalar(field(src, "m_Name:", 2).ok_or_else(|| bad("missing animation clip name"))?)?;
    if name.is_empty() {
        return Err(bad("empty animation clip name"));
    }
    for key in [
        "m_RotationCurves:",
        "m_CompressedRotationCurves:",
        "m_EulerCurves:",
        "m_PositionCurves:",
        "m_ScaleCurves:",
        "m_PPtrCurves:",
        "m_Events:",
    ] {
        if field(src, key, 2).is_some_and(|s| s != "[]") {
            return Ok(None);
        }
    }
    let stop = block(src, "m_AnimationClipSettings:", 2).and_then(|s| field(s, "m_StopTime:", 4));
    if stop.and_then(|x| x.parse::<f32>().ok()) != Some(0.0) {
        return Ok(None);
    }
    let Some(curves) = block(src, "m_FloatCurves:", 2)
    else {
        return Ok(None);
    };
    let mut bindings = Vec::new();
    for curve in entries(curves, "  - curve:") {
        if field(curve, "classID:", 4) != Some("137") || field(curve, "script:", 4) != Some("{fileID: 0}") {
            return Ok(None);
        }
        let attribute = scalar(field(curve, "attribute:", 4).ok_or_else(|| bad("missing animation attribute"))?)?;
        let prefix = "blendShape.";
        if !attribute.starts_with(prefix) || attribute.len() == prefix.len() {
            return Ok(None);
        }
        let morph = match attribute {
            Cow::Borrowed(v) => Cow::Borrowed(&v[prefix.len()..]),
            Cow::Owned(mut v) => {
                v.drain(..prefix.len());
                Cow::Owned(v)
            }
        };
        let path = scalar(field(curve, "path:", 4).ok_or_else(|| bad("missing blend shape path"))?)?;
        let Some(keys) = block(curve, "m_Curve:", 6)
        else {
            return Ok(None);
        };
        if keys.lines().filter(|line| line.starts_with("      - ")).count() != 1
            || field(keys, "time:", 8).and_then(|v| v.parse::<f32>().ok()) != Some(0.0)
        {
            return Ok(None);
        }
        let percent = field(keys, "value:", 8).and_then(|v| v.parse::<f32>().ok()).filter(|v| (0.0..=100.0).contains(v));
        let Some(percent) = percent
        else {
            return Ok(None);
        };
        bindings.push(PoseBinding { path, morph, percent });
    }
    Ok((!bindings.is_empty()).then_some(FacialPose { name, bindings }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn face_pose_preserves_zero_weight_and_decodes_quoted_name_in_crlf() {
        let clip = r#"%YAML 1.1
--- !u!74 &7400000
AnimationClip:
  m_Name: "Two weights"
  m_RotationCurves: []
  m_FloatCurves:
  - curve:
      m_Curve:
      - serializedVersion: 3
        time: 0
        value: 0
    attribute: "blendShape.eye_\u25C7"
    path: Body
    classID: 137
    script: {fileID: 0}
  - curve:
      m_Curve:
      - serializedVersion: 3
        time: 0
        value: 75
    attribute: lip
    path: Body
    classID: 137
    script: {fileID: 0}
  m_AnimationClipSettings:
    m_StopTime: 0
  m_Events: []
"#;
        assert!(facial_pose(clip.as_bytes()).unwrap().is_none(), "mixed clips are not partially applied");
        let clip = clip.replace("attribute: lip", "attribute: blendShape.lip").replace('\n', "\r\n");
        let pose = facial_pose(clip.as_bytes()).unwrap().unwrap();
        assert_eq!(pose.name, "Two weights");
        assert_eq!(pose.bindings[0].morph, "eye_◇");
        assert_eq!(pose.bindings[0].percent, 0.0);
        assert_eq!(pose.bindings[1].percent, 75.0);
    }
}
