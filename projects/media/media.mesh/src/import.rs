//! Exchange import: OBJ text becomes an editable document.
//!
//! The format records stay with `data.text.obj`; this module decides what each
//! record becomes in the neutral model: one definition per imported file, one
//! placement at identity, named OBJ materials as document slots and per-corner
//! texture coordinates. Authoring history, modifiers and hidden controllers are
//! not invented, and normals (which a mesh does not store) are reported rather
//! than dropped silently.

use geometry::{Affine3, scale3};
use media_types::Error;

use crate::{CornerUv, DefinitionId, Mesh, MeshDocument, Morph, VertexId};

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
    let mut mesh = Mesh::new();
    let ids: Vec<VertexId> = parsed.positions.iter().map(|position| mesh.add_vertex(*position)).collect();
    let mut document = MeshDocument::new();
    let mut slots = Vec::with_capacity(parsed.materials.len());
    for name in &parsed.materials {
        if name == "default" {
            slots.push(0);
        }
        else {
            slots.push(document.add_material(name, "#b8b8bd")?);
        }
    }
    let mut uv_samples = Vec::new();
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
        }
    }
    if !uv_samples.is_empty() {
        mesh.set_corner_uvs(&uv_samples)?;
    }
    let name = parsed.name.as_deref().map(str::trim).filter(|name| !name.is_empty()).unwrap_or("imported");
    let definition = document.add_definition(name, mesh)?;
    document.add_object(name, definition, Affine3::IDENTITY)?;
    let mut warnings = Vec::new();
    if !parsed.normals.is_empty() {
        warnings.push("obj: vertex normals are not stored by a mesh document".to_owned());
    }
    let report = ImportReport {
        definitions: document.definitions().len(),
        objects: document.objects().len(),
        materials: document.materials().len(),
        vertices: parsed.positions.len(),
        faces: parsed.faces.len(),
        uv_corners: uv_samples.len(),
        joints: 0,
        textures: 0,
        animations: 0,
        warnings,
    };
    Ok((document, report))
}

