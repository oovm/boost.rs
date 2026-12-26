//! Model exchange: a document becomes a glTF document plus its binary buffer.
//!
//! This module is the only place that knows both sides. It reads a
//! [`MeshDocument`], decides what each fact becomes — a face corner becomes a
//! vertex, a placement becomes a node, a shape key becomes a morph target, a
//! skeleton becomes a skin, a clip becomes baked animation samplers — and hands
//! the result to `data.text.gltf` as a typed document. It never assembles file
//! bytes: the JSON comes from the format crate and the container from
//! `data.binary.glb`.
//!
//! glTF is a metre format while the document is millimetres, so positions and
//! translations are divided by 1000 exactly once, here. Rotations, scales and
//! normals are not lengths and are not touched.
//!
//! The atlas's `v` axis is flipped because glTF's UV origin is the top-left.
//! Every face corner becomes its own vertex, which keeps flat shading exact and
//! lets a seam carry two UVs; triangles are the face's own fan, so an authored
//! quad is two triangles and an n-gon is n−2.

use std::collections::{BTreeMap, HashMap};

use data_text_gltf::buffer_target::{ARRAY_BUFFER, ELEMENT_ARRAY_BUFFER};
use data_text_gltf::component_type::{FLOAT, UNSIGNED_INT, UNSIGNED_SHORT};
use data_text_gltf::sampler_filter::{LINEAR, LINEAR_MIPMAP_LINEAR};
use data_text_gltf::sampler_wrap::REPEAT;
use data_text_gltf::{
    Accessor, AccessorKind, Animation, AnimationChannel, AnimationPath, AnimationSampler, AnimationTarget, Asset, Buffer, BufferView,
    Document, Image, Interpolation, Material, Mesh, Node, NormalTextureInfo, PbrMetallicRoughness, Primitive, PrimitiveMode, Sampler,
    Scene, Skin, Texture, TextureInfo,
};
use geometry::{Affine3, Mat3, Quat, Vec3, length3, scale3};
use media_motion::Track;
use media_skeletal_animation::{Clip, Key, LoopMode, Skeleton};
use media_types::Error;

use crate::{DefinitionId, FaceId, Influence, MeshDocument, WeightedVertex};

/// How the exchange document is written.
#[derive(Clone, Debug)]
pub struct BinaryGltfExportOptions {
    /// Optional generator string stored in `asset.generator`.
    pub generator: Option<String>,
    /// Frames per second used to turn key frames into glTF seconds.
    pub frames_per_second: f32,
    /// Animations to bake into the file; each one needs the document skeleton.
    pub animations: Vec<BinaryGltfAnimation>,
}

impl Default for BinaryGltfExportOptions {
    fn default() -> Self {
        Self { generator: None, frames_per_second: 24.0, animations: Vec::new() }
    }
}

/// One animation to write: keyed joint turns, joint offsets, placement offsets
/// and morph weights over a length in frames.
#[derive(Clone, Debug)]
pub struct BinaryGltfAnimation {
    /// Clip name written into `animation.name`.
    pub name: String,
    /// Length in frames; sampling covers every whole frame of it.
    pub length_in_frames: i32,
    /// How the clip repeats, which decides how the seam is sampled.
    pub loop_mode: LoopMode,
    /// Joint rotations, one track per joint.
    pub joint_rotations: Vec<BinaryGltfJointRotation>,
    /// Joint translations, added to each joint's rest local translation.
    pub joint_translations: Vec<BinaryGltfJointTranslation>,
    /// Placement translations, added to each placement's rest translation.
    pub object_translations: Vec<BinaryGltfObjectTranslation>,
    /// Shape-key weights, addressed by definition and morph name.
    pub morph_weights: Vec<BinaryGltfMorphWeightTrack>,
}

/// One joint's rotation keys inside an animation, named by joint.
#[derive(Clone, Debug)]
pub struct BinaryGltfJointRotation {
    /// Joint name, which the skeleton keeps unique.
    pub joint: String,
    /// Keys in clip frames.
    pub keys: Vec<Key<Quat>>,
}

/// One joint's local translation over time, in millimetres.
///
/// The values are offsets from the joint's rest local translation, so an author
/// who only wants a bounce keys the bounce and never has to restate the rest
/// pose.
#[derive(Clone, Debug)]
pub struct BinaryGltfJointTranslation {
    /// Joint name.
    pub joint: String,
    /// Keys in clip frames.
    pub keys: Vec<Key<Vec3>>,
}

/// One placement's local translation over time, in millimetres.
///
/// Like a joint track, the values are offsets from the placement's rest
/// translation; the channel itself replaces the node translation, so the rest
/// value is added back before the metres are written.
#[derive(Clone, Debug)]
pub struct BinaryGltfObjectTranslation {
    /// Placement name, which the document keeps unique.
    pub object: String,
    /// Keys in clip frames.
    pub keys: Vec<Key<Vec3>>,
}

/// One shape key's weight over time, in `0..=1`.
#[derive(Clone, Debug)]
pub struct BinaryGltfMorphWeightTrack {
    /// Definition the shape key belongs to.
    pub definition: u32,
    /// Morph name inside that definition.
    pub morph: String,
    /// Keys in clip frames.
    pub keys: Vec<Key<f32>>,
}

/// One exchange document: the typed glTF document and the bytes its accessors
/// address.
///
/// Keeping the two apart lets a caller inspect or re-serialize the document
/// without unpacking a container, and lets `data.text.gltf` validate it before
/// any chunk is written.
#[derive(Clone, Debug)]
pub struct ExchangeDocument {
    /// The document the mapping produced.
    pub document: Document,
    /// Buffer zero: positions, normals, uvs, joints, weights, indices, inverse
    /// bind matrices, animation samples and embedded images.
    pub binary: Vec<u8>,
}

/// Maps one document to a glTF document and its binary buffer.
///
/// # Errors
/// No visible placement, a definition whose stack cannot evaluate, a material
/// colour that is not a recognised hex form, or a face with fewer than three
/// corners.
pub fn export_document(document: &MeshDocument, options: &BinaryGltfExportOptions) -> Result<ExchangeDocument, Error> {
    if document.materials().iter().any(|slot| slot.mtoon.is_some()) {
        return Err(Error::unsupported("binary glTF export cannot preserve MToon materials"));
    }
    if document.materials().iter().any(|slot| slot.toon_layers.is_some()
        || slot.emission.is_some_and(|layer| layer.mask.is_some() || layer.mode != crate::EmissionMode::GltfAdd))
    {
        return Err(Error::unsupported("binary glTF cannot represent source Toon or non-glTF emission layers"));
    }
    let mut builder = Builder::default();
    let mut exported: BTreeMap<(u32, Vec<(u16, u16)>), usize> = BTreeMap::new();
    // Joint nodes come first so a skin can name them by index without a second
    // pass over the node list. Morph-weight channels name the node each placement
    // became, so the mapping is kept while the nodes are pushed.
    let mut nodes = Vec::new();
    let joint_nodes = push_joints(&mut nodes, document.skeleton())?;
    // Only root joints belong to the scene: a child joint already hangs off its
    // parent's `children`, and listing it twice is a validator error.
    let mut scene_nodes: Vec<usize> = Vec::new();
    if let (Some(skeleton), Some(start)) = (document.skeleton(), joint_nodes) {
        for (index, joint) in skeleton.joints().iter().enumerate() {
            if joint.parent.is_none() {
                scene_nodes.push(start + index);
            }
        }
    }
    let mut object_nodes: BTreeMap<u32, usize> = BTreeMap::new();
    let materials = material_list(document)?;
    // Which material slots carry a map: a primitive that references one needs
    // texture coordinates or the file is invalid glTF.
    let textured: Vec<bool> = document
        .materials()
        .iter()
        .map(|slot| slot.texture.is_some() || slot.normal_texture.is_some() || slot.metallic_roughness_texture.is_some() || slot.emission.is_some_and(|layer| layer.texture.is_some()))
        .collect();
    let material_names: Vec<String> = document.materials().iter().map(|slot| slot.name.clone()).collect();
    for object in document.objects().iter().filter(|object| object.visible) {
        let overrides: Vec<(u16, u16)> = object.material_overrides.iter().map(|(slot, target)| (*slot, *target)).collect();
        let key = (object.definition.0, overrides.clone());
        let index = match exported.get(&key) {
            Some(index) => *index,
            None => {
                let definition = document
                    .definition(object.definition)
                    .ok_or_else(|| Error::invalid_input(format!("binary glTF: no definition {}", object.definition.0)))?;
                // Shape keys become morph targets, which only stay a per-corner
                // delta while the topology is the cage's own.
                let shaped = !definition.morphs.is_empty() && definition.modifiers.is_empty();
                let weights: Vec<f32> = definition.morphs.iter().map(|morph| morph.weight).collect();
                // The written base is the neutral cage: glTF composes the targets
                // itself, so baking the authored weights into the positions would
                // count them twice.
                let base = if shaped {
                    document.evaluated_mesh_with_morphs(object.definition, &[])?
                }
                else {
                    document.evaluated_mesh(object.definition)?
                };
                let mut targets = Vec::new();
                if shaped {
                    for index in 0..definition.morphs.len() {
                        let mut single = vec![0.0; definition.morphs.len()];
                        single[index] = 1.0;
                        let target = document
                            .evaluated_mesh_with_morphs(object.definition, &single)?
                            .ok_or_else(|| Error::invalid_input(format!("binary glTF: no definition {}", object.definition.0)))?;
                        targets.push(target);
                    }
                }
                let mesh = base.ok_or_else(|| Error::invalid_input(format!("binary glTF: no definition {}", object.definition.0)))?;
                let mesh = if overrides.is_empty() {
                    mesh
                }
                else {
                    let mut remapped = mesh;
                    let changes: Vec<(FaceId, u16)> = remapped
                        .faces()
                        .filter_map(|face| object.material_overrides.get(&face.material).map(|target| (face.id, *target)))
                        .collect();
                    for (face, target) in changes {
                        remapped.set_material(face, target)?;
                    }
                    remapped
                };
                // A binding is only written when the document owns a skeleton:
                // joint numbers without one name nothing.
                let binding = if joint_nodes.is_some() && !definition.weights.is_empty() {
                    Some(definition.weights.as_slice())
                }
                else {
                    None
                };
                let index = builder.push_mesh(
                    definition.name.clone(),
                    &mesh,
                    &targets.iter().collect::<Vec<_>>(),
                    &weights,
                    binding,
                    &textured,
                    &material_names,
                )?;
                exported.insert(key.clone(), index);
                index
            }
        };
        let bound = joint_nodes.is_some() && !document.weights(object.definition).is_empty();
        let node = if bound {
            // A glTF skinned node's own transform is ignored by consumers, so it
            // stays identity and the placement transform moves into the skin's
            // inverse bind matrices instead.
            let skeleton =
                document.skeleton().ok_or_else(|| Error::invalid_input("binary glTF: a bound placement needs a document skeleton"))?;
            let skin = builder.push_skin(skeleton, joint_nodes.expect("a skeleton has joint nodes"), &object.transform)?;
            Node { name: Some(object.name.clone()), mesh: Some(index), skin: Some(skin), ..Node::default() }
        }
        else {
            builder.node(object.name.clone(), index, &object.transform)?
        };
        object_nodes.insert(object.id.0, nodes.len());
        scene_nodes.push(nodes.len());
        nodes.push(node);
    }
    if nodes.is_empty() {
        return Err(Error::invalid_input("binary glTF: the document has no visible placement"));
    }
    let animations = builder.animations(document, joint_nodes, &object_nodes, options)?;
    let textures = builder.textures(document);
    builder.assemble(nodes, scene_nodes, materials, animations, textures, options)
}

/// Maps the document and writes the container in one step.
///
/// # Errors
/// The same mapping failures as [`export_document`], a document the format
/// layer refuses, and any container failure.
pub fn write_binary_gltf(document: &MeshDocument, options: &BinaryGltfExportOptions) -> Result<Vec<u8>, Error> {
    let exchange = export_document(document, options)?;
    exchange.document.validate().map_err(|error| Error::invalid_input(format!("binary glTF: {error}")))?;
    let json = exchange.document.to_json_bytes().map_err(|error| Error::invalid_input(format!("binary glTF: {error}")))?;
    data_binary_glb::write(&json, &exchange.binary).map_err(|error| Error::invalid_input(format!("binary glTF: {error}")))
}

/// The document's embedded textures, in the three arrays they become: `images`,
/// `samplers` and `textures`.
#[derive(Default)]
struct Textures {
    images: Vec<Image>,
    samplers: Vec<Sampler>,
    textures: Vec<Texture>,
}

