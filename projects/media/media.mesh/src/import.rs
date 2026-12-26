//! Exchange import: OBJ text becomes an editable document.
//!
//! The format records stay with `data.text.obj`; this module decides what each
//! record becomes in the neutral model: one definition per imported file, one
//! placement at identity, named OBJ materials as document slots and per-corner
//! texture coordinates. Authoring history, modifiers and hidden controllers are
//! not invented, and normals (which a mesh does not store) are reported rather
//! than dropped silently.

use geometry::{Affine3, Quat, Vec3, add3, distance3, dot3, normalize3, scale3, sub3};
use media_skeletal_animation::{JointId, JointRecord, JointRole, Skeleton};
use media_types::Error;

use crate::{
    ClipRecord, CornerNormal, CornerUv, DefinitionId, FaceId, Influence, MAX_INFLUENCES, MaterialAlphaMode, Mesh, MeshDocument, Morph, MorphTrack, ObjectId, ObjectKey,
    ObjectTrack, RotationKey, RotationTrack, TranslationKey, TranslationTrack, VertexId, WeightKey, WeightedVertex,
};
use crate::resource::ResourceSet;
use data_text_obj::MtlDocument;

/// Frame rate assumed when imported glTF animation times are turned into frames.
const IMPORT_FPS: f32 = 24.0;

/// One imported skin: document joint index per glTF skin joint slot.
struct ImportedSkin {
    joints: Vec<u32>,
}

/// Skeleton recovered from the glTF skins, with node and skin lookups.
struct ImportedSkeleton {
    records: Vec<JointRecord>,
    skins: Vec<ImportedSkin>,
    node_joint: std::collections::HashMap<usize, u32>,
}

/// Counts and limits of one imported asset.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportReport {
    /// Definitions created.
    pub definitions: usize,
    /// Placements created.
    pub objects: usize,
    /// Material slots in the resulting document.
    pub materials: usize,
    /// Live vertices imported.
    pub vertices: usize,
    /// Faces imported.
    pub faces: usize,
    /// Face corners that carry a texture coordinate.
    pub uv_corners: usize,
    /// Skeleton joints created.
    pub joints: usize,
    /// Embedded textures created.
    pub textures: usize,
    /// Stored clips created.
    pub animations: usize,
    /// Source features that could not be represented.
    pub warnings: Vec<String>,
}

/// Imports Wavefront OBJ text into a fresh document and its report.
///
/// The companion `mtllib` is recorded in the parsed document but not read; use
/// [`import_obj_with_resources`] to carry the MTL materials and their maps.
///
/// # Errors
/// Malformed text, a dangling record reference, a face with fewer than three
/// distinct corners, or a file with no vertices or faces is `invalid_input`.
pub fn import_obj(text: &str) -> Result<(MeshDocument, ImportReport), Error> {
    let parsed = data_text_obj::Document::parse(text).map_err(|error| Error::invalid_input(format!("obj: {error}")))?;
    parsed.validate().map_err(|error| Error::invalid_input(format!("obj: {error}")))?;
    if parsed.positions.is_empty() {
        return Err(Error::invalid_input("obj: the file has no vertices"));
    }
    if parsed.faces.is_empty() {
        return Err(Error::invalid_input("obj: the file has no faces"));
    }
    let mut warnings = Vec::new();
    build_obj_document(parsed, None, &ResourceSet::default(), &mut warnings)
}

/// Imports OBJ text together with its companion MTL library and textures.
///
/// The `mtllib` named by the OBJ is resolved from `resources` by the same
/// relative-path rules as the glTF importer. MTL colours, opacity, the
/// illumination model and `map_Kd` diffuse maps are carried; `map_d` alpha
/// maps and other vendor records are reported as losses. A referenced library
/// or texture that is absent is a stable error rather than a silent skip.
///
/// OBJ is Y-up, right-handed, and carries no unit field; positions are kept in
/// the author's own units and no axis or handedness flip is applied.
///
/// # Errors
/// Malformed OBJ/MTL text, an unresolvable companion file, a dangling record
/// reference, or a file with no vertices or faces is `invalid_input`.
pub fn import_obj_with_resources(
    text: &str,
    resources: &std::collections::BTreeMap<String, Vec<u8>>,
) -> Result<(MeshDocument, ImportReport), Error> {
    let parsed = data_text_obj::Document::parse(text).map_err(|error| Error::invalid_input(format!("obj: {error}")))?;
    parsed.validate().map_err(|error| Error::invalid_input(format!("obj: {error}")))?;
    if parsed.positions.is_empty() {
        return Err(Error::invalid_input("obj: the file has no vertices"));
    }
    if parsed.faces.is_empty() {
        return Err(Error::invalid_input("obj: the file has no faces"));
    }
    let set = ResourceSet::from_map(resources);
    let mut warnings = Vec::new();
    let mtl = match &parsed.mtllib {
        Some(uri) => {
            let bytes = set
                .resolve(uri)
                .map_err(|_| Error::invalid_input(format!("obj: material library `{uri}` is missing from the companion files"))
                    .with_context("resource", uri.clone()))?;
            let mtl_text = std::str::from_utf8(bytes)
                .map_err(|_| Error::invalid_input(format!("obj: material library `{uri}` is not UTF-8 text")))?;
            let document = MtlDocument::parse(mtl_text).map_err(|error| Error::invalid_input(format!("obj/mtl: {error}")))?;
            warnings.extend(document.unknown.iter().map(|record| format!("obj/mtl: {record}")));
            Some(document)
        }
        None => None,
    };
    build_obj_document(parsed, mtl.as_ref(), &set, &mut warnings)
}

/// Shared OBJ mesh builder for the resource-free and companion-resource paths.
fn build_obj_document(
    parsed: data_text_obj::Document,
    mtl: Option<&MtlDocument>,
    resources: &ResourceSet,
    warnings: &mut Vec<String>,
) -> Result<(MeshDocument, ImportReport), Error> {
    let mut mesh = Mesh::new();
    let ids: Vec<VertexId> = parsed.positions.iter().map(|position| mesh.add_vertex(*position)).collect();
    let mut document = MeshDocument::new();
    let mut slots = Vec::with_capacity(parsed.materials.len());
    let mut texture_names = std::collections::HashSet::new();
    let mut texture_count = 0usize;
    for name in &parsed.materials {
        if name == "default" {
            slots.push(0);
            continue;
        }
        let entry = mtl.and_then(|library| library.by_name(name));
        let base_hex = entry
            .and_then(|material| material.kd)
            .map(|kd| color_hex([kd[0], kd[1], kd[2], 1.0]))
            .unwrap_or("#b8b8bd".to_owned());
        let slot = document.add_material(name, &base_hex)?;
        if let Some(material) = entry {
            let opacity = material.opacity().unwrap_or(1.0);
            let kd = material.kd.unwrap_or([0.72, 0.72, 0.74]);
            document.set_material_base_factor(slot, Some([kd[0], kd[1], kd[2], opacity]))?;
            let double_sided = material.illum == Some(2);
            let alpha_mode = if opacity < 1.0 { MaterialAlphaMode::Blend } else { MaterialAlphaMode::Opaque };
            document.set_material_surface(slot, alpha_mode, 0.5, double_sided)?;
            if let Some(map) = &material.map_kd {
                match resolve_obj_texture(map, resources, &mut texture_names) {
                    Ok(Some((texture_name, bytes))) => {
                        let texture = document.add_texture(&texture_name, "image/png", bytes)?;
                        document.assign_texture(slot, Some(texture))?;
                        texture_count += 1;
                    }
                    Ok(None) => warnings.push(format!("obj/mtl: material `{name}` map_Kd `{map}` is not a PNG and was skipped")),
                    Err(error) => return Err(error),
                }
            }
            if let Some(map_d) = &material.map_d {
                warnings.push(format!("obj/mtl: material `{name}` alpha map `{map_d}` is not carried into the document"));
            }
        }
        slots.push(slot);
    }
    let mut uv_samples = Vec::new();
    let mut normal_samples = Vec::new();
    for (index, face) in parsed.faces.iter().enumerate() {
        let loop_ids: Vec<VertexId> = face.corners.iter().map(|corner| ids[corner.position]).collect();
        let id = mesh
            .add_face(&loop_ids)
            .map_err(|error| Error::invalid_input(format!("obj: face {index}: {}", error.message)))?;
        if let Some(material) = face.material {
            mesh.set_material(id, slots[material])?;
        }
        for (corner, entry) in face.corners.iter().enumerate() {
            if let Some(uv) = entry.texture_coordinate {
                uv_samples.push(CornerUv { face: id, corner: corner as u32, uv: parsed.texture_coordinates[uv] });
            }
            if let Some(normal) = entry.normal {
                let value = parsed.normals[normal];
                if value.iter().all(|component| component.is_finite()) && value.iter().map(|component| component * component).sum::<f32>() > 1e-12 {
                    normal_samples.push(CornerNormal { face: id, corner: corner as u32, normal: value });
                }
            }
        }
    }
    if !uv_samples.is_empty() {
        mesh.set_corner_uvs(&uv_samples)?;
    }
    if !normal_samples.is_empty() {
        mesh.set_corner_normals(&normal_samples)?;
    }
    let name = parsed.name.as_deref().map(str::trim).filter(|name| !name.is_empty()).unwrap_or("imported");
    let definition = document.add_definition(name, mesh)?;
    document.add_object(name, definition, Affine3::IDENTITY)?;
    let report = ImportReport {
        definitions: document.definitions().len(),
        objects: document.objects().len(),
        materials: document.materials().len(),
        vertices: parsed.positions.len(),
        faces: parsed.faces.len(),
        uv_corners: uv_samples.len(),
        joints: 0,
        textures: texture_count,
        animations: 0,
        warnings: warnings.clone(),
    };
    Ok((document, report))
}

/// Imports an STL binary or ASCII file into a fresh document and its report.
///
/// Each STL facet becomes one triangle with its three corners as independent
/// vertices; the facet normal is stored per corner. STL carries no unit,
/// material, skeleton or shared vertex table, so the document holds one neutral
/// material and no animation. Coordinates are kept as authored: STL files do
/// not state a unit or up axis, and no axis, handedness or unit conversion is
/// applied. Degenerate facets are kept and counted in the report.
///
/// # Errors
/// A truncated or count-mismatched binary record, a non-finite coordinate, an
/// unclosed ASCII facet, or bytes that match neither carrier is
/// `invalid_input`.
pub fn import_stl(bytes: &[u8]) -> Result<(MeshDocument, ImportReport), Error> {
    let stl = data_binary_stl::parse(bytes).map_err(|error| Error::invalid_input(format!("stl: {error}")))?;
    let mut mesh = Mesh::new();
    let mut normal_samples = Vec::new();
    for (triangle_index, triangle) in stl.triangles.iter().enumerate() {
        let corners: Vec<VertexId> = triangle.vertices.iter().map(|position| mesh.add_vertex(*position)).collect();
        let id = mesh
            .add_face(&corners)
            .map_err(|error| Error::invalid_input(format!("stl: facet {triangle_index}: {}", error.message)))?;
        for corner in 0..3 {
            normal_samples.push(CornerNormal { face: id, corner: corner as u32, normal: triangle.normal });
        }
    }
    if !normal_samples.is_empty() {
        mesh.set_corner_normals(&normal_samples)?;
    }
    let mut document = MeshDocument::new();
    let definition = document.add_definition("stl", mesh)?;
    document.add_object("stl", definition, Affine3::IDENTITY)?;
    let mut warnings = Vec::new();
    if stl.degenerate > 0 {
        warnings.push(format!("stl: {} degenerate facet(s) were kept in the document", stl.degenerate));
    }
    let report = ImportReport {
        definitions: document.definitions().len(),
        objects: document.objects().len(),
        materials: document.materials().len(),
        vertices: stl.triangles.len() * 3,
        faces: stl.triangles.len(),
        uv_corners: 0,
        joints: 0,
        textures: 0,
        animations: 0,
        warnings,
    };
    Ok((document, report))
}

/// Imports a Metasequoia MQO text document and its companion textures.
///
/// Each MQO object becomes one definition and one identity placement; the
/// material table is shared across objects. Face `m<index>` tags map onto the
/// document material slots, and `texture` references resolve like the OBJ
/// maps. MQO is treated as Y-up, right-handed, and carries no unit field, so
/// coordinates are kept as authored with no axis, handedness or unit
/// conversion. Unknown sections and material properties are listed in the
/// report rather than dropped silently.
///
/// # Errors
/// A non-MQO header, an out-of-range vertex or material index, an
/// unresolvable texture, or a face that cannot be built is `invalid_input`.
pub fn import_mqo(text: &str, resources: &std::collections::BTreeMap<String, Vec<u8>>) -> Result<(MeshDocument, ImportReport), Error> {
    let mqo = data_text_mqo::parse(text).map_err(|error| Error::invalid_input(format!("mqo: {error}")))?;
    assemble_mqo(mqo,resources,true)
}

/// Imports native UTF-8/CP932 MQO, with missing texture references reported in preview mode.
pub fn import_mqo_bytes(bytes: &[u8], resources: &std::collections::BTreeMap<String, Vec<u8>>, strict: bool) -> Result<(MeshDocument, ImportReport), Error> {
    let mqo = data_text_mqo::parse_bytes(bytes).map_err(|error| Error::invalid_input(format!("mqo: {error}")))?;
    assemble_mqo(mqo,resources,strict)
}

fn assemble_mqo(mqo: data_text_mqo::MqoDocument, resources: &std::collections::BTreeMap<String, Vec<u8>>, strict: bool) -> Result<(MeshDocument, ImportReport), Error> {
    let set = ResourceSet::from_map(resources);
    let mut warnings: Vec<String> = Vec::new();
    if !mqo.version.is_empty() && !mqo.version.starts_with("Ver 2") && !mqo.version.starts_with("Ver 3") && !mqo.version.starts_with("Ver 4") && mqo.version != "Text Ver 1.0" {
        warnings.push(format!("mqo: version `{}` is not a tested Metasequoia version", mqo.version));
    }
    let mut document = MeshDocument::new();
    let mut slots = Vec::with_capacity(mqo.materials.len());
    let mut texture_names = std::collections::HashSet::new();
    let mut texture_count = 0usize;
    for (index,material) in mqo.materials.iter().enumerate() {
        let kd = material.color.unwrap_or([0.72, 0.72, 0.74]);
        let name = if document.materials().iter().any(|m|m.name==material.name) {format!("{} [mqo:{index}]",material.name)} else {material.name.clone()};
        let slot = document.add_material(&name, &color_hex([kd[0], kd[1], kd[2], 1.0]))?;
        let alpha = material.alpha.unwrap_or(1.0);
        document.set_material_base_factor(slot, Some([kd[0], kd[1], kd[2], alpha]))?;
        let alpha_mode = if alpha < 1.0 { MaterialAlphaMode::Blend } else { MaterialAlphaMode::Opaque };
        document.set_material_surface(slot, alpha_mode, 0.5, false)?;
        if let Some(map) = &material.texture {
            match resolve_obj_texture(&map.replace('\\',"/"), &set, &mut texture_names) {
                Ok(Some((name, bytes))) => {
                    let texture = document.add_texture(&name, "image/png", bytes)?;
                    document.assign_texture(slot, Some(texture))?;
                    texture_count += 1;
                }
                Ok(None) => warnings.push(format!("mqo: material `{}` texture `{map}` is not a PNG and was skipped", material.name)),
                Err(_) if !strict => warnings.push(format!("mqo: material {} has unresolved texture {map}", material.name)),
                Err(error) => return Err(error),
            }
        }
        slots.push(slot);
    }
    let mut total_vertices = 0usize;
    let mut total_faces = 0usize;
    let mut uv_corners = 0;
    for (index,object) in mqo.objects.iter().enumerate() {
        if object.vertices.is_empty() || object.faces.is_empty() {
            return Err(Error::invalid_input(format!(
                "mqo: object `{}` holds {} vertices and {} faces; an empty object cannot be imported",
                object.name,
                object.vertices.len(),
                object.faces.len()
            )));
        }
        let mut mesh = Mesh::new();
        let ids: Vec<VertexId> = object.vertices.iter().map(|position| mesh.add_vertex(*position)).collect();
        let mut samples = Vec::new();
        for (face_index, face) in object.faces.iter().enumerate() {
            let loop_ids: Vec<VertexId> = face.vertices.iter().map(|&vertex| ids[vertex]).collect();
            let id = mesh
                .add_face(&loop_ids)
                .map_err(|error| Error::invalid_input(format!("mqo: object `{}` face {face_index}: {}", object.name, error.message)))?;
            samples.extend(face.uv.iter().enumerate().map(|(i,&[u,v])| CornerUv {face:id,corner:i as u32,uv:[u,1.0-v]}));
            if let Some(material) = face.material {
                mesh.set_material(id, slots[material])?;
            }
        }
        mesh.set_corner_uvs(&samples)?;
        uv_corners += samples.len();
        total_vertices += object.vertices.len();
        total_faces += object.faces.len();
        let name = if document.definitions().iter().any(|d|d.name==object.name) {format!("{} [mqo:{index}]",object.name)} else {object.name.clone()};
        let definition = document.add_definition(&name, mesh)?;
        document.add_object(&name, definition, Affine3::IDENTITY)?;
    }
    warnings.extend(mqo.unknown.iter().map(|record| format!("mqo: {record}")));
    let report = ImportReport {
        definitions: document.definitions().len(),
        objects: document.objects().len(),
        materials: document.materials().len(),
        vertices: total_vertices,
        faces: total_faces,
        uv_corners,
        joints: 0,
        textures: texture_count,
        animations: 0,
        warnings,
    };
    Ok((document, report))
}