/// Imports a binary glTF file into a fresh document and its report.
///
/// Triangles, placements (including the rest placement recovered from a skin),
/// materials with base colour, embedded PNG textures, per-corner UVs and shape
/// keys are imported. Skins, animations and non-PNG images are reported as
/// dropped features rather than guessed at.
///
/// # Errors
/// A malformed container or glTF document, an external buffer, an unsupported
/// primitive mode, or a mesh with no triangle faces is `invalid_input`.
pub fn import_glb(bytes: &[u8]) -> Result<(MeshDocument, ImportReport), Error> {
    let chunks = data_binary_glb::read(bytes).map_err(|error| Error::invalid_input(format!("glb: {error}")))?;
    let gltf = data_text_gltf::Document::from_json_slice(chunks.json)
        .map_err(|error| Error::invalid_input(format!("glb: {error}")))?;
    if gltf.asset.version != "2.0" {
        return Err(Error::invalid_input(format!("glb: asset version `{}` is not `2.0`", gltf.asset.version)));
    }
    gltf.validate().map_err(|error| Error::invalid_input(format!("glb: {error}")))?;
    let binary = chunks.binary.unwrap_or(&[]);
    let mut warnings = Vec::new();
    for (kind, _) in &chunks.unknown {
        warnings.push(format!("glb: unknown chunk type {kind:#010x} was ignored"));
    }
    let mut document = MeshDocument::new();
    // --- embedded PNG images become document textures ------------------------
    let mut image_textures: Vec<Option<u16>> = vec![None; gltf.images.len()];
    let mut texture_names: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (index, image) in gltf.images.iter().enumerate() {
        let Some(view) = image.buffer_view else {
            warnings.push(format!("glb: image {index} is not embedded and was skipped"));
            continue;
        };
        let bytes = view_bytes(&gltf, binary, view)?.to_vec();
        let is_png = bytes.starts_with(&[0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n']);
        let mime = image.mime_type.as_deref().unwrap_or(if is_png { "image/png" } else { "" });
        if !is_png || !mime.eq_ignore_ascii_case("image/png") {
            warnings.push(format!("glb: image {index} is not a PNG and was skipped"));
            continue;
        }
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
    for (index, material) in gltf.materials.iter().enumerate() {
        let color = color_hex(material.pbr_metallic_roughness.base_color_factor);
        let base = material.name.as_deref().map(str::trim).filter(|name| !name.is_empty()).map(str::to_owned).unwrap_or_else(|| format!("material-{index}"));
        let slot = if index == 0 && base == "default" && color == "#b8b8bd" {
            0
        }
        else {
            let name = unique_name(&mut material_names, base, index);
            document.add_material(&name, &color)?
        };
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
        assign(&material.pbr_metallic_roughness.metallic_roughness_texture, crate::TextureUsage::MetallicRoughness, "metallic-roughness")?;
        let normal = material.normal_texture.as_ref().map(|info| data_text_gltf::TextureInfo { index: info.index, tex_coord: info.tex_coord });
        assign(&normal, crate::TextureUsage::Normal, "normal")?;
    }
    // --- node world transforms ----------------------------------------------
    let worlds = node_worlds(&gltf)?;
    let mut definition_slots: Vec<Option<DefinitionId>> = vec![None; gltf.meshes.len()];
    let mut object_names: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut definition_names: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut warned_skin = false;
    let mut reported_animation = false;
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
        let definition = match definition_slots.get(mesh_index).copied().flatten() {
            Some(definition) => definition,
            None => {
                let mesh = gltf.meshes.get(mesh_index).ok_or_else(|| Error::invalid_input(format!("glb: node {node_index} names mesh {mesh_index}")))?;
                let base = mesh.name.as_deref().map(str::trim).filter(|name| !name.is_empty()).map(str::to_owned).unwrap_or_else(|| format!("mesh-{mesh_index}"));
                let name = unique_name(&mut definition_names, base, mesh_index);
                let (imported, morphs, counts) =
                    import_mesh(&gltf, binary, mesh_index, &material_slots, &mut warnings)?;
                let id = document.add_definition(&name, imported)?;
                for morph in morphs {
                    document.add_morph(id, morph)?;
                }
                vertices += counts.vertices;
                faces += counts.faces;
                uv_corners += counts.uv_corners;
                definitions += 1;
                definition_slots[mesh_index] = Some(id);
                id
            }
        };
        let placement = if let Some(skin_index) = node.skin {
            if !warned_skin {
                warnings.push("glb: skins and weights are imported as static rest geometry".to_owned());
                warned_skin = true;
            }
            let skin = gltf.skins.get(skin_index).ok_or_else(|| Error::invalid_input(format!("glb: node {node_index} names skin {skin_index}")))?;
            let (Some(&joint), Some(inverse_bind)) = (skin.joints.first(), skin.inverse_bind_matrices) else {
                return Err(Error::invalid_input(format!("glb: skin {skin_index} has no joints or inverse bind matrices")));
            };
            let joint_world = worlds
                .matrices
                .get(joint)
                .and_then(|transform| *transform)
                .ok_or_else(|| Error::invalid_input(format!("glb: skin {skin_index} names a joint node outside the scene")))?;
            joint_world.then(&read_matrix(&gltf, binary, inverse_bind, 0)?)
        }
        else {
            worlds
                .matrices
                .get(node_index)
                .and_then(|transform| *transform)
                .ok_or_else(|| Error::invalid_input(format!("glb: node {node_index} is not reachable from the scene")))? 
        };
        if !gltf.animations.is_empty() && !reported_animation {
            warnings.push("glb: animations are not imported".to_owned());
            reported_animation = true;
        }
        let base = node.name.as_deref().map(str::trim).filter(|name| !name.is_empty()).map(str::to_owned).unwrap_or_else(|| format!("object-{node_index}"));
        let name = unique_name(&mut object_names, base, node_index);
        let basis = placement.basis();
        let transform = Affine3 { m: geometry::Mat3 { x: basis[0], y: basis[1], z: basis[2] }, t: scale3(placement.t, 1000.0) };
        document.add_object(&name, definition, transform)?;
        objects += 1;
    }
    if definitions == 0 {
        return Err(Error::invalid_input("glb: the scene has no mesh placement"));
    }
    document.validate()?;
    let report = ImportReport {
        definitions,
        objects,
        materials: document.materials().len(),
        vertices,
        faces,
        uv_corners,
        joints: 0,
        textures: document.textures().len(),
        animations: 0,
        warnings,
    };
    Ok((document, report))
}

struct NodeWorlds {
    matrices: Vec<Option<Affine3>>,
    order: Vec<usize>,
}

fn node_worlds(document: &data_text_gltf::Document) -> Result<NodeWorlds, Error> {
    let mut matrices: Vec<Option<Affine3>> = vec![None; document.nodes.len()];
    let mut order = Vec::new();
    let roots: Vec<usize> = if let Some(scene) = document.scene {
        document.scenes.get(scene).map(|scene| scene.nodes.clone()).unwrap_or_default()
    }
    else if let Some(scene) = document.scenes.first() {
        scene.nodes.clone()
    }
    else {
        (0..document.nodes.len()).collect()
    };
    for root in roots {
        walk_node(document, root, Affine3::IDENTITY, &mut matrices, &mut order)?;
    }
    Ok(NodeWorlds { matrices, order })
}

fn walk_node(
    document: &data_text_gltf::Document,
    index: usize,
    parent: Affine3,
    matrices: &mut [Option<Affine3>],
    order: &mut Vec<usize>,
) -> Result<(), Error> {
    let node = document.nodes.get(index).ok_or_else(|| Error::invalid_input(format!("glb: scene names missing node {index}")))?;
    if matrices[index].is_some() {
        return Ok(());
    }
    let local = node_local(node, index)?;
    let world = parent.then(&local);
    matrices[index] = Some(world);
    order.push(index);
    for &child in &node.children {
        walk_node(document, child, world, matrices, order)?;
    }
    Ok(())
}

fn node_local(node: &data_text_gltf::Node, index: usize) -> Result<Affine3, Error> {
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
    binary: &[u8],
    mesh_index: usize,
    material_slots: &[u16],
    warnings: &mut Vec<String>,
) -> Result<(Mesh, Vec<Morph>, MeshCounts), Error> {
    let source = document.meshes.get(mesh_index).ok_or_else(|| Error::invalid_input(format!("glb: missing mesh {mesh_index}")))?;
    let mut mesh = Mesh::new();
    let mut positions_map: std::collections::HashMap<(u32, u32, u32), VertexId> = std::collections::HashMap::new();
    let mut morph_deltas: Vec<std::collections::BTreeMap<VertexId, [f32; 3]>> = Vec::new();
    let mut uv_corners = 0usize;
    let mut degenerate = 0usize;
    for (primitive_index, primitive) in source.primitives.iter().enumerate() {
        if primitive.mode != data_text_gltf::PrimitiveMode::Triangles {
            return Err(Error::invalid_input(format!(
                "glb: mesh {mesh_index} primitive {primitive_index} uses unsupported mode {}",
                primitive.mode.number()
            )));
        }
        let position_accessor = *primitive
            .attributes
            .get("POSITION")
            .ok_or_else(|| Error::invalid_input(format!("glb: mesh {mesh_index} primitive {primitive_index} has no POSITION attribute")))?;
        let floats = accessor_floats(document, binary, position_accessor)?;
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
            Some(accessor) => accessor_indices(document, binary, accessor)?,
            None => (0..vertex_count).collect(),
        };
        if indices.len() % 3 != 0 {
            return Err(Error::invalid_input(format!("glb: mesh {mesh_index} primitive {primitive_index} index count is not a multiple of three")));
        }
        let uvs = match primitive.attributes.get("TEXCOORD_0") {
            Some(&accessor) => {
                let values = accessor_floats(document, binary, accessor)?;
                if values.len() != vertex_count * 2 {
                    return Err(Error::invalid_input(format!("glb: mesh {mesh_index} primitive {primitive_index} UV count disagrees with positions")));
                }
                Some(values)
            }
            None => None,
        };
        let material = match primitive.material {
            Some(index) => *material_slots.get(index).ok_or_else(|| Error::invalid_input(format!("glb: mesh {mesh_index} names missing material {index}")))?,
            None => 0,
        };
        let mut samples = Vec::new();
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
        }
        if !samples.is_empty() {
            uv_corners += samples.len();
            mesh.set_corner_uvs(&samples)?;
        }
        for (target_index, target) in primitive.targets.iter().enumerate() {
            let Some(&position_accessor) = target.get("POSITION") else {
                continue;
            };
            let deltas = accessor_floats(document, binary, position_accessor)?;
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
            name: format!("morph-{index}"),
            weight: source.weights.get(index).copied().unwrap_or(0.0),
            offsets: deltas
                .into_iter()
                .map(|(vertex, offset)| crate::VertexOffset { vertex, offset })
                .collect(),
        })
        .collect();
    let counts = MeshCounts { vertices: mesh.vertex_count(), faces: mesh.face_count(), uv_corners };
    Ok((mesh, morphs, counts))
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
    if a >= 0.999_5 {
        format!("#{:02x}{:02x}{:02x}", channel(r), channel(g), channel(b))
    }
    else {
        format!("#{:02x}{:02x}{:02x}{:02x}", channel(r), channel(g), channel(b), channel(a))
    }
}