/// One node per joint, in skeleton order; answers the start index when there is
/// a skeleton.
///
/// A joint node's local transform is `parent_world⁻¹ · rest_world`, so the chain
/// of nodes reproduces the rest pose and an inverse bind matrix is exact. The
/// local transform is written as `translation` and `rotation` rather than a
/// `matrix`: glTF forbids animating a node that carries a matrix, and a joint is
/// exactly the node a clip turns.
fn push_joints(nodes: &mut Vec<Node>, skeleton: Option<&Skeleton>) -> Result<Option<usize>, Error> {
    let Some(skeleton) = skeleton
    else {
        return Ok(None);
    };
    let start = nodes.len();
    let world = skeleton.rest_world()?;
    for (index, joint) in skeleton.joints().iter().enumerate() {
        let local = match joint.parent {
            None => world[index],
            Some(parent) => world[parent.0 as usize]
                .inverse()
                .ok_or_else(|| Error::invalid_input("binary glTF: a joint transform is singular"))?
                .then(&world[index]),
        };
        let basis = local.basis();
        let rotation = Quat::from_basis(&Mat3::from_columns(basis[0], basis[1], basis[2])).ok_or_else(|| {
            Error::invalid_input(format!("binary glTF: joint `{}` rest transform is not a rotation", joint.name))
        })?;
        let translation = local.t;
        let children: Vec<usize> = skeleton
            .joints()
            .iter()
            .filter(|other| other.parent == Some(joint.id))
            .map(|other| start + other.id.0 as usize)
            .collect();
        nodes.push(Node {
            matrix: None,
            name: Some(joint.name.clone()),
            mesh: None,
            skin: None,
            children,
            translation: Some([translation[0] / 1000.0, translation[1] / 1000.0, translation[2] / 1000.0]),
            rotation: Some([rotation.x, rotation.y, rotation.z, rotation.w]),
            scale: None,
        });
    }
    Ok(Some(start))
}

/// A keyed track, refused when it is empty or its keys are out of order.
///
/// A glTF sampler has no notion of "no key", so an empty track is a mistake the
/// writer cannot paper over, and out-of-order keys would make the sampled values
/// depend on read order.
fn keyed_track<T: Clone>(animation: &str, keys: &[Key<T>]) -> Result<Track<T>, Error> {
    if keys.is_empty() {
        return Err(Error::invalid_input(format!("animation `{animation}` has a track without keys")));
    }
    let track = Track::new(keys.to_vec());
    if !track.is_sorted() {
        return Err(Error::invalid_input(format!("animation `{animation}` has keys out of order")));
    }
    Ok(track)
}

/// A joint's rest local translation in millimetres.
fn joint_rest_translation(skeleton: &Skeleton, index: usize) -> Result<Vec3, Error> {
    let world = skeleton.rest_world()?;
    let joint = &skeleton.joints()[index];
    let local = match joint.parent {
        None => world[index],
        Some(parent) => world[parent.0 as usize]
            .inverse()
            .ok_or_else(|| Error::invalid_input("binary glTF: a joint transform is singular"))?
            .then(&world[index]),
    };
    Ok(local.t)
}

/// A joint's rest local rotation: the orientation a glTF node carries before any
/// animation channel replaces it.
fn joint_rest_rotation(skeleton: &Skeleton, index: usize) -> Result<Quat, Error> {
    let world = skeleton.rest_world()?;
    let joint = &skeleton.joints()[index];
    let local = match joint.parent {
        None => world[index],
        Some(parent) => world[parent.0 as usize]
            .inverse()
            .ok_or_else(|| Error::invalid_input("binary glTF: a joint transform is singular"))?
            .then(&world[index]),
    };
    let basis = local.basis();
    Quat::from_basis(&Mat3::from_columns(basis[0], basis[1], basis[2])).ok_or_else(|| {
        Error::invalid_input(format!("binary glTF: joint `{}` rest transform is not a rotation", joint.name))
    })
}

/// Samples one track through the clip's clock and seam rule.
///
/// The rotation channels already fold the caller's frame into the clip and close
/// a repeating seam by easing the last key back to the first; translation and
/// weight channels sample through the same rule so one loop mode means one
/// behaviour on every channel.
fn sample_looped<T: media_motion::Lerp>(track: &Track<T>, clip: &Clip, frame: f32) -> Option<T> {
    let at = clip.local_frame(frame);
    let first = track.keys.first()?;
    let last = track.keys.last()?;
    if clip.loop_mode() != LoopMode::Repeat {
        return track.at(at);
    }
    if at <= first.at as f32 {
        return Some(first.value.clone());
    }
    if (last.at as f32) < at {
        let span = (clip.length() - last.at) as f32;
        if span <= 0.0 {
            return Some(first.value.clone());
        }
        return Some(T::lerp(&last.value, &first.value, (at - last.at as f32) / span));
    }
    track.at(at)
}

/// Keys grouped per definition, as one slot per morph.
///
/// The channels written later carry the full weight vector, so every definition
/// named by any track answers a vector whose untouched slots are `None` and keep
/// the weight the document holds.
fn morph_tracks(
    document: &MeshDocument,
    animation: &BinaryGltfAnimation,
) -> Result<Vec<(DefinitionId, Vec<Option<Track<f32>>>)>, Error> {
    let mut keyed: BTreeMap<u32, Vec<Option<Track<f32>>>> = BTreeMap::new();
    for morph in &animation.morph_weights {
        let definition = document
            .definition(DefinitionId(morph.definition))
            .ok_or_else(|| Error::invalid_input(format!("animation `{}` names the missing definition {}", animation.name, morph.definition)))?;
        if !definition.modifiers.is_empty() {
            // A keyed stack changes topology, so the file has no morph targets to
            // weight and a channel would name a target that does not exist.
            return Err(Error::invalid_input(format!(
                "animation `{}` keys morphs of `{}`, whose modifier stack changes topology",
                animation.name, definition.name
            )));
        }
        let slot = definition
            .morphs
            .iter()
            .position(|candidate| candidate.name == morph.morph)
            .ok_or_else(|| {
                Error::invalid_input(format!("animation `{}` names the unknown morph `{}` of `{}`", animation.name, morph.morph, definition.name))
            })?;
        let track = keyed_track(&animation.name, &morph.keys)?;
        let slots = keyed.entry(morph.definition).or_insert_with(|| vec![None; definition.morphs.len()]);
        if slots[slot].is_some() {
            return Err(Error::invalid_input(format!("animation `{}` keys the morph `{}` twice", animation.name, morph.morph)));
        }
        slots[slot] = Some(track);
    }
    Ok(keyed.into_iter().map(|(definition, slots)| (DefinitionId(definition), slots)).collect())
}

/// One material as glTF `pbrMetallicRoughness`.
///
/// All three map slots are written where glTF keeps them: base colour and
/// metallic-roughness inside `pbrMetallicRoughness`, the normal map at the
/// material root.
fn material_list(document: &MeshDocument) -> Result<Vec<Material>, Error> {
    let textures = document.textures().len();
    let named = |slot: &crate::MaterialSlot, texture: u16, usage: &str| -> Result<usize, Error> {
        if (texture as usize) >= textures {
            return Err(Error::invalid_input(format!("material `{}` names missing texture {texture} as its {usage}", slot.name)));
        }
        Ok(texture as usize)
    };
    document
        .materials()
        .iter()
        .map(|slot| {
            let rgba = match slot.base_color_factor {
                Some(factor) => factor,
                None => parse_color(&slot.color)?,
            };
            let transform = slot.uv_transform.map(|uv| data_text_gltf::TextureTransform {
                offset: [uv.offset[0], (1.0 - uv.scale[1]) - uv.offset[1]], scale: uv.scale, ..Default::default()
            });
            let mut pbr = PbrMetallicRoughness {
                base_color_factor: rgba,
                metallic_factor: slot.metallic_factor.unwrap_or(if slot.metallic_roughness_texture.is_some() { 1.0 } else { 0.0 }),
                roughness_factor: slot.roughness_factor.unwrap_or(1.0),
                base_color_texture: None,
                metallic_roughness_texture: None,
            };
            if let Some(texture) = slot.texture {
                pbr.base_color_texture = Some(TextureInfo { index: named(slot, texture, "base colour")?, tex_coord: 0, transform });
            }
            if let Some(texture) = slot.metallic_roughness_texture {
                pbr.metallic_roughness_texture = Some(TextureInfo { index: named(slot, texture, "metallic-roughness")?, tex_coord: 0, transform });
            }
            let alpha_mode = match slot.alpha_mode {
                crate::MaterialAlphaMode::Opaque => None,
                crate::MaterialAlphaMode::Mask => Some(data_text_gltf::AlphaMode::Mask),
                crate::MaterialAlphaMode::Blend => Some(data_text_gltf::AlphaMode::Blend),
            };
            let mut material = Material {
                unlit: false,
                name: Some(slot.name.clone()),
                pbr_metallic_roughness: pbr,
                alpha_mode,
                alpha_cutoff: (slot.alpha_mode == crate::MaterialAlphaMode::Mask).then_some(slot.alpha_cutoff),
                double_sided: slot.double_sided.then_some(true),
                normal_texture: None,
                ..Material::default()
            };
            if let Some(layer) = slot.emission {
                material.emissive_factor = Some(layer.color);
                material.emissive_strength = (layer.strength != 1.0).then_some(layer.strength);
                if let Some(texture) = layer.texture {
                    material.emissive_texture = Some(TextureInfo { index: named(slot, texture, "emissive")?, tex_coord: 0, transform });
                }
            }
            if let Some(texture) = slot.normal_texture {
                material.normal_texture = Some(NormalTextureInfo { index: named(slot, texture, "normal")?, tex_coord: 0, scale: slot.normal_scale, transform });
            }
            Ok(material)
        })
        .collect()
}

/// `#rgb`, `#rrggbb` or `#rrggbbaa` to linear RGBA.
fn parse_color(text: &str) -> Result<[f32; 4], Error> {
    let hex = text.strip_prefix('#').unwrap_or(text);
    let expand = |pair: &str| u8::from_str_radix(pair, 16).map_err(|_| Error::invalid_input(format!("colour `{text}` is not hex")));
    let (r, g, b, a) = match hex.len() {
        3 => {
            let r = expand(&hex[0..1].repeat(2))?;
            let g = expand(&hex[1..2].repeat(2))?;
            let b = expand(&hex[2..3].repeat(2))?;
            (r, g, b, 255)
        }
        6 | 8 => {
            let r = expand(&hex[0..2])?;
            let g = expand(&hex[2..4])?;
            let b = expand(&hex[4..6])?;
            let a = if hex.len() == 8 { expand(&hex[6..8])? } else { 255 };
            (r, g, b, a)
        }
        _ => return Err(Error::invalid_input(format!("colour `{text}` is not a hex colour"))),
    };
    Ok([srgb(r), srgb(g), srgb(b), f32::from(a) / 255.0])
}

/// One sRGB byte as a linear component, which is what glTF stores.
fn srgb(value: u8) -> f32 {
    let value = f32::from(value) / 255.0;
    if value <= 0.040_45 { value / 12.92 } else { ((value + 0.055) / 1.055).powf(2.4) }
}

/// Accumulates the binary buffer and the collections that address it.
#[derive(Default)]
struct Builder {
    binary: Vec<u8>,
    views: Vec<BufferView>,
    accessors: Vec<Accessor>,
    meshes: Vec<Mesh>,
    skins: Vec<Skin>,
}

impl Builder {
    /// Appends 4-byte aligned floats and answers the byte offset.
    fn floats(&mut self, values: &[f32]) -> usize {
        while self.binary.len() % 4 != 0 {
            self.binary.push(0);
        }
        let offset = self.binary.len();
        for value in values {
            self.binary.extend_from_slice(&value.to_le_bytes());
        }
        offset
    }

    /// Appends 4-byte aligned indices and answers the byte offset.
    fn indices(&mut self, values: &[u32]) -> usize {
        while self.binary.len() % 4 != 0 {
            self.binary.push(0);
        }
        let offset = self.binary.len();
        for value in values {
            self.binary.extend_from_slice(&value.to_le_bytes());
        }
        offset
    }

    /// Appends 4-byte aligned joint indices and answers the byte offset.
    fn shorts(&mut self, values: &[u16]) -> usize {
        while self.binary.len() % 4 != 0 {
            self.binary.push(0);
        }
        let offset = self.binary.len();
        for value in values {
            self.binary.extend_from_slice(&value.to_le_bytes());
        }
        offset
    }

    /// A buffer view; `target` is omitted for data that is not a vertex buffer,
    /// which glTF requires of inverse bind matrices and animation samplers.
    fn view(&mut self, offset: usize, length: usize, target: Option<u32>) -> usize {
        self.views.push(BufferView::embedded(offset, length, target));
        self.views.len() - 1
    }

    fn accessor(&mut self, view: usize, component: u32, count: usize, kind: AccessorKind, bounds: Option<(Vec<f32>, Vec<f32>)>) -> usize {
        let mut accessor = Accessor::new(view, component, count, kind);
        if let Some((min, max)) = bounds {
            accessor.min = Some(min);
            accessor.max = Some(max);
        }
        self.accessors.push(accessor);
        self.accessors.len() - 1
    }