/// Resolves an OBJ/MTL diffuse map to PNG bytes, reusing a shared texture slot
/// for identical paths. Returns `Ok(None)` when the bytes are not a PNG.
fn resolve_obj_texture(
    map: &str,
    resources: &ResourceSet,
    texture_names: &mut std::collections::HashSet<String>,
) -> Result<Option<(String, Vec<u8>)>, Error> {
    let bytes = resources
        .resolve(map)
        .map_err(|_| Error::invalid_input(format!("obj/mtl: map_Kd `{map}` is missing from the companion files"))
            .with_context("resource", map.to_owned()))?;
    const PNG: [u8; 8] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];
    if !bytes.starts_with(&PNG) {
        return Ok(None);
    }
    let texture_name = map.rsplit('/').next().unwrap_or(map).to_owned();
    let unique_name = if texture_names.insert(texture_name.clone()) {
        texture_name
    } else {
        let unique = format!("{texture_name}#{}", texture_names.len());
        texture_names.insert(unique.clone());
        unique
    };
    Ok(Some((unique_name, bytes.to_vec())))
}

/// Imports a binary glTF file into a fresh document and its report.
///
/// Triangles, placements, materials with base colour, embedded PNG textures,
/// per-corner UVs, shape keys, skins and animation clips are imported. Skins
/// become the document skeleton and per-vertex weights; animation times are
/// converted to frames at 24 frames per second. Features that cannot be carried
/// (such as scale tracks or unsupported image data) are reported as warnings. External resources
/// resolve through [`import_glb_with_resources`] and are refused with their URI
/// when absent.
///
/// # Errors
/// A malformed container or glTF document, an unresolvable external resource,
/// an unsupported primitive mode, or a mesh with no triangle faces is
/// `invalid_input`.
pub fn import_glb(bytes: &[u8]) -> Result<(MeshDocument, ImportReport), Error> {
    import_glb_with_resources(bytes, &std::collections::BTreeMap::new())
}

/// Imports a binary glTF file while resolving external buffers and images from
/// a supplied path-to-bytes map. A referenced resource that is absent is
/// refused with its exact URI instead of being skipped.
///
/// # Errors
/// The same errors as [`import_glb`], plus a missing external resource or a
/// buffer shorter than its declared byte length.
pub fn import_glb_with_resources(
    bytes: &[u8],
    resources: &std::collections::BTreeMap<String, Vec<u8>>,
) -> Result<(MeshDocument, ImportReport), Error> {
    let (document, report, _) = import_glb_with_source_map(bytes, resources)?;
    Ok((document, report))
}

/// Maps carrier indices to the document identities allocated by import.
pub struct GltfSourceMap {
    pub nodes: std::collections::HashMap<usize, ObjectId>,
    /// Original mesh indices mapped to definitions shared by their placements.
    pub meshes: Vec<Option<DefinitionId>>,
    pub materials: Vec<u16>,
    /// Exact carrier material names, before trimming, deduplication or default naming.
    pub source_material_names: Vec<Option<String>>,
    /// Source material indices whose legacy MToon shader was successfully projected.
    pub legacy_mtoon_materials: std::collections::BTreeSet<usize>,
    /// Source glTF nodes which became skeleton joints.
    pub joints: std::collections::HashMap<usize, u32>,
    pub unlit_materials: std::collections::BTreeSet<usize>,
    pub unsupported_uv_materials: std::collections::BTreeSet<usize>,
}

/// Project a legacy MToon expression onto existing editable material slots.
/// The clip owner must reject the complete expression if any binding fails.
pub fn legacy_material_poses(
    values: &[data_text_vrm::LegacyMaterialValue], source: &GltfSourceMap, document: &MeshDocument,
) -> Result<Vec<crate::MaterialPose>, Error> {
    use crate::{MaterialPose, MaterialUvTransform};
    use std::collections::{BTreeMap, BTreeSet};
    let mut poses = BTreeMap::<u16, MaterialPose>::new();
    let mut uv_axes = BTreeMap::<u16, u8>::new();
    let mut seen = BTreeSet::new();
    for binding in values {
        let name = binding.material.as_str();
        let property = binding.property.as_str();
        let mut matches = source.source_material_names.iter().enumerate().filter_map(|(i, value)| (value.as_deref() == Some(name)).then_some(i));
        let material = matches.next().ok_or_else(|| Error::invalid_input(format!("legacy material {name:?} does not exist")))?;
        if matches.next().is_some() {
            return Err(Error::invalid_input(format!("legacy material {name:?} is ambiguous")));
        }
        let slot = source.materials[material];
        if !source.legacy_mtoon_materials.contains(&material) {
            return Err(Error::unsupported(format!("legacy material {name:?} property {property:?} has no projected MToon shader")));
        }
        if !seen.insert((slot, property)) {
            return Err(Error::invalid_input(format!("duplicate {property:?} binding on legacy material {name:?}")));
        }
        let rest = &document.materials()[usize::from(slot)];
        let pose = poses.entry(slot).or_insert(MaterialPose { slot, ..Default::default() });
        let [x, y, z, w] = binding.target;
        let rgb = [x, y, z];
        let linear_rgb = || -> Result<[f32; 3], Error> {
            if rgb.into_iter().any(|v| !(0.0..=1.0).contains(&v)) {
                return Err(Error::invalid_input(format!("legacy MToon {property:?} on {name:?} requires sRGB in 0..=1")));
            }
            Ok(rgb.map(|value| geometry::types::srgb_to_linear(f64::from(value)) as f32))
        };
        match property {
            "_Color" => {
                let [r, g, b] = linear_rgb()?;
                pose.base_color = Some([r, g, b, w]);
            }
            "_ShadeColor" => pose.shade_color = Some(linear_rgb()?),
            "_RimColor" => pose.rim_color = Some(linear_rgb()?),
            "_EmissionColor" => pose.emission_color = Some(rgb),
            "_OutlineColor" if rest.mtoon.and_then(|m| m.outline).is_some() => pose.outline_color = Some(linear_rgb()?),
            "_MainTex_ST" | "_MainTex_ST_S" | "_MainTex_ST_T" => {
                if source.unsupported_uv_materials.contains(&material) {
                    return Err(Error::unsupported(format!("legacy material {name:?} cannot use its authored UV layout")));
                }
                let axes = match property { "_MainTex_ST_S" => 1, "_MainTex_ST_T" => 2, _ => 3 };
                let written = uv_axes.entry(slot).or_default();
                if *written & axes != 0 {
                    return Err(Error::invalid_input(format!("overlapping UV bindings on legacy material {name:?}")));
                }
                *written |= axes;
                // Unlike the serialized static _MainTex vector, Unity's animated
                // _ST value is [scaleX, scaleY, offsetX, offsetY] in bottom-left UV.
                let uv = pose.uv_transform.get_or_insert(rest.uv_transform.unwrap_or(MaterialUvTransform::IDENTITY));
                if axes & 1 != 0 { uv.scale[0] = x; uv.offset[0] = z; }
                if axes & 2 != 0 { uv.scale[1] = y; uv.offset[1] = w; }
            }
            _ => return Err(Error::unsupported(format!("legacy material {name:?} has no supported expression property {property:?}"))),
        }
    }
    Ok(poses.into_values().collect())
}

/// Imports GLB and retains source identities for format extensions.
pub fn import_glb_with_source_map(
    bytes: &[u8], resources: &std::collections::BTreeMap<String, Vec<u8>>,
) -> Result<(MeshDocument, ImportReport, GltfSourceMap), Error> {
    import_carrier(bytes, resources, &[], false)
}

/// Projects legacy VRM material properties through the same editable glTF material path.
/// The sidecar is parsed by the format reader before this call; no GLB is rewritten.
pub fn import_vrm_carrier(
    bytes: &[u8], resources: &std::collections::BTreeMap<String, Vec<u8>>,
    sidecar: &data_text_vrm::VrmDocument, strict: bool,
) -> Result<(MeshDocument, ImportReport, GltfSourceMap), Error> {
    import_carrier(bytes, resources, &sidecar.legacy_mtoon, strict)
}

fn import_carrier(
    bytes: &[u8], resources: &std::collections::BTreeMap<String, Vec<u8>>,
    legacy: &[data_text_vrm::LegacyMtoon], strict: bool,
) -> Result<(MeshDocument, ImportReport, GltfSourceMap), Error> {
    let chunks = data_binary_glb::read(bytes).map_err(|error| Error::invalid_input(format!("glb: {error}")))?;
    let mut gltf = data_text_gltf::Document::from_json_slice(chunks.json)
        .map_err(|error| Error::invalid_input(format!("glb: {error}")))?;
    let mut warnings = Vec::new();
    for (kind, _) in &chunks.unknown {
        warnings.push(format!("glb: unknown chunk type {kind:#010x} was ignored"));
    }
    let set = ResourceSet::from_map(resources);
    let mut migrated = std::collections::BTreeMap::new();
    for source in legacy {
        let index = source.material;
        let result = gltf.materials.get(index).ok_or_else(|| Error::invalid_input("legacy record has no carrier material"))
            .and_then(|material| legacy_mtoon(material, source, gltf.textures.len()));
        match result {
            Ok((material, projection)) => {
                gltf.materials[index] = material;
                migrated.insert(index, projection);
            }
            Err(error) if strict => return Err(error.with_context("vrm0_material", index.to_string())),
            Err(error) => warnings.push(format!("VRM 0.x material {index} uses carrier fallback: {}", error.message)),
        }
    }
    import_gltf_document(gltf, chunks.binary, &set, "glb", warnings, migrated)
}

struct LegacyMtoonProjection {
    shading: data_text_gltf::MtoonShading,
    rest_uv: Option<crate::MaterialUvTransform>,
}

/// Maps the supported legacy shader channels to the neutral MToon inputs. The
/// lighting range mapping follows UniVRM's MToon10Migrator: preserve the legacy
/// lower and upper limits in the centre/width form used by MToon 1.0.
fn legacy_mtoon(
    carrier: &data_text_gltf::Material, source: &data_text_vrm::LegacyMtoon, texture_count: usize,
) -> Result<(data_text_gltf::Material, LegacyMtoonProjection), Error> {
    use data_text_gltf::{AlphaMode, MtoonOutline, MtoonOutlineWidth, MtoonShading, NormalTextureInfo, TextureInfo, TextureTransform};
    let fail = |what| Error::invalid_input(format!("invalid legacy MToon {what}"));
    if source.invalid { return Err(fail("property")); }
    if source.textures.iter().flatten().any(|&i| i >= texture_count) { return Err(fail("texture index")); }
    let linear = |x: f32| geometry::types::srgb_to_linear(f64::from(x.clamp(0., 1.))) as f32;
    let rgb = |c: [f32; 4]| [linear(c[0]), linear(c[1]), linear(c[2])];
    let [base, shade, normal, emission, rim, sphere] = source.textures;
    let [cutoff, blend, cull] = source.surface;
    let mut material = carrier.clone();
    // The glTF fallback is often unlit. The source MToon lighting wins.
    material.unlit = false;
    material.mtoon = None;
    if let Some(mode) = blend {
        material.alpha_mode = Some(match mode {
            0. => AlphaMode::Opaque, 1. => AlphaMode::Mask, 2. | 3. => AlphaMode::Blend,
            _ => return Err(fail("blend mode")),
        });
    }
    if let Some(value) = cutoff {
        if !(0.0..=1.0).contains(&value) { return Err(fail("alpha cutoff")); }
        material.alpha_cutoff = Some(value);
    }
    if let Some(mode) = cull {
        material.double_sided = Some(match mode {
            0. => true, 2. => false, 1. => return Err(Error::unsupported("VRM 0.x front-face culling")),
            _ => return Err(fail("culling mode")),
        });
    }
    if let Some(color) = source.base {
        let [r, g, b] = rgb(color);
        material.pbr_metallic_roughness.base_color_factor = [r, g, b, color[3].clamp(0., 1.)];
    }
    let rest_uv = source.base_st.map(|[x, y, sx, sy]| crate::MaterialUvTransform { scale: [sx, sy], offset: [x, y] });
    let transform = rest_uv.filter(|uv| *uv != crate::MaterialUvTransform::IDENTITY).map(|uv| {
        // The carrier texture transform uses top-left UV.
        let [sx, sy] = uv.scale;
        let [x, y] = uv.offset;
        TextureTransform { offset: [x, 1. - sy - y], scale: [sx, sy], ..Default::default() }
    });
    let mapped = |index| TextureInfo { index, tex_coord: 0, transform };
    if let Some(index) = base { material.pbr_metallic_roughness.base_color_texture = Some(mapped(index)); }
    if let Some(index) = normal {
        material.normal_texture = Some(NormalTextureInfo { index, tex_coord: 0, transform, scale: source.normal_scale });
    }
    if let Some(index) = emission { material.emissive_texture = Some(mapped(index)); }
    if let Some(color) = source.emission {
        material.emissive_factor = Some(color);
        material.emissive_strength = None;
    }
    let [source_shift, source_toony] = source.shade_response;
    let min = source_shift.unwrap_or(0.);
    let max = 1. + (min - 1.) * source_toony.unwrap_or(0.9).clamp(0.,1.);
    let [power, lift] = source.rim_response;
    let power = power.unwrap_or(1.);
    if power < 0. { return Err(fail("rim Fresnel power")); }
    let [mode, width, max_distance, mix] = source.outline;
    let size = width.unwrap_or(0.);
    let distance = max_distance.unwrap_or(1.);
    let outline = match mode.unwrap_or(0.) {
        0. => None,
        1. => Some(MtoonOutlineWidth::World(size * 0.01)),
        2. => Some(MtoonOutlineWidth::LegacyScreen { width: size * 0.005, max_distance: distance }),
        _ => return Err(fail("outline width mode")),
    }.filter(|_| !source.unsupported_outline_cull).map(|width| -> Result<_, Error> {
        let lighting_mix = mix.unwrap_or(0.);
        if size < 0. || distance < 0. || !(0.0..=1.0).contains(&lighting_mix)
            || source.outline_texture.is_some_and(|i| i >= texture_count) {
            return Err(fail("outline factors or texture index"));
        }
        Ok(MtoonOutline { width, width_texture: source.outline_texture.map(mapped), legacy_red_mask: true,
            color: source.outline_color.map_or([0.; 3], rgb), lighting_mix })
    }).transpose()?;
    let shade = MtoonShading {
        outline,
        shade_color: source.shade.map_or([0.97,0.81,0.81].map(linear), rgb), shade_texture: shade.map(mapped),
        shift: (-(max + min) * 0.5).clamp(-1., 1.), shift_texture: None, shift_scale: 1.,
        toony: (1. - (max - min) * 0.5).clamp(0., 1.),
        matcap_factor: [1.; 3], matcap_texture: sphere.map(|index| TextureInfo { index, ..Default::default() }),
        rim_color: source.rim.map_or([0.; 3], rgb), rim_power: power, rim_lift: lift.unwrap_or(0.),
        rim_texture: rim.map(mapped), rim_mix: 1.,
    };
    Ok((material, LegacyMtoonProjection { shading: shade, rest_uv }))
}

/// Imports a standalone `.gltf` JSON document together with its external
/// `.bin` buffer and companion images.
///
/// The geometry, material, skeleton and animation mapping is the same code path
/// as the binary glTF importer; only the carrier differs: there is no embedded
/// binary chunk, so every buffer must name a URI that resolves against
/// `resources`. A referenced buffer or image that is absent is refused with
/// its exact URI instead of being skipped.
///
/// The source is glTF 2.0: Y-up, right-handed, metres. Project space is
/// millimetres, Y-up, right-handed; positions are scaled by 1000 once, and no
/// axis or handedness flip is applied.
///
/// # Errors
/// A malformed glTF document, an unresolvable external resource, an unsupported
/// primitive mode, or a mesh with no triangle faces is `invalid_input`.
pub fn import_gltf(text: &str, resources: &std::collections::BTreeMap<String, Vec<u8>>) -> Result<(MeshDocument, ImportReport), Error> {
    let gltf = data_text_gltf::Document::from_json_str(text).map_err(|error| Error::invalid_input(format!("gltf: {error}")))?;
    let set = ResourceSet::from_map(resources);
    let (document, report, _) = import_gltf_document(gltf, None, &set, "gltf", Vec::new(), Default::default())?;
    Ok((document, report))
}