fn view_bytes<'a>(document: &data_text_gltf::Document, binary: &'a [u8], view_index: usize) -> Result<&'a [u8], Error> {
    let view = document.buffer_views.get(view_index).ok_or_else(|| Error::invalid_input(format!("glb: missing buffer view {view_index}")))?;
    if view.buffer != 0 {
        return Err(Error::invalid_input(format!("glb: buffer view {view_index} names external buffer {}", view.buffer)));
    }
    let end = view.byte_offset.checked_add(view.byte_length).ok_or_else(|| Error::invalid_input(format!("glb: buffer view {view_index} overflows")))?;
    binary.get(view.byte_offset..end).ok_or_else(|| Error::invalid_input(format!("glb: buffer view {view_index} reads past the binary chunk")))
}

fn accessor_slice<'a>(document: &data_text_gltf::Document, binary: &'a [u8], accessor_index: usize) -> Result<(&'a [u8], data_text_gltf::Accessor), Error> {
    let accessor = document.accessors.get(accessor_index).ok_or_else(|| Error::invalid_input(format!("glb: missing accessor {accessor_index}")))?;
    let view_index = accessor.buffer_view.ok_or_else(|| Error::invalid_input(format!("glb: accessor {accessor_index} has no buffer view")))?;
    let bytes = view_bytes(document, binary, view_index)?;
    let element = accessor.element_size().ok_or_else(|| Error::invalid_input(format!("glb: accessor {accessor_index} has an unknown component type")))?;
    let start = accessor.byte_offset.unwrap_or(0);
    let total = element * accessor.count;
    let end = start.checked_add(total).ok_or_else(|| Error::invalid_input(format!("glb: accessor {accessor_index} overflows")))?;
    Ok((bytes.get(start..end).ok_or_else(|| Error::invalid_input(format!("glb: accessor {accessor_index} reads past its view")))?, accessor.clone()))
}