    /// Splits one evaluated mesh into per-corner vertices and one primitive per material.
    ///
    /// `targets` are the same definition with one shape key at full weight, so the
    /// per-corner difference from `mesh` is that key's displacement. `weights` are
    /// the authored weights written beside the targets. `textured` marks material
    /// slots that carry a map: a primitive using one without texture coordinates
    /// is refused instead of written as invalid glTF.
    fn push_mesh(
        &mut self,
        name: String,
        mesh: &crate::Mesh,
        targets: &[&crate::Mesh],
        weights: &[f32],
        binding: Option<&[WeightedVertex]>,
        textured: &[bool],
        material_names: &[String],
    ) -> Result<usize, Error> {
        let mut positions: Vec<f32> = Vec::new();
        let mut normals: Vec<f32> = Vec::new();
        let mut uvs: Vec<f32> = Vec::new();
        let mut has_uv = true;
        let mut groups: BTreeMap<u16, Vec<u32>> = BTreeMap::new();
        let mut min = [f32::INFINITY; 3];
        let mut max = [f32::NEG_INFINITY; 3];
        // Which cage vertex each exported corner came from, so a binding can be
        // read in the same order as the positions.
        let mut cage: Vec<u32> = Vec::new();
        // One displacement buffer per target, filled in the same corner order as
        // the base positions.
        let mut target_positions: Vec<Vec<f32>> = vec![Vec::new(); targets.len()];
        let mut target_normals: Vec<Vec<f32>> = vec![Vec::new(); targets.len()];
        let mut target_min: Vec<[f32; 3]> = vec![[f32::INFINITY; 3]; targets.len()];
        let mut target_max: Vec<[f32; 3]> = vec![[f32::NEG_INFINITY; 3]; targets.len()];
        for face in mesh.faces() {
            if face.vertices.len() < 3 {
                return Err(Error::invalid_input(format!("binary glTF: face {} has fewer than three corners", face.id.0)));
            }
            let normal = mesh.face_normal(face.id).unwrap_or([0.0, 0.0, 1.0]);
            let base = (positions.len() / 3) as u32;
            let mut corners = Vec::with_capacity(face.vertices.len());
            for (corner, vertex) in face.vertices.iter().enumerate() {
                let local = mesh
                    .position(*vertex)
                    .ok_or_else(|| Error::invalid_input(format!("binary glTF: face {} names a missing vertex", face.id.0)))?;
                let position = [local[0] / 1000.0, local[1] / 1000.0, local[2] / 1000.0];
                for axis in 0..3 {
                    min[axis] = min[axis].min(position[axis]);
                    max[axis] = max[axis].max(position[axis]);
                }
                positions.extend_from_slice(&position);
                let authored = mesh.corner_normal(face.id, corner).unwrap_or(normal);
                normals.extend_from_slice(&authored);
                cage.push(vertex.0);
                match mesh.corner_uv(face.id, corner) {
                    Some(uv) => uvs.extend_from_slice(&[uv[0], 1.0 - uv[1]]),
                    None => has_uv = false,
                }
                for (index, target) in targets.iter().enumerate() {
                    let moved = target.position(*vertex).ok_or_else(|| {
                        Error::invalid_input(format!("binary glTF: a morph target of `{name}` lost vertex {}", vertex.0))
                    })?;
                    let delta = [
                        (moved[0] - local[0]) / 1000.0,
                        (moved[1] - local[1]) / 1000.0,
                        (moved[2] - local[2]) / 1000.0,
                    ];
                    for axis in 0..3 {
                        target_min[index][axis] = target_min[index][axis].min(delta[axis]);
                        target_max[index][axis] = target_max[index][axis].max(delta[axis]);
                    }
                    target_positions[index].extend_from_slice(&delta);
                    let turned = target.face_normal(face.id).unwrap_or(normal);
                    target_normals[index].extend_from_slice(&[turned[0] - normal[0], turned[1] - normal[1], turned[2] - normal[2]]);
                }
                corners.push(base + corner as u32);
            }
            let indices = groups.entry(face.material).or_default();
            for index in 1..corners.len() - 1 {
                indices.extend_from_slice(&[corners[0], corners[index], corners[index + 1]]);
            }
        }
        if positions.is_empty() {
            return Err(Error::invalid_input(format!("binary glTF: definition `{name}` has no faces")));
        }
        let count = positions.len() / 3;
        if has_uv && uvs.len() != count * 2 {
            has_uv = false;
        }
        let position_offset = self.floats(&positions);
        let position_view = self.view(position_offset, positions.len() * 4, Some(ARRAY_BUFFER));
        let position_accessor = self.accessor(position_view, FLOAT, count, AccessorKind::Vec3, Some((min.to_vec(), max.to_vec())));
        let normal_offset = self.floats(&normals);
        let normal_view = self.view(normal_offset, normals.len() * 4, Some(ARRAY_BUFFER));
        let normal_accessor = self.accessor(normal_view, FLOAT, count, AccessorKind::Vec3, None);
        let mut attributes: BTreeMap<String, usize> = BTreeMap::new();
        attributes.insert("POSITION".to_owned(), position_accessor);
        attributes.insert("NORMAL".to_owned(), normal_accessor);
        if has_uv && !uvs.is_empty() {
            let uv_offset = self.floats(&uvs);
            let uv_view = self.view(uv_offset, uvs.len() * 4, Some(ARRAY_BUFFER));
            let uv_accessor = self.accessor(uv_view, FLOAT, count, AccessorKind::Vec2, None);
            attributes.insert("TEXCOORD_0".to_owned(), uv_accessor);
        }
        if let Some(binding) = binding {
            // Each glTF skin attribute is a VEC4. Emit a second set only
            // when at least one corner of this primitive needs it.
            let by_vertex: HashMap<u32, &[Influence]> =
                binding.iter().map(|entry| (entry.vertex.0, entry.influences.as_slice())).collect();
            let rows = cage.iter().map(|vertex| by_vertex.get(vertex).copied()
                .ok_or_else(|| Error::invalid_input(format!("binary glTF: vertex {vertex} of `{name}` has no binding"))))
                .collect::<Result<Vec<_>, _>>()?;
            let sets = rows.iter().map(|row| row.len()).max().unwrap_or(0).div_ceil(4);
            for set in 0..sets {
                let mut joints = Vec::with_capacity(count * 4);
                let mut influences = Vec::with_capacity(count * 4);
                for row in &rows {
                    for slot in set * 4..set * 4 + 4 {
                        let (joint, weight) = row.get(slot).map_or((0, 0.0), |link| (link.joint, link.weight));
                        joints.push(u16::try_from(joint).map_err(|_| {
                            Error::invalid_input(format!("binary glTF: joint {joint} exceeds u16 indices"))
                        })?);
                        influences.push(weight);
                    }
                }
                let offset = self.shorts(&joints);
                let view = self.view(offset, joints.len() * 2, Some(ARRAY_BUFFER));
                self.accessors.push(Accessor::new(view, UNSIGNED_SHORT, count, AccessorKind::Vec4));
                attributes.insert(format!("JOINTS_{set}"), self.accessors.len() - 1);
                let offset = self.floats(&influences);
                let view = self.view(offset, influences.len() * 4, Some(ARRAY_BUFFER));
                self.accessors.push(Accessor::new(view, FLOAT, count, AccessorKind::Vec4));
                attributes.insert(format!("WEIGHTS_{set}"), self.accessors.len() - 1);
            }
        }
        let mut morphs = Vec::with_capacity(target_positions.len());
        for (index, deltas) in target_positions.iter().enumerate() {
            let offset = self.floats(deltas);
            let view = self.view(offset, deltas.len() * 4, Some(ARRAY_BUFFER));
            let position = self.accessor(view, FLOAT, count, AccessorKind::Vec3, Some((target_min[index].to_vec(), target_max[index].to_vec())));
            let normals = &target_normals[index];
            let offset = self.floats(normals);
            let view = self.view(offset, normals.len() * 4, Some(ARRAY_BUFFER));
            let normal = self.accessor(view, FLOAT, count, AccessorKind::Vec3, None);
            let mut target: BTreeMap<String, usize> = BTreeMap::new();
            target.insert("POSITION".to_owned(), position);
            target.insert("NORMAL".to_owned(), normal);
            morphs.push(target);
        }
        let mut primitives = Vec::new();
        let strip_uv = !(has_uv && !uvs.is_empty());
        for (slot, indices) in groups {
            if indices.is_empty() {
                continue;
            }
            let offset = self.indices(&indices);
            let view = self.view(offset, indices.len() * 4, Some(ELEMENT_ARRAY_BUFFER));
            let accessor = self.accessor(view, UNSIGNED_INT, indices.len(), AccessorKind::Scalar, None);
            let material = if (slot as usize) < textured.len() { slot as usize } else { 0 };
            if strip_uv && textured.get(material).copied().unwrap_or(false) {
                let material_name = material_names.get(material).map_or("<unnamed>", String::as_str);
                return Err(Error::invalid_input(format!(
                    "binary glTF: definition `{name}` has no texture coordinates for its textured material `{material_name}`"
                )));
            }
            primitives.push(Primitive {
                attributes: attributes.clone(),
                indices: Some(accessor),
                material: Some(material),
                mode: PrimitiveMode::Triangles,
                targets: morphs.clone(),
            });
        }
        self.meshes.push(Mesh { name: Some(name), primitives, weights: if morphs.is_empty() { Vec::new() } else { weights.to_vec() } });
        Ok(self.meshes.len() - 1)
    }

    /// One placement as a glTF node.
    ///
    /// The transform is written as `translation`, `rotation` and `scale` rather
    /// than a `matrix`, because glTF forbids animating a node that carries a
    /// matrix and a placement is exactly the node an object translation channel
    /// moves. The basis is a rotation followed by a per-axis scale, so the scale
    /// is the column length and the rotation is what is left after normalising.
    fn node(&self, name: String, mesh: usize, transform: &Affine3) -> Result<Node, Error> {
        let basis = transform.basis();
        let mut scale = [0.0f32; 3];
        let mut unit = [[0.0f32; 3]; 3];
        for axis in 0..3 {
            let length = length3(basis[axis]);
            if length <= 1e-6 {
                return Err(Error::invalid_input(format!("binary glTF: node `{name}` has a zero scale")));
            }
            scale[axis] = length;
            unit[axis] = scale3(basis[axis], 1.0 / length);
        }
        let rotation = Quat::from_basis(&Mat3::from_columns(unit[0], unit[1], unit[2]))
            .ok_or_else(|| Error::invalid_input(format!("binary glTF: node `{name}` is not a rotation and a scale")))?;
        let translation = transform.t;
        Ok(Node {
            matrix: None,
            name: Some(name),
            mesh: Some(mesh),
            skin: None,
            children: Vec::new(),
            translation: Some([translation[0] / 1000.0, translation[1] / 1000.0, translation[2] / 1000.0]),
            rotation: Some([rotation.x, rotation.y, rotation.z, rotation.w]),
            scale: Some(scale),
        })
    }

    /// One skin over the joint nodes for a skinned placement, returning its index.
    ///
    /// glTF ignores a skinned mesh node's own transform, so the placement
    /// transform is folded into the inverse bind matrices: the bind inverse is
    /// `rest_world⁻¹ · placement`, which puts the skinned result in the same
    /// world space the source document evaluates. glTF matrices are
    /// column-major and lengths are metres, so each inverse is written column by
    /// column with its translation divided by a thousand.
    fn push_skin(&mut self, skeleton: &Skeleton, start: usize, placement: &Affine3) -> Result<usize, Error> {
        let world = skeleton.rest_world()?;
        let mut inverse = Vec::with_capacity(world.len() * 16);
        for transform in &world {
            let inverse_transform =
                transform.inverse().ok_or_else(|| Error::invalid_input("binary glTF: a joint transform is singular"))?;
            let bound = inverse_transform.then(placement);
            for column in bound.basis() {
                inverse.extend_from_slice(&[column[0], column[1], column[2], 0.0]);
            }
            let translation = bound.t;
            inverse.extend_from_slice(&[translation[0] / 1000.0, translation[1] / 1000.0, translation[2] / 1000.0, 1.0]);
        }
        let count = world.len();
        let offset = self.floats(&inverse);
        let view = self.view(offset, inverse.len() * 4, None);
        self.accessors.push(Accessor::new(view, FLOAT, count, AccessorKind::Mat4));
        let accessor = self.accessors.len() - 1;
        let root = skeleton.joints().iter().position(|joint| joint.parent.is_none()).unwrap_or(0);
        let name = if self.skins.is_empty() { "skin".to_owned() } else { format!("skin.{}", self.skins.len()) };
        self.skins.push(Skin {
            name: Some(name),
            joints: (0..count).map(|index| start + index).collect(),
            inverse_bind_matrices: Some(accessor),
            skeleton: Some(start + root),
        });
        Ok(self.skins.len() - 1)
    }

