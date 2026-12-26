//! The constraints the format states, checked against one document.
//!
//! A writer uses this as its last gate: a document that passes can be handed
//! to a validator without a second reading. A reader uses it after parsing, so
//! a file that names a missing texture is an error at the boundary rather than
//! a panic inside a consumer.

use crate::component_type::{FLOAT, UNSIGNED_BYTE, UNSIGNED_INT, UNSIGNED_SHORT};use crate::document::Document;
use crate::error::Error;
use crate::{
    Accessor, AccessorKind, AnimationPath, BufferView, Image, Material, Mesh, Node, Primitive, Scene, Skin, Texture,
};

/// Attribute names this model understands, with the element type and component
/// types each one allows.
const ATTRIBUTES: [(&str, AccessorKind, &[u32]); 6] = [
    ("POSITION", AccessorKind::Vec3, &[FLOAT]),
    ("NORMAL", AccessorKind::Vec3, &[FLOAT]),
    ("TEXCOORD_0", AccessorKind::Vec2, &[FLOAT, UNSIGNED_BYTE, UNSIGNED_SHORT]),
    ("TEXCOORD_1", AccessorKind::Vec2, &[FLOAT, UNSIGNED_BYTE, UNSIGNED_SHORT]),
    ("JOINTS_0", AccessorKind::Vec4, &[UNSIGNED_BYTE, UNSIGNED_SHORT]),
    ("WEIGHTS_0", AccessorKind::Vec4, &[FLOAT, UNSIGNED_BYTE, UNSIGNED_SHORT]),
];

fn attribute_spec(name: &str) -> Option<(AccessorKind, &[u32])> {
    if let Some((_, kind, components)) = ATTRIBUTES.iter().find(|(known, ..)| *known == name) {
        return Some((*kind, components));
    }
    let rest = name.strip_prefix("JOINTS_").map(|rest| (rest, AccessorKind::Vec4, &[UNSIGNED_BYTE, UNSIGNED_SHORT][..])).or_else(|| {
        name.strip_prefix("WEIGHTS_").map(|rest| (rest, AccessorKind::Vec4, &[FLOAT, UNSIGNED_BYTE, UNSIGNED_SHORT][..]))
    })?;
    let (digits, kind, components) = rest;
    let index: usize = digits.parse().ok()?;
    if index.to_string() != digits {
        return None;
    }
    Some((kind, components))
}

impl Document {
    /// Checks every reference, byte range and per-item rule the format states.
    ///
    /// # Errors
    /// A missing reference, an accessor that reads past its view, a primitive
    /// without positions, a skin whose matrices do not match its joints, an
    /// animation whose input has no bounds, or a node graph with a shared child
    /// or a cycle.
    pub fn validate(&self) -> Result<(), Error> {
        self.validate_buffers()?;
        for (index, view) in self.buffer_views.iter().enumerate() {
            self.validate_buffer_view(index, view)?;
        }
        for (index, accessor) in self.accessors.iter().enumerate() {
            self.validate_accessor(index, accessor)?;
        }
        for (index, mesh) in self.meshes.iter().enumerate() {
            self.validate_mesh(index, mesh)?;
        }
        for (index, material) in self.materials.iter().enumerate() {
            self.validate_material(index, material)?;
        }
        for (index, image) in self.images.iter().enumerate() {
            self.validate_image(index, image)?;
        }
        for (index, texture) in self.textures.iter().enumerate() {
            self.validate_texture(index, texture)?;
        }
        for (index, skin) in self.skins.iter().enumerate() {
            self.validate_skin(index, skin)?;
        }
        for (index, scene) in self.scenes.iter().enumerate() {
            self.validate_scene(index, scene)?;
        }
        self.validate_nodes()?;
        for (index, animation) in self.animations.iter().enumerate() {
            self.validate_animation(index, animation)?;
        }
        if let Some(scene) = self.scene {
            if scene >= self.scenes.len() {
                return Err(Error::reference("scene", scene, self.scenes.len()));
            }
        }
        Ok(())
    }