fn accessor_floats(document: &data_text_gltf::Document, binary: &[u8], accessor_index: usize) -> Result<Vec<f32>, Error> {
    let (bytes, accessor) = accessor_slice(document, binary, accessor_index)?;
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

fn accessor_indices(document: &data_text_gltf::Document, binary: &[u8], accessor_index: usize) -> Result<Vec<usize>, Error> {
    let (bytes, accessor) = accessor_slice(document, binary, accessor_index)?;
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

fn read_matrix(document: &data_text_gltf::Document, binary: &[u8], accessor_index: usize, matrix_index: usize) -> Result<Affine3, Error> {
    let values = accessor_floats(document, binary, accessor_index)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Influence, WeightedVertex};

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
        assert!(report.warnings.iter().any(|warning| warning.contains("normals")));
        assert_eq!(document.definitions()[0].name, "lid");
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
            .add_morph(definition, Morph { name: "lift".into(), weight: 0.25, offsets: vec![crate::VertexOffset { vertex: VertexId(0), offset: [0.0, 0.0, 10.0] }] })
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
        let (imported, report) = import_glb(&glb).expect("the skinned export imports as static rest geometry");
        assert_eq!(report.definitions, 1);
        assert_eq!(report.objects, 1);
        assert_eq!(report.joints, 0);
        assert!(report.warnings.iter().any(|warning| warning.contains("skins")), "{:?}", report.warnings);
        let placement = &imported.objects()[0];
        assert!((placement.transform.t[0] - 200.0).abs() < 1e-3, "recovered X placement: {:?}", placement.transform.t);
        assert!((placement.transform.t[1] - 30.0).abs() < 1e-3, "recovered Y placement: {:?}", placement.transform.t);
        assert_eq!(imported.definitions()[0].mesh.face_count(), 1);
    }

    #[test]
    fn glb_import_refuses_a_foreign_container() {
        let error = import_glb(b"not a glb").expect_err("foreign bytes are refused");
        assert_eq!(error.code(), "invalid_input");
        assert!(error.message.contains("glb:"), "{}", error.message);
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