    /// Bakes every animation into glTF samplers: one channel per keyed joint
    /// rotation, one per keyed joint translation and one per placement of a
    /// keyed shape key.
    ///
    /// Easing and curves are evaluated here once per frame, so a consumer only
    /// has to interpolate linearly between samples; times are seconds, a
    /// translation is metres and a rotation is written `x, y, z, w` as glTF
    /// requires.
    fn animations(
        &mut self,
        document: &MeshDocument,
        joint_nodes: Option<usize>,
        object_nodes: &BTreeMap<u32, usize>,
        options: &BinaryGltfExportOptions,
    ) -> Result<Vec<Animation>, Error> {
        if options.animations.is_empty() {
            return Ok(Vec::new());
        }
        if !(options.frames_per_second.is_finite() && options.frames_per_second > 0.0) {
            return Err(Error::invalid_input(format!("binary glTF: {} frames per second is not a rate", options.frames_per_second)));
        }
        let mut written = Vec::with_capacity(options.animations.len());
        for animation in &options.animations {
            let mut clip = Clip::new(&animation.name, animation.length_in_frames)?;
            clip.set_loop_mode(animation.loop_mode);
            let mut samplers: Vec<AnimationSampler> = Vec::new();
            let mut channels: Vec<AnimationChannel> = Vec::new();
            if !animation.joint_rotations.is_empty() {
                let skeleton = document
                    .skeleton()
                    .ok_or_else(|| Error::invalid_input("binary glTF: animations need a document skeleton"))?;
                let start = joint_nodes.ok_or_else(|| Error::invalid_input("binary glTF: animations need joint nodes"))?;
                for track in &animation.joint_rotations {
                    let joint = skeleton.joint_by_name(&track.joint).ok_or_else(|| {
                        Error::invalid_input(format!("animation `{}` names the unknown joint `{}`", animation.name, track.joint))
                    })?;
                    for key in &track.keys {
                        clip.insert_key(joint, key.clone())?;
                    }
                }
                for track in &animation.joint_rotations {
                    let joint = skeleton
                        .joint_by_name(&track.joint)
                        .ok_or_else(|| Error::invalid_input(format!("animation `{}` names the unknown joint `{}`", animation.name, track.joint)))?;
                    // A glTF node's rotation replaces the node's rest local
                    // rotation, while a sampled pose rotation is stated in the
                    // joint's own rest frame; compose them once here so frame
                    // zero is the rest pose and every frame is the same pose the
                    // source engine evaluates.
                    let rest_rotation = joint_rest_rotation(skeleton, joint.0 as usize)?;
                    let mut times = Vec::with_capacity(animation.length_in_frames as usize + 1);
                    let mut rotations = Vec::with_capacity((animation.length_in_frames as usize + 1) * 4);
                    for frame in 0..=animation.length_in_frames {
                        times.push(frame as f32 / options.frames_per_second);
                        let rotation = rest_rotation.mul(&clip.sample(frame as f32)?.rotation(joint)).normalize().unwrap_or(Quat::IDENTITY);
                        rotations.extend_from_slice(&[rotation.x, rotation.y, rotation.z, rotation.w]);
                    }
                    let count = times.len();
                    let input = self.times(&times);
                    let offset = self.floats(&rotations);
                    let view = self.view(offset, rotations.len() * 4, None);
                    let output = self.accessor(view, FLOAT, count, AccessorKind::Vec4, None);
                    samplers.push(AnimationSampler { input, output, interpolation: Interpolation::Linear });
                    channels.push(AnimationChannel {
                        sampler: samplers.len() - 1,
                        target: AnimationTarget { node: Some(start + joint.0 as usize), path: AnimationPath::Rotation },
                    });
                }
            }
            for translation in &animation.joint_translations {
                let skeleton = document
                    .skeleton()
                    .ok_or_else(|| Error::invalid_input("binary glTF: a translation channel needs a document skeleton"))?;
                let start = joint_nodes.ok_or_else(|| Error::invalid_input("binary glTF: a translation channel needs joint nodes"))?;
                let joint = skeleton.joint_by_name(&translation.joint).ok_or_else(|| {
                    Error::invalid_input(format!("animation `{}` names the unknown joint `{}`", animation.name, translation.joint))
                })?;
                let track = keyed_track(&animation.name, &translation.keys)?;
                let rest = joint_rest_translation(skeleton, joint.0 as usize)?;
                let mut times = Vec::with_capacity(animation.length_in_frames as usize + 1);
                let mut offsets = Vec::with_capacity((animation.length_in_frames as usize + 1) * 3);
                for frame in 0..=animation.length_in_frames {
                    times.push(frame as f32 / options.frames_per_second);
                    let offset = sample_looped(&track, &clip, frame as f32).unwrap_or([0.0, 0.0, 0.0]);
                    // The channel replaces the node's translation, so the rest
                    // offset is added back before the millimetres become metres.
                    for axis in 0..3 {
                        offsets.push((rest[axis] + offset[axis]) / 1000.0);
                    }
                }
                let count = times.len();
                let input = self.times(&times);
                let offset = self.floats(&offsets);
                let view = self.view(offset, offsets.len() * 4, None);
                let output = self.accessor(view, FLOAT, count, AccessorKind::Vec3, None);
                samplers.push(AnimationSampler { input, output, interpolation: Interpolation::Linear });
                channels.push(AnimationChannel {
                    sampler: samplers.len() - 1,
                    target: AnimationTarget { node: Some(start + joint.0 as usize), path: AnimationPath::Translation },
                });
            }
            for track in &animation.object_translations {
                let object = document
                    .objects()
                    .iter()
                    .find(|object| object.visible && object.name == track.object)
                    .ok_or_else(|| {
                        Error::invalid_input(format!("animation `{}` names the unknown placement `{}`", animation.name, track.object))
                    })?;
                if joint_nodes.is_some() && !document.weights(object.definition).is_empty() {
                    // A skinned node's own transform is ignored by glTF
                    // consumers, so a node translation cannot move it; refuse
                    // instead of writing a channel that plays as a no-op.
                    return Err(Error::invalid_input(format!(
                        "animation `{}` moves the skinned placement `{}`, which a glTF node translation cannot carry",
                        animation.name, track.object
                    )));
                }
                let node = object_nodes
                    .get(&object.id.0)
                    .copied()
                    .ok_or_else(|| Error::invalid_input("binary glTF: a placement has no node"))?;
                let keys = keyed_track(&animation.name, &track.keys)?;
                let rest = object.transform.t;
                let mut times = Vec::with_capacity(animation.length_in_frames as usize + 1);
                let mut offsets = Vec::with_capacity((animation.length_in_frames as usize + 1) * 3);
                for frame in 0..=animation.length_in_frames {
                    times.push(frame as f32 / options.frames_per_second);
                    let offset = sample_looped(&keys, &clip, frame as f32).unwrap_or([0.0, 0.0, 0.0]);
                    for axis in 0..3 {
                        offsets.push((rest[axis] + offset[axis]) / 1000.0);
                    }
                }
                let count = times.len();
                let input = self.times(&times);
                let offset = self.floats(&offsets);
                let view = self.view(offset, offsets.len() * 4, None);
                let output = self.accessor(view, FLOAT, count, AccessorKind::Vec3, None);
                samplers.push(AnimationSampler { input, output, interpolation: Interpolation::Linear });
                channels.push(AnimationChannel {
                    sampler: samplers.len() - 1,
                    target: AnimationTarget { node: Some(node), path: AnimationPath::Translation },
                });
            }
            for (definition, tracks) in morph_tracks(document, animation)? {
                let definition = document.definition(definition).ok_or_else(|| Error::invalid_input("binary glTF: a morph track names no definition"))?;
                let mut times = Vec::with_capacity(animation.length_in_frames as usize + 1);
                let mut weights = Vec::with_capacity((animation.length_in_frames as usize + 1) * tracks.len());
                for frame in 0..=animation.length_in_frames {
                    times.push(frame as f32 / options.frames_per_second);
                    for (slot, morph) in definition.morphs.iter().enumerate() {
                        // An unkeyed target keeps the weight the document holds, so
                        // the channel is always the full weight vector glTF wants.
                        let weight = match &tracks[slot] {
                            Some(track) => sample_looped(track, &clip, frame as f32).unwrap_or(morph.weight),
                            None => morph.weight,
                        };
                        weights.push(weight);
                    }
                }
                let input = self.times(&times);
                let offset = self.floats(&weights);
                let view = self.view(offset, weights.len() * 4, None);
                let output = self.accessor(view, FLOAT, weights.len(), AccessorKind::Scalar, None);
                samplers.push(AnimationSampler { input, output, interpolation: Interpolation::Linear });
                let mut placed = 0usize;
                for object in document.objects().iter().filter(|object| object.visible && object.definition == definition.id) {
                    let node = object_nodes.get(&object.id.0).copied().ok_or_else(|| Error::invalid_input("binary glTF: a placement has no node"))?;
                    channels.push(AnimationChannel {
                        sampler: samplers.len() - 1,
                        target: AnimationTarget { node: Some(node), path: AnimationPath::Weights },
                    });
                    placed += 1;
                }
                if placed == 0 {
                    return Err(Error::invalid_input(format!(
                        "animation `{}` keys morphs of `{}`, which has no visible placement",
                        animation.name, definition.name
                    )));
                }
            }
            written.push(Animation { name: Some(animation.name.clone()), samplers, channels });
        }
        Ok(written)
    }

    /// One time accessor for a set of per-frame samples, with the bounds glTF
    /// requires on animation input.
    ///
    /// The accessor is `SCALAR`, so its bounds are one-element arrays; writing
    /// three components for a single-component accessor is a validator error.
    fn times(&mut self, times: &[f32]) -> usize {
        let offset = self.floats(times);
        let view = self.view(offset, times.len() * 4, None);
        self.accessor(view, FLOAT, times.len(), AccessorKind::Scalar, Some((vec![times[0]], vec![times[times.len() - 1]])))
    }

    /// 把文档里的内嵌纹理写进二进制块：一张图一个 bufferView、一个共享采样器、
    /// 一个纹理项按下标对应文档里的纹理下标。
    fn textures(&mut self, document: &MeshDocument) -> Textures {
        let mut written = Textures::default();
        if document.textures().is_empty() {
            return written;
        }
        while self.binary.len() % 4 != 0 {
            self.binary.push(0);
        }
        for texture in document.textures() {
            let offset = self.binary.len();
            self.binary.extend_from_slice(&texture.bytes);
            self.views.push(BufferView::embedded(offset, texture.bytes.len(), None));
            let view = self.views.len() - 1;
            written.images.push(Image {
                buffer_view: Some(view),
                mime_type: Some(texture.media_type.clone()),
                name: Some(texture.name.clone()),
                uri: None,
            });
            while self.binary.len() % 4 != 0 {
                self.binary.push(0);
            }
        }
        // 一张图一个采样器太浪费，纹理共用同一个：线性过滤、重复平铺。
        written.samplers.push(Sampler {
            mag_filter: Some(LINEAR),
            min_filter: Some(LINEAR_MIPMAP_LINEAR),
            wrap_s: Some(REPEAT),
            wrap_t: Some(REPEAT),
        });
        for index in 0..written.images.len() {
            written.textures.push(Texture { sampler: Some(0), source: Some(index) });
        }
        written
    }

    /// Builds the document around the accumulated collections.
    fn assemble(
        self,
        nodes: Vec<Node>,
        scene_nodes: Vec<usize>,
        materials: Vec<Material>,
        animations: Vec<Animation>,
        textures: Textures,
        options: &BinaryGltfExportOptions,
    ) -> Result<ExchangeDocument, Error> {
        let Builder { binary, views, accessors, meshes, skins } = self;
        if meshes.is_empty() {
            return Err(Error::invalid_input("binary glTF: there is nothing to export"));
        }
        if views.is_empty() {
            return Err(Error::invalid_input("binary glTF: no accessor was written"));
        }
        let byte_length = binary.len();
        let mut document = Document::new();
        document.asset = Asset { version: "2.0".to_owned(), generator: options.generator.clone() };
        document.scene = Some(0);
        document.scenes.push(Scene { name: None, nodes: scene_nodes });
        document.nodes = nodes;
        document.meshes = meshes;
        document.materials = materials;
        document.accessors = accessors;
        document.buffer_views = views;
        document.buffers.push(Buffer { byte_length, uri: None });
        document.images = textures.images;
        document.samplers = textures.samplers;
        document.textures = textures.textures;
        document.skins = skins;
        document.animations = animations;
        Ok(ExchangeDocument { document, binary })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DefinitionId, Mesh, UnwrapOptions};
    use serde_json::{Value, json};

    /// Reads a written GLB back into its JSON and binary chunk.
    fn parse(bytes: &[u8]) -> (Value, Vec<u8>) {
        let chunks = data_binary_glb::read(bytes).expect("a glb");
        let json: Value = serde_json::from_str(chunks.json_text().expect("json text")).expect("json parses");
        (json, chunks.binary.unwrap_or_default().to_vec())
    }

    fn floats(json: &Value, bin: &[u8], accessor: usize) -> Vec<f32> {
        let accessor = &json["accessors"][accessor];
        let view = &json["bufferViews"][accessor["bufferView"].as_u64().unwrap() as usize];
        let offset = view["byteOffset"].as_u64().unwrap() as usize;
        let length = view["byteLength"].as_u64().unwrap() as usize;
        assert_eq!(length, accessor["count"].as_u64().unwrap() as usize * 4 * component_width(&accessor["type"]));
        bin[offset..offset + length].chunks_exact(4).map(|chunk| f32::from_le_bytes(chunk.try_into().unwrap())).collect()
    }

    fn component_width(kind: &Value) -> usize {
        match kind.as_str() {
            Some("SCALAR") => 1,
            Some("VEC2") => 2,
            Some("VEC3") => 3,
            Some("VEC4") => 4,
            Some("MAT4") => 16,
            other => panic!("unexpected accessor type {other:?}"),
        }
    }

