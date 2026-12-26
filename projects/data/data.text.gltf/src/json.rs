//! Hand-written JSON read and write for the glTF 2.0 document model.
//!
//! The document and its nested structures map onto the `data-text-json` value
//! AST directly: optional fields are omitted when absent, collections the
//! format allows to be empty are omitted when empty, and every field uses the
//! spelling the format prescribes.

use std::collections::BTreeMap;

use data_text_json::ast::{JsonArray, JsonField, JsonNumber, JsonObject, JsonString, JsonValueNode};

use crate::{
    document::{
        Accessor, AccessorKind, AlphaMode, Animation, AnimationChannel, AnimationPath, AnimationSampler, AnimationTarget, Asset, Buffer,
        BufferView, Document, Image, Interpolation, Material, Mesh, Mtoon, MtoonOutline, MtoonOutlineWidth, MtoonShading, Node, NormalTextureInfo, PbrMetallicRoughness, Primitive, PrimitiveMode,
        Sampler, Scene, Skin, Texture, TextureInfo, TextureTransform,
    },
    Error,
};

fn json_error(message: impl Into<String>) -> Error {
    Error::Json(message.into())
}

fn json_string(value: &str) -> JsonValueNode {
    JsonValueNode::String(JsonString { value: value.to_string(), span: (0..0).into() })
}

fn json_bool(value: bool) -> JsonValueNode {
    JsonValueNode::Boolean(data_text_json::ast::JsonBoolean { value, span: (0..0).into() })
}

fn json_usize(value: usize) -> JsonValueNode {
    JsonValueNode::Number(JsonNumber::from_i128(value as i128))
}

fn json_u32(value: u32) -> JsonValueNode {
    JsonValueNode::Number(JsonNumber::from_i128(i128::from(value)))
}

fn json_f32(value: f32) -> JsonValueNode {
    if value.is_finite() {
        JsonValueNode::Number(JsonNumber::from_f64(f64::from(value)))
    }
    else {
        JsonValueNode::Null(data_text_json::ast::JsonNull { span: (0..0).into() })
    }
}

fn json_array(items: Vec<JsonValueNode>) -> JsonValueNode {
    JsonValueNode::Array(JsonArray { elements: items, span: (0..0).into() })
}

fn json_object<K: Into<String>>(fields: Vec<(K, JsonValueNode)>) -> JsonValueNode {
    JsonValueNode::Object(JsonObject {
        fields: fields
            .into_iter()
            .map(|(name, value)| JsonField {
                name: JsonString { value: name.into(), span: (0..0).into() },
                value,
                span: (0..0).into(),
            })
            .collect(),
        span: (0..0).into(),
    })
}

fn json_f32_array(values: &[f32]) -> JsonValueNode {
    json_array(values.iter().map(|value| json_f32(*value)).collect())
}

fn json_usize_array(values: &[usize]) -> JsonValueNode {
    json_array(values.iter().map(|value| json_usize(*value)).collect())
}

fn json_index_map(values: &BTreeMap<String, usize>) -> JsonValueNode {
    json_object(values.iter().map(|(name, value)| (name.clone(), json_usize(*value))).collect())
}

fn parse_array<'a>(value: &'a JsonValueNode, context: &str) -> Result<&'a [JsonValueNode], Error> {
    value
        .as_array()
        .map(|array| array.elements.as_slice())
        .ok_or_else(|| json_error(format!("{context} must be a JSON array")))
}

fn parse_object<'a>(value: &'a JsonValueNode, context: &str) -> Result<&'a JsonObject, Error> {
    value.as_object().ok_or_else(|| json_error(format!("{context} must be a JSON object")))
}

fn parse_string<'a>(value: &'a JsonValueNode, context: &str) -> Result<&'a str, Error> {
    value.as_str().ok_or_else(|| json_error(format!("{context} must be a JSON string")))
}

fn parse_bool(value: &JsonValueNode, context: &str) -> Result<bool, Error> {
    value.as_bool().ok_or_else(|| json_error(format!("{context} must be a JSON boolean")))
}

fn parse_usize(value: &JsonValueNode, context: &str) -> Result<usize, Error> {
    value
        .as_u64()
        .and_then(|number| usize::try_from(number).ok())
        .ok_or_else(|| json_error(format!("{context} must be a non-negative integer")))
}

fn parse_u32(value: &JsonValueNode, context: &str) -> Result<u32, Error> {
    value
        .as_u64()
        .and_then(|number| u32::try_from(number).ok())
        .ok_or_else(|| json_error(format!("{context} must be an unsigned 32-bit integer")))
}

fn parse_f32(value: &JsonValueNode, context: &str) -> Result<f32, Error> {
    value.as_f64().map(|number| number as f32).ok_or_else(|| json_error(format!("{context} must be a number")))
}

fn parse_f32_array<const N: usize>(value: &JsonValueNode, context: &str) -> Result<[f32; N], Error> {
    let items = parse_array(value, context)?;
    if items.len() != N {
        return Err(json_error(format!("{context} must have {N} numbers")));
    }
    let mut out = [0.0_f32; N];
    for (index, item) in items.iter().enumerate() {
        out[index] = parse_f32(item, context)?;
    }
    Ok(out)
}

fn parse_f32_vec(value: &JsonValueNode, context: &str) -> Result<Vec<f32>, Error> {
    parse_array(value, context)?.iter().map(|item| parse_f32(item, context)).collect()
}

fn parse_index_map(value: &JsonValueNode, context: &str) -> Result<BTreeMap<String, usize>, Error> {
    let object = parse_object(value, context)?;
    let mut out = BTreeMap::new();
    for field in &object.fields {
        out.insert(field.name.value.clone(), parse_usize(&field.value, context)?);
    }
    Ok(out)
}

fn required<'a>(object: &'a JsonObject, key: &str, context: &str) -> Result<&'a JsonValueNode, Error> {
    object.get(key).ok_or_else(|| json_error(format!("{context} is missing `{key}`")))
}

fn optional_string(object: &JsonObject, key: &str, context: &str) -> Result<Option<String>, Error> {
    match object.get(key) {
        None | Some(JsonValueNode::Null(_)) => Ok(None),
        Some(value) => Ok(Some(parse_string(value, &format!("{context}.{key}"))?.to_string())),
    }
}

