//! VRM detection and sidecar import over the raw glTF JSON AST.
//!
//! The parser does not reconstruct geometry: it reads the `extensions` blocks
//! a VRM avatar carries and projects them onto the structured sidecar in
//! [`model`]. Every extension name it does not model is retained in
//! [`VrmDocument::unknown_extensions`] and surfaced in the loss report;
//! nothing is silently dropped.

use data_text_json::{JsonValueNode, parse};
use media_types::Error as MediaError;

use crate::model::{
    Collider, ColliderKind, Expression, ExpressionOverride, ExpressionOverrides, FirstPerson, HumanoidBone, LegacyMtoon, LookAt, LookAtRangeMap, LookAtRangeMaps, MtoonMaterial,
    SpringBoneGroup, VrmDocument, VrmKind,
};

const KNOWN_10_EXTENSIONS: &[&str] = &["VRM", "VRMC_materials_mtoon", "VRMC_springBone", "VRMC_vrm"];
const KNOWN_0X_EXTENSIONS: &[&str] = &[
    "VRMMeta", "VRMHumanoid", "VRMFirstPerson", "VRMBlendShape", "VRMLookAt", "VRMSpringBone",
    "VRM", "VRMMaterials",
];

fn as_object(value: &JsonValueNode) -> Option<&data_text_json::ast::JsonObject> {
    value.as_object()
}

trait NodeGet {
    fn get_field(&self, key: &str) -> Option<&JsonValueNode>;
}

impl NodeGet for JsonValueNode {
    fn get_field(&self, key: &str) -> Option<&JsonValueNode> {
        self.get(key)
    }
}

impl NodeGet for data_text_json::ast::JsonObject {
    fn get_field(&self, key: &str) -> Option<&JsonValueNode> {
        self.get(key)
    }
}

fn field<'a, N: NodeGet>(object: &'a N, key: &str) -> Option<&'a JsonValueNode> {
    object.get_field(key)
}

fn as_str(value: &JsonValueNode) -> Option<&str> {
    value.as_str()
}

fn as_index(value: &JsonValueNode) -> Option<usize> {
    value.as_u64().and_then(|n| usize::try_from(n).ok())
}

fn as_f32(value: &JsonValueNode) -> Option<f32> {
    value.as_f64().map(|n| n as f32)
}

fn vec3(value: &JsonValueNode) -> Option<[f32; 3]> {
    let array = value.as_array()?;
    if array.elements.len() < 3 {
        return None;
    }
    Some([
        as_f32(&array.elements[0])?,
        as_f32(&array.elements[1])?,
        as_f32(&array.elements[2])?,
    ])
}

fn vec4(value: &JsonValueNode) -> Option<[f32; 4]> {
    let array = value.as_array()?;
    if array.elements.len() < 4 {
        return None;
    }
    Some([
        as_f32(&array.elements[0])?,
        as_f32(&array.elements[1])?,
        as_f32(&array.elements[2])?,
        as_f32(&array.elements[3])?,
    ])
}

/// Detects the VRM schema carried by a parsed glTF root object.
#[must_use]
pub fn probe(root: &JsonValueNode) -> Option<VrmKind> {
    let extensions = field(root, "extensions")?;
    if field(extensions, "VRMC_vrm").is_some() {
        return Some(VrmKind::Vrm10);
    }
    if let Some(vrm) = field(extensions, "VRM") {
        // Early local fixtures used VRM as a spelling of VRMC_vrm, without a version.
        // The official 0.x carrier uses this same root key but has the legacy layout.
        let early_alias = field(vrm, "specVersion").is_none() && field(vrm, "expressions").is_some();
        return Some(if early_alias { VrmKind::Vrm10 } else { VrmKind::Vrm0x });
    }
    if KNOWN_0X_EXTENSIONS.iter().any(|key| field(extensions, key).is_some()) {
        return Some(VrmKind::Vrm0x);
    }
    None
}

/// Parses the glTF JSON text and returns the VRM sidecar.
///
/// Fails when the carrier is not a JSON object, declares no recognized VRM
/// extension, or the VRM block is not an object.
pub fn import_vrm(json: &str) -> Result<VrmDocument, MediaError> {
    let root = parse(json).map_err(|message| MediaError::invalid_input(message).with_context("vrm_json", "parse"))?;
    let Some(kind) = probe(&root) else {
        return Err(MediaError::invalid_input("glTF document carries no recognized VRM extension"));
    };

    if matches!(kind, VrmKind::Vrm0x) {
        if let Some(vrm) = field(&root, "extensions").and_then(|ext| field(ext, "VRM")) {
            if vrm.as_object().is_none() { return Err(MediaError::invalid_input("VRM 0.x block is not an object")); }
            if let Some(version) = field(vrm, "specVersion") {
                if !version.as_str().is_some_and(|s| s.strip_prefix("0.").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))) {
                    return Err(MediaError::unsupported("unsupported extensions.VRM specVersion"));
                }
            }
        }
    }
    let mut document = VrmDocument { kind: Some(kind), ..VrmDocument::default() };
    collect_root_extensions(&root, &mut document);

    match kind {
        VrmKind::Vrm10 => parse_vrm10(&root, &mut document)?,
        VrmKind::Vrm0x => parse_vrm0x(&root, &mut document)?,
    }
    Ok(document)
}