    fn indices(json: &Value, bin: &[u8], accessor: usize) -> Vec<u32> {
        let accessor = &json["accessors"][accessor];
        let view = &json["bufferViews"][accessor["bufferView"].as_u64().unwrap() as usize];
        let offset = view["byteOffset"].as_u64().unwrap() as usize;
        let length = view["byteLength"].as_u64().unwrap() as usize;
        bin[offset..offset + length].chunks_exact(4).map(|chunk| u32::from_le_bytes(chunk.try_into().unwrap())).collect()
    }

    fn shorts(json: &Value, bin: &[u8], accessor: usize) -> Vec<u16> {
        let accessor = &json["accessors"][accessor];
        let view = &json["bufferViews"][accessor["bufferView"].as_u64().unwrap() as usize];
        let offset = view["byteOffset"].as_u64().unwrap() as usize;
        let length = view["byteLength"].as_u64().unwrap() as usize;
        bin[offset..offset + length].chunks_exact(2).map(|chunk| u16::from_le_bytes(chunk.try_into().unwrap())).collect()
    }

    fn joint(name: &str, parent: Option<&str>, head: Vec3, tail: Vec3) -> media_skeletal_animation::JointRecord {
        media_skeletal_animation::JointRecord {
            name: name.to_owned(),
            parent: parent.map(str::to_owned),
            head,
            tail,
            up: [0.0, 0.0, 1.0],
            role: media_skeletal_animation::JointRole::Deform,
            hinge: None,
        }
    }

    fn boxed_document() -> (MeshDocument, DefinitionId) {
        let mut document = MeshDocument::new();
        let definition = document.add_definition("crate", Mesh::boxy([1000.0, 1000.0, 1000.0])).expect("a box");
        document.add_object("crate-a", definition, Affine3::IDENTITY).expect("a placement");
        (document, definition)
    }

    #[test]
    fn material_alpha_mode_cutoff_double_sided_and_linear_factor_round_trip() {
        let (mut document, _) = boxed_document();
        document.set_material_surface(0, crate::MaterialAlphaMode::Mask, 0.3, true).expect("surface");
        document.set_material_base_factor(0, Some([1.0, 0.0, 0.0, 0.5])).expect("linear factor");
        let glb = write_binary_gltf(&document, &BinaryGltfExportOptions::default()).expect("a glb");
        let (json, _) = parse(&glb);
        let material = &json["materials"][0];
        assert_eq!(material["alphaMode"], json!("MASK"));
        // The exchange model keeps material factors in `f32`; the JSON factor
        // is the widened `f32` value, so compare within `f32` epsilon rather
        // than against the exact `f64` literal `0.3` (0.3 is not representable
        // in `f32`). The round-trip check below already asserts the imported
        // slot keeps the cutoff.
        assert!(
            (material["alphaCutoff"].as_f64().expect("alphaCutoff is a number") - 0.3).abs() < 1e-6,
            "alphaCutoff keeps the f32 cutoff: {material:?}"
        );
        assert_eq!(material["doubleSided"], json!(true));
        assert_eq!(material["pbrMetallicRoughness"]["baseColorFactor"], json!([1.0, 0.0, 0.0, 0.5]));
        let (imported, _) = crate::import::import_glb(&glb).expect("imports");
        let slot = imported
            .materials()
            .iter()
            .find(|slot| slot.base_color_factor == Some([1.0, 0.0, 0.0, 0.5]))
            .expect("the imported material keeps its exact linear factor");
        assert_eq!(slot.alpha_mode, crate::MaterialAlphaMode::Mask);
        assert!((slot.alpha_cutoff - 0.3).abs() < 1e-6);
        assert!(slot.double_sided);
        assert_eq!(slot.color, "#ff000080", "the display hex carries linear alpha");

        document.set_material_surface(0, crate::MaterialAlphaMode::Blend, 0.5, false).expect("blend");
        let glb = write_binary_gltf(&document, &BinaryGltfExportOptions::default()).expect("a glb");
        let (json, _) = parse(&glb);
        assert_eq!(json["materials"][0]["alphaMode"], json!("BLEND"));
        assert!(json["materials"][0].get("doubleSided").is_none(), "default false is omitted");

        let (plain, _) = boxed_document();
        let glb = write_binary_gltf(&plain, &BinaryGltfExportOptions::default()).expect("a glb");
        let (json, _) = parse(&glb);
        assert!(json["materials"][0].get("alphaMode").is_none(), "opaque default is omitted");
        assert!(json["materials"][0].get("alphaCutoff").is_none());
    }

    #[test]
    fn gltf_emissive_texture_and_shared_uv_transform_round_trip() {
        let (mut document, definition) = boxed_document();
        let mesh = &mut document.definitions.iter_mut().find(|entry| entry.id == definition).unwrap().mesh;
        let corners: Vec<_> = mesh.faces().flat_map(|face| (0..face.len()).map(move |corner| (face.id, corner))).collect();
        for (face, corner) in corners {
            mesh.set_corner_uv(face, corner, [0.25, 0.5]).unwrap();
        }
        let texels = data_binary_png::encode_png(1, 1, &[8, 127, 15, 0]).unwrap();
        let texture = document.add_texture("emission", "image/png", texels).unwrap();
        let uv = crate::MaterialUvTransform::from_top_left([0.25, 0.5], [0.125, 0.25]);
        document.set_material_uv_transform(0, uv).unwrap();
        document.set_material_emission(0, Some(crate::EmissionLayer {
            texture: Some(texture), mask: None, color: [0.125, 0.5, 1.0], strength: 2.0, mode: crate::EmissionMode::GltfAdd,
        })).unwrap();
        let glb = write_binary_gltf(&document, &BinaryGltfExportOptions::default()).unwrap();
        let (json, _) = parse(&glb);
        let material = &json["materials"][0];
        assert_eq!(material["emissiveFactor"], json!([0.125, 0.5, 1.0]));
        assert_eq!(material["extensions"]["KHR_materials_emissive_strength"]["emissiveStrength"], json!(2.0));
        let encoded = &material["emissiveTexture"]["extensions"]["KHR_texture_transform"];
        assert_eq!(encoded["offset"], json!([0.125, 0.25]));
        assert_eq!(encoded["scale"], json!([0.25, 0.5]));
        let (restored, _) = crate::import::import_glb(&glb).unwrap();
        let restored = restored.materials().iter().find(|slot| slot.emission.is_some()).unwrap();
        assert_eq!(restored.uv_transform, Some(uv));
        assert_eq!(restored.emission, document.materials()[0].emission);
    }

    #[test]
    fn a_box_exports_metre_positions_and_one_material() {
        let (document, _) = boxed_document();
        let glb = write_binary_gltf(&document, &BinaryGltfExportOptions::default()).expect("a glb");
        let (json, bin) = parse(&glb);
        assert_eq!(json["asset"]["version"], "2.0");
        assert_eq!(json["nodes"].as_array().map(Vec::len), Some(1));
        assert_eq!(json["meshes"].as_array().map(Vec::len), Some(1));
        let primitive = &json["meshes"][0]["primitives"][0];
        assert_eq!(primitive["mode"], 4, "triangles");
        let positions = floats(&json, &bin, primitive["attributes"]["POSITION"].as_u64().unwrap() as usize);
        assert_eq!(positions.len(), 6 * 4 * 3, "six quads with their own four corners");
        let accessor = &json["accessors"][primitive["attributes"]["POSITION"].as_u64().unwrap() as usize];
        for axis in 0..3 {
            assert!((accessor["min"][axis].as_f64().unwrap() + 0.5).abs() < 1e-5, "min is half a metre: {accessor}");
            assert!((accessor["max"][axis].as_f64().unwrap() - 0.5).abs() < 1e-5, "max is half a metre");
        }
        let indices = indices(&json, &bin, primitive["indices"].as_u64().unwrap() as usize);
        assert_eq!(indices.len(), 6 * 6, "twelve triangles");
        assert_eq!(json["materials"].as_array().map(Vec::len), Some(1));
        assert_eq!(json["buffers"][0]["byteLength"].as_u64().map(|value| value as usize), Some(bin.len()));
    }

    #[test]
    fn a_node_translation_is_written_in_metres_and_uvs_are_flipped() {
        let (mut document, definition) = boxed_document();
        document.set_object_transform(document.objects()[0].id, Affine3::translate([1000.0, 2000.0, -500.0])).expect("a move");
        let mut cut = document.definition_mesh(definition).expect("a cage").clone();
        let edges = cut.edges();
        cut.mark_seams(&edges).expect("cut every edge");
        let report = cut.unwrap(&UnwrapOptions { resolution: 64, ..UnwrapOptions::default() }).expect("unwrap");
        assert_eq!(report.islands, 6, "six separate islands");
        let authored = (0..6).find_map(|corner| cut.corner_uv(FaceId(0), corner)).expect("the first face carries a uv");
        document.set_definition_mesh(definition, cut.clone()).expect("the cut box");
        let glb = write_binary_gltf(&document, &BinaryGltfExportOptions::default()).expect("a glb");
        let (json, bin) = parse(&glb);
        let translation = json["nodes"][0]["translation"].as_array().expect("a translation");
        assert_eq!(translation.len(), 3);
        assert!((translation[0].as_f64().unwrap() - 1.0).abs() < 1e-6, "x translation is one metre: {translation:?}");
        assert!((translation[1].as_f64().unwrap() - 2.0).abs() < 1e-6);
        assert!((translation[2].as_f64().unwrap() + 0.5).abs() < 1e-6);
        assert_eq!(json["nodes"][0]["scale"], json!([1.0, 1.0, 1.0]), "an unmoved basis has unit scale");
        assert_eq!(json["nodes"][0].get("matrix"), None, "a node is TRS so it can be animated");
        let primitive = &json["meshes"][0]["primitives"][0];
        let uv = floats(&json, &bin, primitive["attributes"]["TEXCOORD_0"].as_u64().expect("uv") as usize);
        assert!(uv.iter().all(|value| (0.0..=1.0).contains(value)), "uvs stay in the unit square");
        // Corner 0 of face 0 is the first emitted vertex, and its v is flipped.
        assert!((uv[0] - authored[0]).abs() < 1e-6, "{uv:?} vs {authored:?}");
        assert!((uv[1] - (1.0 - authored[1])).abs() < 1e-6, "the v axis is flipped for glTF: {uv:?} vs {authored:?}");
    }

    #[test]
    fn a_scaled_and_turned_placement_is_written_as_trs() {
        let (mut document, _) = boxed_document();
        let turn = Quat::from_axis_angle([0.0, 0.0, 1.0], 90.0).expect("a turn");
        // Scale first, then turn, then move: the basis is a rotation times a
        // per-axis scale, which is exactly what TRS can spell.
        let transform = Affine3::translate([1000.0, 0.0, 0.0]).then(&Affine3::from_quat(turn)).then(&Affine3::scale([2.0, 1.0, 0.5]));
        document.set_object_transform(document.objects()[0].id, transform).expect("a move");
        let glb = write_binary_gltf(&document, &BinaryGltfExportOptions::default()).expect("a glb");
        let (json, _) = parse(&glb);
        let node = &json["nodes"][0];
        assert!((node["translation"][0].as_f64().expect("x") - 1.0).abs() < 1e-6, "{node}");
        let scale = node["scale"].as_array().expect("a scale");
        assert!((scale[0].as_f64().expect("x") - 2.0).abs() < 1e-6, "the scale is the column length: {scale:?}");
        assert!((scale[1].as_f64().expect("y") - 1.0).abs() < 1e-6);
        assert!((scale[2].as_f64().expect("z") - 0.5).abs() < 1e-6);
        // A quarter turn about +Z sends +X to +Y, so the written quaternion is
        // the same turn and not a scaled matrix.
        let rotation = node["rotation"].as_array().expect("a rotation");
        assert!((rotation[2].as_f64().expect("z") - 0.707_106_8).abs() < 1e-6, "{rotation:?}");
        assert!((rotation[3].as_f64().expect("w") - 0.707_106_8).abs() < 1e-6);
        // A mirror is not a rotation plus a positive scale and is refused.
        document.set_object_transform(document.objects()[0].id, Affine3::scale([-1.0, 1.0, 1.0])).expect("a mirror");
        let error = write_binary_gltf(&document, &BinaryGltfExportOptions::default()).expect_err("a mirror has no TRS");
        assert!(error.message.contains("not a rotation and a scale"), "{}", error.message);
    }

    #[test]
    fn a_mesh_without_uvs_omits_the_texture_accessor() {
        let (document, _) = boxed_document();
        let glb = write_binary_gltf(&document, &BinaryGltfExportOptions::default()).expect("a glb");
        let (json, _) = parse(&glb);
        let attributes = &json["meshes"][0]["primitives"][0]["attributes"];
        assert!(attributes.get("TEXCOORD_0").is_none(), "no uv, no accessor");
        assert!(attributes.get("NORMAL").is_some());
    }