fn optional_usize(object: &JsonObject, key: &str, context: &str) -> Result<Option<usize>, Error> {
    match object.get(key) {
        None | Some(JsonValueNode::Null(_)) => Ok(None),
        Some(value) => Ok(Some(parse_usize(value, &format!("{context}.{key}"))?)),
    }
}

fn optional_u32(object: &JsonObject, key: &str, context: &str) -> Result<Option<u32>, Error> {
    match object.get(key) {
        None | Some(JsonValueNode::Null(_)) => Ok(None),
        Some(value) => Ok(Some(parse_u32(value, &format!("{context}.{key}"))?)),
    }
}

fn optional_bool(object: &JsonObject, key: &str, context: &str) -> Result<Option<bool>, Error> {
    match object.get(key) {
        None | Some(JsonValueNode::Null(_)) => Ok(None),
        Some(value) => Ok(Some(parse_bool(value, &format!("{context}.{key}"))?)),
    }
}

fn optional_f32(object: &JsonObject, key: &str, context: &str) -> Result<Option<f32>, Error> {
    match object.get(key) {
        None | Some(JsonValueNode::Null(_)) => Ok(None),
        Some(value) => Ok(Some(parse_f32(value, &format!("{context}.{key}"))?)),
    }
}

fn optional_f32_array<const N: usize>(object: &JsonObject, key: &str, context: &str) -> Result<Option<[f32; N]>, Error> {
    match object.get(key) {
        None | Some(JsonValueNode::Null(_)) => Ok(None),
        Some(value) => Ok(Some(parse_f32_array(value, &format!("{context}.{key}"))?)),
    }
}

fn optional_f32_vec(object: &JsonObject, key: &str, context: &str) -> Result<Option<Vec<f32>>, Error> {
    match object.get(key) {
        None | Some(JsonValueNode::Null(_)) => Ok(None),
        Some(value) => Ok(Some(parse_f32_vec(value, &format!("{context}.{key}"))?)),
    }
}

fn optional_object<'a>(object: &'a JsonObject, key: &str) -> Option<&'a JsonValueNode> {
    match object.get(key) {
        None | Some(JsonValueNode::Null(_)) => None,
        Some(value) => Some(value),
    }
}

fn optional_array(object: &JsonObject, key: &str) -> Result<Option<Vec<JsonValueNode>>, Error> {
    match object.get(key) {
        None | Some(JsonValueNode::Null(_)) => Ok(None),
        Some(value) => Ok(Some(parse_array(value, key)?.to_vec())),
    }
}