/// Shared glTF mapping for the binary carrier and the standalone JSON carrier.
fn import_gltf_document(
    gltf: data_text_gltf::Document,
    embedded: Option<&[u8]>,
    resources: &ResourceSet,
    label: &str,
    mut warnings: Vec<String>,
    migrated_mtoon: std::collections::BTreeMap<usize, LegacyMtoonProjection>,
) -> Result<(MeshDocument, ImportReport, GltfSourceMap), Error> {
    if gltf.asset.version != "2.0" {
        return Err(Error::invalid_input(format!("{label}: asset version `{}` is not `2.0`", gltf.asset.version)));
    }
    gltf.validate().map_err(|error| Error::invalid_input(format!("{label}: {error}")))?;
    let embedded = embedded.unwrap_or(&[]);
    let mut resolved_buffers: Vec<Vec<u8>> = Vec::with_capacity(gltf.buffers.len());
    for (index, buffer) in gltf.buffers.iter().enumerate() {
        let bytes: &[u8] = if let Some(uri) = &buffer.uri {
            resources.resolve(uri).map_err(|_| {
                Error::invalid_input(format!("{label}: buffer {index} references missing external resource `{uri}`"))
                    .with_context("resource", uri.clone())
            })?
        }
        else if index == 0 {
            embedded
        }
        else {
            return Err(Error::invalid_input(format!("{label}: buffer {index} has no embedded chunk or external uri")));
        };
        if bytes.len() < buffer.byte_length {
            return Err(Error::invalid_input(format!(
                "{label}: buffer {index} holds {} bytes but declares {}",
                bytes.len(),
                buffer.byte_length
            )));
        }
        resolved_buffers.push(bytes[..buffer.byte_length].to_vec());
    }
    let buffers: Vec<&[u8]> = resolved_buffers.iter().map(Vec::as_slice).collect();
    let mut document = MeshDocument::new();
    // --- supported embedded or resolved images become document textures -----
    let mut image_textures: Vec<Option<u16>> = vec![None; gltf.images.len()];
    let mut texture_names: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (index, image) in gltf.images.iter().enumerate() {
        let bytes = if let Some(view) = image.buffer_view {
            view_bytes(&gltf, &buffers, view)?.to_vec()
        }
        else if let Some(uri) = &image.uri {
            resources
                .resolve(uri)
                .map_err(|_| {
                    Error::invalid_input(format!("{label}: image {index} references missing external resource `{uri}`"))
                        .with_context("resource", uri.clone())
                })?
                .to_vec()
        }
        else {
            warnings.push(format!("{label}: image {index} is not embedded and was skipped"));
            continue;
        };
        let is_png = bytes.starts_with(&[0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n']);
        let is_jpeg = bytes.starts_with(&[0xFF, 0xD8, 0xFF]);
        let mime = image.mime_type.as_deref().unwrap_or(if is_png { "image/png" } else if is_jpeg { "image/jpeg" } else { "" });
        let bytes = if is_png && mime.eq_ignore_ascii_case("image/png") {
            bytes
        } else if is_jpeg && mime.eq_ignore_ascii_case("image/jpeg") {
            let limits = media_image::DecodeLimits::pixel_budget(16_777_216);
            match media_image::decode_jpeg(&bytes, limits) {
                Ok(image) => {
                    let b = image.bitmap;
                    data_binary_png::encode_png(b.width, b.height, &b.rgba)
                        .map_err(|error| Error::invalid_input(format!("{label}: image {index}: {error}")))?
                }
                Err(error) => {
                    warnings.push(format!("{label}: image {index} JPEG decode failed: {error}"));
                    continue;
                }
            }
        } else {
            warnings.push(format!("{label}: image {index} has unsupported data for MIME type {mime:?}"));
            continue;
        };
        let base = image.name.as_deref().map(str::trim).filter(|name| !name.is_empty()).map(str::to_owned).unwrap_or_else(|| format!("image-{index}"));
        let name = unique_name(&mut texture_names, base, index);
        image_textures[index] = Some(document.add_texture(&name, "image/png", bytes)?);
    }
    let texture_slots: Vec<Option<u16>> =
        gltf.textures.iter().map(|texture| texture.source.and_then(|source| image_textures.get(source).copied().flatten())).collect();
    // --- material slots ------------------------------------------------------
    let mut material_slots: Vec<u16> = Vec::with_capacity(gltf.materials.len());
    let mut material_names: std::collections::HashSet<String> = std::collections::HashSet::new();
    material_names.insert("default".to_owned());
    let uses_implicit_material = gltf.meshes.iter().flat_map(|mesh| &mesh.primitives).any(|primitive| primitive.material.is_none());
    let mut unlit_materials = std::collections::BTreeSet::new();
    let mut unsupported_uv_materials = std::collections::BTreeSet::new();
    for (index, material) in gltf.materials.iter().enumerate() {
        let color = color_hex(material.pbr_metallic_roughness.base_color_factor);
        let base = material.name.as_deref().map(str::trim).filter(|name| !name.is_empty()).map(str::to_owned).unwrap_or_else(|| format!("material-{index}"));
        let slot = if !uses_implicit_material && index == 0 && base == "default" && color == "#b8b8bd" {
            0
        }
        else {
            let name = unique_name(&mut material_names, base, index);
            document.add_material(&name, &color)?
        };
        let alpha_mode = match material.alpha_mode.unwrap_or(data_text_gltf::AlphaMode::Opaque) {
            data_text_gltf::AlphaMode::Opaque => crate::MaterialAlphaMode::Opaque,
            data_text_gltf::AlphaMode::Mask => crate::MaterialAlphaMode::Mask,
            data_text_gltf::AlphaMode::Blend => crate::MaterialAlphaMode::Blend,
        };
        document.set_material_surface(
            slot,
            alpha_mode,
            material.alpha_cutoff.unwrap_or(0.5),
            material.double_sided.unwrap_or(false),
        )?;
        document.set_material_base_factor(slot, Some(material.pbr_metallic_roughness.base_color_factor))?;
        let normal_scale = material.normal_texture.as_ref().and_then(|info| info.scale);
        if !material.unlit {
            let has_mr_map = material.pbr_metallic_roughness.metallic_roughness_texture.is_some();
            let metallic = material.pbr_metallic_roughness.metallic_factor;
            let roughness = material.pbr_metallic_roughness.roughness_factor;
            // Parser fills omitted glTF factors with 1.0. On untextured materials keep legacy
            // matte shading for the default glTF pair (1, 1) and the untextured dielectric pair
            // (0, 1), while honouring non-default scalars or MR maps.
            let default_matte_pair = roughness == 1.0 && (metallic == 1.0 || metallic == 0.0);
            let (metallic_factor, roughness_factor) =
                if has_mr_map || !default_matte_pair { (Some(metallic), Some(roughness)) } else { (None, None) };
            document
                .set_material_pbr_factors(slot, metallic_factor, roughness_factor, normal_scale)
                .map_err(|e| Error::invalid_input(format!("material {index} pbr factors: {e}")))?;
        } else if normal_scale.is_some() {
            document
                .set_material_pbr_factors(slot, None, None, normal_scale)
                .map_err(|e| Error::invalid_input(format!("material {index} normal scale: {e}")))?;
        }
        material_slots.push(slot);
        let mut assign = |texture: &Option<data_text_gltf::TextureInfo>, usage: crate::TextureUsage, what: &str| -> Result<(), Error> {
            let Some(info) = texture else {
                return Ok(());
            };
            match texture_slots.get(info.index).copied().flatten() {
                Some(texture) => document.assign_texture_usage(slot, Some(texture), usage),
                None => {
                    warnings.push(format!("glb: material {index} {what} names a texture with no embedded PNG"));
                    Ok(())
                }
            }
        };
        assign(&material.pbr_metallic_roughness.base_color_texture, crate::TextureUsage::Base, "base colour")?;
        let pbr = &material.pbr_metallic_roughness;
        let normal = material.normal_texture.as_ref().map(|info| data_text_gltf::TextureInfo {
            index: info.index, tex_coord: info.tex_coord, transform: info.transform,
        });
        let migrated = migrated_mtoon.get(&index);
        let mtoon = migrated.map(|source| &source.shading).or_else(|| material.mtoon.as_ref().and_then(data_text_gltf::Mtoon::shading));
        if !material.unlit && mtoon.is_none() {
            assign(&pbr.metallic_roughness_texture, crate::TextureUsage::MetallicRoughness, "metallic-roughness")?;
        }
        if !material.unlit || mtoon.is_some() {
            assign(&normal, crate::TextureUsage::Normal, "normal")?;
        }
        if material.unlit && mtoon.is_none() {
            warnings.push(format!("{label}: material {index} uses KHR_materials_unlit; preview uses lit base colour, ignoring PBR lighting maps"));
        }
        if let Some(shade) = mtoon {
            let unsupported_outline_uv = shade.outline.as_ref().and_then(|source| source.width_texture.as_ref())
                .is_some_and(|info| info.transform.unwrap_or_default().tex_coord.unwrap_or(info.tex_coord) != 0);
            if unsupported_outline_uv {
                warnings.push(format!("{label}: material {index} MToon outline width uses an unsupported UV set; outline omitted"));
            }
            let mut bind = |info: Option<&data_text_gltf::TextureInfo>, usage: &str| {
                info.and_then(|info| {
                    let texture = texture_slots.get(info.index).copied().flatten();
                    if texture.is_none() {
                        warnings.push(format!("{label}: material {index} {usage} texture is unavailable"));
                    }
                    texture
                })
            };
            document.set_material_mtoon(slot, Some(crate::MtoonShading {
                shade_color: shade.shade_color, shade_texture: bind(shade.shade_texture.as_ref(), "MToon shade"),
                shift: shade.shift, shift_texture: bind(shade.shift_texture.as_ref(), "MToon shift"),
                shift_scale: shade.shift_scale, toony: shade.toony,
                rim: if shade.rim_color != [0.0; 3] || shade.matcap_texture.is_some() || shade.rim_texture.is_some()
                    || shade.rim_power != 5.0 || shade.rim_lift != 0.0 || shade.rim_mix != 1.0 {
                    let matcap = shade.matcap_texture.as_ref().and_then(|info| {
                        let texture = bind(Some(info), "MToon MatCap")?;
                        let uv = info.transform.unwrap_or_default();
                        Some(crate::MtoonMatcap { factor: shade.matcap_factor, texture,
                            transform: crate::MaterialUvTransform { scale: uv.scale, offset: uv.offset }, rotation: uv.rotation })
                    });
                    Some(crate::MtoonRim { color: shade.rim_color, power: shade.rim_power, lift: shade.rim_lift,
                        lighting_mix: shade.rim_mix, mask: bind(shade.rim_texture.as_ref(), "MToon rim mask"), matcap })
                } else { None },
                outline: shade.outline.as_ref().and_then(|source| {
                    use crate::MtoonOutlineWidth as Width;
                    let width = match source.width {
                        data_text_gltf::MtoonOutlineWidth::World(v) => Width::World { millimetres: 1000.0 * v },
                        data_text_gltf::MtoonOutlineWidth::Screen(v) => Width::Screen { fraction: v },
                        data_text_gltf::MtoonOutlineWidth::LegacyScreen { width, max_distance } =>
                            Width::LegacyScreen { fraction: width, max_distance_mm: 1000.0 * max_distance },
                    };
                    let mask = if let Some(info) = &source.width_texture {
                        let uv = info.transform.unwrap_or_default();
                        if unsupported_outline_uv {
                            return None;
                        }
                        let texture = bind(Some(info), "MToon outline width")?;
                        Some(crate::MtoonOutlineMask { texture, transform: crate::MaterialUvTransform { scale: uv.scale, offset: uv.offset },
                            rotation: uv.rotation, legacy_red: source.legacy_red_mask })
                    } else { None };
                    Some(crate::MtoonOutline { width, color: source.color, lighting_mix: source.lighting_mix, mask })
                }),
            }))?;
            let unsupported = [
                ("giEqualizationFactor", "GI"),
                ("uvAnimationMaskTexture", "UV animation"),
                ("uvAnimationScrollXSpeedFactor", "UV animation"),
                ("uvAnimationScrollYSpeedFactor", "UV animation"),
                ("uvAnimationRotationSpeedFactor", "UV animation"),
                ("transparentWithZWrite", "transparent Z write"),
                ("renderQueueOffsetNumber", "render queue offset"),
            ];
            let omitted: std::collections::BTreeSet<_> = unsupported.into_iter()
                .filter_map(|(key, label)| material.mtoon.as_ref().is_some_and(|ext| ext.has_property(key)).then_some(label)).collect();
            if !omitted.is_empty() {
                warnings.push(format!("{label}: material {index} MToon properties not evaluated: {}",
                    omitted.into_iter().collect::<Vec<_>>().join(", ")));
            }
        } else if material.mtoon.is_some() {
            warnings.push(format!("{label}: material {index} has missing or unsupported MToon specVersion; using glTF preview"));
        }
        // The MToon material uses emission even when its core glTF fallback is unlit.
        let emission = (!material.unlit || material.mtoon.is_some()).then_some(material.emissive_texture.as_ref()).flatten();
        if material.unlit && material.mtoon.is_none() {
            unlit_materials.insert(index);
        } else {
            let color = material.emissive_factor.unwrap_or([0.0; 3]);
            let texture = emission.and_then(|info| texture_slots.get(info.index).copied().flatten());
            if emission.is_some() && texture.is_none() {
                warnings.push(format!("{label}: material {index} emission names a texture with no embedded PNG"));
            } else if color != [0.0; 3] || texture.is_some() || material.emissive_strength.is_some() {
                document.set_material_emission(slot, Some(crate::EmissionLayer {
                    texture, mask: None, color, strength: material.emissive_strength.unwrap_or(1.0), mode: crate::EmissionMode::GltfAdd,
                }))?;
            }
        }
        let maps = pbr.base_color_texture.iter().chain(emission)
            .chain(pbr.metallic_roughness_texture.iter().filter(|_| !material.unlit && mtoon.is_none()))
            .chain(normal.iter().filter(|_| !material.unlit || mtoon.is_some()))
            .chain(mtoon.into_iter().flat_map(|shade| shade.shade_texture.iter().chain(&shade.shift_texture).chain(&shade.rim_texture)));
        let mut shared = None;
        for info in maps {
            let uv = info.transform.unwrap_or_default();
            let transform = crate::MaterialUvTransform::from_top_left(uv.scale, uv.offset);
            if uv.tex_coord.unwrap_or(info.tex_coord) != 0 || uv.rotation != 0.0 || shared.is_some_and(|current| current != transform) {
                unsupported_uv_materials.insert(index);
                warnings.push(format!("{label}: material {index} uses rotation, nonzero UV set, or different per-map UV transforms"));
                break;
            }
            shared = Some(transform);
        }
        // A legacy split-axis expression needs the authored rest transform
        // even when there are no surface textures to infer it from.
        let shared = shared.or_else(|| migrated.and_then(|source| source.rest_uv));
        if let Some(transform) = shared.filter(|_| !unsupported_uv_materials.contains(&index)) {
            document.set_material_uv_transform(slot, transform)?;
        }
    }
    // --- node world transforms and skeleton ----------------------------------
    let worlds = node_worlds(&gltf)?;
    let node_parent = node_parents(&gltf);
    let skeleton = import_skeleton(&gltf, &worlds, &node_parent)?;
    if let Some(skeleton) = &skeleton {
        document.set_skeleton(&skeleton.records)?;
    }
    let mut definition_slots: Vec<Option<DefinitionId>> = vec![None; gltf.meshes.len()];
    let mut object_names: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut definition_names: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut node_definitions: std::collections::HashMap<usize, DefinitionId> = std::collections::HashMap::new();
    let mut node_objects: std::collections::HashMap<usize, ObjectId> = std::collections::HashMap::new();
    let mut vertices = 0usize;
    let mut faces = 0usize;
    let mut uv_corners = 0usize;
    let mut objects = 0usize;
    let mut definitions = 0usize;
    for &node_index in &worlds.order {
        let node = &gltf.nodes[node_index];
        let Some(mesh_index) = node.mesh else {
            continue;
        };
        let skin_joints: Option<Vec<u32>> = node
            .skin
            .and_then(|index| skeleton.as_ref().and_then(|skeleton| skeleton.skins.get(index)).map(|skin| skin.joints.clone()));
        let definition = match definition_slots.get(mesh_index).copied().flatten() {
            Some(definition) => definition,
            None => {
                let mesh = gltf.meshes.get(mesh_index).ok_or_else(|| Error::invalid_input(format!("glb: node {node_index} names mesh {mesh_index}")))?;
                let base = mesh.name.as_deref().map(str::trim).filter(|name| !name.is_empty()).map(str::to_owned).unwrap_or_else(|| format!("mesh-{mesh_index}"));
                let name = unique_name(&mut definition_names, base, mesh_index);
                let (imported, morphs, counts, weights) =
                    import_mesh(&gltf, &buffers, mesh_index, &material_slots, skin_joints.as_deref(), &mut warnings)?;
                let id = document.add_definition(&name, imported)?;
                for morph in morphs {
                    document.add_morph(id, morph)?;
                }
                if let Some(weights) = weights {
                    document.set_weights(id, weights)?;
                }
                vertices += counts.vertices;
                faces += counts.faces;
                uv_corners += counts.uv_corners;
                definitions += 1;
                definition_slots[mesh_index] = Some(id);
                id
            }
        };
        node_definitions.insert(node_index, definition);
        let placement = if let Some(skin_index) = node.skin {
            let skin = gltf.skins.get(skin_index).ok_or_else(|| Error::invalid_input(format!("glb: node {node_index} names skin {skin_index}")))?;
            let (Some(&joint), Some(inverse_bind)) = (skin.joints.first(), skin.inverse_bind_matrices) else {
                return Err(Error::invalid_input(format!("glb: skin {skin_index} has no joints or inverse bind matrices")));
            };
            let joint_world = worlds
                .matrices
                .get(joint)
                .and_then(|transform| *transform)
                .ok_or_else(|| Error::invalid_input(format!("glb: skin {skin_index} names a joint node outside the scene")))?;
            joint_world.then(&read_matrix(&gltf, &buffers, inverse_bind, 0)?)
        }
        else {
            worlds
                .matrices
                .get(node_index)
                .and_then(|transform| *transform)
                .ok_or_else(|| Error::invalid_input(format!("glb: node {node_index} is not reachable from the scene")))? 
        };
        let base = node.name.as_deref().map(str::trim).filter(|name| !name.is_empty()).map(str::to_owned).unwrap_or_else(|| format!("object-{node_index}"));
        let name = unique_name(&mut object_names, base, node_index);
        let basis = placement.basis();
        let transform = Affine3 { m: geometry::Mat3 { x: basis[0], y: basis[1], z: basis[2] }, t: scale3(placement.t, 1000.0) };
        let object = document.add_object(&name, definition, transform)?;
        node_objects.insert(node_index, object);
        objects += 1;
    }
    if definitions == 0 {
        return Err(Error::invalid_input("glb: the scene has no mesh placement"));
    }
    let clips = import_animations(&gltf, &buffers, skeleton.as_ref(), &node_definitions, &node_objects, &document, &mut warnings)?;
    for clip in &clips {
        document.add_clip(clip.clone())?;
    }
    document.validate()?;
    let report = ImportReport {
        definitions,
        objects,
        materials: document.materials().len(),
        vertices,
        faces,
        uv_corners,
        joints: document.skeleton().map_or(0, Skeleton::len),
        textures: document.textures().len(),
        animations: clips.len(),
        warnings,
    };
    let joints = skeleton.map_or_else(Default::default, |skeleton| skeleton.node_joint);
    Ok((document, report, GltfSourceMap { nodes: node_objects, meshes: definition_slots, materials: material_slots,
        source_material_names: gltf.materials.iter().map(|material| material.name.clone()).collect(),
        legacy_mtoon_materials: migrated_mtoon.into_keys().collect(), joints, unlit_materials, unsupported_uv_materials }))
}

pub(crate) fn node_parents(gltf: &data_text_gltf::Document) -> Vec<Option<usize>> {
    let mut parents = vec![None; gltf.nodes.len()];
    for (index, node) in gltf.nodes.iter().enumerate() {
        for &child in &node.children {
            if let Some(slot) = parents.get_mut(child) {
                *slot = Some(index);
            }
        }
    }
    parents
}

fn import_skeleton(
    gltf: &data_text_gltf::Document,
    worlds: &NodeWorlds,
    parents: &[Option<usize>],
) -> Result<Option<ImportedSkeleton>, Error> {
    if gltf.skins.is_empty() {
        return Ok(None);
    }
    let mut joint_nodes: Vec<usize> = Vec::new();
    let mut node_to_old: std::collections::HashMap<usize, u32> = std::collections::HashMap::new();
    for skin in &gltf.skins {
        for &node in &skin.joints {
            if !node_to_old.contains_key(&node) {
                node_to_old.insert(node, joint_nodes.len() as u32);
                joint_nodes.push(node);
            }
        }
    }
    if joint_nodes.is_empty() {
        return Ok(None);
    }
    // Sort by absolute node depth. The distance to the nearest joint can be
    // one for both a parent and its child, and skin.joints need not be ordered.
    let mut depths = vec![0usize; gltf.nodes.len()];
    for &node in &worlds.order {
        depths[node] = parents[node].map_or(0, |parent| depths[parent] + 1);
    }
    let mut old_parents: Vec<Option<u32>> = Vec::with_capacity(joint_nodes.len());
    for &node in &joint_nodes {
        let mut parent = parents.get(node).copied().flatten();
        let mut found = None;
        while let Some(candidate) = parent {
            if let Some(&old) = node_to_old.get(&candidate) {
                found = Some(old);
                break;
            }
            parent = parents.get(candidate).copied().flatten();
        }
        old_parents.push(found);
    }
    let mut order: Vec<usize> = (0..joint_nodes.len()).collect();
    order.sort_by_key(|&old| (depths[joint_nodes[old]], old));
    let mut remap = vec![0u32; joint_nodes.len()];
    for (new_index, &old) in order.iter().enumerate() {
        remap[old] = new_index as u32;
    }
    let count = order.len();
    let mut used_names: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut names: Vec<String> = Vec::with_capacity(count);
    for &old in &order {
        let node = joint_nodes[old];
        let base = gltf.nodes[node]
            .name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("joint-{node}"));
        names.push(unique_name(&mut used_names, base, node));
    }
    let mut heads: Vec<Vec3> = Vec::with_capacity(count);
    let mut axes: Vec<Vec3> = Vec::with_capacity(count);
    let mut ups: Vec<Vec3> = Vec::with_capacity(count);
    for &old in &order {
        let node = joint_nodes[old];
        let world = worlds
            .matrices
            .get(node)
            .and_then(|entry| *entry)
            .ok_or_else(|| Error::invalid_input(format!("glb: skin joint node {node} is not reachable from the scene")))?;
        let basis = world.basis();
        let axis = normalize3(basis[1]).ok_or_else(|| Error::invalid_input(format!("glb: skin joint node {node} has no bone axis")))?;
        let project = |column: Vec3| normalize3(sub3(column, scale3(axis, dot3(column, axis))));
        let up = project(basis[2]).or_else(|| project(basis[0])).ok_or_else(|| {
            Error::invalid_input(format!("glb: skin joint node {node} has no up direction off its bone axis"))
        })?;
        heads.push(scale3(world.t, 1000.0));
        axes.push(axis);
        ups.push(up);
    }
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); count];
    let mut new_parents: Vec<Option<u32>> = vec![None; count];
    for (new_index, &old) in order.iter().enumerate() {
        if let Some(parent_old) = old_parents[old] {
            let parent_new = remap[parent_old as usize];
            new_parents[new_index] = Some(parent_new);
            children[parent_new as usize].push(new_index);
        }
    }
    let mut lengths = vec![0.0f32; count];
    for index in 0..count {
        if let Some(distance) =
            children[index].iter().map(|&child| distance3(heads[child], heads[index])).find(|distance| *distance > 1e-3)
        {
            lengths[index] = distance;
        }
    }
    for index in 0..count {
        if lengths[index] <= 1e-3 {
            lengths[index] = new_parents[index]
                .map(|parent| lengths[parent as usize] * 0.5)
                .filter(|length| *length > 1e-3)
                .unwrap_or(20.0);
        }
    }
    let mut records = Vec::with_capacity(count);
    for index in 0..count {
        records.push(JointRecord {
            name: names[index].clone(),
            parent: new_parents[index].map(|parent| names[parent as usize].clone()),
            head: heads[index],
            tail: add3(heads[index], scale3(axes[index], lengths[index])),
            up: ups[index],
            role: JointRole::Deform,
            hinge: None,
        });
    }
    let skins = gltf
        .skins
        .iter()
        .map(|skin| ImportedSkin {
            joints: skin
                .joints
                .iter()
                .filter_map(|node| node_to_old.get(node).map(|old| remap[*old as usize]))
                .collect(),
        })
        .collect();
    let node_joint = node_to_old.into_iter().map(|(node, old)| (node, remap[old as usize])).collect();
    Ok(Some(ImportedSkeleton { records, skins, node_joint }))
}