    #[test]
    fn two_material_slots_become_two_primitives_over_one_vertex_set() {
        let (mut document, definition) = boxed_document();
        document.add_material("brass", "#cc9933").expect("a second slot");
        let mut mesh = document.definition_mesh(definition).expect("a cage").clone();
        let faces: Vec<_> = mesh.faces().map(|face| face.id).collect();
        mesh.set_material(faces[0], 1).expect("a slot");
        document.set_definition_mesh(definition, mesh).expect("the mesh");
        let glb = write_binary_gltf(&document, &BinaryGltfExportOptions::default()).expect("a glb");
        let (json, _) = parse(&glb);
        let primitives = json["meshes"][0]["primitives"].as_array().expect("primitives");
        assert_eq!(primitives.len(), 2, "one primitive per material that is used");
        assert_eq!(json["materials"].as_array().map(Vec::len), Some(2));
        let first = primitives[0]["attributes"]["POSITION"].as_u64();
        let second = primitives[1]["attributes"]["POSITION"].as_u64();
        assert_eq!(first, second, "both primitives share the vertex accessor");
        assert_eq!(primitives[0]["material"].as_u64(), Some(0));
        assert_eq!(primitives[1]["material"].as_u64(), Some(1));
    }

    #[test]
    fn a_subdivided_definition_exports_its_evaluated_mesh() {
        let (mut document, definition) = boxed_document();
        document.add_modifier(definition, crate::Modifier::Subdivide { levels: 1 }).expect("a layer");
        let glb = write_binary_gltf(&document, &BinaryGltfExportOptions::default()).expect("a glb");
        let (json, bin) = parse(&glb);
        let primitive = &json["meshes"][0]["primitives"][0];
        let indices = indices(&json, &bin, primitive["indices"].as_u64().unwrap() as usize);
        assert_eq!(indices.len(), 24 * 6, "twenty-four quads, two triangles each");
    }

    #[test]
    fn a_shape_key_becomes_a_target_over_a_neutral_base() {
        // 顶面抬 40 mm 的形态，权重已经写在文档里：导出的基础网仍必须是中性网，
        // 位移落在 target 上，权重写在 mesh.weights，三者相加才是作者看到的形状。
        let (mut document, definition) = boxed_document();
        let mesh = document.definition_mesh(definition).expect("a cage").clone();
        let offsets: Vec<crate::VertexOffset> = mesh
            .vertices()
            .filter(|vertex| (vertex.position[1] - 500.0).abs() < 1.0)
            .map(|vertex| crate::VertexOffset { vertex: vertex.id, offset: [0.0, 40.0, 0.0] })
            .collect();
        assert_eq!(offsets.len(), 4, "the four corners of the top face");
        document.add_morph(definition, crate::Morph { normal_offsets: Vec::new(), name: "lift".to_owned(), weight: 1.0, offsets }).expect("a key");
        let glb = write_binary_gltf(&document, &BinaryGltfExportOptions::default()).expect("a glb");
        let (json, bin) = parse(&glb);
        let primitive = &json["meshes"][0]["primitives"][0];
        let base = floats(&json, &bin, primitive["attributes"]["POSITION"].as_u64().unwrap() as usize);
        let top = base.iter().skip(1).step_by(3).fold(f32::MIN, |best, value| best.max(*value));
        assert!((top - 0.5).abs() < 1e-6, "基础网是中性网，不是已经抬起的网：{top}");
        assert_eq!(json["meshes"][0]["weights"], json!([1.0]));
        let targets = primitive["targets"].as_array().expect("targets");
        assert_eq!(targets.len(), 1);
        let deltas = floats(&json, &bin, targets[0]["POSITION"].as_u64().expect("target position") as usize);
        assert_eq!(deltas.len(), base.len(), "one delta per exported corner");
        let lifted = deltas.chunks_exact(3).filter(|delta| (delta[1] - 0.04).abs() < 1e-6).count();
        assert_eq!(lifted, 12, "the top face and the top edge of the four sides move: {lifted}");
        assert_eq!(deltas.iter().filter(|value| value.abs() > 1e-6).count(), 12, "nothing else moves");
        // The normal delta is written too, so a lit consumer keeps flat shading.
        let normals = floats(&json, &bin, targets[0]["NORMAL"].as_u64().expect("target normal") as usize);
        assert_eq!(normals.len(), base.len());
        assert!(normals.iter().all(|value| value.abs() < 1e-6), "a flat lift turns no normal");
    }

    #[test]
    fn a_modifier_that_changes_topology_exports_without_targets() {
        // 细分后的顶点与笼顶点不再一一对应，逐角位移就失去了意义：宁可不出目标，
        // 也不写一份对不上的位移。
        let (mut document, definition) = boxed_document();
        let mesh = document.definition_mesh(definition).expect("a cage").clone();
        let offsets = mesh.vertices().map(|vertex| crate::VertexOffset { vertex: vertex.id, offset: [0.0, 40.0, 0.0] }).collect();
        document.add_morph(definition, crate::Morph { normal_offsets: Vec::new(), name: "lift".to_owned(), weight: 1.0, offsets }).expect("a key");
        document.add_modifier(definition, crate::Modifier::Subdivide { levels: 1 }).expect("a layer");
        let glb = write_binary_gltf(&document, &BinaryGltfExportOptions::default()).expect("a glb");
        let (json, _) = parse(&glb);
        let primitive = &json["meshes"][0]["primitives"][0];
        assert!(primitive.get("targets").is_none(), "no targets over a subdivided cage");
        assert!(json["meshes"][0].get("weights").is_none());
    }

    #[test]
    fn a_document_skeleton_is_written_as_a_skin() {
        let mut document = MeshDocument::new();
        let definition = document.add_definition("crate", Mesh::boxy([1000.0, 1000.0, 1000.0])).expect("a box");
        document.add_object("crate-a", definition, Affine3::IDENTITY).expect("a placement");
        // The root points along +X, so its basis is a quarter turn and the child's
        // local transform has to be expressed in that turned space: a wrong
        // composition order would put the child at (0.5, 0, 0) instead of
        // (0, 0.5, 0) here.
        let joints = [joint("root", None, [0.0, 0.0, 0.0], [500.0, 0.0, 0.0]), joint("top", Some("root"), [500.0, 0.0, 0.0], [500.0, 500.0, 0.0])];
        document.set_skeleton(&joints).expect("a skeleton");
        let ids: Vec<_> = document.definition_mesh(definition).expect("a cage").vertices().map(|vertex| vertex.id).collect();
        let bound: Vec<WeightedVertex> = ids
            .iter()
            .map(|vertex| WeightedVertex { vertex: *vertex, influences: vec![Influence { joint: 0, weight: 1.0 }] })
            .collect();
        document.set_weights(definition, bound).expect("a binding");
        let glb = write_binary_gltf(&document, &BinaryGltfExportOptions::default()).expect("a glb");
        let (json, bin) = parse(&glb);
        assert_eq!(json["skins"].as_array().map(Vec::len), Some(1));
        let skin = &json["skins"][0];
        assert_eq!(skin["joints"], json!([0, 1]), "one node per joint, in skeleton order");
        assert_eq!(skin["skeleton"], json!(0), "the root joint is the skeleton root");
        assert_eq!(json["scenes"][0]["nodes"], json!([0, 2]), "only the root joint and the placement are scene roots");
        let ibm_index = skin["inverseBindMatrices"].as_u64().expect("inverse bind") as usize;
        let ibm_view = json["accessors"][ibm_index]["bufferView"].as_u64().expect("ibm view") as usize;
        assert_eq!(json["bufferViews"][ibm_view].get("target"), None, "inverse bind matrices carry no buffer target");
        let inverse = floats(&json, &bin, ibm_index);
        assert_eq!(inverse.len(), 32, "two column-major matrices");
        assert_eq!(json["nodes"][0]["children"], json!([1]), "the child hangs off the root");
        // The root's rest world is a quarter turn, so its inverse bind is the
        // transpose of that turn and sits at the origin.
        assert_eq!(&inverse[0..4], &[0.0, 1.0, 0.0, 0.0], "the inverse turn of the root");
        assert!(inverse[12..15].iter().all(|value| value.abs() < 1e-6), "the root's inverse has no translation");
        let root_rotation = json["nodes"][0]["rotation"].as_array().expect("a rotation");
        assert!((root_rotation[2].as_f64().expect("z") + 0.707_106_8).abs() < 1e-6, "a quarter turn about -Z: {root_rotation:?}");
        assert!((root_rotation[3].as_f64().expect("w") - 0.707_106_8).abs() < 1e-6, "and its cosine");
        // The child's local transform is written in the turned root space.
        let child = json["nodes"][1]["translation"].as_array().expect("a translation");
        assert!(child[0].as_f64().expect("x").abs() < 1e-6, "no local x: {child:?}");
        assert!((child[1].as_f64().expect("y") - 0.5).abs() < 1e-6, "half a metre up in root space: {child:?}");
        // The child's rest world sits at (0.5, 0, 0), so its inverse translation
        // is half a metre back along -X.
        assert!((inverse[16 + 12] + 0.5).abs() < 1e-6, "inverse translation: {}", inverse[16 + 12]);
        // The mesh node names the skin, and every primitive carries the binding.
        let node = json["nodes"].as_array().expect("nodes").iter().find(|node| node.get("mesh").is_some()).expect("a mesh node");
        assert_eq!(node["skin"], json!(0));
        assert_eq!(node.get("translation"), None, "a skinned node keeps no local transform");
        assert_eq!(node.get("rotation"), None);
        assert_eq!(node.get("scale"), None);
        let attributes = &json["meshes"][0]["primitives"][0]["attributes"];
        let weights = floats(&json, &bin, attributes["WEIGHTS_0"].as_u64().expect("weights") as usize);
        assert!(
            weights.chunks_exact(4).all(|quad| (quad[0] - 1.0).abs() < 1e-6 && quad[1..].iter().all(|value| value.abs() < 1e-6)),
            "one weight of one and three zeros per corner"
        );
        let joints = shorts(&json, &bin, attributes["JOINTS_0"].as_u64().expect("joints") as usize);
        assert_eq!(joints.len(), weights.len(), "one joint index per weight");
        assert!(joints.iter().all(|joint| *joint == 0), "the crate is bound to the root");
        // A document without a skeleton writes no skin at all.
        let (plain, _) = boxed_document();
        let glb = write_binary_gltf(&plain, &BinaryGltfExportOptions::default()).expect("a glb");
        let (json, _) = parse(&glb);
        assert!(json.get("skins").is_none(), "no skeleton, no skin");
        assert!(json["meshes"][0]["primitives"][0]["attributes"].get("JOINTS_0").is_none());
    }

    #[test]
    fn six_influence_weights_export_and_reimport_gltf_second_set() {
        let (mut document, definition) = boxed_document();
        let joints: Vec<_> = (0..6)
            .map(|index| {
                let name = format!("j{index}");
                let parent = if index == 0 { None } else { Some("j0") };
                joint(&name, parent, [index as f32 * 10.0, 0.0, 0.0], [index as f32 * 10.0, 100.0, 0.0])
            })
            .collect();
        document.set_skeleton(&joints).expect("six joints");
        let weights = vec![
            Influence { joint: 0, weight: 0.2 },
            Influence { joint: 1, weight: 0.2 },
            Influence { joint: 2, weight: 0.15 },
            Influence { joint: 3, weight: 0.15 },
            Influence { joint: 4, weight: 0.15 },
            Influence { joint: 5, weight: 0.15 },
        ];
        let ids: Vec<_> = document.definition_mesh(definition).expect("cage").vertices().map(|vertex| vertex.id).collect();
        let bound: Vec<WeightedVertex> = ids.iter().map(|vertex| WeightedVertex { vertex: *vertex, influences: weights.clone() }).collect();
        document.set_weights(definition, bound.clone()).expect("six influences");
        let glb = write_binary_gltf(&document, &BinaryGltfExportOptions::default()).expect("a glb");
        let (json, bin) = parse(&glb);
        let attributes = &json["meshes"][0]["primitives"][0]["attributes"];
        assert!(attributes.get("JOINTS_2").is_none(), "six influences need only two sets");
        let w0 = floats(&json, &bin, attributes["WEIGHTS_0"].as_u64().expect("weights 0") as usize);
        let w1 = floats(&json, &bin, attributes["WEIGHTS_1"].as_u64().expect("weights 1") as usize);
        let j1 = shorts(&json, &bin, attributes["JOINTS_1"].as_u64().expect("joints 1") as usize);
        assert!(w0.chunks_exact(4).all(|q| (q[0] - 0.2).abs() < 1e-6 && (q[1] - 0.2).abs() < 1e-6 && (q[2] - 0.15).abs() < 1e-6 && (q[3] - 0.15).abs() < 1e-6));
        assert!(w1.chunks_exact(4).all(|q| (q[0] - 0.15).abs() < 1e-6 && (q[1] - 0.15).abs() < 1e-6 && q[2] == 0.0 && q[3] == 0.0));
        assert!(j1.chunks_exact(4).all(|q| q == [4, 5, 0, 0]));
        let (reopened, _) = crate::import::import_glb(&glb).expect("reimport six influences");
        let redef = reopened.weights(definition);
        assert_eq!(redef.len(), bound.len());
        for row in redef {
            assert_eq!(row.influences.len(), 6, "all six influences survive reimport");
            assert!((row.influences.iter().map(|i| i.weight).sum::<f32>() - 1.0).abs() < 1e-5);
        }
    }