fn collect_root_extensions(root: &JsonValueNode, document: &mut VrmDocument) {
    let Some(extensions) = field(root, "extensions").and_then(as_object) else {
        return;
    };
    let known: &[&str] = match document.kind {
        Some(VrmKind::Vrm10) => KNOWN_10_EXTENSIONS,
        _ => KNOWN_0X_EXTENSIONS,
    };
    for entry in &extensions.fields {
        let name = entry.name.value.as_str();
        if !known.contains(&name) {
            document.unknown_extensions.insert(name.to_owned());
        }
    }
}

fn parse_vrm10(root: &JsonValueNode, document: &mut VrmDocument) -> Result<(), MediaError> {
    let vrm = field(root, "extensions")
        .and_then(|ext| field(ext, "VRMC_vrm").or_else(|| field(ext, "VRM")))
        .and_then(as_object)
        .ok_or_else(|| MediaError::invalid_input("VRM 1.0 block is not an object"))?;

    if let Some(meta) = field(vrm, "meta").and_then(as_object) {
        if let Some(name) = field(meta, "name").and_then(as_str) {
            document.meta.name = Some(name.to_owned());
        }
        if let Some(version) = field(meta, "version").and_then(as_str) {
            document.meta.version = Some(version.to_owned());
        }
        if let Some(authors) = field(meta, "authors").and_then(|a| a.as_array()) {
            document.meta.authors = authors.elements.iter().filter_map(as_str).map(str::to_owned).collect();
        }
        if let Some(contact) = field(meta, "contactInformation").and_then(as_str) {
            document.meta.contact = Some(contact.to_owned());
        }
        if let Some(reference) = field(meta, "reference").and_then(as_str) {
            document.meta.reference = Some(reference.to_owned());
        }
        if let Some(license) = field(meta, "licenseName").and_then(as_str) {
            document.meta.license = Some(license.to_owned());
        }
        if let Some(thumb) = field(meta, "thumbnailImage").and_then(as_index) {
            document.meta.thumbnail_texture = Some(thumb);
        }
    }

    if let Some(humanoid) = field(vrm, "humanoid").and_then(as_object) {
        if let Some(bones) = field(humanoid, "humanBones").and_then(as_object) {
            for entry in &bones.fields {
                document.humanoid.push(HumanoidBone {
                    bone: entry.name.value.clone(),
                    node: field(&entry.value, "node").and_then(as_index),
                });
            }
        } else if let Some(bones) = field(humanoid, "humanoidBones").and_then(|a| a.as_array()) {
            for entry in &bones.elements {
                let Some(bone) = field(entry, "bone").and_then(as_str) else {
                    continue;
                };
                document.humanoid.push(HumanoidBone {
                    bone: bone.to_owned(),
                    node: field(entry, "node").and_then(as_index),
                });
            }
        }
    }

    if let Some(expressions) = field(vrm, "expressions").and_then(as_object) {
        collect_preset_expressions(expressions, document);
        if let Some(custom) = field(expressions, "custom").and_then(as_object) {
            for entry in &custom.fields {
                if let Some(value) = as_object(&entry.value) {
                    let expression = named_expression(&entry.name.value, value, false, document);
                    document.expressions.push(expression);
                }
            }
        } else if let Some(custom) = field(expressions, "custom").and_then(|a| a.as_array()) {
            for entry in &custom.elements {
                document.expressions.push(parse_expression(entry, None));
            }
        }
    }

    if let Some(look_at) = field(vrm, "lookAt").and_then(as_object) {
        let kind = field(look_at, "type").and_then(as_str).map(str::to_owned);
        let output_default = if kind.as_deref() == Some("expression") { 1.0 } else { 10.0 };
        let map = |name| {
            let mut result = LookAtRangeMap { input_max_value: 90.0, output_scale: output_default };
            if let Some(value) = field(look_at, name) {
                let object = value.as_object()?;
                if let Some(input) = field(object, "inputMaxValue") {
                    result.input_max_value = as_f32(input).filter(|n| (0.0..=180.0).contains(n))?;
                }
                if let Some(output) = field(object, "outputScale") {
                    result.output_scale = as_f32(output).filter(|n| n.is_finite())?;
                }
            }
            Some(result)
        };
        let maps = || Some(LookAtRangeMaps {
            horizontal_inner: map("rangeMapHorizontalInner")?,
            horizontal_outer: map("rangeMapHorizontalOuter")?,
            vertical_down: map("rangeMapVerticalDown")?,
            vertical_up: map("rangeMapVerticalUp")?,
        });
        let range_maps = maps();
        if range_maps.is_none() {
            document.losses.push("VRM lookAt has an invalid range map".into());
        }
        document.look_at = Some(LookAt {
            kind,
            offset: field(look_at, "offsetFromHeadBone").and_then(vec3),
            range: field(look_at, "rangeHorizontalInner").and_then(as_f32),
            range_maps,
        });
    }

    if let Some(spring) = field(vrm, "springBone").and_then(as_object) {
        collect_spring_bones(spring, document);
    }

    collect_mtoon(root, document);
    Ok(())
}