/// Encodes a document into the JSON value AST.
pub(crate) fn document_to_node(document: &Document) -> JsonValueNode {
    let mut fields: Vec<(&'static str, JsonValueNode)> = Vec::new();
    fields.push(("asset", asset_to_node(&document.asset)));
    let mut extensions = Vec::new();
    if document.materials.iter().any(|m| m.unlit) {
        extensions.push(json_string("KHR_materials_unlit"));
    }
    if document.materials.iter().any(|m| m.mtoon.is_some()) {
        extensions.push(json_string("VRMC_materials_mtoon"));
    }
    if document.materials.iter().any(|m| m.emissive_strength.is_some()) {
        extensions.push(json_string("KHR_materials_emissive_strength"));
    }
    if document.materials.iter().any(|m| {
        let pbr = &m.pbr_metallic_roughness;
        let mtoon = m.mtoon.as_ref().and_then(Mtoon::shading);
        pbr.base_color_texture.iter().chain(&pbr.metallic_roughness_texture).chain(&m.emissive_texture)
            .chain(mtoon.into_iter().flat_map(MtoonShading::texture_infos))
            .any(|info| info.transform.is_some()) || m.normal_texture.as_ref().is_some_and(|info| info.transform.is_some())
    }) {
        extensions.push(json_string("KHR_texture_transform"));
    }
    if !extensions.is_empty() {
        fields.push(("extensionsUsed", json_array(extensions)));
    }
    if let Some(scene) = document.scene {
        fields.push(("scene", json_usize(scene)));
    }
    fields.push(("scenes", json_array(document.scenes.iter().map(scene_to_node).collect())));
    fields.push(("nodes", json_array(document.nodes.iter().map(node_to_node).collect())));
    fields.push(("meshes", json_array(document.meshes.iter().map(mesh_to_node).collect())));
    if !document.materials.is_empty() {
        fields.push(("materials", json_array(document.materials.iter().map(material_to_node).collect())));
    }
    fields.push(("accessors", json_array(document.accessors.iter().map(accessor_to_node).collect())));
    fields.push(("bufferViews", json_array(document.buffer_views.iter().map(buffer_view_to_node).collect())));
    fields.push(("buffers", json_array(document.buffers.iter().map(buffer_to_node).collect())));
    if !document.images.is_empty() {
        fields.push(("images", json_array(document.images.iter().map(image_to_node).collect())));
    }
    if !document.samplers.is_empty() {
        fields.push(("samplers", json_array(document.samplers.iter().map(sampler_to_node).collect())));
    }
    if !document.textures.is_empty() {
        fields.push(("textures", json_array(document.textures.iter().map(texture_to_node).collect())));
    }
    if !document.skins.is_empty() {
        fields.push(("skins", json_array(document.skins.iter().map(skin_to_node).collect())));
    }
    if !document.animations.is_empty() {
        fields.push(("animations", json_array(document.animations.iter().map(animation_to_node).collect())));
    }
    json_object(fields)
}

fn asset_to_node(asset: &Asset) -> JsonValueNode {
    let mut fields: Vec<(&'static str, JsonValueNode)> = Vec::new();
    fields.push(("version", json_string(&asset.version)));
    if let Some(generator) = &asset.generator {
        fields.push(("generator", json_string(generator)));
    }
    json_object(fields)
}

fn scene_to_node(scene: &Scene) -> JsonValueNode {
    let mut fields: Vec<(&'static str, JsonValueNode)> = Vec::new();
    if let Some(name) = &scene.name {
        fields.push(("name", json_string(name)));
    }
    fields.push(("nodes", json_usize_array(&scene.nodes)));
    json_object(fields)
}

fn node_to_node(node: &Node) -> JsonValueNode {
    let mut fields: Vec<(&'static str, JsonValueNode)> = Vec::new();
    if let Some(name) = &node.name {
        fields.push(("name", json_string(name)));
    }
    if let Some(mesh) = node.mesh {
        fields.push(("mesh", json_usize(mesh)));
    }
    if let Some(skin) = node.skin {
        fields.push(("skin", json_usize(skin)));
    }
    if !node.children.is_empty() {
        fields.push(("children", json_usize_array(&node.children)));
    }
    if let Some(matrix) = node.matrix {
        fields.push(("matrix", json_f32_array(&matrix)));
    }
    if let Some(translation) = node.translation {
        fields.push(("translation", json_f32_array(&translation)));
    }
    if let Some(rotation) = node.rotation {
        fields.push(("rotation", json_f32_array(&rotation)));
    }
    if let Some(scale) = node.scale {
        fields.push(("scale", json_f32_array(&scale)));
    }
    json_object(fields)
}

fn mesh_to_node(mesh: &Mesh) -> JsonValueNode {
    let mut fields: Vec<(&'static str, JsonValueNode)> = Vec::new();
    if let Some(name) = &mesh.name {
        fields.push(("name", json_string(name)));
    }
    fields.push(("primitives", json_array(mesh.primitives.iter().map(primitive_to_node).collect())));
    if !mesh.weights.is_empty() {
        fields.push(("weights", json_f32_array(&mesh.weights)));
    }
    json_object(fields)
}

fn primitive_to_node(primitive: &Primitive) -> JsonValueNode {
    let mut fields: Vec<(&'static str, JsonValueNode)> = Vec::new();
    fields.push(("attributes", json_index_map(&primitive.attributes)));
    if let Some(indices) = primitive.indices {
        fields.push(("indices", json_usize(indices)));
    }
    if let Some(material) = primitive.material {
        fields.push(("material", json_usize(material)));
    }
    fields.push(("mode", primitive_mode_to_node(primitive.mode)));
    if !primitive.targets.is_empty() {
        fields.push(("targets", json_array(primitive.targets.iter().map(json_index_map).collect())));
    }
    json_object(fields)
}

pub(crate) fn primitive_mode_to_node(mode: PrimitiveMode) -> JsonValueNode {
    json_u32(mode.number())
}

fn alpha_mode_to_node(mode: AlphaMode) -> JsonValueNode {
    json_string(match mode {
        AlphaMode::Opaque => "OPAQUE",
        AlphaMode::Mask => "MASK",
        AlphaMode::Blend => "BLEND",
    })
}

fn material_to_node(material: &Material) -> JsonValueNode {
    let mut fields: Vec<(&'static str, JsonValueNode)> = Vec::new();
    let mut extensions = Vec::new();
    if material.unlit {
        extensions.push(("KHR_materials_unlit", json_object::<String>(vec![])));
    }
    if let Some(mtoon) = &material.mtoon {
        extensions.push(("VRMC_materials_mtoon", mtoon.raw.clone()));
    }
    if let Some(strength) = material.emissive_strength {
        extensions.push(("KHR_materials_emissive_strength", json_object(vec![("emissiveStrength", json_f32(strength))])));
    }
    if !extensions.is_empty() {
        fields.push(("extensions", json_object(extensions)));
    }
    if let Some(factor) = material.emissive_factor {
        fields.push(("emissiveFactor", json_f32_array(&factor)));
    }
    if let Some(texture) = &material.emissive_texture {
        fields.push(("emissiveTexture", texture_info_to_node(texture)));
    }
    if let Some(name) = &material.name {
        fields.push(("name", json_string(name)));
    }
    fields.push(("pbrMetallicRoughness", pbr_to_node(&material.pbr_metallic_roughness)));
    if let Some(alpha_mode) = material.alpha_mode {
        fields.push(("alphaMode", alpha_mode_to_node(alpha_mode)));
    }
    if let Some(alpha_cutoff) = material.alpha_cutoff {
        fields.push(("alphaCutoff", json_f32(alpha_cutoff)));
    }
    if let Some(double_sided) = material.double_sided {
        fields.push(("doubleSided", json_bool(double_sided)));
    }
    if let Some(normal_texture) = &material.normal_texture {
        fields.push(("normalTexture", normal_texture_to_node(normal_texture)));
    }
    json_object(fields)
}

fn pbr_to_node(pbr: &PbrMetallicRoughness) -> JsonValueNode {
    let mut fields: Vec<(&'static str, JsonValueNode)> = Vec::new();
    fields.push(("baseColorFactor", json_f32_array(&pbr.base_color_factor)));
    fields.push(("metallicFactor", json_f32(pbr.metallic_factor)));
    fields.push(("roughnessFactor", json_f32(pbr.roughness_factor)));
    if let Some(texture) = &pbr.base_color_texture {
        fields.push(("baseColorTexture", texture_info_to_node(texture)));
    }
    if let Some(texture) = &pbr.metallic_roughness_texture {
        fields.push(("metallicRoughnessTexture", texture_info_to_node(texture)));
    }
    json_object(fields)
}

fn texture_info_to_node(texture: &TextureInfo) -> JsonValueNode {
    let mut fields = vec![("index", json_usize(texture.index)), ("texCoord", json_u32(texture.tex_coord))];
    if let Some(transform) = texture.transform {
        fields.push(("extensions", texture_transform_to_node(transform)));
    }
    json_object(fields)
}

fn texture_transform_to_node(transform: TextureTransform) -> JsonValueNode {
    let mut fields = vec![("scale", json_f32_array(&transform.scale)), ("offset", json_f32_array(&transform.offset))];
    if transform.rotation != 0.0 {
        fields.push(("rotation", json_f32(transform.rotation)));
    }
    if let Some(coord) = transform.tex_coord {
        fields.push(("texCoord", json_u32(coord)));
    }
    json_object(vec![("KHR_texture_transform", json_object(fields))])
}

fn normal_texture_to_node(texture: &NormalTextureInfo) -> JsonValueNode {
    let mut fields: Vec<(&'static str, JsonValueNode)> = Vec::new();
    fields.push(("index", json_usize(texture.index)));
    fields.push(("texCoord", json_u32(texture.tex_coord)));
    if let Some(transform) = texture.transform {
        fields.push(("extensions", texture_transform_to_node(transform)));
    }
    if let Some(scale) = texture.scale {
        fields.push(("scale", json_f32(scale)));
    }
    json_object(fields)
}

pub(crate) fn accessor_kind_to_node(kind: AccessorKind) -> JsonValueNode {
    json_string(match kind {
        AccessorKind::Scalar => "SCALAR",
        AccessorKind::Vec2 => "VEC2",
        AccessorKind::Vec3 => "VEC3",
        AccessorKind::Vec4 => "VEC4",
        AccessorKind::Mat2 => "MAT2",
        AccessorKind::Mat3 => "MAT3",
        AccessorKind::Mat4 => "MAT4",
    })
}

fn accessor_to_node(accessor: &Accessor) -> JsonValueNode {
    let mut fields: Vec<(&'static str, JsonValueNode)> = Vec::new();
    if let Some(buffer_view) = accessor.buffer_view {
        fields.push(("bufferView", json_usize(buffer_view)));
    }
    if let Some(byte_offset) = accessor.byte_offset {
        fields.push(("byteOffset", json_usize(byte_offset)));
    }
    fields.push(("componentType", json_u32(accessor.component_type)));
    if let Some(normalized) = accessor.normalized {
        fields.push(("normalized", json_bool(normalized)));
    }
    fields.push(("count", json_usize(accessor.count)));
    fields.push(("type", accessor_kind_to_node(accessor.kind)));
    if let Some(min) = &accessor.min {
        fields.push(("min", json_f32_array(min)));
    }
    if let Some(max) = &accessor.max {
        fields.push(("max", json_f32_array(max)));
    }
    if let Some(name) = &accessor.name {
        fields.push(("name", json_string(name)));
    }
    if let Some(sparse) = &accessor.sparse {
        fields.push(("sparse", json_object(vec![
            ("count", json_usize(sparse.count)),
            ("indices", json_object(vec![("bufferView", json_usize(sparse.indices_view)),
                ("byteOffset", json_usize(sparse.indices_offset)), ("componentType", json_u32(sparse.indices_component))])),
            ("values", json_object(vec![("bufferView", json_usize(sparse.values_view)), ("byteOffset", json_usize(sparse.values_offset))])),
        ])));
    }
    json_object(fields)
}

fn buffer_view_to_node(view: &BufferView) -> JsonValueNode {
    let mut fields: Vec<(&'static str, JsonValueNode)> = Vec::new();
    fields.push(("buffer", json_usize(view.buffer)));
    fields.push(("byteOffset", json_usize(view.byte_offset)));
    fields.push(("byteLength", json_usize(view.byte_length)));
    if let Some(target) = view.target {
        fields.push(("target", json_u32(target)));
    }
    if let Some(name) = &view.name {
        fields.push(("name", json_string(name)));
    }
    json_object(fields)
}

fn buffer_to_node(buffer: &Buffer) -> JsonValueNode {
    let mut fields: Vec<(&'static str, JsonValueNode)> = Vec::new();
    fields.push(("byteLength", json_usize(buffer.byte_length)));
    if let Some(uri) = &buffer.uri {
        fields.push(("uri", json_string(uri)));
    }
    json_object(fields)
}

fn image_to_node(image: &Image) -> JsonValueNode {
    let mut fields: Vec<(&'static str, JsonValueNode)> = Vec::new();
    if let Some(buffer_view) = image.buffer_view {
        fields.push(("bufferView", json_usize(buffer_view)));
    }
    if let Some(mime_type) = &image.mime_type {
        fields.push(("mimeType", json_string(mime_type)));
    }
    if let Some(name) = &image.name {
        fields.push(("name", json_string(name)));
    }
    if let Some(uri) = &image.uri {
        fields.push(("uri", json_string(uri)));
    }
    json_object(fields)
}

fn sampler_to_node(sampler: &Sampler) -> JsonValueNode {
    let mut fields: Vec<(&'static str, JsonValueNode)> = Vec::new();
    if let Some(mag_filter) = sampler.mag_filter {
        fields.push(("magFilter", json_u32(mag_filter)));
    }
    if let Some(min_filter) = sampler.min_filter {
        fields.push(("minFilter", json_u32(min_filter)));
    }
    if let Some(wrap_s) = sampler.wrap_s {
        fields.push(("wrapS", json_u32(wrap_s)));
    }
    if let Some(wrap_t) = sampler.wrap_t {
        fields.push(("wrapT", json_u32(wrap_t)));
    }
    json_object(fields)
}

fn texture_to_node(texture: &Texture) -> JsonValueNode {
    let mut fields: Vec<(&'static str, JsonValueNode)> = Vec::new();
    if let Some(sampler) = texture.sampler {
        fields.push(("sampler", json_usize(sampler)));
    }
    if let Some(source) = texture.source {
        fields.push(("source", json_usize(source)));
    }
    json_object(fields)
}

fn skin_to_node(skin: &Skin) -> JsonValueNode {
    let mut fields: Vec<(&'static str, JsonValueNode)> = Vec::new();
    if let Some(name) = &skin.name {
        fields.push(("name", json_string(name)));
    }
    fields.push(("joints", json_usize_array(&skin.joints)));
    if let Some(inverse_bind_matrices) = skin.inverse_bind_matrices {
        fields.push(("inverseBindMatrices", json_usize(inverse_bind_matrices)));
    }
    if let Some(skeleton) = skin.skeleton {
        fields.push(("skeleton", json_usize(skeleton)));
    }
    json_object(fields)
}

fn animation_to_node(animation: &Animation) -> JsonValueNode {
    let mut fields: Vec<(&'static str, JsonValueNode)> = Vec::new();
    if let Some(name) = &animation.name {
        fields.push(("name", json_string(name)));
    }
    fields.push(("samplers", json_array(animation.samplers.iter().map(animation_sampler_to_node).collect())));
    fields.push(("channels", json_array(animation.channels.iter().map(animation_channel_to_node).collect())));
    json_object(fields)
}

fn animation_sampler_to_node(sampler: &AnimationSampler) -> JsonValueNode {
    json_object(vec![
        ("input", json_usize(sampler.input)),
        ("output", json_usize(sampler.output)),
        ("interpolation", interpolation_to_node(sampler.interpolation)),
    ])
}

fn animation_channel_to_node(channel: &AnimationChannel) -> JsonValueNode {
    json_object(vec![
        ("sampler", json_usize(channel.sampler)),
        ("target", animation_target_to_node(&channel.target)),
    ])
}

fn animation_target_to_node(target: &AnimationTarget) -> JsonValueNode {
    let mut fields: Vec<(&'static str, JsonValueNode)> = Vec::new();
    if let Some(node) = target.node {
        fields.push(("node", json_usize(node)));
    }
    fields.push(("path", animation_path_to_node(target.path)));
    json_object(fields)
}

pub(crate) fn animation_path_to_node(path: AnimationPath) -> JsonValueNode {
    json_string(match path {
        AnimationPath::Translation => "translation",
        AnimationPath::Rotation => "rotation",
        AnimationPath::Scale => "scale",
        AnimationPath::Weights => "weights",
    })
}

pub(crate) fn interpolation_to_node(interpolation: Interpolation) -> JsonValueNode {
    json_string(match interpolation {
        Interpolation::Linear => "LINEAR",
        Interpolation::Step => "STEP",
        Interpolation::CubicSpline => "CUBICSPLINE",
    })
}

pub(crate) fn parse_primitive_mode(value: &JsonValueNode) -> Result<PrimitiveMode, Error> {
    let number = parse_u32(value, "mode")?;
    PrimitiveMode::from_number(number).ok_or_else(|| json_error(format!("mode {number} is not a primitive mode")))
}

fn parse_alpha_mode(value: &JsonValueNode) -> Result<AlphaMode, Error> {
    match parse_string(value, "alphaMode")? {
        "OPAQUE" => Ok(AlphaMode::Opaque),
        "MASK" => Ok(AlphaMode::Mask),
        "BLEND" => Ok(AlphaMode::Blend),
        other => Err(json_error(format!("`{other}` is not an alpha mode"))),
    }
}

fn parse_accessor_kind(value: &JsonValueNode) -> Result<AccessorKind, Error> {
    match parse_string(value, "type")? {
        "SCALAR" => Ok(AccessorKind::Scalar),
        "VEC2" => Ok(AccessorKind::Vec2),
        "VEC3" => Ok(AccessorKind::Vec3),
        "VEC4" => Ok(AccessorKind::Vec4),
        "MAT2" => Ok(AccessorKind::Mat2),
        "MAT3" => Ok(AccessorKind::Mat3),
        "MAT4" => Ok(AccessorKind::Mat4),
        other => Err(json_error(format!("`{other}` is not an accessor kind"))),
    }
}

fn parse_animation_path(value: &JsonValueNode) -> Result<AnimationPath, Error> {
    match parse_string(value, "target.path")? {
        "translation" => Ok(AnimationPath::Translation),
        "rotation" => Ok(AnimationPath::Rotation),
        "scale" => Ok(AnimationPath::Scale),
        "weights" => Ok(AnimationPath::Weights),
        other => Err(json_error(format!("`{other}` is not an animation path"))),
    }
}

fn parse_interpolation(value: &JsonValueNode) -> Result<Interpolation, Error> {
    match parse_string(value, "interpolation")? {
        "LINEAR" => Ok(Interpolation::Linear),
        "STEP" => Ok(Interpolation::Step),
        "CUBICSPLINE" => Ok(Interpolation::CubicSpline),
        other => Err(json_error(format!("`{other}` is not an interpolation"))),
    }
}

fn asset_from_node(value: &JsonValueNode) -> Result<Asset, Error> {
    let object = parse_object(value, "asset")?;
    Ok(Asset {
        version: parse_string(required(object, "version", "asset")?, "asset.version")?.to_string(),
        generator: optional_string(object, "generator", "asset")?,
    })
}

fn scene_from_node(value: &JsonValueNode) -> Result<Scene, Error> {
    let object = parse_object(value, "scenes[]")?;
    Ok(Scene {
        name: optional_string(object, "name", "scenes[]")?,
        nodes: match optional_array(object, "nodes")? {
            Some(items) => items.iter().map(|item| parse_usize(item, "scenes[].nodes")).collect::<Result<Vec<_>, _>>()?,
            None => Vec::new(),
        },
    })
}

fn node_from_node(value: &JsonValueNode) -> Result<Node, Error> {
    let object = parse_object(value, "nodes[]")?;
    Ok(Node {
        name: optional_string(object, "name", "nodes[]")?,
        mesh: optional_usize(object, "mesh", "nodes[]")?,
        skin: optional_usize(object, "skin", "nodes[]")?,
        children: match optional_array(object, "children")? {
            Some(items) => items.iter().map(|item| parse_usize(item, "nodes[].children")).collect::<Result<Vec<_>, _>>()?,
            None => Vec::new(),
        },
        matrix: optional_f32_array(object, "matrix", "nodes[]")?,
        translation: optional_f32_array(object, "translation", "nodes[]")?,
        rotation: optional_f32_array(object, "rotation", "nodes[]")?,
        scale: optional_f32_array(object, "scale", "nodes[]")?,
    })
}

fn mesh_from_node(value: &JsonValueNode) -> Result<Mesh, Error> {
    let object = parse_object(value, "meshes[]")?;
    Ok(Mesh {
        name: optional_string(object, "name", "meshes[]")?,
        primitives: match optional_array(object, "primitives")? {
            Some(items) => items.iter().map(primitive_from_node).collect::<Result<Vec<_>, _>>()?,
            None => Vec::new(),
        },
        weights: optional_f32_vec(object, "weights", "meshes[]")?.unwrap_or_default(),
    })
}

fn primitive_from_node(value: &JsonValueNode) -> Result<Primitive, Error> {
    let object = parse_object(value, "primitives[]")?;
    Ok(Primitive {
        attributes: match object.get("attributes") {
            None | Some(JsonValueNode::Null(_)) => BTreeMap::new(),
            Some(value) => parse_index_map(value, "primitives[].attributes")?,
        },
        indices: optional_usize(object, "indices", "primitives[]")?,
        material: optional_usize(object, "material", "primitives[]")?,
        mode: match object.get("mode") {
            None => PrimitiveMode::Triangles,
            Some(value) => parse_primitive_mode(value)?,
        },
        targets: match optional_array(object, "targets")? {
            Some(items) => items.iter().map(|item| parse_index_map(item, "primitives[].targets")).collect::<Result<Vec<_>, _>>()?,
            None => Vec::new(),
        },
    })
}

fn mtoon_from_node(value: &JsonValueNode) -> Result<Mtoon, Error> {
    let context = "VRMC_materials_mtoon";
    let object = parse_object(value, context)?;
    let shading = if optional_string(object, "specVersion", context)?.as_deref() == Some("1.0") {
        let shift_node = object.get("shadingShiftTexture");
        let shift_scale = shift_node.map(|value| optional_f32(parse_object(value, "shadingShiftTexture")?, "scale", context))
            .transpose()?.flatten().unwrap_or(1.0);
        let width = optional_f32(object, "outlineWidthFactor", context)?.unwrap_or(0.0);
        if !width.is_finite() || width < 0.0 {
            return Err(Error::constraint(context, "invalid outlineWidthFactor"));
        }
        let outline = match optional_string(object, "outlineWidthMode", context)?.as_deref() {
            None | Some("none") => None,
            Some("worldCoordinates") => Some(MtoonOutlineWidth::World(width)),
            Some("screenCoordinates") => Some(MtoonOutlineWidth::Screen(width)),
            Some(_) => return Err(Error::constraint(context, "unknown outlineWidthMode")),
        }.map(|width| -> Result<_, Error> {
            Ok(MtoonOutline {
                width,
                width_texture: object.get("outlineWidthMultiplyTexture").map(texture_info_from_node).transpose()?,
                legacy_red_mask: false,
                color: optional_f32_array(object, "outlineColorFactor", context)?.unwrap_or([0.0; 3]),
                lighting_mix: optional_f32(object, "outlineLightingMixFactor", context)?.unwrap_or(1.0),
            })
        }).transpose()?;
        Some(MtoonShading {
            outline,
            shade_color: optional_f32_array(object, "shadeColorFactor", context)?.unwrap_or([0.0; 3]),
            shade_texture: object.get("shadeMultiplyTexture").map(texture_info_from_node).transpose()?,
            shift: optional_f32(object, "shadingShiftFactor", context)?.unwrap_or(0.0),
            shift_texture: shift_node.map(texture_info_from_node).transpose()?,
            shift_scale,
            toony: optional_f32(object, "shadingToonyFactor", context)?.unwrap_or(0.9),
            matcap_factor: optional_f32_array(object, "matcapFactor", context)?.unwrap_or([1.0; 3]),
            matcap_texture: object.get("matcapTexture").map(texture_info_from_node).transpose()?,
            rim_color: optional_f32_array(object, "parametricRimColorFactor", context)?.unwrap_or([0.0; 3]),
            rim_power: optional_f32(object, "parametricRimFresnelPowerFactor", context)?.unwrap_or(5.0),
            rim_lift: optional_f32(object, "parametricRimLiftFactor", context)?.unwrap_or(0.0),
            rim_texture: object.get("rimMultiplyTexture").map(texture_info_from_node).transpose()?,
            rim_mix: optional_f32(object, "rimLightingMixFactor", context)?.unwrap_or(1.0),
        })
    } else {
        None
    };
    Ok(Mtoon { raw: value.clone(), shading })
}

fn material_from_node(value: &JsonValueNode) -> Result<Material, Error> {
    let object = parse_object(value, "materials[]")?;
    let extensions = object.get("extensions").map(|v| parse_object(v, "extensions")).transpose()?;
    let strength = extensions.and_then(|ext| ext.get("KHR_materials_emissive_strength"))
        .map(|v| parse_object(v, "KHR_materials_emissive_strength")).transpose()?;
    Ok(Material {
        unlit: extensions.is_some_and(|ext| ext.get("KHR_materials_unlit").is_some()),
        mtoon: extensions.and_then(|ext| ext.get("VRMC_materials_mtoon")).map(mtoon_from_node).transpose()?,
        emissive_factor: object.get("emissiveFactor").map(|v| parse_f32_array(v, "emissiveFactor")).transpose()?,
        emissive_texture: match optional_object(object, "emissiveTexture") {
            Some(value) => Some(texture_info_from_node(value)?),
            None => None,
        },
        emissive_strength: strength.map(|v| optional_f32(v, "emissiveStrength", "KHR_materials_emissive_strength"))
            .transpose()?.flatten(),
        name: optional_string(object, "name", "materials[]")?,
        pbr_metallic_roughness: match object.get("pbrMetallicRoughness") {
            Some(value) => pbr_from_node(value)?,
            None => PbrMetallicRoughness {
                base_color_factor: [1.0; 4], metallic_factor: 1.0, roughness_factor: 1.0,
                base_color_texture: None, metallic_roughness_texture: None,
            },
        },
        alpha_mode: match object.get("alphaMode") {
            None | Some(JsonValueNode::Null(_)) => None,
            Some(value) => Some(parse_alpha_mode(value)?),
        },
        alpha_cutoff: optional_f32(object, "alphaCutoff", "materials[]")?,
        double_sided: optional_bool(object, "doubleSided", "materials[]")?,
        normal_texture: match optional_object(object, "normalTexture") {
            Some(value) => Some(normal_texture_from_node(value)?),
            None => None,
        },
    })
}

fn pbr_from_node(value: &JsonValueNode) -> Result<PbrMetallicRoughness, Error> {
    let object = parse_object(value, "pbrMetallicRoughness")?;
    Ok(PbrMetallicRoughness {
        base_color_factor: object.get("baseColorFactor").map(|v| parse_f32_array(v, "baseColorFactor")).transpose()?.unwrap_or([1.0; 4]),
        metallic_factor: object.get("metallicFactor").map(|v| parse_f32(v, "metallicFactor")).transpose()?.unwrap_or(1.0),
        roughness_factor: object.get("roughnessFactor").map(|v| parse_f32(v, "roughnessFactor")).transpose()?.unwrap_or(1.0),
        base_color_texture: match optional_object(object, "baseColorTexture") {
            Some(value) => Some(texture_info_from_node(value)?),
            None => None,
        },
        metallic_roughness_texture: match optional_object(object, "metallicRoughnessTexture") {
            Some(value) => Some(texture_info_from_node(value)?),
            None => None,
        },
    })
}

fn texture_transform_from_node(object: &JsonObject) -> Result<Option<TextureTransform>, Error> {
    let Some(extensions) = object.get("extensions") else { return Ok(None); };
    let Some(value) = parse_object(extensions, "textureInfo.extensions")?.get("KHR_texture_transform") else { return Ok(None); };
    let ext = parse_object(value, "KHR_texture_transform")?;
    Ok(Some(TextureTransform {
        offset: ext.get("offset").map(|v| parse_f32_array(v, "texture offset")).transpose()?.unwrap_or([0.0; 2]),
        scale: ext.get("scale").map(|v| parse_f32_array(v, "texture scale")).transpose()?.unwrap_or([1.0; 2]),
        rotation: optional_f32(ext, "rotation", "KHR_texture_transform")?.unwrap_or_default(),
        tex_coord: ext.get("texCoord").map(|v| parse_u32(v, "texture texCoord")).transpose()?,
    }))
}

fn texture_info_from_node(value: &JsonValueNode) -> Result<TextureInfo, Error> {
    let object = parse_object(value, "textureInfo")?;
    Ok(TextureInfo {
        transform: texture_transform_from_node(object)?,
        index: parse_usize(required(object, "index", "textureInfo")?, "textureInfo.index")?,
        tex_coord: match object.get("texCoord") {
            None | Some(JsonValueNode::Null(_)) => 0,
            Some(value) => parse_u32(value, "textureInfo.texCoord")?,
        },
    })
}

fn normal_texture_from_node(value: &JsonValueNode) -> Result<NormalTextureInfo, Error> {
    let object = parse_object(value, "normalTexture")?;
    Ok(NormalTextureInfo {
        transform: texture_transform_from_node(object)?,
        index: parse_usize(required(object, "index", "normalTexture")?, "normalTexture.index")?,
        tex_coord: match object.get("texCoord") {
            None | Some(JsonValueNode::Null(_)) => 0,
            Some(value) => parse_u32(value, "normalTexture.texCoord")?,
        },
        scale: optional_f32(object, "scale", "normalTexture")?,
    })
}

fn accessor_from_node(value: &JsonValueNode) -> Result<Accessor, Error> {
    let object = parse_object(value, "accessors[]")?;
    let sparse = object.get("sparse").map(|value| {
        let context = "accessor.sparse";
        let sparse = parse_object(value, context)?;
        let indices = parse_object(required(sparse, "indices", context)?, context)?;
        let values = parse_object(required(sparse, "values", context)?, context)?;
        Ok::<_, Error>(crate::document::SparseAccessor {
            count: parse_usize(required(sparse, "count", context)?, context)?,
            indices_view: parse_usize(required(indices, "bufferView", context)?, context)?,
            indices_offset: optional_usize(indices, "byteOffset", context)?.unwrap_or(0),
            indices_component: parse_u32(required(indices, "componentType", context)?, context)?,
            values_view: parse_usize(required(values, "bufferView", context)?, context)?,
            values_offset: optional_usize(values, "byteOffset", context)?.unwrap_or(0),
        })
    }).transpose()?;
    Ok(Accessor {
        sparse,
        buffer_view: optional_usize(object, "bufferView", "accessors[]")?,
        byte_offset: optional_usize(object, "byteOffset", "accessors[]")?,
        component_type: parse_u32(required(object, "componentType", "accessors[]")?, "accessors[].componentType")?,
        normalized: optional_bool(object, "normalized", "accessors[]")?,
        count: parse_usize(required(object, "count", "accessors[]")?, "accessors[].count")?,
        kind: parse_accessor_kind(required(object, "type", "accessors[]")?)?,
        min: optional_f32_vec(object, "min", "accessors[]")?,
        max: optional_f32_vec(object, "max", "accessors[]")?,
        name: optional_string(object, "name", "accessors[]")?,
    })
}

fn buffer_view_from_node(value: &JsonValueNode) -> Result<BufferView, Error> {
    let object = parse_object(value, "bufferViews[]")?;
    Ok(BufferView {
        buffer: parse_usize(required(object, "buffer", "bufferViews[]")?, "bufferViews[].buffer")?,
        byte_offset: match object.get("byteOffset") {
            None | Some(JsonValueNode::Null(_)) => 0,
            Some(value) => parse_usize(value, "bufferViews[].byteOffset")?,
        },
        byte_length: parse_usize(required(object, "byteLength", "bufferViews[]")?, "bufferViews[].byteLength")?,
        target: optional_u32(object, "target", "bufferViews[]")?,
        name: optional_string(object, "name", "bufferViews[]")?,
    })
}

fn buffer_from_node(value: &JsonValueNode) -> Result<Buffer, Error> {
    let object = parse_object(value, "buffers[]")?;
    Ok(Buffer {
        byte_length: parse_usize(required(object, "byteLength", "buffers[]")?, "buffers[].byteLength")?,
        uri: optional_string(object, "uri", "buffers[]")?,
    })
}

fn image_from_node(value: &JsonValueNode) -> Result<Image, Error> {
    let object = parse_object(value, "images[]")?;
    Ok(Image {
        buffer_view: optional_usize(object, "bufferView", "images[]")?,
        mime_type: optional_string(object, "mimeType", "images[]")?,
        name: optional_string(object, "name", "images[]")?,
        uri: optional_string(object, "uri", "images[]")?,
    })
}

fn sampler_from_node(value: &JsonValueNode) -> Result<Sampler, Error> {
    let object = parse_object(value, "samplers[]")?;
    Ok(Sampler {
        mag_filter: optional_u32(object, "magFilter", "samplers[]")?,
        min_filter: optional_u32(object, "minFilter", "samplers[]")?,
        wrap_s: optional_u32(object, "wrapS", "samplers[]")?,
        wrap_t: optional_u32(object, "wrapT", "samplers[]")?,
    })
}

fn texture_from_node(value: &JsonValueNode) -> Result<Texture, Error> {
    let object = parse_object(value, "textures[]")?;
    Ok(Texture {
        sampler: optional_usize(object, "sampler", "textures[]")?,
        source: optional_usize(object, "source", "textures[]")?,
    })
}

fn skin_from_node(value: &JsonValueNode) -> Result<Skin, Error> {
    let object = parse_object(value, "skins[]")?;
    Ok(Skin {
        name: optional_string(object, "name", "skins[]")?,
        joints: match optional_array(object, "joints")? {
            Some(items) => items.iter().map(|item| parse_usize(item, "skins[].joints")).collect::<Result<Vec<_>, _>>()?,
            None => Vec::new(),
        },
        inverse_bind_matrices: optional_usize(object, "inverseBindMatrices", "skins[]")?,
        skeleton: optional_usize(object, "skeleton", "skins[]")?,
    })
}

fn animation_from_node(value: &JsonValueNode) -> Result<Animation, Error> {
    let object = parse_object(value, "animations[]")?;
    Ok(Animation {
        name: optional_string(object, "name", "animations[]")?,
        samplers: match optional_array(object, "samplers")? {
            Some(items) => items.iter().map(animation_sampler_from_node).collect::<Result<Vec<_>, _>>()?,
            None => Vec::new(),
        },
        channels: match optional_array(object, "channels")? {
            Some(items) => items.iter().map(animation_channel_from_node).collect::<Result<Vec<_>, _>>()?,
            None => Vec::new(),
        },
    })
}

fn animation_sampler_from_node(value: &JsonValueNode) -> Result<AnimationSampler, Error> {
    let object = parse_object(value, "animation.samplers[]")?;
    Ok(AnimationSampler {
        input: parse_usize(required(object, "input", "animation.samplers[]")?, "animation.samplers[].input")?,
        output: parse_usize(required(object, "output", "animation.samplers[]")?, "animation.samplers[].output")?,
        interpolation: match object.get("interpolation") {
            None | Some(JsonValueNode::Null(_)) => Interpolation::Linear,
            Some(value) => parse_interpolation(value)?,
        },
    })
}

fn animation_channel_from_node(value: &JsonValueNode) -> Result<AnimationChannel, Error> {
    let object = parse_object(value, "animation.channels[]")?;
    Ok(AnimationChannel {
        sampler: parse_usize(required(object, "sampler", "animation.channels[]")?, "animation.channels[].sampler")?,
        target: animation_target_from_node(required(object, "target", "animation.channels[]")?)?,
    })
}

fn animation_target_from_node(value: &JsonValueNode) -> Result<AnimationTarget, Error> {
    let object = parse_object(value, "animation.channels[].target")?;
    Ok(AnimationTarget {
        node: optional_usize(object, "node", "animation.channels[].target")?,
        path: parse_animation_path(required(object, "path", "animation.channels[].target")?)?,
    })
}

/// Decodes a document from its JSON value AST.
pub(crate) fn document_from_node(value: &JsonValueNode) -> Result<Document, Error> {
    let object = parse_object(value, "glTF root")?;
    let mut document = Document::new();
    document.asset = asset_from_node(required(object, "asset", "glTF root")?)?;
    document.scene = optional_usize(object, "scene", "glTF root")?;
    document.scenes = match optional_array(object, "scenes")? {
        Some(items) => items.iter().map(scene_from_node).collect::<Result<Vec<_>, _>>()?,
        None => Vec::new(),
    };
    document.nodes = match optional_array(object, "nodes")? {
        Some(items) => items.iter().map(node_from_node).collect::<Result<Vec<_>, _>>()?,
        None => Vec::new(),
    };
    document.meshes = match optional_array(object, "meshes")? {
        Some(items) => items.iter().map(mesh_from_node).collect::<Result<Vec<_>, _>>()?,
        None => Vec::new(),
    };
    document.materials = match optional_array(object, "materials")? {
        Some(items) => items.iter().map(material_from_node).collect::<Result<Vec<_>, _>>()?,
        None => Vec::new(),
    };
    document.accessors = match optional_array(object, "accessors")? {
        Some(items) => items.iter().map(accessor_from_node).collect::<Result<Vec<_>, _>>()?,
        None => Vec::new(),
    };
    document.buffer_views = match optional_array(object, "bufferViews")? {
        Some(items) => items.iter().map(buffer_view_from_node).collect::<Result<Vec<_>, _>>()?,
        None => Vec::new(),
    };
    document.buffers = match optional_array(object, "buffers")? {
        Some(items) => items.iter().map(buffer_from_node).collect::<Result<Vec<_>, _>>()?,
        None => Vec::new(),
    };
    document.images = match optional_array(object, "images")? {
        Some(items) => items.iter().map(image_from_node).collect::<Result<Vec<_>, _>>()?,
        None => Vec::new(),
    };
    document.samplers = match optional_array(object, "samplers")? {
        Some(items) => items.iter().map(sampler_from_node).collect::<Result<Vec<_>, _>>()?,
        None => Vec::new(),
    };
    document.textures = match optional_array(object, "textures")? {
        Some(items) => items.iter().map(texture_from_node).collect::<Result<Vec<_>, _>>()?,
        None => Vec::new(),
    };
    document.skins = match optional_array(object, "skins")? {
        Some(items) => items.iter().map(skin_from_node).collect::<Result<Vec<_>, _>>()?,
        None => Vec::new(),
    };
    document.animations = match optional_array(object, "animations")? {
        Some(items) => items.iter().map(animation_from_node).collect::<Result<Vec<_>, _>>()?,
        None => Vec::new(),
    };
    Ok(document)
}

/// Parses a document from JSON text.
pub(crate) fn document_from_str(text: &str) -> Result<Document, Error> {
    let root = data_text_json::parse(text).map_err(Error::Json)?;
    document_from_node(&root)
}