    #[test]
    fn a_clip_is_baked_into_gltf_animation_channels() {
        let mut document = MeshDocument::new();
        let definition = document.add_definition("crate", Mesh::boxy([1000.0, 1000.0, 1000.0])).expect("a box");
        document.add_object("crate-a", definition, Affine3::IDENTITY).expect("a placement");
        let joints = [joint("root", None, [0.0, 0.0, 0.0], [0.0, 500.0, 0.0])];
        document.set_skeleton(&joints).expect("a skeleton");
        let ids: Vec<_> = document.definition_mesh(definition).expect("a cage").vertices().map(|vertex| vertex.id).collect();
        let bound: Vec<WeightedVertex> = ids
            .iter()
            .map(|vertex| WeightedVertex { vertex: *vertex, influences: vec![Influence { joint: 0, weight: 1.0 }] })
            .collect();
        document.set_weights(definition, bound).expect("a binding");
        let turn = |degrees: f32| Quat::from_axis_angle([0.0, 0.0, 1.0], degrees).expect("a turn");
        let options = BinaryGltfExportOptions {
            frames_per_second: 24.0,
            animations: vec![BinaryGltfAnimation {
                name: "wave".to_owned(),
                length_in_frames: 12,
                loop_mode: LoopMode::Once,
                joint_rotations: vec![BinaryGltfJointRotation {
                    joint: "root".to_owned(),
                    keys: vec![Key::linear(0, turn(0.0)), Key::linear(6, turn(90.0)), Key::linear(12, turn(90.0))],
                }],
                joint_translations: Vec::new(),
                object_translations: Vec::new(),
                morph_weights: Vec::new(),
            }],
            ..BinaryGltfExportOptions::default()
        };
        let glb = write_binary_gltf(&document, &options).expect("a glb");
        let (json, bin) = parse(&glb);
        let animation = &json["animations"][0];
        assert_eq!(animation["name"], "wave");
        assert_eq!(animation["channels"].as_array().map(Vec::len), Some(1));
        assert_eq!(animation["channels"][0]["target"]["node"], json!(0), "the channel turns the joint node");
        assert_eq!(animation["channels"][0]["target"]["path"], "rotation");
        assert_eq!(animation["samplers"][0]["interpolation"], "LINEAR");
        // Thirteen samples from frame zero to frame twelve, a twenty-fourth of a
        // second apart.
        let times = floats(&json, &bin, animation["samplers"][0]["input"].as_u64().expect("input") as usize);
        assert_eq!(times.len(), 13);
        assert!((times[0]).abs() < 1e-6 && (times[12] - 0.5).abs() < 1e-6, "half a second at 24 fps: {times:?}");
        let input_index = animation["samplers"][0]["input"].as_u64().expect("input") as usize;
        let input = &json["accessors"][input_index];
        assert_eq!(input["min"], json!([0.0]), "glTF requires single-component time bounds");
        assert_eq!(input["max"], json!([0.5]));
        let input_view = input["bufferView"].as_u64().expect("input view") as usize;
        let output_view = json["accessors"][animation["samplers"][0]["output"].as_u64().expect("output") as usize]["bufferView"]
            .as_u64()
            .expect("output view") as usize;
        assert_eq!(json["bufferViews"][input_view].get("target"), None, "animation input has no buffer target");
        assert_eq!(json["bufferViews"][output_view].get("target"), None, "animation output has no buffer target");
        // The baked rotation at frame three is the 45 degree half turn, xyzw order.
        let rotations = floats(&json, &bin, animation["samplers"][0]["output"].as_u64().expect("output") as usize);
        assert_eq!(rotations.len(), 13 * 4);
        assert!((rotations[3 * 4 + 2] - 0.382_683_4).abs() < 1e-4, "sin(22.5) about z: {rotations:?}");
        assert!((rotations[3 * 4 + 3] - 0.923_879_5).abs() < 1e-4, "cos(22.5) as w");
        assert!((rotations[6 * 4 + 2] - 0.707_106_8).abs() < 1e-4, "frame six is the whole turn");
        assert!((rotations[12 * 4 + 2] - 0.707_106_8).abs() < 1e-4, "a single pass holds its last key");
        // An animation names joints by hand, so a typo is refused rather than
        // silently written as an empty channel.
        let typo = BinaryGltfExportOptions {
            animations: vec![BinaryGltfAnimation {
                name: "wave".to_owned(),
                length_in_frames: 12,
                loop_mode: LoopMode::Once,
                joint_rotations: vec![BinaryGltfJointRotation { joint: "wing".to_owned(), keys: vec![Key::linear(0, turn(0.0))] }],
                joint_translations: Vec::new(),
                object_translations: Vec::new(),
                morph_weights: Vec::new(),
            }],
            ..BinaryGltfExportOptions::default()
        };
        let error = write_binary_gltf(&document, &typo).expect_err("no such joint");
        assert!(error.message.contains("unknown joint"), "{}", error.message);
    }

    #[test]
    fn a_translation_and_a_shape_key_weight_become_channels() {
        let mut document = MeshDocument::new();
        let definition = document.add_definition("jaw", Mesh::boxy([1000.0, 1000.0, 1000.0])).expect("a box");
        document.add_object("jaw", definition, Affine3::IDENTITY).expect("a placement");
        let joints = [joint("root", None, [0.0, 0.0, 0.0], [0.0, 500.0, 0.0])];
        document.set_skeleton(&joints).expect("a skeleton");
        // A skeleton makes the writer emit a skin, so every vertex needs a binding.
        let ids: Vec<_> = document.definition_mesh(definition).expect("a cage").vertices().map(|vertex| vertex.id).collect();
        let bound: Vec<WeightedVertex> = ids
            .iter()
            .map(|vertex| WeightedVertex { vertex: *vertex, influences: vec![Influence { joint: 0, weight: 1.0 }] })
            .collect();
        document.set_weights(definition, bound).expect("a binding");
        // A second, unskinned placement: only an unskinned node carries a
        // translation channel in glTF without being ignored by consumers.
        let flap = document.add_definition("flap", Mesh::boxy([200.0, 200.0, 200.0])).expect("a box");
        document.add_object("flap", flap, Affine3::IDENTITY).expect("a placement");
        // One shape key lifting the top half, authored at a quarter weight.
        let mesh = document.definition_mesh(definition).expect("a cage").clone();
        let offsets = mesh
            .vertices()
            .filter(|vertex| vertex.position[1] > 0.0)
            .map(|vertex| crate::VertexOffset { vertex: vertex.id, offset: [0.0, 200.0, 0.0] })
            .collect();
        document.add_morph(definition, crate::Morph { normal_offsets: Vec::new(), name: "open".to_owned(), weight: 0.25, offsets }).expect("a key");
        let open = |weight: f32| Key::linear(if weight == 0.0 { 0 } else { 4 }, weight);
        let options = BinaryGltfExportOptions {
            frames_per_second: 24.0,
            animations: vec![BinaryGltfAnimation {
                name: "nod".to_owned(),
                length_in_frames: 4,
                loop_mode: LoopMode::Once,
                joint_rotations: Vec::new(),
                object_translations: vec![BinaryGltfObjectTranslation {
                    object: "flap".to_owned(),
                    keys: vec![Key::linear(0, [0.0, 0.0, 0.0]), Key::linear(4, [0.0, 50.0, 0.0])],
                }],
                joint_translations: vec![BinaryGltfJointTranslation {
                    joint: "root".to_owned(),
                    keys: vec![Key::linear(0, [0.0, 0.0, 0.0]), Key::linear(4, [0.0, 250.0, 0.0])],
                }],
                morph_weights: vec![BinaryGltfMorphWeightTrack { definition: definition.0, morph: "open".to_owned(), keys: vec![open(0.0), open(1.0)] }],
            }],
            ..BinaryGltfExportOptions::default()
        };
        let glb = write_binary_gltf(&document, &options).expect("a glb");
        let (json, bin) = parse(&glb);
        let animation = &json["animations"][0];
        assert_eq!(animation["channels"].as_array().map(Vec::len), Some(3), "one channel per keyed property");
        let sampler_of = |path: &str, node: u64| {
            let channel = animation["channels"]
                .as_array()
                .expect("channels")
                .iter()
                .find(|channel| channel["target"]["path"] == path && channel["target"]["node"] == json!(node))
                .unwrap_or_else(|| panic!("a {path} channel on node {node}"));
            &animation["samplers"][channel["sampler"].as_u64().expect("a sampler") as usize]
        };
        // The translation channel replaces the node translation, so the rest
        // value comes back with the offset added and millimetres become metres.
        let translation = sampler_of("translation", 0);
        let offsets = floats(&json, &bin, translation["output"].as_u64().expect("output") as usize);
        assert_eq!(offsets.len(), 5 * 3, "five frames of a vec3");
        assert!((offsets[1]).abs() < 1e-6, "frame zero is the rest translation: {offsets:?}");
        assert!((offsets[2 * 3 + 1] - 0.125).abs() < 1e-6, "half of 250 mm at frame two: {offsets:?}");
        assert!((offsets[4 * 3 + 1] - 0.25).abs() < 1e-6, "the last key lifts a quarter of a metre: {offsets:?}");
        // The unskinned placement's own channel moves its mesh node, not a joint.
        let placement = sampler_of("translation", 2);
        let hop = floats(&json, &bin, placement["output"].as_u64().expect("output") as usize);
        assert_eq!(hop.len(), 5 * 3);
        assert!((hop[1]).abs() < 1e-6, "frame zero keeps the placement: {hop:?}");
        assert!((hop[4 * 3 + 1] - 0.05).abs() < 1e-6, "50 mm is five centimetres: {hop:?}");
        // The weight channel carries the whole weight vector: the keyed target
        // follows its track and the file needs no second target to exist.
        let weights = sampler_of("weights", 1);
        let values = floats(&json, &bin, weights["output"].as_u64().expect("output") as usize);
        assert_eq!(values.len(), 5, "five frames of one target");
        assert!((values[0]).abs() < 1e-6, "the key starts closed: {values:?}");
        assert!((values[2] - 0.5).abs() < 1e-6, "halfway at frame two: {values:?}");
        assert!((values[4] - 1.0).abs() < 1e-6, "the last key is fully open: {values:?}");
        // A typo in the morph name is refused, and a keyed stack has no targets.
        let typo = BinaryGltfExportOptions {
            animations: vec![BinaryGltfAnimation {
                name: "nod".to_owned(),
                length_in_frames: 4,
                loop_mode: LoopMode::Once,
                joint_rotations: Vec::new(),
                joint_translations: Vec::new(),
                object_translations: Vec::new(),
                morph_weights: vec![BinaryGltfMorphWeightTrack { definition: definition.0, morph: "shut".to_owned(), keys: vec![open(0.0)] }],
            }],
            ..BinaryGltfExportOptions::default()
        };
        let error = write_binary_gltf(&document, &typo).expect_err("no such morph");
        assert!(error.message.contains("unknown morph"), "{}", error.message);
        // A node translation cannot move a skinned placement in glTF, so the
        // writer refuses it instead of baking a channel a player ignores.
        let skinned_move = BinaryGltfExportOptions {
            animations: vec![BinaryGltfAnimation {
                name: "nod".to_owned(),
                length_in_frames: 4,
                loop_mode: LoopMode::Once,
                joint_rotations: Vec::new(),
                joint_translations: Vec::new(),
                object_translations: vec![BinaryGltfObjectTranslation {
                    object: "jaw".to_owned(),
                    keys: vec![Key::linear(0, [0.0, 0.0, 0.0]), Key::linear(4, [0.0, 50.0, 0.0])],
                }],
                morph_weights: Vec::new(),
            }],
            ..BinaryGltfExportOptions::default()
        };
        let error = write_binary_gltf(&document, &skinned_move).expect_err("a skinned placement ignores node translation");
        assert!(error.message.contains("skinned placement"), "{}", error.message);
        // A keyed stack changes the topology, so the file has no targets to weight.
        // The channel needs no skeleton, which keeps this document independent of
        // the skin above.
        let mut stacked = MeshDocument::new();
        let other = stacked.add_definition("shell", Mesh::boxy([500.0, 500.0, 500.0])).expect("a box");
        stacked.add_object("shell", other, Affine3::IDENTITY).expect("a placement");
        let shell = stacked.definition_mesh(other).expect("a cage").clone();
        let lifts: Vec<_> = shell.vertices().map(|vertex| crate::VertexOffset { vertex: vertex.id, offset: [0.0, 100.0, 0.0] }).collect();
        stacked.add_morph(other, crate::Morph { normal_offsets: Vec::new(), name: "puff".to_owned(), weight: 0.0, offsets: lifts }).expect("a key");
        stacked.add_modifier(other, crate::Modifier::Subdivide { levels: 1 }).expect("a layer");
        let stacked_options = BinaryGltfExportOptions {
            animations: vec![BinaryGltfAnimation {
                name: "puff".to_owned(),
                length_in_frames: 4,
                loop_mode: LoopMode::Once,
                joint_rotations: Vec::new(),
                joint_translations: Vec::new(),
                object_translations: Vec::new(),
                morph_weights: vec![BinaryGltfMorphWeightTrack { definition: other.0, morph: "puff".to_owned(), keys: vec![open(0.0), open(1.0)] }],
            }],
            ..BinaryGltfExportOptions::default()
        };
        let error = write_binary_gltf(&stacked, &stacked_options).expect_err("the stack changes the topology");
        assert!(error.message.contains("changes topology"), "{}", error.message);
    }