fn collect_preset_expressions<N: NodeGet>(expressions: &N, document: &mut VrmDocument) {
    let Some(preset) = field(expressions, "preset").and_then(as_object) else {
        return;
    };
    for entry in &preset.fields {
        let name = entry.name.value.as_str();
        let Some(value) = as_object(&entry.value) else { continue };
        let expression = named_expression(name, value, true, document);
        document.expressions.push(expression);
    }
}

fn parse_expression(entry: &JsonValueNode, preset: Option<&str>) -> Expression {
    let name = field(entry, "name").and_then(as_str).unwrap_or_default().to_owned();
    let preset = field(entry, "preset").and_then(as_str).map(str::to_owned).or_else(|| preset.map(str::to_owned));
    let targets = collect_targets(entry);
    Expression { name, preset, targets, legacy_morph_binds: Vec::new(), legacy_material_values: Vec::new(), morph_binds: Vec::new(), material_colors: Vec::new(), texture_transforms: Vec::new(), invalid_binding: false, is_binary: false, overrides: Default::default() }
}

fn named_expression<N: NodeGet>(name: &str, source: &N, preset: bool, document: &mut VrmDocument) -> Expression {
    let mut morph_binds = Vec::new();
    let array = |key| field(source, key).map_or(Some(&[][..]), |v| v.as_array().map(|a| a.elements.as_slice()));
    let material_colors = array("materialColorBinds").and_then(|items| items.iter().map(|item| {
        let value = field(item, "targetValue")?;
        if value.as_array()?.elements.len() != 4 { return None; }
        let rgba = vec4(value)?;
        rgba.iter().all(|v| v.is_finite()).then_some((field(item, "material").and_then(as_index)?,
            field(item, "type").and_then(as_str)?.to_owned(), rgba))
    }).collect::<Option<Vec<_>>>());
    let texture_transforms = array("textureTransformBinds").and_then(|items| items.iter().map(|item| {
        let vector = |key, default| {
            let Some(value) = field(item, key) else { return Some(default); };
            let values = &value.as_array()?.elements;
            let [x, y] = values.as_slice() else { return None; };
            let xy = [as_f32(x)?, as_f32(y)?];
            xy.iter().all(|v| v.is_finite()).then_some(xy)
        };
        Some((field(item, "material").and_then(as_index)?, vector("scale", [1.0; 2])?, vector("offset", [0.0; 2])?))
    }).collect::<Option<Vec<_>>>());
    let mut invalid_binding = material_colors.is_none() || texture_transforms.is_none();
    if invalid_binding { document.losses.push(format!("VRM expression {name:?} has an invalid material binding")); }
    if let Some(binds) = field(source, "morphTargetBinds") {
        let read = |item: &JsonValueNode| -> Option<(usize, usize, f32)> {
            Some((field(item, "node").and_then(as_index)?, field(item, "index").and_then(as_index)?,
                field(item, "weight").and_then(as_f32).filter(|v| (0.0..=1.0).contains(v))?))
        };
        match binds.as_array().and_then(|list| list.elements.iter().map(read).collect::<Option<Vec<_>>>()) {
            Some(values) => morph_binds = values,
            None => {
                invalid_binding = true;
                document.losses.push(format!("VRM expression {name:?} has an invalid morphTargetBinds array"));
            }
        }
    }
    let mut rule = |key| match field(source, key).map(as_str) {
        None | Some(Some("none")) => ExpressionOverride::None,
        Some(Some("block")) => ExpressionOverride::Block,
        Some(Some("blend")) => ExpressionOverride::Blend,
        _ => {
            invalid_binding = true;
            document.losses.push(format!("VRM expression {name:?} has invalid {key}"));
            ExpressionOverride::None
        }
    };
    let overrides = ExpressionOverrides { blink: rule("overrideBlink"), mouth: rule("overrideMouth"), look_at: rule("overrideLookAt") };
    Expression { name: name.to_owned(), preset: preset.then(|| name.to_owned()), targets: collect_targets(source), legacy_morph_binds: Vec::new(), legacy_material_values: Vec::new(), morph_binds,
        material_colors: material_colors.unwrap_or_default(), texture_transforms: texture_transforms.unwrap_or_default(), invalid_binding,
        is_binary: matches!(field(source, "isBinary"), Some(JsonValueNode::Boolean(value)) if value.value), overrides }
}

fn collect_targets<N: NodeGet>(expression: &N) -> Vec<(usize, usize)> {
    let Some(meshes) = field(expression, "meshes").and_then(|a| a.as_array()) else {
        return Vec::new();
    };
    let mut targets = Vec::new();
    for mesh in &meshes.elements {
        let Some(mesh_index) = field(mesh, "mesh").and_then(as_index) else { continue };
        if let Some(blend_shape_index) = field(mesh, "blendShapeIndex").and_then(as_index) {
            targets.push((mesh_index, blend_shape_index));
        }
    }
    targets
}