    fn validate_buffers(&self) -> Result<(), Error> {
        for (index, buffer) in self.buffers.iter().enumerate() {
            if buffer.byte_length == 0 {
                return Err(Error::constraint(format!("buffer {index}"), "a buffer declares no bytes"));
            }
        }
        Ok(())
    }

    fn validate_buffer_view(&self, index: usize, view: &BufferView) -> Result<(), Error> {
        if view.buffer >= self.buffers.len() {
            return Err(Error::reference("buffer", view.buffer, self.buffers.len()));
        }
        if view.byte_length == 0 {
            return Err(Error::constraint(format!("buffer view {index}"), "a view declares no bytes"));
        }
        // Image payloads are byte strings, not component arrays. An image-only
        // view needs bounds checks but may begin on any byte boundary.
        let image_only = view.target.is_none()
            && self.images.iter().any(|image| image.buffer_view == Some(index))
            && !self.accessors.iter().any(|accessor| accessor.buffer_view == Some(index)
                || accessor.sparse.as_ref().is_some_and(|sparse| sparse.indices_view == index || sparse.values_view == index));
        if view.byte_offset % 4 != 0 && !image_only {
            return Err(Error::constraint(format!("buffer view {index}"), format!("offset {} is not a multiple of four", view.byte_offset)));
        }
        let end = view.byte_offset.saturating_add(view.byte_length);
        if end > self.buffers[view.buffer].byte_length {
            return Err(Error::constraint(
                format!("buffer view {index}"),
                format!("ends at byte {end} but buffer {} holds {} bytes", view.buffer, self.buffers[view.buffer].byte_length),
            ));
        }
        Ok(())
    }

    fn validate_accessor(&self, index: usize, accessor: &Accessor) -> Result<(), Error> {
        if accessor.count == 0 {
            return Err(Error::constraint(format!("accessor {index}"), "an accessor declares no elements"));
        }
        let Some(element) = accessor.element_size() else {
            return Err(Error::constraint(format!("accessor {index}"), format!("component type {} is not defined", accessor.component_type)));
        };
        let component = accessor.component_size().unwrap_or(1);
        let offset = accessor.byte_offset.unwrap_or(0);
        if offset % component != 0 {
            return Err(Error::constraint(format!("accessor {index}"), format!("offset {offset} is not a multiple of the component size {component}")));
        }
        if let Some(view_index) = accessor.buffer_view {
            let available = self.buffer_views.get(view_index)
                .ok_or_else(|| Error::reference("accessor buffer view", view_index, self.buffer_views.len()))?.byte_length;
            let needed = element.saturating_mul(accessor.count);
            if offset.saturating_add(needed) > available {
                return Err(Error::AccessorBounds { accessor: index, view: view_index, offset, needed, available });
            }
        } else if accessor.sparse.is_none() || accessor.byte_offset.is_some() {
            return Err(Error::constraint(format!("accessor {index}"), "a viewless accessor needs sparse data and cannot specify a byte offset"));
        }
        if let Some(sparse) = &accessor.sparse {
            if sparse.count == 0 || sparse.count > accessor.count {
                return Err(Error::constraint(format!("accessor {index}"), "sparse count is outside the accessor range"));
            }
            let index_size = match sparse.indices_component {
                UNSIGNED_BYTE => 1,
                UNSIGNED_SHORT => 2,
                UNSIGNED_INT => 4,
                _ => return Err(Error::constraint(format!("accessor {index}"), "invalid sparse index component")),
            };
            for (view, start, alignment, size) in [
                (sparse.indices_view, sparse.indices_offset, index_size, index_size),
                (sparse.values_view, sparse.values_offset, component, element),
            ] {
                let range = self.buffer_views.get(view)
                    .ok_or_else(|| Error::reference("sparse accessor buffer view", view, self.buffer_views.len()))?;
                let needed = size.saturating_mul(sparse.count);
                if range.target.is_some() || start % alignment != 0
                    || range.byte_offset.saturating_add(start) % alignment != 0
                    || start.saturating_add(needed) > range.byte_length {
                    return Err(Error::constraint(format!("accessor {index}"), format!("invalid sparse range in view {view}")));
                }
            }
        }
        for (name, bounds) in [("min", &accessor.min), ("max", &accessor.max)] {
            if let Some(bounds) = bounds {
                if bounds.len() != accessor.kind.component_count() {
                    return Err(Error::constraint(
                        format!("accessor {index}"),
                        format!("{name} has {} components but a {:?} element has {}", bounds.len(), accessor.kind, accessor.kind.component_count()),
                    ));
                }
            }
        }
        if let (Some(min), Some(max)) = (&accessor.min, &accessor.max) {
            if min.iter().zip(max).any(|(low, high)| low > high) {
                return Err(Error::constraint(format!("accessor {index}"), "a minimum exceeds its maximum"));
            }
        }
        Ok(())
    }