pub(crate) struct NodeWorlds {
    pub(crate) matrices: Vec<Option<Affine3>>,
    order: Vec<usize>,
}

pub(crate) fn node_worlds(document: &data_text_gltf::Document) -> Result<NodeWorlds, Error> {
    let mut matrices: Vec<Option<Affine3>> = vec![None; document.nodes.len()];
    let mut order = Vec::new();
    let roots: Vec<usize> = if let Some(scene) = document.scene {
        document.scenes.get(scene).map(|scene| scene.nodes.clone()).unwrap_or_default()
    }
    else if let Some(scene) = document.scenes.first() {
        scene.nodes.clone()
    }
    else {
        node_parents(document).iter().enumerate().filter_map(|(index, parent)| parent.is_none().then_some(index)).collect()
    };
    let mut pending = roots.into_iter().rev().map(|root| (root, Affine3::IDENTITY)).collect::<Vec<_>>();
    while let Some((index, parent)) = pending.pop() {
        let node = document.nodes.get(index).ok_or_else(|| Error::invalid_input(format!("glb: scene names missing node {index}")))?;
        if matrices[index].is_some() {
            continue;
        }
        let world = parent.then(&node_local(node, index)?);
        matrices[index] = Some(world);
        order.push(index);
        pending.extend(node.children.iter().rev().map(|&child| (child, world)));
    }
    Ok(NodeWorlds { matrices, order })
}

pub(crate) fn node_local(node: &data_text_gltf::Node, index: usize) -> Result<Affine3, Error> {
    if let Some(m) = node.matrix {
        return Ok(Affine3 {
            m: geometry::Mat3::from_columns([m[0], m[1], m[2]], [m[4], m[5], m[6]], [m[8], m[9], m[10]]),
            t: [m[12], m[13], m[14]],
        });
    }
    let translation = node.translation.unwrap_or([0.0; 3]);
    let rotation = node.rotation.unwrap_or([0.0, 0.0, 0.0, 1.0]);
    let scale = node.scale.unwrap_or([1.0; 3]);
    if !translation.iter().all(|value| value.is_finite()) || !rotation.iter().all(|value| value.is_finite()) || !scale.iter().all(|value| value.is_finite()) {
        return Err(Error::invalid_input(format!("glb: node {index} has a non-finite transform")));
    }
    if scale.iter().any(|value| *value <= 0.0) {
        return Err(Error::invalid_input(format!("glb: node {index} has a non-positive scale")));
    }
    let length = (rotation[0] * rotation[0] + rotation[1] * rotation[1] + rotation[2] * rotation[2] + rotation[3] * rotation[3]).sqrt();
    let (x, y, z, w) = if length > 1e-9 {
        (rotation[0] / length, rotation[1] / length, rotation[2] / length, rotation[3] / length)
    }
    else {
        (0.0, 0.0, 0.0, 1.0)
    };
    let quat = geometry::Quat { w, x, y, z };
    let scale_matrix = geometry::Mat3 { x: [scale[0], 0.0, 0.0], y: [0.0, scale[1], 0.0], z: [0.0, 0.0, scale[2]] };
    Ok(Affine3 { m: quat.to_mat3().then(&scale_matrix), t: translation })
}

struct MeshCounts {
    vertices: usize,
    faces: usize,
    uv_corners: usize,
}

fn import_mesh(
    document: &data_text_gltf::Document,
    buffers: &[&[u8]],
    mesh_index: usize,
    material_slots: &[u16],
    skin_joints: Option<&[u32]>,
    warnings: &mut Vec<String>,
) -> Result<(Mesh, Vec<Morph>, MeshCounts, Option<Vec<WeightedVertex>>), Error> {
    let source = document.meshes.get(mesh_index).ok_or_else(|| Error::invalid_input(format!("glb: missing mesh {mesh_index}")))?;
    let mut mesh = Mesh::new();
    let mut positions_map: std::collections::HashMap<(u32, u32, u32), VertexId> = std::collections::HashMap::new();
    let mut morph_deltas: Vec<std::collections::BTreeMap<VertexId, [f32; 3]>> = Vec::new();
    let mut uv_corners = 0usize;
    let mut degenerate = 0usize;
    let skin_requested = skin_joints.is_some();
    let mut skin_incomplete = false;
    let mut skin_raw: std::collections::BTreeMap<u32, Vec<(u32, f32)>> = std::collections::BTreeMap::new();
    for (primitive_index, primitive) in source.primitives.iter().enumerate() {
        use data_text_gltf::PrimitiveMode;
        if !matches!(primitive.mode, PrimitiveMode::Triangles | PrimitiveMode::TriangleStrip | PrimitiveMode::TriangleFan) {
            return Err(Error::invalid_input(format!(
                "glb: mesh {mesh_index} primitive {primitive_index} uses unsupported mode {}",
                primitive.mode.number()
            )));
        }
        let position_accessor = *primitive
            .attributes
            .get("POSITION")
            .ok_or_else(|| Error::invalid_input(format!("glb: mesh {mesh_index} primitive {primitive_index} has no POSITION attribute")))?;
        let floats = accessor_floats(document, buffers, position_accessor)?;
        if floats.len() % 3 != 0 {
            return Err(Error::invalid_input(format!("glb: mesh {mesh_index} primitive {primitive_index} positions are not Vec3")));
        }
        let vertex_count = floats.len() / 3;
        let mut positions = Vec::with_capacity(vertex_count);
        for index in 0..vertex_count {
            positions.push([floats[index * 3] * 1000.0, floats[index * 3 + 1] * 1000.0, floats[index * 3 + 2] * 1000.0]);
        }
        let mut vertex_ids = Vec::with_capacity(vertex_count);
        for position in &positions {
            let key = (clean_bit(position[0]), clean_bit(position[1]), clean_bit(position[2]));
            let id = *positions_map.entry(key).or_insert_with(|| mesh.add_vertex(*position));
            vertex_ids.push(id);
        }
        let indices = match primitive.indices {
            Some(accessor) => accessor_indices(document, buffers, accessor)?,
            None => (0..vertex_count).collect(),
        };
        // Strip parity advances even through degenerate connector triangles.
        let indices = match primitive.mode {
            PrimitiveMode::TriangleStrip => indices.windows(3).enumerate().flat_map(|(i, v)| {
                if i % 2 == 0 { [v[0], v[1], v[2]] } else { [v[1], v[0], v[2]] }
            }).collect(),
            PrimitiveMode::TriangleFan => indices.windows(3).flat_map(|v| [indices[0], v[1], v[2]]).collect(),
            _ => indices,
        };
        if indices.len() % 3 != 0 {
            return Err(Error::invalid_input(format!("glb: mesh {mesh_index} primitive {primitive_index} index count is not a multiple of three")));
        }
        if primitive.attributes.contains_key("TEXCOORD_1") {
            warnings.push(format!("glb: mesh {mesh_index} primitive {primitive_index} TEXCOORD_1 is not projected into the editable mesh"));
        }
        let uvs = match primitive.attributes.get("TEXCOORD_0") {
            Some(&accessor) => {
                let values = accessor_floats(document, buffers, accessor)?;
                if values.len() != vertex_count * 2 {
                    return Err(Error::invalid_input(format!("glb: mesh {mesh_index} primitive {primitive_index} UV count disagrees with positions")));
                }
                Some(values)
            }
            None => None,
        };
        let normals = match primitive.attributes.get("NORMAL") {
            Some(&accessor) => {
                let values = accessor_floats(document, buffers, accessor)?;
                if values.len() != vertex_count * 3 {
                    return Err(Error::invalid_input(format!(
                        "glb: mesh {mesh_index} primitive {primitive_index} normal count disagrees with positions"
                    )));
                }
                Some(values)
            }
            None => None,
        };
        if let Some(mapping) = skin_joints {
            let context = || format!("glb: mesh {mesh_index} primitive {primitive_index}");
            let mut sets = Vec::new();
            for set in 0..MAX_INFLUENCES.div_ceil(4) {
                match (primitive.attributes.get(&format!("JOINTS_{set}")), primitive.attributes.get(&format!("WEIGHTS_{set}"))) {
                    (Some(&joints), Some(&weights)) if sets.len() == set => {
                        let joints = accessor_floats(document, buffers, joints)?;
                        let weights = accessor_floats(document, buffers, weights)?;
                        if joints.len() != vertex_count * 4 || weights.len() != vertex_count * 4 {
                            return Err(Error::invalid_input(format!("{} skin attributes disagree with positions", context())));
                        }
                        sets.push((joints, weights));
                    }
                    (None, None) => (),
                    _ => return Err(Error::invalid_input(format!("{} has a missing or unpaired skin set {set}", context()))),
                }
            }
            if let Some(attribute) = primitive.attributes.keys().find(|key| {
                key.strip_prefix("JOINTS_").or_else(|| key.strip_prefix("WEIGHTS_")).is_some_and(|n|
                    n.parse::<usize>().ok().is_none_or(|n| n >= MAX_INFLUENCES.div_ceil(4)))
            }) {
                return Err(Error::unsupported(format!("{} exceeds editable skin sets at {attribute}", context())));
            }
            if sets.is_empty() { skin_incomplete = true; }
            else {
                for (vertex, id) in vertex_ids.iter().enumerate() {
                    let mut links = std::collections::BTreeMap::<u32, f32>::new();
                    for (joints, weights) in &sets {
                        for i in vertex * 4..vertex * 4 + 4 {
                            let (slot, weight) = (joints[i], weights[i]);
                            if !weight.is_finite() || weight < 0.0 || !slot.is_finite() || slot < 0.0 || slot.fract() != 0.0 || slot as usize >= mapping.len() {
                                return Err(Error::invalid_input(format!("{} invalid joint or weight at vertex {vertex}", context())));
                            }
                            if weight > 0.0 { *links.entry(mapping[slot as usize]).or_default() += weight; }
                        }
                    }
                    skin_raw.entry(id.0).or_insert_with(|| links.into_iter().collect());
                }
            }
        }
        let material = match primitive.material {
            Some(index) => *material_slots.get(index).ok_or_else(|| Error::invalid_input(format!("glb: mesh {mesh_index} names missing material {index}")))?,
            None => 0,
        };
        let mut samples = Vec::new();
        let mut normal_samples = Vec::new();
        for triangle in indices.chunks_exact(3) {
            let (a, b, c) = (triangle[0], triangle[1], triangle[2]);
            if a >= vertex_count || b >= vertex_count || c >= vertex_count {
                return Err(Error::invalid_input(format!("glb: mesh {mesh_index} primitive {primitive_index} index is out of range")));
            }
            let ids = [vertex_ids[a], vertex_ids[b], vertex_ids[c]];
            if ids[0] == ids[1] || ids[1] == ids[2] || ids[0] == ids[2] {
                degenerate += 1;
                continue;
            }
            let id = mesh.add_face(&ids)?;
            mesh.set_material(id, material)?;
            if let Some(uvs) = &uvs {
                for (corner, vertex) in [a, b, c].into_iter().enumerate() {
                    samples.push(CornerUv { face: id, corner: corner as u32, uv: [uvs[vertex * 2], 1.0 - uvs[vertex * 2 + 1]] });
                }
            }
            if let Some(normals) = &normals {
                for (corner, vertex) in [a, b, c].into_iter().enumerate() {
                    let normal = [normals[vertex * 3], normals[vertex * 3 + 1], normals[vertex * 3 + 2]];
                    if normal.iter().all(|value| value.is_finite()) && normal.iter().map(|value| value * value).sum::<f32>() > 1e-12 {
                        normal_samples.push(CornerNormal { face: id, corner: corner as u32, normal });
                    }
                }
            }
        }
        if !samples.is_empty() {
            uv_corners += samples.len();
            mesh.set_corner_uvs(&samples)?;
        }
        if !normal_samples.is_empty() {
            mesh.set_corner_normals(&normal_samples)?;
        }
        for (target_index, target) in primitive.targets.iter().enumerate() {
            let Some(&position_accessor) = target.get("POSITION") else {
                continue;
            };
            let deltas = accessor_floats(document, buffers, position_accessor)?;
            if deltas.len() != vertex_count * 3 {
                return Err(Error::invalid_input(format!("glb: mesh {mesh_index} primitive {primitive_index} morph target disagrees with positions")));
            }
            if morph_deltas.len() <= target_index {
                morph_deltas.resize_with(target_index + 1, std::collections::BTreeMap::new);
            }
            for (index, vertex) in vertex_ids.iter().enumerate() {
                let delta = [deltas[index * 3] * 1000.0, deltas[index * 3 + 1] * 1000.0, deltas[index * 3 + 2] * 1000.0];
                if delta.iter().any(|value| *value != 0.0) {
                    morph_deltas[target_index].entry(*vertex).or_insert(delta);
                }
            }
        }
    }
    if degenerate > 0 {
        warnings.push(format!("glb: mesh {mesh_index} skipped {degenerate} degenerate triangles"));
    }
    if mesh.face_count() == 0 {
        return Err(Error::invalid_input(format!("glb: mesh {mesh_index} has no triangle faces")));
    }
    let morphs = morph_deltas
        .into_iter()
        .enumerate()
        .map(|(index, deltas)| Morph {
            normal_offsets: Vec::new(),
            name: format!("morph-{index}"),
            weight: source.weights.get(index).copied().unwrap_or(0.0),
            offsets: deltas
                .into_iter()
                .map(|(vertex, offset)| crate::VertexOffset { vertex, offset })
                .collect(),
        })
        .collect();
    let counts = MeshCounts { vertices: mesh.vertex_count(), faces: mesh.face_count(), uv_corners };
    let weights = if skin_requested {
        if skin_incomplete {
            warnings.push(format!("glb: mesh {mesh_index} lacks complete skin attributes and was bound as static"));
            None
        }
        else {
            let mut bound: Vec<WeightedVertex> = Vec::with_capacity(mesh.vertex_count());
            let mut complete = true;
            for vertex in mesh.vertices() {
                let Some(entries) = skin_raw.get(&vertex.id.0) else {
                    complete = false;
                    break;
                };
                let total: f32 = entries.iter().map(|(_, weight)| *weight).sum();
                if total <= 1e-6 {
                    complete = false;
                    break;
                }
                let influences = entries.iter().map(|&(joint, weight)| Influence { joint, weight: weight / total }).collect();
                bound.push(WeightedVertex { vertex: vertex.id, influences });
            }
            if complete {
                Some(bound)
            }
            else {
                warnings.push(format!("glb: mesh {mesh_index} has vertices without skin weights and was bound as static"));
                None
            }
        }
    }
    else {
        None
    };
    Ok((mesh, morphs, counts, weights))
}