fn collect_spring_bones<N: NodeGet>(spring: &N, document: &mut VrmDocument) {
    let Some(groups) = field(spring, "boneGroups")
        .or_else(|| field(spring, "springBoneGroups"))
        .and_then(|a| a.as_array())
    else {
        return;
    };
    for group in &groups.elements {
        let name = field(group, "name").and_then(as_str).map(str::to_owned);
        let bones = field(group, "bones")
            .and_then(|a| a.as_array())
            .map(|list| list.elements.iter().filter_map(as_index).collect())
            .unwrap_or_default();
        let collider_groups = field(group, "colliderGroups")
            .or_else(|| field(group, "colliderGroup"))
            .and_then(|a| a.as_array())
            .map(|list| list.elements.iter().filter_map(as_index).collect())
            .unwrap_or_default();
        let colliders = field(group, "colliders")
            .and_then(|a| a.as_array())
            .map(|list| list.elements.iter().map(parse_collider).collect())
            .unwrap_or_default();
        document.spring_bones.push(SpringBoneGroup { name, bones, collider_groups, colliders });
    }
}

fn parse_collider(entry: &JsonValueNode) -> Collider {
    let node = field(entry, "node").and_then(as_index);
    let shape = field(entry, "shape").and_then(as_object);
    let (kind, center, radius, height, direction) = match shape {
        Some(shape) => {
            if let Some(sphere) = field(shape, "sphere").and_then(as_object) {
                (
                    ColliderKind::Sphere,
                    field(sphere, "offset").and_then(vec3),
                    field(sphere, "radius").and_then(as_f32),
                    None,
                    None,
                )
            } else if let Some(capsule) = field(shape, "capsule").and_then(as_object) {
                (
                    ColliderKind::Capsule,
                    field(capsule, "offset").and_then(vec3),
                    field(capsule, "radius").and_then(as_f32),
                    field(capsule, "height").and_then(as_f32),
                    field(capsule, "direction").and_then(vec3),
                )
            } else {
                (ColliderKind::Unknown, None, None, None, None)
            }
        }
        None => (ColliderKind::Unknown, None, None, None, None),
    };
    Collider { kind, node, center, radius, height, direction }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VRM10: &str = r#"{
      "extensions": {
        "VRM": {
          "meta": { "name": "Test", "version": "1.0", "authors": ["A", "B"], "contactInformation": "c", "reference": "r", "thumbnailImage": 2, "licenseName": "CC0" },
          "humanoid": { "humanoidBones": [{ "bone": "hips", "node": 0 }, { "bone": "leftUpperArm", "node": 3 }] },
          "expressions": {
            "preset": { "aa": { "meshes": [{ "mesh": 1, "blendShapeIndex": 0 }] } },
            "custom": [{ "name": "wink", "meshes": [{ "mesh": 1, "blendShapeIndex": 2 }] }]
          },
          "lookAt": { "type": "headBone", "offsetFromHeadBone": [0, 0.1, 0], "rangeHorizontalInner": 10 },
          "springBone": { "boneGroups": [{ "name": "hair", "bones": [5, 6], "colliderGroups": [0] }] }
        },
        "VRM_vendor_unknown": { "note": "kept for loss report" }
      },
      "materials": [{ "extensions": { "VRMC_materials_mtoon": { "shadeColorFactor": [0.2, 0.3, 0.4, 1], "outlineMode": "None" } } }]
    }"#;

    const VRM0X: &str = r#"{
      "extensions": {
        "VRMMeta": { "title": "Legacy", "author": "Z", "thumbnailTexture": 1 },
        "VRMHumanoid": { "bones": [{ "bone": "hips", "node": 0 }] },
        "VRMBlendShape": { "blendShapeGroups": [{ "name": "a", "presetName": "aa", "meshes": [{ "mesh": 0, "blendShapeIndex": 1 }] }] },
        "VRMLookAt": { "type": "bone", "offset": [0, 0, 0], "range": 15 },
        "VRMSpringBone": { "springBoneGroups": [{ "bones": [2], "colliders": [
          { "node": 3, "shape": { "sphere": { "offset": [0, 1, 0], "radius": 0.2 } } },
          { "node": 4, "shape": { "capsule": { "offset": [0, 0, 0], "radius": 0.1, "height": 1.0, "direction": [0, 1, 0] } } }
        ] }] },
        "VRMFirstPerson": { "firstPersonBone": 5, "firstPersonBoneOffset": [0, 0.1, 0], "firstPersonMesh": [{ "mesh": 6, "firstPersonFlag": "Auto" }] }
      },
      "materials": [{ "extensions": { "VRMC_materials_mtoon": { "shadeColor": [0.1, 0.2, 0.3, 1], "shadeTexture": 2, "outlineWidth": 0.02, "outlineColor": [0, 0, 0, 1], "rimColor": [0.5, 0.5, 0.5, 1], "rimLightingMix": 0.3, "emissiveColor": [0.1, 0.1, 0.1] } } }]
    }"#;

    #[test]
    fn parses_vrm10_sidecar_numerically() {
        let doc = import_vrm(VRM10).expect("vrm 1.0 parses");
        assert_eq!(doc.kind, Some(VrmKind::Vrm10));
        assert_eq!(doc.meta.name.as_deref(), Some("Test"));
        assert_eq!(doc.meta.version.as_deref(), Some("1.0"));
        assert_eq!(doc.meta.authors, vec!["A", "B"]);
        assert_eq!(doc.meta.thumbnail_texture, Some(2));
        assert_eq!(doc.meta.license.as_deref(), Some("CC0"));
        assert_eq!(doc.humanoid.len(), 2);
        assert_eq!(doc.humanoid[0].bone, "hips");
        assert_eq!(doc.humanoid[0].node, Some(0));
        assert_eq!(doc.expressions.len(), 2);
        let aa = &doc.expressions[0];
        assert_eq!(aa.preset.as_deref(), Some("aa"));
        assert_eq!(aa.targets, vec![(1, 0)]);
        let wink = &doc.expressions[1];
        assert_eq!(wink.name, "wink");
        assert!(wink.preset.is_none());
        assert_eq!(wink.targets, vec![(1, 2)]);
        let look = doc.look_at.expect("lookAt present");
        assert_eq!(look.kind.as_deref(), Some("headBone"));
        assert_eq!(look.offset, Some([0.0, 0.1, 0.0]));
        assert_eq!(look.range, Some(10.0));
        assert_eq!(doc.spring_bones.len(), 1);
        assert_eq!(doc.spring_bones[0].bones, vec![5, 6]);
        assert_eq!(doc.spring_bones[0].collider_groups, vec![0]);
        assert_eq!(doc.mtoon.len(), 1);
        assert_eq!(doc.mtoon[0].shade_color, Some([0.2, 0.3, 0.4, 1.0]));
        assert!(doc.unknown_extensions.contains("VRM_vendor_unknown"));
    }

    #[test]
    fn parses_legacy_vrm0x_sidecar() {
        let doc = import_vrm(VRM0X).expect("vrm 0.x parses");
        assert_eq!(doc.kind, Some(VrmKind::Vrm0x));
        assert_eq!(doc.meta.name.as_deref(), Some("Legacy"));
        assert_eq!(doc.meta.authors, vec!["Z"]);
        assert_eq!(doc.meta.thumbnail_texture, Some(1));
        assert_eq!(doc.humanoid.len(), 1);
        assert_eq!(doc.expressions.len(), 1);
        assert_eq!(doc.expressions[0].preset.as_deref(), Some("aa"));
        assert_eq!(doc.expressions[0].targets, vec![(0, 1)]);
        assert_eq!(doc.look_at.expect("lookAt").range, Some(15.0));
        assert_eq!(doc.spring_bones.len(), 1);
        assert_eq!(doc.spring_bones[0].bones, vec![2]);
        let colliders = &doc.spring_bones[0].colliders;
        assert_eq!(colliders.len(), 2);
        assert_eq!(colliders[0].kind, ColliderKind::Sphere);
        assert_eq!(colliders[0].radius, Some(0.2));
        assert_eq!(colliders[1].kind, ColliderKind::Capsule);
        assert_eq!(colliders[1].height, Some(1.0));
        let first = doc.first_person.expect("first person present");
        assert_eq!(first.bone, Some(5));
        assert_eq!(first.mesh_flags, vec![(6, "Auto".to_string())]);
        let mtoon = &doc.mtoon[0];
        assert_eq!(mtoon.shade_color, Some([0.1, 0.2, 0.3, 1.0]));
        assert_eq!(mtoon.shade_texture, Some(2));
        assert_eq!(mtoon.outline_width, Some(0.02));
        assert_eq!(mtoon.rim_lighting_mix, Some(0.3));
        assert_eq!(mtoon.emissive_color, Some([0.1, 0.1, 0.1]));
        assert!(!doc.losses.is_empty());
    }

    #[test]
    fn standard_legacy_container_keeps_mesh_bind_weights_and_shader_channels() {
        let text = r#"{"extensions":{"VRM":{"specVersion":"0.0","meta":{"title":"Legacy","author":"Author"},
            "humanoid":{"humanBones":[{"bone":"head","node":7}]},
            "blendShapeMaster":{"blendShapeGroups":[{"name":"Blink","presetName":"blink","isBinary":true,
                "binds":[{"mesh":2,"index":3,"weight":35}],"materialValues":[
                    {"materialName":"Face", "propertyName":"_Color", "targetValue":[0.5,0.25,1,1]}]},
                {"name":"Bad","binds":[{"mesh":2,"index":3,"weight":101}]}]},
            "materialProperties":[{"shader":"VRM/MToon","textureProperties":{"_MainTex":2,"_ShadeTexture":3,"_SphereAdd":-1},
                "vectorProperties":{"_MainTex":[0.1,0.2,0.8,0.7],"_ShadeColor":[0.5,0.3,0.2,1]},
                "floatProperties":{"_BlendMode":3,"_ShadeShift":-0.5}}]}}}"#;
        let doc = import_vrm(text).unwrap();
        assert_eq!(doc.kind, Some(VrmKind::Vrm0x));
        assert_eq!(doc.meta.name.as_deref(), Some("Legacy"));
        assert_eq!(doc.humanoid[0].node, Some(7));
        assert_eq!(doc.expressions[0].legacy_morph_binds, [(2, 3, 0.35)]);
        assert!(doc.expressions[0].is_binary && doc.expressions[1].invalid_binding);
        assert_eq!(doc.expressions[0].legacy_material_values[0].target, [0.5,0.25,1.0,1.0]);
        let malformed = import_vrm(&text.replace("[0.5,0.25,1,1]", "[0.5,0.25,1,1,1]")).unwrap();
        assert!(malformed.expressions[0].invalid_binding);
        let shader = &doc.legacy_mtoon[0];
        assert_eq!(shader.textures, [Some(2), Some(3), None, None, None, None]);
        assert_eq!(shader.base_st, Some([0.1,0.2,0.8,0.7]));
        assert!(doc.losses.iter().any(|entry| entry.contains("transparent Z write")));
        assert!(import_vrm(&text.replace("0.0", "2.0")).is_err());
    }

    #[test]
    fn rejects_a_plain_gltf_without_vrm() {
        let plain = r#"{ "scene": 0, "nodes": [] }"#;
        let err = import_vrm(plain).expect_err("plain gltf rejected");
        assert!(err.message.contains("VRM"));
    }

    #[test]
    fn rejects_malformed_json() {
        assert!(import_vrm("{ not json").is_err());
    }
}