    #[test]
    fn an_embedded_texture_becomes_a_gltf_image_and_a_base_colour_map() {
        let (mut document, definition) = boxed_document();
        let png = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', 7, 8, 9].to_vec();
        let texture = document.add_texture("checker", "image/png", png.clone()).expect("a texture");
        document.assign_texture(0, Some(texture)).expect("the default slot takes it");
        let mut cut = document.definition_mesh(definition).expect("a cage").clone();
        let edges = cut.edges();
        cut.mark_seams(&edges).expect("cut every edge");
        let report = cut.unwrap(&UnwrapOptions { resolution: 32, ..UnwrapOptions::default() }).expect("unwrap");
        assert_eq!(report.islands, 6);
        document.set_definition_mesh(definition, cut).expect("the unwrapped cage");
        let glb = write_binary_gltf(&document, &BinaryGltfExportOptions::default()).expect("a glb");
        let (json, bin) = parse(&glb);
        assert_eq!(json["images"].as_array().map(Vec::len), Some(1));
        assert_eq!(json["images"][0]["mimeType"], "image/png");
        assert_eq!(json["images"][0]["name"], "checker");
        assert_eq!(json["textures"][0]["source"], json!(0));
        assert_eq!(json["textures"][0]["sampler"], json!(0));
        assert_eq!(json["samplers"][0]["wrapS"], json!(10497), "repeat in both directions");
        assert_eq!(json["materials"][0]["pbrMetallicRoughness"]["baseColorTexture"]["index"], json!(0));
        assert_eq!(json["materials"][0]["pbrMetallicRoughness"]["baseColorTexture"]["texCoord"], json!(0));
        // The bytes land in the binary chunk unchanged.
        let view = &json["bufferViews"][json["images"][0]["bufferView"].as_u64().expect("a view") as usize];
        let offset = view["byteOffset"].as_u64().expect("offset") as usize;
        let length = view["byteLength"].as_u64().expect("length") as usize;
        assert_eq!(&bin[offset..offset + length], png.as_slice(), "the png travels byte for byte");
        // A material without a texture still has no map.
        let (plain, _) = boxed_document();
        let glb = write_binary_gltf(&plain, &BinaryGltfExportOptions::default()).expect("a glb");
        let (json, _) = parse(&glb);
        assert!(json.get("images").is_none(), "no texture, no image array");
        assert!(json["materials"][0]["pbrMetallicRoughness"].get("baseColorTexture").is_none());
    }

    #[test]
    fn a_normal_map_and_a_metallic_roughness_map_travel_in_their_gltf_slots() {
        let (mut document, definition) = boxed_document();
        let mut cut = document.definition_mesh(definition).expect("a cage").clone();
        let edges = cut.edges();
        cut.mark_seams(&edges).expect("cut every edge");
        cut.unwrap(&UnwrapOptions { resolution: 32, ..UnwrapOptions::default() }).expect("unwrap");
        document.set_definition_mesh(definition, cut).expect("the unwrapped cage");
        let png = |tag: u8| [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', tag].to_vec();
        for (name, tag) in [("clay", 1), ("grain", 2), ("sheen", 3)] {
            document.add_texture(name, "image/png", png(tag)).expect("a texture");
        }
        document.assign_texture_usage(0, Some(0), crate::TextureUsage::Base).expect("base colour");
        document.assign_texture_usage(0, Some(1), crate::TextureUsage::Normal).expect("normal");
        document.assign_texture_usage(0, Some(2), crate::TextureUsage::MetallicRoughness).expect("metallic-roughness");
        let glb = write_binary_gltf(&document, &BinaryGltfExportOptions::default()).expect("a glb");
        let (json, _) = parse(&glb);
        assert_eq!(json["images"].as_array().map(Vec::len), Some(3), "one image per embedded png");
        let material = &json["materials"][0];
        // glTF keeps the normal map at the material root and the other two inside
        // `pbrMetallicRoughness`, each naming its own texture index.
        assert_eq!(material["normalTexture"]["index"], json!(1));
        assert_eq!(material["normalTexture"]["texCoord"], json!(0));
        assert_eq!(material["pbrMetallicRoughness"]["baseColorTexture"]["index"], json!(0));
        assert_eq!(material["pbrMetallicRoughness"]["metallicRoughnessTexture"]["index"], json!(2));
        assert_eq!(material["pbrMetallicRoughness"]["metallicRoughnessTexture"]["texCoord"], json!(0));
        // A slot with only a normal map writes no base colour map.
        document.assign_texture_usage(0, None, crate::TextureUsage::Base).expect("clear the base map");
        let glb = write_binary_gltf(&document, &BinaryGltfExportOptions::default()).expect("a glb");
        let (json, _) = parse(&glb);
        assert!(json["materials"][0]["pbrMetallicRoughness"].get("baseColorTexture").is_none());
        assert_eq!(json["materials"][0]["normalTexture"]["index"], json!(1));
    }

    #[test]
    fn an_empty_scene_is_refused_instead_of_written_blank() {
        let document = MeshDocument::new();
        let error = write_binary_gltf(&document, &BinaryGltfExportOptions::default()).expect_err("nothing to export");
        assert!(error.message.contains("no visible placement"), "{}", error.message);
        let mut document = document;
        let definition = document.add_definition("crate", Mesh::boxy([10.0; 3])).expect("a box");
        let object = document.add_object("crate", definition, Affine3::IDENTITY).expect("a placement");
        document.set_object_visible(object, false).expect("hide it");
        let error = write_binary_gltf(&document, &BinaryGltfExportOptions::default()).expect_err("a hidden placement is not exported");
        assert!(error.message.contains("no visible placement"), "{}", error.message);
    }

    #[test]
    fn a_short_hex_colour_expands_and_a_bad_one_is_refused() {
        assert!((parse_color("#fff").expect("white")[0] - 1.0).abs() < 1e-5);
        assert!((parse_color("#00000080").expect("half transparent")[3] - 128.0 / 255.0).abs() < 1e-5);
        let error = parse_color("#12345").expect_err("five digits is not a colour");
        assert!(error.message.contains("hex"), "{}", error.message);
    }

    #[test]
    fn an_instance_material_override_exports_a_material_variant_mesh() {
        let (mut document, definition) = boxed_document();
        document.add_object("crate-b", definition, Affine3::translate([3000.0, 0.0, 0.0])).expect("a second placement");
        document.add_material("brass", "#cc9933").expect("a slot");
        document.set_material_override(crate::ObjectId(1), 0, Some(1)).expect("an override");
        let glb = write_binary_gltf(&document, &BinaryGltfExportOptions::default()).expect("a glb");
        let (json, _) = parse(&glb);
        assert_eq!(json["meshes"].as_array().map(Vec::len), Some(2), "the overridden placement gets its own mesh variant");
        let node_a = json["nodes"].as_array().expect("nodes").iter().find(|node| node["name"] == "crate-a").expect("crate-a");
        let node_b = json["nodes"].as_array().expect("nodes").iter().find(|node| node["name"] == "crate-b").expect("crate-b");
        assert_ne!(node_a["mesh"], node_b["mesh"]);
        assert_eq!(json["meshes"][node_a["mesh"].as_u64().expect("mesh") as usize]["primitives"][0]["material"], json!(0));
        assert_eq!(json["meshes"][node_b["mesh"].as_u64().expect("mesh") as usize]["primitives"][0]["material"], json!(1), "the second placement uses the brass slot");
        assert_ne!(node_a["translation"], node_b["translation"]);
    }

    #[test]
    fn a_textured_material_without_texture_coordinates_is_refused() {
        let (mut document, _) = boxed_document();
        document.add_texture("clay", "image/png", vec![0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', 1]).expect("a png");
        document.assign_texture(0, Some(0)).expect("the default slot takes the map");
        let error = write_binary_gltf(&document, &BinaryGltfExportOptions::default()).expect_err("no uv to sample the map");
        assert!(error.message.contains("no texture coordinates"), "{}", error.message);
        assert!(error.message.contains("default"), "the material is named: {}", error.message);
    }

    #[test]
    fn a_skinned_placement_folds_its_transform_into_the_inverse_bind_matrices() {
        let mut document = MeshDocument::new();
        let definition = document.add_definition("crate", Mesh::boxy([1000.0, 1000.0, 1000.0])).expect("a box");
        let placed = Affine3::translate([2000.0, 0.0, 0.0]).then(&Affine3::from_quat(Quat::from_axis_angle([0.0, 0.0, 1.0], 90.0).expect("a turn")));
        document.add_object("crate-a", definition, placed).expect("a placement");
        let joints = [joint("root", None, [0.0, 0.0, 0.0], [0.0, 500.0, 0.0])];
        document.set_skeleton(&joints).expect("a skeleton");
        let ids: Vec<_> = document.definition_mesh(definition).expect("a cage").vertices().map(|vertex| vertex.id).collect();
        let bound: Vec<WeightedVertex> = ids
            .iter()
            .map(|vertex| WeightedVertex { vertex: *vertex, influences: vec![Influence { joint: 0, weight: 1.0 }] })
            .collect();
        document.set_weights(definition, bound).expect("a binding");
        let glb = write_binary_gltf(&document, &BinaryGltfExportOptions::default()).expect("a glb");
        let (json, bin) = parse(&glb);
        let node = json["nodes"].as_array().expect("nodes").iter().find(|node| node.get("mesh").is_some()).expect("a mesh node");
        assert_eq!(node.get("translation"), None, "the skinned node carries no local transform");
        assert_eq!(node.get("rotation"), None);
        assert_eq!(node.get("scale"), None);
        // The root rest world is the identity, so the inverse bind matrix is the
        // placement transform itself: two metres along +X and a quarter turn.
        let skin = &json["skins"][0];
        let inverse = floats(&json, &bin, skin["inverseBindMatrices"].as_u64().expect("ibm") as usize);
        assert!((inverse[12] - 2.0).abs() < 1e-4, "placement translation lands in the ibm: {inverse:?}");
        assert!(inverse[0].abs() < 1e-4 && (inverse[1] - 1.0).abs() < 1e-4, "placement rotation lands in the ibm: {inverse:?}");
        // The scene only lists the root joint and the placement node.
        assert_eq!(json["scenes"][0]["nodes"], json!([0, 1]));
    }

    #[test]
    fn an_animated_joint_keeps_its_rest_rotation_and_adds_the_pose_turn() {
        // A root bone pointing along +X has a non-identity rest local rotation.
        // A clip that keys zero degrees must still write the rest orientation,
        // because a glTF channel replaces the node's rotation.
        let mut document = MeshDocument::new();
        let definition = document.add_definition("crate", Mesh::boxy([1000.0, 1000.0, 1000.0])).expect("a box");
        document.add_object("crate-a", definition, Affine3::IDENTITY).expect("a placement");
        let joints = [joint("root", None, [0.0, 0.0, 0.0], [500.0, 0.0, 0.0])];
        document.set_skeleton(&joints).expect("a skeleton");
        let ids: Vec<_> = document.definition_mesh(definition).expect("a cage").vertices().map(|vertex| vertex.id).collect();
        let bound: Vec<WeightedVertex> = ids
            .iter()
            .map(|vertex| WeightedVertex { vertex: *vertex, influences: vec![Influence { joint: 0, weight: 1.0 }] })
            .collect();
        document.set_weights(definition, bound).expect("a binding");
        let turn = |degrees: f32| Quat::from_axis_angle([0.0, 0.0, 1.0], degrees).expect("a turn");
        let options = BinaryGltfExportOptions {
            animations: vec![BinaryGltfAnimation {
                name: "turn".to_owned(),
                length_in_frames: 2,
                loop_mode: LoopMode::Once,
                joint_rotations: vec![BinaryGltfJointRotation {
                    joint: "root".to_owned(),
                    keys: vec![Key::linear(0, turn(0.0)), Key::linear(2, turn(0.0))],
                }],
                joint_translations: Vec::new(),
                object_translations: Vec::new(),
                morph_weights: Vec::new(),
            }],
            ..BinaryGltfExportOptions::default()
        };
        let glb = write_binary_gltf(&document, &options).expect("a glb");
        let (json, bin) = parse(&glb);
        let rest = json["nodes"][0]["rotation"].as_array().expect("rest rotation");
        let sampler = &json["animations"][0]["samplers"][0];
        let written = floats(&json, &bin, sampler["output"].as_u64().expect("output") as usize);
        for frame in 0..=2usize {
            let q = &written[frame * 4..frame * 4 + 4];
            let dot: f32 = (0..4).map(|axis| q[axis] * rest[axis].as_f64().expect("component") as f32).sum();
            assert!((dot.abs() - 1.0).abs() < 1e-5, "frame {frame} is the rest rotation: {q:?} vs {rest:?}");
        }
    }
}