fn clean_bit(value: f32) -> u32 {
    if value == 0.0 {
        0.0f32.to_bits()
    }
    else {
        value.to_bits()
    }
}

fn unique_name(used: &mut std::collections::HashSet<String>, base: String, index: usize) -> String {
    if used.insert(base.clone()) {
        return base;
    }
    let alternate = format!("{base}-{index}");
    used.insert(alternate.clone());
    alternate
}

fn color_hex(rgba: [f32; 4]) -> String {
    let channel = |value: f32| -> u8 {
        let value = if value.is_finite() { value.clamp(0.0, 1.0) } else { 0.0 };
        let srgb = if value <= 0.003_130_8 { 12.92 * value } else { 1.055 * value.powf(1.0 / 2.4) - 0.055 };
        (srgb.clamp(0.0, 1.0) * 255.0).round() as u8
    };
    let [r, g, b, a] = rgba;
    let alpha = (a.clamp(0.0, 1.0) * 255.0).round() as u8;
    if alpha >= 255 {
        format!("#{:02x}{:02x}{:02x}", channel(r), channel(g), channel(b))
    }
    else {
        format!("#{:02x}{:02x}{:02x}{:02x}", channel(r), channel(g), channel(b), alpha)
    }
}

fn view_bytes<'a>(document: &data_text_gltf::Document, buffers: &[&'a [u8]], view_index: usize) -> Result<&'a [u8], Error> {
    let view = document.buffer_views.get(view_index).ok_or_else(|| Error::invalid_input(format!("glb: missing buffer view {view_index}")))?;
    let buffer = buffers
        .get(view.buffer)
        .copied()
        .ok_or_else(|| Error::invalid_input(format!("glb: buffer view {view_index} names missing buffer {}", view.buffer)))?;
    let end = view.byte_offset.checked_add(view.byte_length).ok_or_else(|| Error::invalid_input(format!("glb: buffer view {view_index} overflows")))?;
    buffer
        .get(view.byte_offset..end)
        .ok_or_else(|| Error::invalid_input(format!("glb: buffer view {view_index} reads past buffer {}", view.buffer)))
}

fn accessor_slice<'a, 'd>(document: &'d data_text_gltf::Document, buffers: &[&'a [u8]], accessor_index: usize) -> Result<(std::borrow::Cow<'a, [u8]>, &'d data_text_gltf::Accessor), Error> {
    let malformed = |message: &str| Error::invalid_input(format!("glb: accessor {accessor_index} {message}"));
    let accessor = document.accessors.get(accessor_index).ok_or_else(|| malformed("does not exist"))?;
    let element = accessor.element_size().ok_or_else(|| malformed("has an unknown component type"))?;
    let total = accessor.byte_length().ok_or_else(|| malformed("byte length overflows"))?;
    let read = |view, start: usize, length: usize| {
        let bytes = view_bytes(document, buffers, view)?;
        let end = start.checked_add(length).ok_or_else(|| malformed("byte range overflows"))?;
        bytes.get(start..end).ok_or_else(|| malformed("reads past its view"))
    };
    let base = accessor.buffer_view.map(|view| read(view, accessor.byte_offset.unwrap_or(0), total)).transpose()?;
    let Some(sparse) = &accessor.sparse else {
        return Ok((std::borrow::Cow::Borrowed(base.ok_or_else(|| malformed("has no buffer view"))?), accessor));
    };
    // A tiny sparse payload must not reserve arbitrary address space. Apply
    // an explicit expansion limit before allocating the reconstructed view.
    const MAX_EXPANDED_ACCESSOR_BYTES: usize = 256 * 1024 * 1024;
    if total > MAX_EXPANDED_ACCESSOR_BYTES { return Err(malformed("sparse expansion exceeds 256 MiB")); }
    let size = match sparse.indices_component {
        data_text_gltf::component_type::UNSIGNED_BYTE => 1,
        data_text_gltf::component_type::UNSIGNED_SHORT => 2,
        data_text_gltf::component_type::UNSIGNED_INT => 4,
        _ => return Err(malformed("has an invalid sparse index type")),
    };
    let count_bytes = |width: usize| sparse.count.checked_mul(width).ok_or_else(|| malformed("sparse length overflows"));
    let indices = read(sparse.indices_view, sparse.indices_offset, count_bytes(size)?)?;
    let values = read(sparse.values_view, sparse.values_offset, count_bytes(element)?)?;
    let mut data = Vec::new();
    data.try_reserve_exact(total).map_err(|_| malformed("could not allocate expanded sparse data"))?;
    match base {
        Some(bytes) => data.extend_from_slice(bytes),
        None => data.resize(total, 0),
    }
    let mut previous = None;
    for (index, replacement) in indices.chunks_exact(size).zip(values.chunks_exact(element)) {
        let index = match index {
            &[a] => usize::from(a),
            &[a,b] => usize::from(u16::from_le_bytes([a,b])),
            &[a,b,c,d] => u32::from_le_bytes([a,b,c,d]) as usize,
            _ => unreachable!("validated index width"),
        };
        if index >= accessor.count || previous.is_some_and(|prior| index <= prior) {
            return Err(malformed("sparse indices are not strictly increasing within the accessor"));
        }
        previous = Some(index);
        let start = index * element;
        data[start..start + element].copy_from_slice(replacement);
    }
    Ok((std::borrow::Cow::Owned(data), accessor))
}

pub(crate) fn accessor_floats(document: &data_text_gltf::Document, buffers: &[&[u8]], accessor_index: usize) -> Result<Vec<f32>, Error> {
    let (bytes, accessor) = accessor_slice(document, buffers, accessor_index)?;
    let components = accessor.kind.component_count();
    let element = accessor
        .element_size()
        .ok_or_else(|| Error::invalid_input(format!("glb: accessor {accessor_index} has an unknown component type")))?;
    let normalized = accessor.normalized.unwrap_or(false);
    let mut values = Vec::with_capacity(accessor.count * components);
    for chunk in bytes.chunks_exact(element) {
        for component in 0..components {
            let size = element / components;
            let at = component * size;
            let raw = &chunk[at..at + size];
            let value = match accessor.component_type {
                data_text_gltf::component_type::FLOAT => f32::from_le_bytes(raw.try_into().expect("four bytes")),
                data_text_gltf::component_type::UNSIGNED_BYTE => {
                    let value = f32::from(raw[0]);
                    if normalized { value / 255.0 } else { value }
                }
                data_text_gltf::component_type::BYTE => {
                    let value = f32::from(raw[0] as i8);
                    if normalized { (value / 127.0).max(-1.0) } else { value }
                }
                data_text_gltf::component_type::UNSIGNED_SHORT => {
                    let value = f32::from(u16::from_le_bytes(raw.try_into().expect("two bytes")));
                    if normalized { value / 65535.0 } else { value }
                }
                data_text_gltf::component_type::SHORT => {
                    let value = f32::from(i16::from_le_bytes(raw.try_into().expect("two bytes")));
                    if normalized { (value / 32767.0).max(-1.0) } else { value }
                }
                data_text_gltf::component_type::UNSIGNED_INT => {
                    let value = u32::from_le_bytes(raw.try_into().expect("four bytes"));
                    if normalized { value as f32 / 4_294_967_295.0 } else { value as f32 }
                }
                other => return Err(Error::invalid_input(format!("glb: accessor {accessor_index} component type {other} is not supported"))),
            };
            values.push(value);
        }
    }
    Ok(values)
}

fn accessor_indices(document: &data_text_gltf::Document, buffers: &[&[u8]], accessor_index: usize) -> Result<Vec<usize>, Error> {
    let (bytes, accessor) = accessor_slice(document, buffers, accessor_index)?;
    if accessor.kind != data_text_gltf::AccessorKind::Scalar {
        return Err(Error::invalid_input(format!("glb: index accessor {accessor_index} is not Scalar")));
    }
    let mut out = Vec::with_capacity(accessor.count);
    for chunk in bytes.chunks_exact(bytes.len() / accessor.count.max(1)) {
        let index = match accessor.component_type {
            data_text_gltf::component_type::UNSIGNED_BYTE => usize::from(chunk[0]),
            data_text_gltf::component_type::UNSIGNED_SHORT => usize::from(u16::from_le_bytes(chunk.try_into().expect("two bytes"))),
            data_text_gltf::component_type::UNSIGNED_INT => u32::from_le_bytes(chunk.try_into().expect("four bytes")) as usize,
            other => return Err(Error::invalid_input(format!("glb: index accessor {accessor_index} uses component type {other}"))),
        };
        out.push(index);
    }
    Ok(out)
}

fn read_matrix(document: &data_text_gltf::Document, buffers: &[&[u8]], accessor_index: usize, matrix_index: usize) -> Result<Affine3, Error> {
    let values = accessor_floats(document, buffers, accessor_index)?;
    if values.len() < (matrix_index + 1) * 16 {
        return Err(Error::invalid_input(format!("glb: inverse bind accessor {accessor_index} has no matrix {matrix_index}")));
    }
    let base = matrix_index * 16;
    let column = |index: usize| [values[base + index * 4], values[base + index * 4 + 1], values[base + index * 4 + 2]];
    Ok(Affine3 {
        m: geometry::Mat3 { x: column(0), y: column(1), z: column(2) },
        t: [values[base + 12], values[base + 13], values[base + 14]],
    })
}

fn joint_local(world: &[Affine3], skeleton: &Skeleton, joint: u32) -> Result<Affine3, Error> {
    let entry = skeleton.joint(JointId(joint)).ok_or_else(|| Error::invalid_input(format!("glb: missing joint {joint}")))?;
    match entry.parent {
        None => Ok(world[joint as usize]),
        Some(parent) => {
            let inverse = world[parent.0 as usize]
                .inverse()
                .ok_or_else(|| Error::invalid_input("glb: a joint rest transform is singular"))?;
            Ok(inverse.then(&world[joint as usize]))
        }
    }
}

fn quat_axis_degrees(value: Quat) -> (Vec3, f32) {
    let q = value.normalize().unwrap_or(Quat::IDENTITY);
    let (w, x, y, z) = if q.w < 0.0 { (-q.w, -q.x, -q.y, -q.z) } else { (q.w, q.x, q.y, q.z) };
    let w = w.clamp(-1.0, 1.0);
    let degrees = 2.0 * w.acos().to_degrees();
    let sin_half = (1.0 - w * w).max(0.0).sqrt();
    if sin_half < 1e-6 {
        ([0.0, 1.0, 0.0], 0.0)
    }
    else {
        ([x / sin_half, y / sin_half, z / sin_half], degrees)
    }
}

fn sorted_by_at<T>(mut keys: Vec<T>, at: impl Fn(&T) -> i32) -> Vec<T> {
    keys.sort_by_key(|key| at(key));
    let mut out: Vec<T> = Vec::new();
    for key in keys {
        if out.last().is_some_and(|last| at(last) == at(&key)) {
            out.pop();
        }
        out.push(key);
    }
    out
}