    fn validate_mesh(&self, index: usize, mesh: &Mesh) -> Result<(), Error> {
        if mesh.primitives.is_empty() {
            return Err(Error::constraint(format!("mesh {index}"), "a mesh has no primitives"));
        }
        for (slot, primitive) in mesh.primitives.iter().enumerate() {
            self.validate_primitive(index, slot, primitive)?;
        }
        Ok(())
    }

    fn validate_primitive(&self, mesh: usize, slot: usize, primitive: &Primitive) -> Result<(), Error> {
        let item = format!("mesh {mesh} primitive {slot}");
        if primitive.attributes.is_empty() {
            return Err(Error::constraint(item, "a primitive has no attributes"));
        }
        let mut vertices = None;
        for (name, accessor) in &primitive.attributes {
            let Some((kind, components)) = attribute_spec(name) else {
                return Err(Error::constraint(format!("mesh {mesh} primitive {slot}"), format!("attribute `{name}` is not modelled")));
            };
            if *accessor >= self.accessors.len() {
                return Err(Error::reference("attribute accessor", *accessor, self.accessors.len()));
            }
            let accessor = &self.accessors[*accessor];
            if accessor.kind != kind || !components.contains(&accessor.component_type) {
                return Err(Error::constraint(
                    format!("mesh {mesh} primitive {slot}"),
                    format!("attribute `{name}` is {:?}/{} but the format requires {:?}", accessor.kind, accessor.component_type, kind),
                ));
            }
            if name == "TEXCOORD_1" && (accessor.normalized.unwrap_or(false) != (accessor.component_type != FLOAT)) {
                return Err(Error::constraint(&item, "TEXCOORD_1 requires float or normalized unsigned components"));
            }
            match vertices {
                None => vertices = Some(accessor.count),
                Some(count) if count != accessor.count => {
                    return Err(Error::constraint(format!("mesh {mesh} primitive {slot}"), "attributes disagree on the vertex count"));
                }
                Some(_) => {}
            }
        }
        if !primitive.attributes.contains_key("POSITION") {
            return Err(Error::constraint(format!("mesh {mesh} primitive {slot}"), "a primitive needs POSITION"));
        }
        let positions = &self.accessors[primitive.attributes["POSITION"]];
        if positions.min.is_none() || positions.max.is_none() {
            return Err(Error::constraint(format!("mesh {mesh} primitive {slot}"), "POSITION needs min and max"));
        }
        if let Some(indices) = primitive.indices {
            if indices >= self.accessors.len() {
                return Err(Error::reference("index accessor", indices, self.accessors.len()));
            }
            let accessor = &self.accessors[indices];
            if accessor.kind != AccessorKind::Scalar || ![UNSIGNED_BYTE, UNSIGNED_SHORT, UNSIGNED_INT].contains(&accessor.component_type) {
                return Err(Error::constraint(format!("mesh {mesh} primitive {slot}"), "indices must be scalar unsigned integers"));
            }
        }
        if let Some(material) = primitive.material {
            if material >= self.materials.len() {
                return Err(Error::reference("material", material, self.materials.len()));
            }
        }
        for target in &primitive.targets {
            for (_, accessor) in target {
                if *accessor >= self.accessors.len() {
                    return Err(Error::reference("morph accessor", *accessor, self.accessors.len()));
                }
                if Some(self.accessors[*accessor].count) != vertices {
                    return Err(Error::constraint(format!("mesh {mesh} primitive {slot}"), "a morph target disagrees with the vertex count"));
                }
            }
        }
        Ok(())
    }