fn collect_mtoon(root: &JsonValueNode, document: &mut VrmDocument) {
    let Some(materials) = field(root, "materials").and_then(|a| a.as_array()) else {
        return;
    };
    for (index, material) in materials.elements.iter().enumerate() {
        let Some(extensions) = field(material, "extensions").and_then(as_object) else {
            continue;
        };
        let Some(mtoon) = field(extensions, "VRMC_materials_mtoon").and_then(as_object)
            .or_else(|| field(extensions, "VRM_mtoon").and_then(as_object))
            .or_else(|| field(extensions, "MToon").and_then(as_object))
        else {
            continue;
        };
        let shade_texture = field(mtoon, "shadeTexture")
            .or_else(|| field(mtoon, "shadeTextureIndex"))
            .and_then(as_index);
        let outline_width = field(mtoon, "outlineWidth").or_else(|| field(mtoon, "outlineWidthFactor")).and_then(as_f32);
        let outline_color = field(mtoon, "outlineColorFactor").or_else(|| field(mtoon, "outlineColor")).and_then(vec4);
        let rim_color = field(mtoon, "rimColorFactor").or_else(|| field(mtoon, "rimColor")).and_then(vec4);
        let rim_lighting_mix = field(mtoon, "rimLightingMix").and_then(as_f32);
        let emissive_color = field(mtoon, "emissiveColorFactor").or_else(|| field(mtoon, "emissiveColor")).and_then(vec3);
        document.mtoon.push(MtoonMaterial {
            material: index,
            shade_color: field(mtoon, "shadeColorFactor").or_else(|| field(mtoon, "shadeColor")).and_then(vec4),
            shade_texture,
            outline_mode: field(mtoon, "outlineMode").and_then(as_str).map(str::to_owned),
            outline_width,
            outline_color,
            rim_color,
            rim_lighting_mix,
            emissive_color,
        });
    }
}