#[allow(clippy::too_many_lines)]
fn import_animations(
    gltf: &data_text_gltf::Document,
    buffers: &[&[u8]],
    imported_skeleton: Option<&ImportedSkeleton>,
    node_definitions: &std::collections::HashMap<usize, DefinitionId>,
    node_objects: &std::collections::HashMap<usize, ObjectId>,
    document: &MeshDocument,
    warnings: &mut Vec<String>,
) -> Result<Vec<ClipRecord>, Error> {
    if gltf.animations.is_empty() {
        return Ok(Vec::new());
    }
    let skeleton = document.skeleton();
    let world = match skeleton {
        Some(skeleton) => Some(skeleton.rest_world()?),
        None => None,
    };
    let mut used_names: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut clips = Vec::new();
    let mut warned_scale = false;
    for (animation_index, animation) in gltf.animations.iter().enumerate() {
        let base = animation
            .name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("animation-{animation_index}"));
        let clip_name = unique_name(&mut used_names, base, animation_index);
        let mut rotations: Vec<(u32, Vec<RotationKey>)> = Vec::new();
        let mut translations: Vec<(u32, Vec<TranslationKey>)> = Vec::new();
        let mut objects: Vec<(String, Vec<ObjectKey>)> = Vec::new();
        let mut morphs: Vec<(u32, String, Vec<WeightKey>)> = Vec::new();
        let mut max_frame = 0i32;
        let mut skipped = 0usize;
        for channel in &animation.channels {
            let Some(sampler) = animation.samplers.get(channel.sampler) else {
                return Err(Error::invalid_input(format!(
                    "glb: animation {animation_index} names missing sampler {}",
                    channel.sampler
                )));
            };
            let times = accessor_floats(gltf, buffers, sampler.input)?;
            if times.is_empty() {
                continue;
            }
            if times.iter().any(|time| !time.is_finite() || *time < 0.0) {
                return Err(Error::invalid_input(format!("glb: animation {animation_index} has a negative or non-finite time")));
            }
            let mut samples: Vec<(i32, usize)> = Vec::new();
            for (sample_index, time) in times.iter().enumerate() {
                let frame = (time * IMPORT_FPS).round() as i32;
                if let Some(last) = samples.last_mut() {
                    if last.0 == frame {
                        last.1 = sample_index;
                        continue;
                    }
                }
                samples.push((frame, sample_index));
            }
            if let Some(&(frame, _)) = samples.last() {
                max_frame = max_frame.max(frame);
            }
            let Some(node) = channel.target.node else {
                skipped += 1;
                continue;
            };
            let joint_of = imported_skeleton.and_then(|entry| entry.node_joint.get(&node).copied());
            match channel.target.path {
                data_text_gltf::AnimationPath::Rotation => {
                    let (Some(skeleton), Some(world), Some(joint)) = (skeleton, world.as_ref(), joint_of) else {
                        skipped += 1;
                        continue;
                    };
                    let values = accessor_floats(gltf, buffers, sampler.output)?;
                    if values.len() != times.len() * 4 {
                        return Err(Error::invalid_input(format!(
                            "glb: animation {animation_index} rotation output disagrees with its times"
                        )));
                    }
                    let rest = joint_local(world, skeleton, joint)?;
                    let rest_rotation = Quat::from_basis(&rest.m).ok_or_else(|| {
                        Error::invalid_input(format!("glb: joint {joint} rest rotation is not a rotation"))
                    })?;
                    let inverse = Quat { w: rest_rotation.w, x: -rest_rotation.x, y: -rest_rotation.y, z: -rest_rotation.z };
                    let mut keys = Vec::with_capacity(samples.len());
                    for &(frame, sample_index) in &samples {
                        let base = sample_index * 4;
                        let sampled = Quat { x: values[base], y: values[base + 1], z: values[base + 2], w: values[base + 3] }
                            .normalize()
                            .ok_or_else(|| {
                                Error::invalid_input(format!("glb: animation {animation_index} has a zero rotation sample"))
                            })?;
                        let (axis, degrees) = quat_axis_degrees(inverse.mul(&sampled));
                        keys.push(RotationKey { at: frame, axis, degrees, ease: media_skeletal_animation::Ease::Linear, curve: None });
                    }
                    if let Some(entry) = rotations.iter_mut().find(|(id, _)| *id == joint) {
                        entry.1.extend(keys);
                    }
                    else {
                        rotations.push((joint, keys));
                    }
                }
                data_text_gltf::AnimationPath::Translation => {
                    let values = accessor_floats(gltf, buffers, sampler.output)?;
                    if values.len() != times.len() * 3 {
                        return Err(Error::invalid_input(format!(
                            "glb: animation {animation_index} translation output disagrees with its times"
                        )));
                    }
                    if let (Some(skeleton), Some(world), Some(joint)) = (skeleton, world.as_ref(), joint_of) {
                        let rest = joint_local(world, skeleton, joint)?.t;
                        let mut keys = Vec::with_capacity(samples.len());
                        for &(frame, sample_index) in &samples {
                            let base = sample_index * 3;
                            let offset = [
                                values[base] * 1000.0 - rest[0],
                                values[base + 1] * 1000.0 - rest[1],
                                values[base + 2] * 1000.0 - rest[2],
                            ];
                            keys.push(TranslationKey {
                                at: frame,
                                offset,
                                ease: media_skeletal_animation::Ease::Linear,
                                curve: None,
                            });
                        }
                        if let Some(entry) = translations.iter_mut().find(|(id, _)| *id == joint) {
                            entry.1.extend(keys);
                        }
                        else {
                            translations.push((joint, keys));
                        }
                    }
                    else if let Some(object) = node_objects.get(&node) {
                        let Some(entry) = document.objects().iter().find(|entry| entry.id == *object) else {
                            skipped += 1;
                            continue;
                        };
                        let rest = entry.transform.t;
                        let mut keys = Vec::with_capacity(samples.len());
                        for &(frame, sample_index) in &samples {
                            let base = sample_index * 3;
                            let offset = [
                                values[base] * 1000.0 - rest[0],
                                values[base + 1] * 1000.0 - rest[1],
                                values[base + 2] * 1000.0 - rest[2],
                            ];
                            keys.push(ObjectKey { at: frame, offset, ease: media_skeletal_animation::Ease::Linear, curve: None });
                        }
                        if let Some(existing) = objects.iter_mut().find(|(name, _)| name == &entry.name) {
                            existing.1.extend(keys);
                        }
                        else {
                            objects.push((entry.name.clone(), keys));
                        }
                    }
                    else {
                        skipped += 1;
                    }
                }
                data_text_gltf::AnimationPath::Weights => {
                    let Some(definition) = node_definitions.get(&node).copied() else {
                        skipped += 1;
                        continue;
                    };
                    let Some(entry) = document.definition(definition) else {
                        skipped += 1;
                        continue;
                    };
                    let targets = entry.morphs.len();
                    if targets == 0 {
                        skipped += 1;
                        continue;
                    }
                    let values = accessor_floats(gltf, buffers, sampler.output)?;
                    let frame_count = times.len();
                    if values.len() % frame_count != 0 {
                        return Err(Error::invalid_input(format!(
                            "glb: animation {animation_index} weight output disagrees with its times"
                        )));
                    }
                    let per_frame = values.len() / frame_count;
                    for slot in 0..per_frame.min(targets) {
                        let name = entry.morphs[slot].name.clone();
                        let mut keys = Vec::with_capacity(samples.len());
                        for &(frame, sample_index) in &samples {
                            keys.push(WeightKey {
                                at: frame,
                                weight: values[sample_index * per_frame + slot],
                                ease: media_skeletal_animation::Ease::Linear,
                                curve: None,
                            });
                        }
                        if let Some(existing) = morphs.iter_mut().find(|(id, morph, _)| *id == definition.0 && morph == &name) {
                            existing.2.extend(keys);
                        }
                        else {
                            morphs.push((definition.0, name, keys));
                        }
                    }
                }
                data_text_gltf::AnimationPath::Scale => {
                    if !warned_scale {
                        warnings.push("glb: animation scale channels are not imported".to_owned());
                        warned_scale = true;
                    }
                    skipped += 1;
                }
            }
        }
        if rotations.is_empty() && translations.is_empty() && objects.is_empty() && morphs.is_empty() {
            if !animation.channels.is_empty() {
                warnings.push(format!("glb: animation {animation_index} has no supported channels and was skipped"));
            }
            continue;
        }
        if skipped > 0 {
            warnings.push(format!("glb: animation {animation_index} skipped {skipped} unsupported channels"));
        }
        let length = max_frame.max(1);
        let rotation_tracks = rotations
            .into_iter()
            .map(|(joint, keys)| RotationTrack {
                joint: skeleton.expect("rotation tracks need a skeleton").joint(JointId(joint)).expect("a joint").name.clone(),
                keys: sorted_by_at(keys, |key| key.at),
            })
            .collect();
        let translation_tracks = translations
            .into_iter()
            .map(|(joint, keys)| TranslationTrack {
                joint: skeleton.expect("translation tracks need a skeleton").joint(JointId(joint)).expect("a joint").name.clone(),
                keys: sorted_by_at(keys, |key| key.at),
            })
            .collect();
        let object_tracks = objects
            .into_iter()
            .map(|(object, keys)| ObjectTrack { object, keys: sorted_by_at(keys, |key| key.at) })
            .collect();
        let morph_tracks = morphs
            .into_iter()
            .map(|(definition, morph, keys)| MorphTrack {
                definition,
                morph,
                keys: sorted_by_at(keys, |key| key.at),
            })
            .collect();
        clips.push(ClipRecord {
            fbx_motion: None,
            vmd_motion: None,
            timed_motion: None,
            binary_expression: false,
            expression_overrides: None,
            material_poses: Vec::new(),
            name: clip_name,
            length,
            loop_mode: media_skeletal_animation::LoopMode::Once,
            window: None,
            tracks: rotation_tracks,
            translations: translation_tracks,
            objects: object_tracks,
            morphs: morph_tracks,
        });
    }
    Ok(clips)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_accessor_overrides_base_elements_and_rejects_bad_indices() {
        use data_text_gltf::{Accessor, AccessorKind, BufferView, Document, SparseAccessor, component_type};
        let mut model = Document::new();
        model.buffer_views = vec![BufferView::embedded(0, 2, None), BufferView::embedded(4, 8, None), BufferView::embedded(12, 12, None)];
        let mut accessor = Accessor::new(2, component_type::FLOAT, 3, AccessorKind::Scalar);
        accessor.sparse = Some(SparseAccessor { count: 2, indices_view: 0, indices_offset: 0,
            indices_component: component_type::UNSIGNED_BYTE, values_view: 1, values_offset: 0 });
        model.accessors.push(accessor);
        let mut bytes = vec![0, 2, 0, 0];
        bytes.extend([5.0f32, -4.0, 1.0, 2.0, 3.0].into_iter().flat_map(f32::to_le_bytes));
        assert_eq!(accessor_floats(&model, &[&bytes], 0).unwrap(), [5.0, 2.0, -4.0]);
        model.accessors[0].buffer_view = None;
        assert_eq!(accessor_floats(&model, &[&bytes], 0).unwrap(), [5.0, 0.0, -4.0]);
        for invalid in [0, 3] {
            bytes[1] = invalid;
            assert!(accessor_floats(&model, &[&bytes], 0).is_err());
        }
    }

    #[test]
    fn obj_import_keeps_positions_quads_uvs_and_named_materials() {
        let text = "o lid\n\
            v 0 0 0\n\
            v 10 0 0\n\
            v 10 10 0\n\
            v 0 10 0\n\
            vt 0 0\n\
            vt 1 0\n\
            vt 1 1\n\
            vt 0 1\n\
            vn 0 0 1\n\
            usemtl brass\n\
            f 1/1/1 2/2/1 3/3/1 4/4/1\n";
        let (document, report) = import_obj(text).expect("a valid obj");
        assert_eq!(report.definitions, 1);
        assert_eq!(report.objects, 1);
        assert_eq!(report.vertices, 4);
        assert_eq!(report.faces, 1);
        assert_eq!(report.uv_corners, 4);
        assert_eq!(report.materials, 2, "the neutral slot plus the named material");
        assert!(report.warnings.is_empty(), "authored normals are stored: {:?}", report.warnings);
        assert_eq!(document.definitions()[0].name, "lid");
        let stored = &document.definitions()[0].mesh;
        assert_eq!(stored.corner_normal(FaceId(0), 0), Some([0.0, 0.0, 1.0]), "the authored normal stays on its corner");
        assert_eq!(document.objects()[0].name, "lid");
        assert_eq!(document.materials()[1].name, "brass");
        let mesh = &document.definitions()[0].mesh;
        assert_eq!(mesh.vertex_count(), 4);
        assert_eq!(mesh.face_count(), 1);
        let face = mesh.faces().next().expect("one face");
        assert_eq!(face.vertices.len(), 4, "the quad stays a quad");
        assert_eq!(face.material, 1);
        assert_eq!(mesh.corner_uv(face.id, 2), Some([1.0, 1.0]));
        assert_eq!(mesh.corner_uv(face.id, 3), Some([0.0, 1.0]));
    }

    #[test]
    fn obj_import_round_trips_the_export_mapping() {
        let original = Mesh::boxy([20.0, 10.0, 4.0]);
        let options = crate::ObjOptions { name: Some("box".into()), materials: vec!["default".into()], precision: Some(6) };
        let text = crate::to_obj_with(&original, &options);
        let (document, report) = import_obj(&text).expect("our own export imports");
        assert_eq!(report.vertices, 8);
        assert_eq!(report.faces, 6);
        assert_eq!(report.warnings, Vec::<String>::new());
        let mesh = &document.definitions()[0].mesh;
        assert_eq!(mesh.vertex_count(), original.vertex_count());
        assert_eq!(mesh.face_count(), original.face_count());
        for (left, right) in mesh.vertices().zip(original.vertices()) {
            for axis in 0..3 {
                assert!((left.position[axis] - right.position[axis]).abs() < 1e-5);
            }
        }
    }

    #[test]
    fn pbr_factors_validate_ranges_atomically_and_round_trip_through_glb() {
        let mut doc = MeshDocument::new();
        assert!(doc.set_material_pbr_factors(0, Some(1.2), None, None).is_err());
        assert!(doc.set_material_pbr_factors(0, Some(-0.1), None, None).is_err());
        assert!(doc.set_material_pbr_factors(0, None, Some(2.0), None).is_err());
        assert!(doc.set_material_pbr_factors(0, Some(f32::NAN), None, None).is_err());
        assert!(doc.set_material_pbr_factors(0, None, Some(f32::INFINITY), None).is_err());
        assert!(doc.set_material_pbr_factors(0, None, None, Some(f32::NAN)).is_err());
        assert!(doc.set_material_pbr_factors(9, Some(0.5), Some(0.5), None).is_err());
        let after_bad = &doc.materials()[0];
        assert_eq!((after_bad.metallic_factor, after_bad.roughness_factor, after_bad.normal_scale), (None, None, None));

        let mut mesh = Mesh::from_indexed(&[[0.0, 0.0, 0.0], [100.0, 0.0, 0.0], [100.0, 100.0, 0.0], [0.0, 100.0, 0.0]], &[vec![0, 1, 2, 3]])
            .expect("a quad");
        let face = mesh.faces().next().expect("one face").id;
        let corners = (0..4).map(|corner| CornerUv { face, corner, uv: [corner as f32 * 0.25, 1.0 - corner as f32 * 0.25] }).collect::<Vec<_>>();
        mesh.set_corner_uvs(&corners).expect("corner uvs");
        let png = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', 1, 2, 3, 4];
        let mr_tex = doc.add_texture("mr", "image/png", png.to_vec()).expect("mr texture");
        let nm_tex = doc.add_texture("nm", "image/png", png.to_vec()).expect("normal texture");
        let slot = doc.add_material("metal", "#8899aa").expect("material");
        doc.set_material_pbr_factors(slot, Some(0.6), Some(0.25), Some(0.4)).expect("valid factors");
        doc.assign_texture_usage(slot, Some(mr_tex), crate::TextureUsage::MetallicRoughness).expect("mr assign");
        doc.assign_texture_usage(slot, Some(nm_tex), crate::TextureUsage::Normal).expect("normal assign");
        doc.set_material_pbr_factors(0, Some(0.35), Some(0.4), None).expect("default slot factors");
        let definition = doc.add_definition("plate", mesh).expect("definition");
        doc.add_object("plate", definition, Affine3::IDENTITY).expect("placement");

        let glb = crate::model_exchange::write_binary_gltf(&doc, &crate::model_exchange::BinaryGltfExportOptions::default())
            .expect("a glb");
        let json_len = u32::from_le_bytes(glb[12..16].try_into().expect("chunk len")) as usize;
        let json: serde_json::Value = serde_json::from_slice(&glb[20..20 + json_len]).expect("gltf json");
        let exported_mats = json["materials"].as_array().expect("materials array");
        for (value, expected) in [
            (exported_mats[0]["pbrMetallicRoughness"]["metallicFactor"].as_f64().expect("f64"), 0.35_f64),
            (exported_mats[1]["pbrMetallicRoughness"]["metallicFactor"].as_f64().expect("f64"), 0.6_f64),
            (exported_mats[1]["pbrMetallicRoughness"]["roughnessFactor"].as_f64().expect("f64"), 0.25_f64),
            (exported_mats[1]["normalTexture"]["scale"].as_f64().expect("f64"), 0.4_f64),
        ] {
            assert!((value - expected).abs() < 1e-5, "exported scalar {value} differs from {expected}");
        }

        let (reopened, _) = import_glb(&glb).expect("the export imports");
        let rt = &reopened.materials()[usize::from(slot)];
        assert_eq!(rt.metallic_factor, Some(0.6));
        assert_eq!(rt.roughness_factor, Some(0.25));
        assert_eq!(rt.normal_scale, Some(0.4));
        assert_eq!(reopened.materials()[0].metallic_factor, Some(0.35));

        // Untextured materials with default glTF factors keep legacy matte (None) slots,
        // while a non-default metallicFactor activates PBR factors on the new slot.
        let positions = [0.0f32, 0.0, 0.0, 50.0, 0.0, 0.0, 0.0, 50.0, 0.0];
        let raw: Vec<u8> = positions.into_iter().flat_map(f32::to_le_bytes).collect();
        let mut resources = std::collections::BTreeMap::new();
        resources.insert("mesh.bin".to_owned(), raw);
        for (mf, expected) in [(None, None), (Some(1.0), None), (Some(0.0), None), (Some(0.5), Some(0.5_f32))] {
            let mut mr = serde_json::Map::new();
            if let Some(mf) = mf {
                mr.insert("metallicFactor".to_owned(), serde_json::json!(mf));
            }
            let doc_json = serde_json::json!({
                "asset": {"version": "2.0"}, "scene": 0, "scenes": [{"nodes": [0]}],
                "nodes": [{"mesh": 0}], "buffers": [{"uri": "mesh.bin", "byteLength": 36}],
                "bufferViews": [{"buffer": 0, "byteOffset": 0, "byteLength": 36}],
                "accessors": [{"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": [0, 0, 0], "max": [50, 50, 0]}],
                "meshes": [{"primitives": [{"attributes": {"POSITION": 0}, "material": 0}]}],
                "materials": [{"name": "untextured", "pbrMetallicRoughness": mr}],
            });
            let text = doc_json.to_string();
            let (imported, _) = import_gltf(&text, &resources).unwrap_or_else(|e| panic!("gltf imports: {e}"));
            let stored = &imported.materials()[imported.materials().len() - 1];
            assert_eq!(stored.metallic_factor, expected, "mf={mf:?} on untextured default roughness");
        }

        // Invalid glTF factors are refused by the parser validator.
        let positions = [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0];
        let raw: Vec<u8> = positions.into_iter().flat_map(f32::to_le_bytes).collect();
        for bad in [serde_json::json!(1.5), serde_json::json!(-0.1), serde_json::json!(-2.0)] {
            let text = serde_json::json!({
                "asset": {"version": "2.0"}, "scene": 0, "scenes": [{"nodes": [0]}],
                "nodes": [{"mesh": 0}], "buffers": [{"byteLength": 36}],
                "bufferViews": [{"buffer": 0, "byteLength": 36}],
                "accessors": [{"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": [0,0,0], "max": [1,1,0]}],
                "meshes": [{"primitives": [{"attributes": {"POSITION": 0}}]}],
                "materials": [{"pbrMetallicRoughness": {"metallicFactor": bad, "roughnessFactor": 0.5}}]
            });
            let bad_glb = data_binary_glb::write(text.to_string().as_bytes(), &raw).expect("bad GLB bytes");
            assert!(import_glb(&bad_glb).is_err(), "invalid metallicFactor {bad} must be rejected");
        }
    }

    #[test]
    fn glb_import_round_trips_a_static_scene() {
        let mut mesh = Mesh::from_indexed(&[[0.0, 0.0, 0.0], [100.0, 0.0, 0.0], [100.0, 100.0, 0.0], [0.0, 100.0, 0.0]], &[vec![0, 1, 2, 3]])
            .expect("a quad");
        let face = mesh.faces().next().expect("one face").id;
        mesh.set_material(face, 1).expect("material slot");
        let corners = (0..4)
            .map(|corner| CornerUv { face, corner, uv: [corner as f32 * 0.25, 1.0 - corner as f32 * 0.25] })
            .collect::<Vec<_>>();
        mesh.set_corner_uvs(&corners).expect("corner uvs");
        let mut document = MeshDocument::new();
        let png = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', 1, 2, 3, 4];
        document.add_texture("checker", "image/png", png.to_vec()).expect("a texture");
        let slot = document.add_material("brass", "#cc9933").expect("a material");
        assert_eq!(slot, 1);
        document.assign_texture(1, Some(0)).expect("base map");
        let definition = document.add_definition("plate", mesh).expect("a definition");
        document
            .add_morph(definition, Morph { normal_offsets: Vec::new(), name: "lift".into(), weight: 0.25, offsets: vec![crate::VertexOffset { vertex: VertexId(0), offset: [0.0, 0.0, 10.0] }] })
            .expect("a shape key");
        document.add_object("plate", definition, Affine3::translate([200.0, 0.0, 0.0])).expect("a placement");
        let glb = crate::model_exchange::write_binary_gltf(&document, &crate::model_exchange::BinaryGltfExportOptions::default())
            .expect("a glb");
        let (imported, report) = import_glb(&glb).expect("the export imports");
        assert_eq!(report.definitions, 1);
        assert_eq!(report.objects, 1);
        assert_eq!(report.vertices, 4, "corner-duplicated positions merge back to four vertices");
        assert_eq!(report.faces, 2, "the quad becomes two triangles");
        assert_eq!(report.uv_corners, 6);
        assert_eq!(report.textures, 1);
        assert_eq!(report.animations, 0);
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        assert_eq!(imported.definitions()[0].name, "plate");
        let imported_mesh = &imported.definitions()[0].mesh;
        assert_eq!(imported_mesh.vertex_count(), 4);
        assert_eq!(imported_mesh.face_count(), 2);
        assert_eq!(imported_mesh.faces().next().expect("face").material, 1);
        assert_eq!(imported.materials()[1].name, "brass");
        assert_eq!(imported.materials()[1].texture, Some(0));
        assert_eq!(imported.textures()[0].bytes, png.to_vec());
        let morph = &imported.definitions()[0].morphs[0];
        assert_eq!(morph.name, "morph-0");
        assert!((morph.weight - 0.25).abs() < 1e-6);
        assert_eq!(morph.offsets.len(), 1);
        assert!((morph.offsets[0].offset[2] - 10.0).abs() < 1e-4);
        let placement = &imported.objects()[0];
        assert_eq!(placement.name, "plate");
        assert!((placement.transform.t[0] - 200.0).abs() < 1e-3, "millimetres once: {:?}", placement.transform.t);
    }

    #[test]
    fn glb_import_recovers_the_rest_placement_of_a_skinned_object() {
        let joints = vec![media_skeletal_animation::JointRecord {
            name: "root".into(),
            parent: None,
            head: [0.0, 0.0, 0.0],
            tail: [0.0, 50.0, 0.0],
            up: [0.0, 0.0, 1.0],
            role: media_skeletal_animation::JointRole::Deform,
            hinge: None,
        }];
        let mut document = MeshDocument::new();
        document.set_skeleton(&joints).expect("a skeleton");
        let mesh = Mesh::from_indexed(&[[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [0.0, 10.0, 0.0]], &[vec![0, 1, 2]]).expect("a triangle");
        let definition = document.add_definition("bound", mesh).expect("a definition");
        let weights = (0..3)
            .map(|vertex| WeightedVertex { vertex: VertexId(vertex), influences: vec![Influence { joint: 0, weight: 1.0 }] })
            .collect();
        document.set_weights(definition, weights).expect("weights");
        let transform = Affine3 { m: geometry::Mat3::IDENTITY, t: [200.0, 30.0, 0.0] };
        document.add_object("bound", definition, transform).expect("a placement");
        let glb = crate::model_exchange::write_binary_gltf(&document, &crate::model_exchange::BinaryGltfExportOptions::default())
            .expect("a glb");
        let (imported, report) = import_glb(&glb).expect("the skinned export imports with its skeleton and weights");
        assert_eq!(report.definitions, 1);
        assert_eq!(report.objects, 1);
        assert_eq!(report.joints, 1);
        assert_eq!(report.animations, 0);
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        let restored = imported.skeleton().expect("a skeleton");
        assert_eq!(restored.joints()[0].name, "root");
        assert!((restored.joints()[0].head[1]).abs() < 1e-3);
        assert!((restored.joints()[0].tail[1] - 20.0).abs() < 1e-3, "leaf tails fall back to twenty millimetres");
        let weights = imported.weights(DefinitionId(0));
        assert_eq!(weights.len(), 3);
        assert!(weights.iter().all(|vertex| vertex.influences.len() == 1 && vertex.influences[0].joint == 0));
        let placement = &imported.objects()[0];
        assert!((placement.transform.t[0] - 200.0).abs() < 1e-3, "recovered X placement: {:?}", placement.transform.t);
        assert!((placement.transform.t[1] - 30.0).abs() < 1e-3, "recovered Y placement: {:?}", placement.transform.t);
        assert_eq!(imported.definitions()[0].mesh.face_count(), 1);
    }

    #[test]
    fn glb_import_restores_skeleton_weights_and_animation_tracks() {
        use crate::model_exchange::{
            BinaryGltfAnimation, BinaryGltfExportOptions, BinaryGltfJointRotation, BinaryGltfJointTranslation,
            BinaryGltfMorphWeightTrack,
        };
        use media_skeletal_animation::{Key, LoopMode};

        let joints = vec![
            JointRecord {
                name: "root".into(),
                parent: None,
                head: [0.0, 0.0, 0.0],
                tail: [0.0, 60.0, 0.0],
                up: [0.0, 0.0, 1.0],
                role: JointRole::Deform,
                hinge: None,
            },
            JointRecord {
                name: "arm".into(),
                parent: Some("root".into()),
                head: [0.0, 60.0, 0.0],
                tail: [40.0, 60.0, 0.0],
                up: [0.0, 0.0, 1.0],
                role: JointRole::Deform,
                hinge: None,
            },
        ];
        let mut document = MeshDocument::new();
        document.set_skeleton(&joints).expect("a skeleton");
        let mesh = Mesh::from_indexed(&[[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [0.0, 60.0, 0.0]], &[vec![0, 1, 2]])
            .expect("a triangle");
        let definition = document.add_definition("bound", mesh).expect("a definition");
        document
            .add_morph(
                definition,
                Morph {
                    normal_offsets: Vec::new(),
                    name: "lift".into(),
                    weight: 0.0,
                    offsets: vec![crate::VertexOffset { vertex: VertexId(2), offset: [0.0, 0.0, 10.0] }],
                },
            )
            .expect("a morph");
        let weights = vec![
            WeightedVertex { vertex: VertexId(0), influences: vec![Influence { joint: 0, weight: 1.0 }] },
            WeightedVertex { vertex: VertexId(1), influences: vec![Influence { joint: 0, weight: 1.0 }] },
            WeightedVertex { vertex: VertexId(2), influences: vec![Influence { joint: 1, weight: 1.0 }] },
        ];
        document.set_weights(definition, weights).expect("weights");
        document.add_object("bound", definition, Affine3::IDENTITY).expect("a placement");
        let animation = BinaryGltfAnimation {
            name: "wave".into(),
            length_in_frames: 6,
            loop_mode: LoopMode::Once,
            joint_rotations: vec![BinaryGltfJointRotation {
                joint: "arm".into(),
                keys: vec![
                    Key::linear(0, Quat::IDENTITY),
                    Key::linear(6, Quat::from_axis_angle([1.0, 0.0, 0.0], 60.0).expect("a turn")),
                ],
            }],
            joint_translations: vec![BinaryGltfJointTranslation {
                joint: "root".into(),
                keys: vec![Key::linear(0, [0.0, 0.0, 0.0]), Key::linear(6, [0.0, 15.0, 0.0])],
            }],
            object_translations: Vec::new(),
            morph_weights: vec![BinaryGltfMorphWeightTrack {
                definition: 0,
                morph: "lift".into(),
                keys: vec![Key::linear(0, 0.0), Key::linear(6, 1.0)],
            }],
        };
        let glb = crate::model_exchange::write_binary_gltf(
            &document,
            &BinaryGltfExportOptions { generator: None, frames_per_second: 24.0, animations: vec![animation] },
        )
        .expect("a glb");
        let (imported, report) = import_glb(&glb).expect("the animated export imports");
        assert_eq!(report.joints, 2);
        assert_eq!(report.animations, 1);
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        let skeleton = imported.skeleton().expect("a skeleton");
        let names: Vec<&str> = skeleton.joints().iter().map(|joint| joint.name.as_str()).collect();
        assert_eq!(names, vec!["root", "arm"]);
        assert_eq!(skeleton.joints()[1].parent, Some(JointId(0)));
        let world = skeleton.rest_world().expect("rest world");
        assert!((world[1].t[1] - 60.0).abs() < 1e-3, "arm rest head: {:?}", world[1].t);
        let weights = imported.weights(DefinitionId(0));
        assert_eq!(weights.len(), 3);
        assert_eq!(weights[2].influences[0].joint, 1);
        let clip = imported.clip("wave").expect("a clip");
        assert_eq!(clip.length, 6);
        let rotation = &clip.tracks[0];
        assert_eq!(rotation.joint, "arm");
        assert_eq!(rotation.keys.last().expect("a key").at, 6);
        assert!((rotation.keys.last().expect("a key").degrees - 60.0).abs() < 1e-2);
        let translation = &clip.translations[0];
        assert_eq!(translation.joint, "root");
        assert!((translation.keys.last().expect("a key").offset[1] - 15.0).abs() < 1e-2);
        let morph = &clip.morphs[0];
        assert_eq!(morph.definition, 0);
        assert_eq!(morph.morph, "morph-0");
        assert!((morph.keys.last().expect("a key").weight - 1.0).abs() < 1e-5);
    }

    #[test]
    fn gltf_matrix_and_triangle_orders_survive_import() {
        let positions = [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 1.0, 1.0, 0.0];
        let bytes: Vec<_> = positions.into_iter().flat_map(f32::to_le_bytes).collect();
        for (mode, second) in [(5, vec![2, 1, 3]), (6, vec![0, 2, 3])] {
            let json = serde_json::json!({
                "asset": {"version": "2.0"}, "scene": 0, "scenes": [{"nodes": [0]}],
                "nodes": [{"mesh": 0, "matrix": [0,1,0,0, -1,0,0,0, 0,0,1,0, 2,0,0,1]}],
                "buffers": [{"byteLength": 48}], "bufferViews": [{"buffer": 0, "byteLength": 48}],
                "accessors": [{"bufferView": 0, "componentType": 5126, "count": 4, "type": "VEC3", "min": [0,0,0], "max": [1,1,0]}],
                "meshes": [{"primitives": [{"attributes": {"POSITION": 0}, "mode": mode}]}]
            });
            let glb = data_binary_glb::write(json.to_string().as_bytes(), &bytes).expect("GLB");
            let (doc, report) = import_glb(&glb).expect("import");
            assert_eq!(report.faces, 2);
            let transform = &doc.objects()[0].transform;
            assert_eq!(transform.t, [2000.0, 0.0, 0.0]);
            let mesh = &doc.definitions()[0].mesh;
            let vertices = &mesh.faces().nth(1).unwrap().vertices;
            assert_eq!(vertices.iter().map(|v| v.0).collect::<Vec<_>>(), second);
        }
    }

    #[test]
    fn glb_import_preserves_authored_corner_normals_and_falls_back_without_them() {
        let mut mesh = Mesh::from_indexed(
            &[[-800.0, -800.0, 0.0], [800.0, -800.0, 0.0], [800.0, 800.0, 0.0], [-800.0, 800.0, 0.0]],
            &[vec![0, 1, 2], vec![0, 2, 3]],
        )
        .expect("a plane");
        let source_faces: Vec<FaceId> = mesh.faces().map(|face| face.id).collect();
        for corner in 0..3 {
            mesh.set_corner_normal(source_faces[0], corner, [0.0, 0.0, 1.0]).expect("front normal");
            mesh.set_corner_normal(source_faces[1], corner, [0.6, 0.0, 0.8]).expect("turned normal");
        }
        let mut document = MeshDocument::new();
        let definition = document.add_definition("plane", mesh).expect("a definition");
        document.add_object("plane", definition, Affine3::IDENTITY).expect("a placement");
        let glb = crate::model_exchange::write_binary_gltf(&document, &crate::model_exchange::BinaryGltfExportOptions::default())
            .expect("a glb");
        let (imported, _) = import_glb(&glb).expect("the export imports");
        let mesh = &imported.definitions()[0].mesh;
        assert_eq!(mesh.vertex_count(), 4, "shared positions stay one topology");
        let faces: Vec<FaceId> = mesh.faces().map(|face| face.id).collect();
        assert_eq!(faces.len(), 2);
        for corner in 0..3 {
            assert_eq!(mesh.corner_normal(faces[0], corner), Some([0.0, 0.0, 1.0]));
            let turned = mesh.corner_normal(faces[1], corner).expect("authored corner normal");
            assert!((turned[0] - 0.6).abs() < 1e-6 && turned[1].abs() < 1e-6 && (turned[2] - 0.8).abs() < 1e-6, "{turned:?}");
        }
        let again = crate::model_exchange::write_binary_gltf(&imported, &crate::model_exchange::BinaryGltfExportOptions::default())
            .expect("re-export");
        let (reopened, _) = import_glb(&again).expect("the re-export imports");
        let reopened_mesh = &reopened.definitions()[0].mesh;
        let reopened_faces: Vec<FaceId> = reopened_mesh.faces().map(|face| face.id).collect();
        for face in 0..2 {
            for corner in 0..3 {
                assert_eq!(reopened_mesh.corner_normal(reopened_faces[face], corner), mesh.corner_normal(faces[face], corner));
            }
        }

        let chunks = data_binary_glb::read(&glb).expect("chunks");
        let mut json: serde_json::Value = serde_json::from_slice(chunks.json).expect("json");
        json["meshes"][0]["primitives"][0]["attributes"].as_object_mut().expect("attributes").remove("NORMAL");
        let stripped = data_binary_glb::write(&serde_json::to_vec(&json).expect("json"), chunks.binary.unwrap_or(&[])).expect("glb");
        let (fallback, report) = import_glb(&stripped).expect("a mesh without authored normals still imports");
        assert!(fallback.definitions()[0].mesh.corner_normals().is_empty(), "geometry normals are computed at render time");
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    }

    #[test]
    fn glb_import_resolves_external_images_and_buffers_and_names_missing_resources() {
        let mut document = MeshDocument::new();
        let png = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', 9, 8, 7, 6];
        document.add_texture("checker", "image/png", png.to_vec()).expect("a texture");
        document.assign_texture(0, Some(0)).expect("base map");
        let mut mesh = Mesh::from_indexed(&[[0.0, 0.0, 0.0], [100.0, 0.0, 0.0], [100.0, 100.0, 0.0], [0.0, 100.0, 0.0]], &[vec![0, 1, 2, 3]])
            .expect("a quad");
        let face = mesh.faces().next().expect("one face").id;
        let corners = (0..4)
            .map(|corner| CornerUv { face, corner, uv: [corner as f32 * 0.25, 1.0 - corner as f32 * 0.25] })
            .collect::<Vec<_>>();
        mesh.set_corner_uvs(&corners).expect("corner uvs");
        let definition = document.add_definition("plate", mesh).expect("a definition");
        document.add_object("plate", definition, Affine3::IDENTITY).expect("a placement");
        let glb = crate::model_exchange::write_binary_gltf(&document, &crate::model_exchange::BinaryGltfExportOptions::default())
            .expect("a glb");

        let chunks = data_binary_glb::read(&glb).expect("chunks");
        let mut json: serde_json::Value = serde_json::from_slice(chunks.json).expect("json");
        json["images"][0] = serde_json::json!({"uri": "textures/checker.png", "name": "checker"});
        let external_image = data_binary_glb::write(&serde_json::to_vec(&json).expect("json"), chunks.binary.unwrap_or(&[]))
            .expect("an external image glb");
        let mut resources = std::collections::BTreeMap::new();
        resources.insert("textures/checker.png".to_owned(), png.to_vec());
        let (imported, report) = import_glb_with_resources(&external_image, &resources).expect("image resource resolves");
        assert_eq!(report.textures, 1);
        assert_eq!(imported.textures()[0].bytes, png);
        let error = import_glb_with_resources(&external_image, &std::collections::BTreeMap::new()).expect_err("missing image");
        assert!(error.message.contains("textures/checker.png"), "{}", error.message);

        let chunks = data_binary_glb::read(&glb).expect("chunks");
        let mut json: serde_json::Value = serde_json::from_slice(chunks.json).expect("json");
        json["buffers"][0]["uri"] = serde_json::json!("mesh.bin");
        let binary = chunks.binary.unwrap_or(&[]).to_vec();
        let external_buffer = data_binary_glb::write(&serde_json::to_vec(&json).expect("json"), &[]).expect("an external buffer glb");
        let mut buffer_resources = std::collections::BTreeMap::new();
        buffer_resources.insert("mesh.bin".to_owned(), binary);
        let (_, report) = import_glb_with_resources(&external_buffer, &buffer_resources).expect("buffer resource resolves");
        assert_eq!(report.vertices, 4);
        let error = import_glb_with_resources(&external_buffer, &std::collections::BTreeMap::new()).expect_err("missing buffer");
        assert!(error.message.contains("mesh.bin"), "{}", error.message);
    }

    #[test]
    fn glb_import_refuses_a_foreign_container() {
        let error = import_glb(b"not a glb").expect_err("foreign bytes are refused");
        assert_eq!(error.code(), "invalid_input");
        assert!(error.message.contains("glb:"), "{}", error.message);
    }

    fn built_static_scene() -> (Vec<u8>, Vec<u8>) {
        let mut mesh = Mesh::from_indexed(&[[0.0, 0.0, 0.0], [100.0, 0.0, 0.0], [100.0, 100.0, 0.0], [0.0, 100.0, 0.0]], &[vec![0, 1, 2, 3]])
            .expect("a quad");
        let face = mesh.faces().next().expect("one face").id;
        mesh.set_material(face, 1).expect("material slot");
        let corners = (0..4)
            .map(|corner| CornerUv { face, corner, uv: [corner as f32 * 0.25, 1.0 - corner as f32 * 0.25] })
            .collect::<Vec<_>>();
        mesh.set_corner_uvs(&corners).expect("corner uvs");
        let png = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', 1, 2, 3, 4].to_vec();
        let mut document = MeshDocument::new();
        document.add_texture("checker", "image/png", png.clone()).expect("a texture");
        let slot = document.add_material("brass", "#cc9933").expect("a material");
        assert_eq!(slot, 1);
        document.assign_texture(1, Some(0)).expect("base map");
        let definition = document.add_definition("plate", mesh).expect("a definition");
        document.add_object("plate", definition, Affine3::translate([200.0, 0.0, 0.0])).expect("a placement");
        let glb = crate::model_exchange::write_binary_gltf(&document, &crate::model_exchange::BinaryGltfExportOptions::default())
            .expect("a glb");
        (glb, png)
    }

    #[test]
    fn standalone_gltf_import_matches_the_glb_for_an_external_buffer_and_texture() {
        let (glb, png) = built_static_scene();
        let chunks = data_binary_glb::read(&glb).expect("chunks");
        let binary = chunks.binary.unwrap_or(&[]).to_vec();
        let mut json: serde_json::Value = serde_json::from_slice(chunks.json).expect("json");
        json["buffers"][0]["uri"] = serde_json::json!("mesh.bin");
        for image in json["images"].as_array_mut().expect("images").iter_mut() {
            let object = image.as_object_mut().expect("image");
            object.remove("bufferView");
            object.insert("uri".to_owned(), serde_json::json!("texture.png"));
        }
        let text = serde_json::to_string(&json).expect("json text");
        let mut resources = std::collections::BTreeMap::new();
        resources.insert("mesh.bin".to_owned(), binary);
        resources.insert("texture.png".to_owned(), png.clone());

        let (glb_doc, glb_report) = import_glb(&glb).expect("glb");
        let (ext_doc, ext_report) = import_gltf(&text, &resources).expect("external gltf");
        assert_eq!(ext_report.definitions, glb_report.definitions);
        assert_eq!(ext_report.objects, glb_report.objects);
        assert_eq!(ext_report.vertices, glb_report.vertices);
        assert_eq!(ext_report.faces, glb_report.faces);
        assert_eq!(ext_report.textures, glb_report.textures);
        assert!(ext_report.warnings.is_empty(), "{:?}", ext_report.warnings);
        let gm = &glb_doc.definitions()[0].mesh;
        let em = &ext_doc.definitions()[0].mesh;
        assert_eq!(em.vertex_count(), gm.vertex_count());
        assert_eq!(em.face_count(), gm.face_count());
        for (a, b) in em.vertices().zip(gm.vertices()) {
            for axis in 0..3 {
                assert!((a.position[axis] - b.position[axis]).abs() < 1e-3, "vertex axis {axis}");
            }
        }
        assert_eq!(ext_doc.materials()[1].name, "brass");
        assert_eq!(ext_doc.materials()[1].texture, Some(0));
        assert_eq!(ext_doc.textures()[0].bytes, png);
    }

    #[test]
    fn standalone_gltf_refuses_missing_bin_and_resolves_percent_encoded_unicode_paths() {
        let (glb, _) = built_static_scene();
        let chunks = data_binary_glb::read(&glb).expect("chunks");
        let binary = chunks.binary.unwrap_or(&[]).to_vec();
        let mut json: serde_json::Value = serde_json::from_slice(chunks.json).expect("json");
        json["buffers"][0]["uri"] = serde_json::json!("%E6%A8%A1%E5%9E%8B/mesh.bin");
        let text = serde_json::to_string(&json).expect("json text");

        let missing = import_gltf(&text, &std::collections::BTreeMap::new()).expect_err("missing bin");
        assert!(missing.message.contains("mesh.bin"), "{}", missing.message);

        let mut resources = std::collections::BTreeMap::new();
        resources.insert("模型/mesh.bin".to_owned(), binary);
        let (_, report) = import_gltf(&text, &resources).expect("percent encoded uri resolves to the unicode key");
        assert_eq!(report.vertices, 4);
    }

    #[test]
    fn obj_with_mtl_imports_color_opacity_double_sided_and_diffuse_map() {
        let obj = "o lid\n\
            mtllib materials.mtl\n\
            v 0 0 0\n\
            v 10 0 0\n\
            v 10 10 0\n\
            v 0 10 0\n\
            vt 0 0\n\
            vt 1 0\n\
            vt 1 1\n\
            vt 0 1\n\
            usemtl brass\n\
            f 1/1 2/2 3/3 4/4\n";
        let mtl = "# comment\n\
            newmtl brass\n\
            Ka 0.1 0.1 0.1\n\
            Kd 0.8 0.4 0.2\n\
            Ks 0.9 0.9 0.9\n\
            Ns 32\n\
            d 0.5\n\
            illum 2\n\
            map_Kd textures/brass.png\n\
            map_d brass-alpha.png\n\
            bump normal.png\n";
        let png = vec![0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', 9, 8, 7, 6];
        let mut resources = std::collections::BTreeMap::new();
        resources.insert("materials.mtl".to_owned(), mtl.as_bytes().to_vec());
        resources.insert("textures/brass.png".to_owned(), png.clone());
        let (document, report) = import_obj_with_resources(obj, &resources).expect("obj with mtl");
        assert_eq!(report.definitions, 1);
        assert_eq!(report.textures, 1);
        assert_eq!(report.materials, 2, "the neutral slot plus brass");
        let slot = &document.materials()[1];
        assert_eq!(slot.name, "brass");
        let factor = slot.base_color_factor.expect("a base factor");
        assert!((factor[0] - 0.8).abs() < 1e-6);
        assert!((factor[1] - 0.4).abs() < 1e-6);
        assert!((factor[2] - 0.2).abs() < 1e-6);
        assert!((factor[3] - 0.5).abs() < 1e-6, "opacity from d");
        assert_eq!(slot.alpha_mode, MaterialAlphaMode::Blend);
        assert!(slot.double_sided, "illum 2 is double-sided");
        assert_eq!(slot.texture, Some(0));
        assert_eq!(document.textures()[0].bytes, png);
        assert!(report.warnings.iter().any(|w| w.contains("alpha map")), "map_d loss: {:?}", report.warnings);
        assert!(report.warnings.iter().any(|w| w.contains("bump")), "unknown record: {:?}", report.warnings);
    }

    #[test]
    fn obj_with_mtl_refuses_a_missing_library_or_texture() {
        let obj = "o lid\nmtllib materials.mtl\nv 0 0 0\nv 10 0 0\nv 10 10 0\nf 1 2 3\n";
        let missing_lib = import_obj_with_resources(obj, &std::collections::BTreeMap::new()).expect_err("missing mtl");
        assert!(missing_lib.message.contains("materials.mtl"), "{}", missing_lib.message);

        let obj_with_slot = "o lid\nmtllib materials.mtl\nv 0 0 0\nv 10 0 0\nv 10 10 0\nusemtl brass\nf 1 2 3\n";
        let mtl = "newmtl brass\nmap_Kd textures/missing.png\n";
        let mut resources = std::collections::BTreeMap::new();
        resources.insert("materials.mtl".to_owned(), mtl.as_bytes().to_vec());
        let missing_map = import_obj_with_resources(obj_with_slot, &resources).expect_err("missing map");
        assert!(missing_map.message.contains("missing.png"), "{}", missing_map.message);
    }

    #[test]
    fn obj_import_without_resources_keeps_the_legacy_behavior() {
        let text = "o lid\nmtllib materials.mtl\nv 0 0 0\nv 10 0 0\nv 10 10 0\nusemtl brass\nf 1 2 3\n";
        let (document, report) = import_obj(text).expect("legacy obj import");
        assert_eq!(report.materials, 2);
        assert!(report.warnings.is_empty(), "legacy path ignores the mtllib name: {:?}", report.warnings);
        assert_eq!(document.materials()[1].name, "brass");
    }

    #[test]
    fn stl_imports_binary_facets_with_normals_and_corners() {
        let triangles = vec![
            data_binary_stl::StlTriangle {
                normal: [0.0, 0.0, 1.0],
                vertices: [[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [0.0, 10.0, 0.0]],
            },
            data_binary_stl::StlTriangle {
                normal: [0.0, 0.0, 1.0],
                vertices: [[10.0, 0.0, 0.0], [10.0, 10.0, 0.0], [0.0, 10.0, 0.0]],
            },
        ];
        let bytes = data_binary_stl::write_binary(&triangles);
        let (document, report) = import_stl(&bytes).expect("binary stl");
        assert_eq!(report.faces, 2);
        assert_eq!(report.vertices, 6);
        assert_eq!(report.materials, 1);
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        let mesh = &document.definitions()[0].mesh;
        assert_eq!(mesh.face_count(), 2);
        let first = mesh.faces().next().expect("a face");
        assert_eq!(mesh.corner_normal(first.id, 0), Some([0.0, 0.0, 1.0]));
        let positions: Vec<[f32; 3]> = mesh.vertices().map(|v| v.position).collect();
        assert_eq!(positions[0], [0.0, 0.0, 0.0]);
        assert_eq!(positions[1], [10.0, 0.0, 0.0]);
        assert_eq!(positions[2], [0.0, 10.0, 0.0]);
    }

    #[test]
    fn stl_imports_ascii_facets_and_keeps_winding() {
        let text = "solid plate\n\
            facet normal 0 0 1\n\
            outer loop\n\
            vertex 0 0 0\n\
            vertex 20 0 0\n\
            vertex 0 20 0\n\
            endloop\n\
            endfacet\n\
            endsolid plate\n";
        let (document, report) = import_stl(text.as_bytes()).expect("ascii stl");
        assert_eq!(report.faces, 1);
        assert_eq!(report.vertices, 3);
        let mesh = &document.definitions()[0].mesh;
        let positions: Vec<[f32; 3]> = mesh.vertices().map(|v| v.position).collect();
        assert_eq!(positions, vec![[0.0, 0.0, 0.0], [20.0, 0.0, 0.0], [0.0, 20.0, 0.0]]);
    }

    #[test]
    fn stl_rejects_non_stl_and_non_finite_input() {
        let error = import_stl(b"plain text, not a mesh").expect_err("not stl");
        assert_eq!(error.code(), "invalid_input");
        let mut bad = data_binary_stl::StlTriangle {
            normal: [0.0, 0.0, 1.0],
            vertices: [[0.0, 0.0, 0.0], [f32::NAN, 0.0, 0.0], [0.0, 10.0, 0.0]],
        };
        bad.vertices[1][0] = f32::INFINITY;
        let bytes = data_binary_stl::write_binary(&[bad]);
        assert!(import_stl(&bytes).is_err());
    }

    #[test]
    fn stl_counts_degenerate_facets_as_a_loss_report() {
        let mut flat = data_binary_stl::StlTriangle {
            normal: [0.0, 0.0, 1.0],
            vertices: [[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [10.0, 0.0, 0.0]],
        };
        flat.vertices[2] = flat.vertices[1];
        let bytes = data_binary_stl::write_binary(&[flat]);
        let (_, report) = import_stl(&bytes).expect("degenerate kept");
        assert_eq!(report.faces, 1);
        assert!(report.warnings.iter().any(|w| w.contains("degenerate")), "{:?}", report.warnings);
    }

    #[test]
    fn mqo_imports_multiple_objects_a_shared_material_and_texture() {
        let text = "Metasequoia Ver 3.0\n\
            Material \"brass\"\n\
            color 0.8 0.4 0.2\n\
            alpha 0.5\n\
            texture textures/brass.png\n\
            Object \"cube\"\n\
            vertex 3\n\
            0 0 0\n\
            10 0 0\n\
            0 10 0\n\
            face 1\n\
            3 0 1 2 m0\n\
            Object \"lid\"\n\
            vertex 3\n\
            0 0 0\n\
            20 0 0\n\
            0 20 0\n\
            face 1\n\
            3 0 1 2 m0\n\
            Eof\n";
        let png = vec![0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', 9, 8, 7, 6];
        let mut resources = std::collections::BTreeMap::new();
        resources.insert("textures/brass.png".to_owned(), png.clone());
        let (document, report) = import_mqo(text, &resources).expect("mqo");
        assert_eq!(report.definitions, 2);
        assert_eq!(report.objects, 2);
        assert_eq!(report.materials, 2, "the neutral slot plus brass");
        assert_eq!(report.vertices, 6);
        assert_eq!(report.faces, 2);
        assert_eq!(report.textures, 1);
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        let slot = &document.materials()[1];
        assert_eq!(slot.name, "brass");
        let factor = slot.base_color_factor.expect("a base factor");
        assert!((factor[0] - 0.8).abs() < 1e-6);
        assert!((factor[1] - 0.4).abs() < 1e-6);
        assert!((factor[2] - 0.2).abs() < 1e-6);
        assert!((factor[3] - 0.5).abs() < 1e-6, "opacity from alpha");
        assert_eq!(slot.alpha_mode, MaterialAlphaMode::Blend);
        assert_eq!(slot.texture, Some(0));
        assert_eq!(document.textures()[0].bytes, png);
        let cube = &document.definitions()[0].mesh;
        let positions: Vec<[f32; 3]> = cube.vertices().map(|v| v.position).collect();
        assert_eq!(positions, vec![[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [0.0, 10.0, 0.0]]);
    }

    #[test]
    fn mqo_refuses_a_missing_texture_and_a_non_mqo_header() {
        let text = "Metasequoia Ver 3.0\nMaterial \"brass\"\ntexture textures/brass.png\nObject \"o\"\nvertex 3\n0 0 0\n1 0 0\n0 1 0\nface 1\n3 0 1 2 m0\nEof\n";
        let missing = import_mqo(text, &std::collections::BTreeMap::new()).expect_err("missing map");
        assert!(missing.message.contains("brass.png"), "{}", missing.message);
        assert_eq!(missing.code(), "invalid_input");
        let error = import_mqo("plain text, not a mesh", &std::collections::BTreeMap::new()).expect_err("not mqo");
        assert_eq!(error.code(), "invalid_input");
    }

    #[test]
    fn mqo_refuses_an_empty_object() {
        let text = "Metasequoia Ver 3.0\nObject \"o\"\nvertex 0\nface 0\nEof\n";
        let error = import_mqo(text, &std::collections::BTreeMap::new()).expect_err("empty object");
        assert_eq!(error.code(), "invalid_input");
        assert!(error.message.contains("empty object"), "{}", error.message);
    }

    #[test]
    fn mqo_lists_unknown_records_and_skips_non_png_textures_as_a_loss() {
        let text = "Metasequoia Ver 3.0\n\
            Material \"brass\"\n\
            texture textures/brass.bmp\n\
            Object \"o\"\n\
            vertex 3\n\
            0 0 0\n\
            1 0 0\n\
            0 1 0\n\
            face 1\n\
            3 0 1 2\n\
            bump normal.png\n\
            Eof\n";
        let bmp = vec![0x42, 0x4D, 9, 8, 7, 6];
        let mut resources = std::collections::BTreeMap::new();
        resources.insert("textures/brass.bmp".to_owned(), bmp);
        let (_, report) = import_mqo(text, &resources).expect("mqo with loss");
        assert_eq!(report.textures, 0);
        assert!(report.warnings.iter().any(|w| w.contains("bmp") && w.contains("not a PNG")), "{:?}", report.warnings);
        assert!(report.warnings.iter().any(|w| w.contains("bump")), "{:?}", report.warnings);
    }

    #[test]
    fn obj_import_refuses_malformed_and_empty_files() {
        let error = import_obj("v 0 0 0\nv 1 zero 0\n").expect_err("a bad number is refused");
        assert_eq!(error.code(), "invalid_input");
        assert!(error.message.contains("obj:"), "{}", error.message);
        let error = import_obj("v 0 0 0\nv 1 0 0\n").expect_err("no faces");
        assert!(error.message.contains("no faces"), "{}", error.message);
        let error = import_obj("o empty\n").expect_err("no positions");
        assert!(error.message.contains("no vertices"), "{}", error.message);
    }
}