    fn validate_material(&self, index: usize, material: &Material) -> Result<(), Error> {
        let textures = self.textures.len();
        let pbr = &material.pbr_metallic_roughness;
        let mtoon = material.mtoon.as_ref().and_then(crate::Mtoon::shading);
        if let Some(shade) = mtoon
            && (!shade.shade_color.into_iter().all(|v| (0.0..=1.0).contains(&v))
                || !shade.matcap_factor.into_iter().chain(shade.rim_color).all(|v| (0.0..=1.0).contains(&v))
                || !shade.rim_power.is_finite() || shade.rim_power < 0.0 || !shade.rim_lift.is_finite()
                || !(0.0..=1.0).contains(&shade.rim_mix)
                || shade.outline.as_ref().is_some_and(|outline| !outline.is_valid())
                || !shade.shift.is_finite() || !shade.shift_scale.is_finite() || !(0.0..=1.0).contains(&shade.toony))
        {
            return Err(Error::constraint(format!("material {index}"), "invalid MToon shading factors"));
        }
        for (name, texture) in [
            ("base colour", pbr.base_color_texture.as_ref().map(|info| info.index)),
            ("emissive", material.emissive_texture.as_ref().map(|info| info.index)),
            ("MToon shade", mtoon.and_then(|m| m.shade_texture.as_ref()).map(|info| info.index)),
            ("MToon shift", mtoon.and_then(|m| m.shift_texture.as_ref()).map(|info| info.index)),
            ("MToon MatCap", mtoon.and_then(|m| m.matcap_texture.as_ref()).map(|info| info.index)),
            ("MToon outline width", mtoon.and_then(|m| m.outline.as_ref()).and_then(|o| o.width_texture.as_ref()).map(|info| info.index)),
            ("MToon rim mask", mtoon.and_then(|m| m.rim_texture.as_ref()).map(|info| info.index)),
            ("metallic-roughness", pbr.metallic_roughness_texture.as_ref().map(|info| info.index)),
        ] {
            if let Some(texture) = texture {
                if texture >= textures {
                    return Err(Error::constraint(format!("material {index}"), format!("{name} names texture {texture} of {textures}")));
                }
            }
        }
        if material.emissive_factor.is_some_and(|rgb| rgb.into_iter().any(|v| !v.is_finite() || v < 0.0))
            || material.emissive_strength.is_some_and(|v| !v.is_finite() || v < 0.0)
        {
            return Err(Error::constraint(format!("material {index}"), "invalid emissive factor or strength"));
        }
        for transform in pbr.base_color_texture.iter().chain(&pbr.metallic_roughness_texture).chain(&material.emissive_texture)
            .chain(mtoon.into_iter().flat_map(crate::MtoonShading::texture_infos))
            .filter_map(|info| info.transform).chain(material.normal_texture.iter().filter_map(|info| info.transform))
        {
            if !transform.offset.into_iter().chain(transform.scale).chain([transform.rotation]).all(f32::is_finite) {
                return Err(Error::constraint(format!("material {index}"), "non-finite texture transform"));
            }
        }
        if !pbr.metallic_factor.is_finite()
            || !(0.0..=1.0).contains(&pbr.metallic_factor)
            || !pbr.roughness_factor.is_finite()
            || !(0.0..=1.0).contains(&pbr.roughness_factor)
        {
            return Err(Error::constraint(format!("material {index}"), "metallicFactor and roughnessFactor must be finite numbers in [0, 1]"));
        }
        if let Some(normal) = &material.normal_texture {
            if normal.index >= textures {
                return Err(Error::constraint(format!("material {index}"), format!("normal names texture {} of {textures}", normal.index)));
            }
            if normal.scale.is_some_and(|scale| !scale.is_finite()) {
                return Err(Error::constraint(format!("material {index}"), "normalTexture.scale must be finite"));
            }
        }
        Ok(())
    }