fn parse_vrm0x(root: &JsonValueNode, document: &mut VrmDocument) -> Result<(), MediaError> {
    let Some(extensions) = field(root, "extensions") else {
        return Err(MediaError::invalid_input("legacy VRM block is missing extensions"));
    };

    if let Some(vrm) = field(extensions, "VRM").and_then(as_object) {
        parse_legacy_container(vrm, document);
        return Ok(());
    }

    if let Some(meta) = field(extensions, "VRMMeta").and_then(as_object) {
        if let Some(name) = field(meta, "title").and_then(as_str) {
            document.meta.name = Some(name.to_owned());
        }
        if let Some(version) = field(meta, "version").and_then(as_str) {
            document.meta.version = Some(version.to_owned());
        }
        if let Some(author) = field(meta, "author").and_then(as_str) {
            document.meta.authors = vec![author.to_owned()];
        }
        if let Some(contact) = field(meta, "contactInformation").and_then(as_str) {
            document.meta.contact = Some(contact.to_owned());
        }
        if let Some(reference) = field(meta, "reference").and_then(as_str) {
            document.meta.reference = Some(reference.to_owned());
        }
        if let Some(thumb) = field(meta, "thumbnailTexture").and_then(as_index) {
            document.meta.thumbnail_texture = Some(thumb);
        }
    }

    if let Some(humanoid) = field(extensions, "VRMHumanoid").and_then(as_object) {
        if let Some(bones) = field(humanoid, "bones").and_then(|a| a.as_array()) {
            for entry in &bones.elements {
                let Some(bone) = field(entry, "bone").and_then(as_str) else { continue };
                document.humanoid.push(HumanoidBone {
                    bone: bone.to_owned(),
                    node: field(entry, "node").and_then(as_index),
                });
            }
        }
    }

    if let Some(blend) = field(extensions, "VRMBlendShape").and_then(as_object) {
        if let Some(groups) = field(blend, "blendShapeGroups").and_then(|a| a.as_array()) {
            for entry in &groups.elements {
                let preset = field(entry, "presetName").and_then(as_str);
                document.expressions.push(parse_expression(entry, preset));
            }
        }
    }

    if let Some(look_at) = field(extensions, "VRMLookAt").and_then(as_object) {
        document.look_at = Some(LookAt {
            kind: field(look_at, "type").and_then(as_str).map(str::to_owned),
            offset: field(look_at, "offset").and_then(vec3),
            range: field(look_at, "range").and_then(as_f32),
            range_maps: None,
        });
    }

    if let Some(spring) = field(extensions, "VRMSpringBone").and_then(as_object) {
        collect_spring_bones(spring, document);
    }

    if let Some(first_person) = field(extensions, "VRMFirstPerson").and_then(as_object) {
        let bone = field(first_person, "firstPersonBone").and_then(as_index);
        let offset = field(first_person, "firstPersonBoneOffset").and_then(vec3);
        let mesh_flags = field(first_person, "firstPersonMesh")
            .and_then(|a| a.as_array())
            .map(|list| {
                list.elements
                    .iter()
                    .filter_map(|entry| {
                        let mesh = field(entry, "mesh").and_then(as_index)?;
                        let flag = field(entry, "firstPersonFlag").and_then(as_str).unwrap_or_default();
                        Some((mesh, flag.to_owned()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        document.first_person = Some(FirstPerson { bone, offset, mesh_flags });
    }

    collect_mtoon(root, document);
    document.losses.push("VRM 0.x MToon texture references and rim/outline baking are not rendered in this stage; retained as facts".to_owned());
    Ok(())
}

fn parse_legacy_container(vrm: &data_text_json::ast::JsonObject, document: &mut VrmDocument) {
    if let Some(meta) = field(vrm, "meta").and_then(as_object) {
        let string = |key| field(meta, key).and_then(as_str).map(str::to_owned);
        document.meta.name = string("title");
        document.meta.version = string("version");
        document.meta.authors = string("author").into_iter().collect();
        document.meta.contact = string("contactInformation");
        document.meta.reference = string("reference");
        document.meta.license = string("licenseName");
        document.meta.thumbnail_texture = field(meta, "texture").and_then(as_index);
    }
    if let Some(bones) = field(vrm, "humanoid").and_then(|v| field(v, "humanBones")).and_then(|v| v.as_array()) {
        for entry in &bones.elements {
            if let Some(bone) = field(entry, "bone").and_then(as_str) {
                document.humanoid.push(HumanoidBone { bone: bone.to_owned(), node: field(entry, "node").and_then(as_index) });
            }
        }
    }
    if let Some(groups) = field(vrm, "blendShapeMaster").and_then(|v| field(v, "blendShapeGroups")).and_then(|v| v.as_array()) {
        for entry in &groups.elements {
            let preset = field(entry, "presetName").and_then(as_str).filter(|name| !name.eq_ignore_ascii_case("unknown"));
            let mut expression = parse_expression(entry, preset);
            if expression.name.trim().is_empty() { expression.name = preset.unwrap_or("").to_owned(); }
            expression.is_binary = matches!(field(entry, "isBinary"), Some(JsonValueNode::Boolean(v)) if v.value);
            if let Some(values) = field(entry, "materialValues") {
                let binding = |v: &JsonValueNode| {
                    let material = field(v, "materialName").and_then(as_str).filter(|s| !s.is_empty())?.to_owned();
                    let property = field(v, "propertyName").and_then(as_str).filter(|s| !s.is_empty())?.to_owned();
                    let value = field(v, "targetValue")?;
                    let target = vec4(value).filter(|x| x.iter().all(|v| v.is_finite()))?;
                    if value.as_array()?.elements.len() != 4 { return None; }
                    Some(crate::LegacyMaterialValue { material, property, target })
                };
                if let Some(values) = values.as_array().and_then(|a| a.elements.iter().map(binding).collect::<Option<Vec<_>>>()) {
                    expression.legacy_material_values = values;
                } else {
                    expression.invalid_binding = true;
                }
            }
            if let Some(binds) = field(entry, "binds") {
                let bind = |v: &JsonValueNode| -> Option<(usize, usize, f32)> {
                    let w = field(v, "weight").and_then(as_f32).filter(|n| (0.0..=100.0).contains(n))?;
                    Some((field(v, "mesh").and_then(as_index)?, field(v, "index").and_then(as_index)?, w / 100.0))
                };
                if let Some(binds) = binds.as_array().and_then(|a| a.elements.iter().map(bind).collect::<Option<Vec<_>>>()) {
                    expression.targets = binds.iter().map(|&(mesh, morph, _)| (mesh, morph)).collect();
                    expression.legacy_morph_binds = binds;
                } else { expression.invalid_binding = true; }
            }
            document.expressions.push(expression);
        }
    }
    if let Some(first) = field(vrm, "firstPerson") {
        let bone = field(first, "firstPersonBone").and_then(as_index);
        let offset = field(first, "firstPersonBoneOffset").and_then(|v| {
            Some([field(v, "x").and_then(as_f32)?, field(v, "y").and_then(as_f32)?, field(v, "z").and_then(as_f32)?])
        });
        let mesh_flags = field(first, "meshAnnotations").and_then(|v| v.as_array()).map(|a| a.elements.iter().filter_map(|v| {
            Some((field(v, "mesh").and_then(as_index)?, field(v, "firstPersonFlag").and_then(as_str)?.to_owned()))
        }).collect()).unwrap_or_default();
        document.first_person = Some(FirstPerson { bone, offset, mesh_flags });
        if let Some(kind) = field(first, "lookAtTypeName").and_then(as_str) {
            document.look_at = Some(LookAt { kind: Some(kind.to_owned()), offset, ..Default::default() });
            document.losses.push("VRM 0.x first-person gaze is not evaluated".into());
        }
    }
    if let Some(spring) = field(vrm, "secondaryAnimation").filter(|v| v.as_object().is_some()) {
        collect_spring_bones(spring, document);
        if !document.spring_bones.is_empty() { document.losses.push("VRM 0.x spring bones and collider response are not evaluated".into()); }
    }
    if let Some(materials) = field(vrm, "materialProperties").and_then(|v| v.as_array()) {
        for (material, entry) in materials.elements.iter().enumerate() {
            let shader = field(entry, "shader").and_then(as_str);
            if shader != Some("VRM/MToon") {
                if shader != Some("VRM_USE_GLTFSHADER") {
                    document.losses.push(format!("VRM 0.x material {material} shader {shader:?} uses the carrier fallback"));
                }
                continue;
            }
            parse_legacy_mtoon(material, entry, document);
        }
    }
}

fn parse_legacy_mtoon(material: usize, entry: &JsonValueNode, document: &mut VrmDocument) {
    use std::cell::Cell;
    let invalid = Cell::new(false);
    let props = |group, key| field(entry, group).and_then(|v| field(v, key));
    let scalar = |key| props("floatProperties", key).and_then(|v| {
        let n = as_f32(v).filter(|n| n.is_finite());
        if n.is_none() { invalid.set(true); }
        n
    });
    let vector = |key| props("vectorProperties", key).and_then(|v| {
        let value = vec4(v).filter(|a| a.iter().all(|x| x.is_finite()));
        if value.is_none() { invalid.set(true); }
        value
    });
    let texture = |key| props("textureProperties", key).and_then(|v| {
        let index = v.as_i128();
        if index == Some(-1) { return None; }
        let value = as_index(v);
        if value.is_none() { invalid.set(true); }
        value
    });
    let shade = vector("_ShadeColor");
    let rim = vector("_RimColor");
    let base = vector("_Color");
    let rgb = |[r, g, b, _]: [f32; 4]| [r, g, b];
    let emission = vector("_EmissionColor").map(rgb);
    let textures = ["_MainTex", "_ShadeTexture", "_BumpMap", "_EmissionMap", "_RimTexture", "_SphereAdd"].map(texture);
    let surface = ["_Cutoff", "_BlendMode", "_CullMode"].map(scalar);
    let shade_response = ["_ShadeShift", "_ShadeToony"].map(scalar);
    let rim_response = ["_RimFresnelPower", "_RimLift"].map(scalar);
    let base_st = vector("_MainTex");
    let normal_scale = scalar("_BumpScale");
    let outline_mode = scalar("_OutlineWidthMode");
    let outline_width = scalar("_OutlineWidth");
    let outline_color = vector("_OutlineColor");
    let outline_texture = texture("_OutlineWidthTexture");
    let outline_mix = match scalar("_OutlineColorMode").unwrap_or(0.) {
        0. => Some(0.),
        1. => Some(scalar("_OutlineLightingMix").unwrap_or(1.)),
        _ => { invalid.set(true); None }
    };
    let outline = [outline_mode, outline_width, scalar("_OutlineScaledMaxDistance"), outline_mix];
    let unsupported_outline_cull = scalar("_OutlineCullMode").is_some_and(|v| v != 1.);
    document.mtoon.push(MtoonMaterial {
        material, shade_color: shade, shade_texture: textures[1], rim_color: rim, emissive_color: emission,
        outline_mode: outline_mode.map(|m| match m { 0. => "none", 1. => "worldCoordinates", 2. => "screenCoordinates", _ => "unknown" }.into()),
        outline_width, outline_color, rim_lighting_mix: scalar("_RimLightingMix"),
    });
    document.legacy_mtoon.push(LegacyMtoon { material, base, shade, rim, emission, base_st, textures, surface, shade_response, rim_response, normal_scale,
        outline, outline_color, outline_texture, unsupported_outline_cull, invalid: invalid.get() });
    let mut losses = Vec::new();
    if outline_mode.is_some_and(|v| v != 0.) && unsupported_outline_cull { losses.push("non-front-face outline culling"); }
    if surface[1] == Some(3.) { losses.push("transparent Z write"); }
    if surface[1].is_some_and(|v| v >= 2.) { losses.push("source render queue"); }
    if props("textureProperties", "_ReceiveShadowTexture").is_some() || props("textureProperties", "_ShadingGradeTexture").is_some()
        || scalar("_ReceiveShadowRate").is_some_and(|v| v != 1.) || scalar("_ShadingGradeRate").is_some_and(|v| v != 1.) { losses.push("shadow grade or receive-shadow control"); }
    if normal_scale.is_some_and(|v| v != 1.) { losses.push("normal map strength"); }
    if props("floatProperties", "_IndirectLightIntensity").is_some() { losses.push("legacy indirect light"); }
    if ["_UvAnimScrollX", "_UvAnimScrollY", "_UvAnimRotation"].into_iter().any(|key| scalar(key).is_some_and(|v| v != 0.)) { losses.push("UV animation"); }
    if scalar("_RimLightingMix").is_some_and(|v| v != 1.) { losses.push("legacy rim lighting mix"); }
    if !losses.is_empty() { document.losses.push(format!("VRM 0.x material {material} MToon properties not evaluated: {}", losses.join(", "))); }
}