    fn validate_image(&self, index: usize, image: &Image) -> Result<(), Error> {
        match (image.buffer_view, &image.mime_type, &image.uri) {
            (Some(view), Some(_), _) => {
                if view >= self.buffer_views.len() {
                    return Err(Error::reference("image buffer view", view, self.buffer_views.len()));
                }
            }
            (Some(view), None, _) => {
                return Err(Error::constraint(format!("image {index}"), format!("buffer view {view} carries no mimeType")));
            }
            (None, _, None) => return Err(Error::constraint(format!("image {index}"), "an image has neither a buffer view nor a uri")),
            (None, _, Some(_)) => {}
        }
        Ok(())
    }

    fn validate_texture(&self, index: usize, texture: &Texture) -> Result<(), Error> {
        if let Some(source) = texture.source {
            if source >= self.images.len() {
                return Err(Error::constraint(format!("texture {index}"), format!("source {source} of {} images", self.images.len())));
            }
        }
        if let Some(sampler) = texture.sampler {
            if sampler >= self.samplers.len() {
                return Err(Error::constraint(format!("texture {index}"), format!("sampler {sampler} of {}", self.samplers.len())));
            }
        }
        Ok(())
    }

    fn validate_skin(&self, index: usize, skin: &Skin) -> Result<(), Error> {
        if skin.joints.is_empty() {
            return Err(Error::constraint(format!("skin {index}"), "a skin has no joints"));
        }
        for joint in &skin.joints {
            if *joint >= self.nodes.len() {
                return Err(Error::reference("joint node", *joint, self.nodes.len()));
            }
        }
        if let Some(skeleton) = skin.skeleton {
            if skeleton >= self.nodes.len() {
                return Err(Error::reference("skeleton node", skeleton, self.nodes.len()));
            }
        }
        if let Some(matrices) = skin.inverse_bind_matrices {
            if matrices >= self.accessors.len() {
                return Err(Error::reference("inverse bind accessor", matrices, self.accessors.len()));
            }
            let accessor = &self.accessors[matrices];
            if accessor.kind != AccessorKind::Mat4 || accessor.component_type != FLOAT {
                return Err(Error::constraint(format!("skin {index}"), "inverse bind matrices must be float MAT4"));
            }
            if accessor.count != skin.joints.len() {
                return Err(Error::constraint(
                    format!("skin {index}"),
                    format!("{} inverse bind matrices for {} joints", accessor.count, skin.joints.len()),
                ));
            }
        }
        Ok(())
    }

    fn validate_scene(&self, _index: usize, scene: &Scene) -> Result<(), Error> {
        for node in &scene.nodes {
            if *node >= self.nodes.len() {
                return Err(Error::reference("scene node", *node, self.nodes.len()));
            }
        }
        Ok(())
    }

    fn validate_nodes(&self) -> Result<(), Error> {
        for (index, node) in self.nodes.iter().enumerate() {
            self.validate_node(index, node)?;
        }
        // A node may hang off at most one parent and the graph must be a forest:
        // a second parent, a self-child or a cycle all make a viewer's traversal
        // ambiguous.
        let mut parents: Vec<Option<usize>> = vec![None; self.nodes.len()];
        for (index, node) in self.nodes.iter().enumerate() {
            for child in &node.children {
                if *child >= self.nodes.len() {
                    return Err(Error::reference("child node", *child, self.nodes.len()));
                }
                if parents[*child].replace(index).is_some() {
                    return Err(Error::constraint(format!("node {child}"), "a node appears under two parents"));
                }
            }
        }
        for start in 0..self.nodes.len() {
            let mut steps = 0;
            let mut cursor = start;
            while let Some(parent) = parents[cursor] {
                cursor = parent;
                steps += 1;
                if steps > self.nodes.len() {
                    return Err(Error::constraint(format!("node {start}"), "the node graph has a cycle"));
                }
            }
        }
        Ok(())
    }

    fn validate_node(&self, index: usize, node: &Node) -> Result<(), Error> {
        if let Some(mesh) = node.mesh {
            if mesh >= self.meshes.len() {
                return Err(Error::reference("node mesh", mesh, self.meshes.len()));
            }
        }
        if let Some(skin) = node.skin {
            if skin >= self.skins.len() {
                return Err(Error::reference("node skin", skin, self.skins.len()));
            }
            if node.mesh.is_none() {
                return Err(Error::constraint(format!("node {index}"), "a skinned node has no mesh"));
            }
        }
        if let Some(m) = node.matrix {
            if node.translation.is_some() || node.rotation.is_some() || node.scale.is_some()
                || !m.iter().all(|v| v.is_finite()) || [m[3], m[7], m[11], m[15]] != [0., 0., 0., 1.] {
                return Err(Error::constraint(format!("node {index}"), "expected a finite affine matrix without TRS".to_owned()));
            }
        }
        if let Some(rotation) = node.rotation {
            let length = rotation.iter().map(|value| value * value).sum::<f32>().sqrt();
            if (length - 1.0).abs() > 1e-3 {
                return Err(Error::constraint(format!("node {index}"), format!("rotation length {length} is not a unit quaternion")));
            }
        }
        Ok(())
    }

    fn validate_animation(&self, index: usize, animation: &crate::Animation) -> Result<(), Error> {
        if animation.channels.is_empty() {
            return Err(Error::constraint(format!("animation {index}"), "an animation has no channels"));
        }
        for (slot, sampler) in animation.samplers.iter().enumerate() {
            if sampler.input >= self.accessors.len() {
                return Err(Error::reference("animation input", sampler.input, self.accessors.len()));
            }
            if sampler.output >= self.accessors.len() {
                return Err(Error::reference("animation output", sampler.output, self.accessors.len()));
            }
            let input = &self.accessors[sampler.input];
            if input.kind != AccessorKind::Scalar || input.component_type != FLOAT {
                return Err(Error::constraint(format!("animation {index} sampler {slot}"), "the input must be scalar float times"));
            }
            if input.min.is_none() || input.max.is_none() {
                return Err(Error::constraint(format!("animation {index} sampler {slot}"), "the input needs min and max"));
            }
        }
        for (slot, channel) in animation.channels.iter().enumerate() {
            if channel.sampler >= animation.samplers.len() {
                return Err(Error::reference("animation sampler", channel.sampler, animation.samplers.len()));
            }
            let Some(node) = channel.target.node else {
                return Err(Error::constraint(format!("animation {index} channel {slot}"), "a channel has no target node"));
            };
            if node >= self.nodes.len() {
                return Err(Error::reference("animation target node", node, self.nodes.len()));
            }
            if self.nodes[node].matrix.is_some() {
                return Err(Error::constraint(format!("animation {index} channel {slot}"), "an animated node cannot use matrix".to_owned()));
            }
            if channel.target.path == AnimationPath::Weights && self.nodes[node].mesh.is_none() {
                return Err(Error::constraint(format!("animation {index} channel {slot}"), "a weights channel targets a node without a mesh"));
            }
        }
        Ok(())
    }
}
