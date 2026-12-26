//! Neutral COLLADA (`.dae`) parser built on `data-text-xml` without third-party XML crates.
//!
//! This crate owns COLLADA format structure only: `<geometry>` primitives (`triangles`,
//! `polylist`, `polygons`, `trifans`, `tristrips`) with per-mesh `<vertices>` indirection
//! and multi-offset `input` tables, `<skin>` (`bind_shape_matrix`, `JOINT`/`INV_BIND_MATRIX`
//! sources and `vertex_weights` `<v>`), `<morph>` targets and default weights, `<material>` →
//! `<effect>` shading/texture-sampler/opacity resolution, `<library_images>`, flattened
//! `<visual_scene>` node transforms and instances, and `<asset>` unit/up-axis.
//!
//! Coordinate-unit conversion, skeleton construction, four-influence weight normalization
//! and scene-document projection belong to the consuming domain library (such as Open3D).
//!
//! Matrices are row-major (`m[r * 4 + c]`) with translation in `m[3]`, `m[7]`, `m[11]`.

#![deny(missing_docs)]

mod model;
mod parser;

pub use model::{
    BindVertexInput, ColladaDocument, Controller, ControllerKind, Corner, Geometry, ImageResource, Material, MaterialBinding, Mat4Row, MorphController,
    MorphTarget, NodeInstance, Polygon, SceneNode, SkinController, UpAxis,
};

use media_types::Error;

/// Parses a UTF-8 COLLADA `.dae` byte slice into the neutral [`ColladaDocument`] model.
pub fn parse_collada(bytes: &[u8]) -> Result<ColladaDocument, Error> {
    parser::parse_document(bytes)
}

impl ColladaDocument {
    /// Associated-constructor alias of [`parse_collada`].
    pub fn parse(bytes: &[u8]) -> Result<Self, Error> {
        parse_collada(bytes)
    }
}

/// Multiplies two row-major 4x4 matrices (`out = a * b`, so `b` acts on a point first).
#[must_use]
pub fn mat4_mul(a: &Mat4Row, b: &Mat4Row) -> Mat4Row {
    let mut out = [0.0; 16];
    for r in 0..4 {
        for c in 0..4 {
            let mut sum = 0.0;
            for k in 0..4 {
                sum += a[r * 4 + k] * b[k * 4 + c];
            }
            out[r * 4 + c] = sum;
        }
    }
    out
}

/// Applies a row-major 4x4 matrix to a 3D point (with perspective divide when `w != 1`).
#[must_use]
pub fn mat4_apply_point(m: &Mat4Row, p: [f64; 3]) -> [f64; 3] {
    let x = m[0] * p[0] + m[1] * p[1] + m[2] * p[2] + m[3];
    let y = m[4] * p[0] + m[5] * p[1] + m[6] * p[2] + m[7];
    let z = m[8] * p[0] + m[9] * p[1] + m[10] * p[2] + m[11];
    let w = m[12] * p[0] + m[13] * p[1] + m[14] * p[2] + m[15];
    if w != 0.0 && w != 1.0 {
        [x / w, y / w, z / w]
    } else {
        [x, y, z]
    }
}

/// Inverts an affine row-major 4x4 matrix via Gauss-Jordan elimination (returns `None` if singular).
#[must_use]
pub fn mat4_inverse(m: &Mat4Row) -> Option<Mat4Row> {
    let mut aug = [[0.0f64; 8]; 4];
    for r in 0..4 {
        for c in 0..4 {
            aug[r][c] = m[r * 4 + c];
        }
        aug[r][4 + r] = 1.0;
    }
    for col in 0..4 {
        let mut pivot = col;
        for r in (col + 1)..4 {
            if aug[r][col].abs() > aug[pivot][col].abs() {
                pivot = r;
            }
        }
        if aug[pivot][col].abs() < 1e-15 {
            return None;
        }
        aug.swap(col, pivot);
        let inv_diag = 1.0 / aug[col][col];
        for c in 0..8 {
            aug[col][c] *= inv_diag;
        }
        for r in 0..4 {
            if r == col {
                continue;
            }
            let factor = aug[r][col];
            for c in 0..8 {
                aug[r][c] -= factor * aug[col][c];
            }
        }
    }
    let mut out = [0.0; 16];
    for r in 0..4 {
        for c in 0..4 {
            out[r * 4 + c] = aug[r][4 + c];
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r##"<?xml version="1.0" encoding="utf-8"?>
<COLLADA xmlns="http://www.collada.org/2005/11/COLLADASchema" version="1.4.1">
  <asset><unit name="cm" meter="0.01"/><up_axis>Z_UP</up_axis></asset>
  <library_images>
    <image id="img0" name="diffuse"><init_from>textures/base.png</init_from></image>
  </library_images>
  <library_effects>
    <effect id="effMat"><profile_COMMON>
      <newparam sid="surf0"><surface type="2D"><init_from>img0</init_from></surface></newparam>
      <newparam sid="samp0"><sampler2D><source>surf0</source></sampler2D></newparam>
      <technique sid="common"><phong>
        <diffuse><texture texture="samp0" texcoord="CHANNEL0"/></diffuse>
        <specular><color>0.5 0.5 0.5 1</color></specular>
        <shininess><float>32</float></shininess>
        <transparent opaque="RGB_ZERO"><color>0.25 0.25 0.25 1</color></transparent>
        <transparency><float>0.4</float></transparency>
      </phong></technique>
    </profile_COMMON></effect>
  </library_effects>
  <library_materials>
    <material id="mat1" name="Paint"><instance_effect url="#effMat"/></material>
    <material id="mat1"><instance_effect url="#missing_eff"/></material>
  </library_materials>
  <library_geometries>
    <geometry id="geo0" name="box"><mesh>
      <source id="pos"><float_array id="posArr" count="12">0 0 0  1 0 0  0 1 0  0 0 1</float_array>
        <technique_common><accessor source="#posArr" count="4" stride="3"><param name="X" type="float"/><param name="Y" type="float"/><param name="Z" type="float"/></accessor></technique_common>
      </source>
      <source id="uv"><float_array id="uvArr" count="8">0 0 1 0 0 1 1 1</float_array>
        <technique_common><accessor source="#uvArr" count="4" stride="2"><param name="S" type="float"/><param name="T" type="float"/></accessor></technique_common>
      </source>
      <vertices id="verts0"><input semantic="POSITION" source="#pos"/></vertices>
      <polylist count="1" material="symA">
        <input semantic="VERTEX" source="#verts0" offset="0"/>
        <input semantic="TEXCOORD" source="#uv" offset="1" set="0"/>
        <vcount>4</vcount>
        <p>0 0 1 1 2 2 3 3</p>
      </polylist>
    </mesh></geometry>
    <geometry id="geoTarget" name="target"><mesh>
      <source id="posT"><float_array id="posTArr" count="12">0 0 0  2 0 0  0 3 0  0 0 4</float_array>
        <technique_common><accessor source="#posTArr" count="4" stride="3"/></technique_common>
      </source>
      <vertices id="vertsT"><input semantic="POSITION" source="#posT"/></vertices>
      <triangles count="2" material="symA">
        <input semantic="VERTEX" source="#vertsT" offset="0"/>
        <p>0 1 2 0 2 3</p>
      </triangles>
    </mesh></geometry>
  </library_geometries>
  <library_controllers>
    <controller id="morphCtrl"><morph method="RELATIVE" source="#geo0">
      <targets>
        <input semantic="MORPH_TARGET" source="#mtSrc"/>
        <input semantic="MORPH_WEIGHT" source="#mwSrc"/>
      </targets>
      <source id="mtSrc"><IDREF_array id="mtArr" count="1">geoTarget</IDREF_array>
        <technique_common><accessor source="#mtArr" count="1" stride="1"><param type="IDREF"/></accessor></technique_common>
      </source>
      <source id="mwSrc"><float_array id="mwArr" count="1">0.5</float_array>
        <technique_common><accessor source="#mwArr" count="1" stride="1"><param type="float"/></accessor></technique_common>
      </source>
    </morph></controller>
    <controller id="skinCtrl"><skin source="#geo0">
      <bind_shape_matrix>1 0 0 0  0 1 0 2  0 0 1 0  0 0 0 1</bind_shape_matrix>
      <source id="jSrc"><Name_array id="jArr" count="2">jointA jointB</Name_array>
        <technique_common><accessor source="#jArr" count="2" stride="1"><param type="Name"/></accessor></technique_common>
      </source>
      <source id="ibmSrc"><float_array id="ibmArr" count="32">1 0 0 0 0 1 0 0 0 0 1 0 0 0 0 1  1 0 0 -10 0 1 0 0 0 0 1 0 0 0 0 1</float_array>
        <technique_common><accessor source="#ibmArr" count="2" stride="16"><param type="float4x4"/></accessor></technique_common>
      </source>
      <source id="wSrc"><float_array id="wArr" count="4">0.25 0.75 1 0</float_array>
        <technique_common><accessor source="#wArr" count="4" stride="1"><param type="float"/></accessor></technique_common>
      </source>
      <joints><input semantic="JOINT" source="#jSrc"/><input semantic="INV_BIND_MATRIX" source="#ibmSrc"/></joints>
      <vertex_weights count="2">
        <input semantic="JOINT" source="#jSrc" offset="0"/>
        <input semantic="WEIGHT" source="#wSrc" offset="1"/>
        <vcount>2 1</vcount>
        <v>0 0 1 1 0 2</v>
      </vertex_weights>
    </skin></controller>
  </library_controllers>
  <library_nodes>
    <node id="libNode" name="LibInst"><translate>5 0 0</translate>
      <node id="libChild"><instance_geometry url="#geo0"><bind_material><technique_common><instance_material symbol="symA" target="#mat1"><bind_vertex_input semantic="CHANNEL0" input_set="2"/></instance_material></technique_common></bind_material></instance_geometry></node>
    </node>
  </library_nodes>
  <library_visual_scenes>
    <visual_scene id="sceneA">
      <node id="jRoot" name="J0" sid="jointA" type="JOINT">
        <translate>1 2 3</translate><rotate>0 0 1 90</rotate><translate>10 0 0</translate>
        <node id="jChild" sid="jointB" type="JOINT"><translate>0 4 0</translate><instance_controller url="#skinCtrl"><skeleton>#jRoot</skeleton></instance_controller></node>
      </node>
      <instance_node url="#libNode"/>
    </visual_scene>
  </library_visual_scenes>
  <scene><instance_visual_scene url="#sceneA"/></scene>
</COLLADA>"##;

    #[test]
    fn parses_meshes_materials_controllers_and_scene() {
        let doc = parse_collada(FIXTURE.as_bytes()).expect("fixture parses");
        assert_eq!(doc.version, "1.4.1");
        assert!((doc.unit_meter - 0.01).abs() < 1e-12);
        assert_eq!(doc.up_axis, UpAxis::ZUp);

        assert_eq!(doc.geometries.len(), 2);
        let g0 = doc.geometry("geo0").unwrap();
        assert_eq!(g0.positions.len(), 4);
        assert_eq!(g0.polygons.len(), 1);
        assert_eq!(g0.polygons[0].material_symbol.as_deref(), Some("symA"));
        assert_eq!(g0.polygons[0].corners.len(), 4);
        assert_eq!(g0.polygons[0].corners[2].position, 2);
        assert_eq!(g0.polygons[0].corners[3].uv_sets.get(&0).copied(), Some([1.0, 1.0]));

        let gt = doc.geometry("geoTarget").unwrap();
        assert_eq!(gt.polygons.len(), 2);
        assert_eq!(gt.polygons[0].corners.iter().map(|c| c.position).collect::<Vec<_>>(), vec![0, 1, 2]);
        assert_eq!(gt.polygons[1].corners.iter().map(|c| c.position).collect::<Vec<_>>(), vec![0, 2, 3]);

        assert_eq!(doc.materials.len(), 1);
        let m = doc.material("mat1").unwrap();
        assert_eq!(m.shading_model, "phong");
        assert_eq!(m.diffuse_image.as_deref(), Some("img0"));
        assert_eq!(m.diffuse_texcoord.as_deref(), Some("CHANNEL0"));
        assert_eq!(m.shininess, Some(32.0));
        assert!((m.opacity - 0.9).abs() < 1e-12);
        assert!(doc.warnings.iter().any(|w| w.contains("duplicate <material id>")));

        let Some(ControllerKind::Skin(skin)) = doc.controllers.iter().find(|c| c.id == "skinCtrl").map(|c| &c.kind) else {
            panic!("expected skin controller");
        };
        assert_eq!(skin.source, "geo0");
        assert_eq!(skin.joints, vec!["jointA".to_string(), "jointB".to_string()]);
        assert!((skin.inverse_bind_matrices[1][3] - -10.0).abs() < 1e-12);
        assert!((skin.bind_shape_matrix[7] - 2.0).abs() < 1e-12);
        assert_eq!(skin.vertex_weights.len(), 2);
        assert_eq!(skin.vertex_weights[0], vec![(0, 0.25), (1, 0.75)]);
        assert_eq!(skin.vertex_weights[1], vec![(0, 1.0)]);

        let Some(ControllerKind::Morph(morph)) = doc.controllers.iter().find(|c| c.id == "morphCtrl").map(|c| &c.kind) else {
            panic!("expected morph controller");
        };
        assert_eq!(morph.method, "RELATIVE");
        assert_eq!(morph.targets.len(), 1);
        assert_eq!(morph.targets[0].geometry, "geoTarget");
        assert_eq!(morph.targets[0].weight, 0.5);

        assert_eq!(doc.scene_roots.len(), 2);
        let root = &doc.nodes[doc.scene_roots[0]];
        assert_eq!(root.sid.as_deref(), Some("jointA"));
        assert!(root.is_joint);
        let applied = mat4_apply_point(&root.local, [0.0, 0.0, 0.0]);
        assert!((applied[0] - 1.0).abs() < 1e-9 && (applied[1] - 12.0).abs() < 1e-9 && (applied[2] - 3.0).abs() < 1e-9);

        let lib_expanded = doc.nodes.iter().position(|n| n.name.as_deref() == Some("LibInst")).expect("instance_node expanded");
        assert_eq!(doc.nodes[lib_expanded].parent, None);
        let inst_child = doc.nodes.iter().position(|n| n.id.as_deref() == Some("libChild")).expect("instance_node child present");
        assert_eq!(doc.nodes[inst_child].parent, Some(lib_expanded));
        match &doc.nodes[inst_child].instances[0] {
            NodeInstance::Geometry { url, materials } => {
                assert_eq!(url, "geo0");
                assert_eq!(materials[0].target, "mat1");
                assert_eq!(materials[0].vertex_inputs[0].input_set, 2);
            }
            _ => panic!("expected geometry instance"),
        }
    }

    #[test]
    fn mat4_inverse_round_trips_and_applies() {
        let t = [1.0, 0.0, 0.0, 3.0, 0.0, 1.0, 0.0, -2.0, 0.0, 0.0, 1.0, 5.0, 0.0, 0.0, 0.0, 1.0];
        let inv = mat4_inverse(&t).unwrap();
        let prod = mat4_mul(&t, &inv);
        assert!(prod[3].abs() < 1e-12);
        let p = mat4_apply_point(&t, [1.0, 2.0, 3.0]);
        assert_eq!(p, [4.0, 0.0, 8.0]);
        let back = mat4_apply_point(&inv, p);
        assert!((back[0] - 1.0).abs() < 1e-12);
    }

    #[test]
    fn rejects_non_collada_and_truncated_polylist() {
        assert!(parse_collada(b"<other/>").is_err());
        let bad = FIXTURE.replace("<p>0 0 1 1 2 2 3 3</p>", "<p>0 0 1 1</p>");
        assert!(parse_collada(bad.as_bytes()).is_err());
        let bad_tris = FIXTURE.replace("<p>0 1 2 0 2 3</p>", "<p>0 1 2 0 2</p>");
        assert!(parse_collada(bad_tris.as_bytes()).is_err());
    }

    #[test]
    fn triangles_multi_input_stride_indexes_every_vertex_tuple() {
        let xml = r##"<COLLADA version="1.4.1"><library_geometries><geometry id="g"><mesh>
          <source id="p"><float_array id="pa" count="12">0 0 0 1 0 0 0 1 0 0 0 1</float_array><technique_common><accessor source="#pa" count="4" stride="3"/></technique_common></source>
          <source id="n"><float_array id="na" count="12">0 0 1 0 0 1 0 0 1 0 0 1</float_array><technique_common><accessor source="#na" count="4" stride="3"/></technique_common></source>
          <source id="t"><float_array id="ta" count="8">0 0 1 0 1 1 0 1</float_array><technique_common><accessor source="#ta" count="4" stride="2"/></technique_common></source>
          <vertices id="v"><input semantic="POSITION" source="#p"/></vertices>
          <triangles count="2">
            <input semantic="VERTEX" source="#g/v" offset="0"/>
            <input semantic="NORMAL" source="#n" offset="1"/>
            <input semantic="TEXCOORD" source="#t" offset="2" set="0"/>
            <p>0 0 0 1 1 1 2 2 2 0 0 0 2 2 2 3 3 3</p>
          </triangles>
        </mesh></geometry></library_geometries><library_visual_scenes><visual_scene id="s"/></library_visual_scenes></COLLADA>"##;
        let doc = parse_collada(xml.as_bytes()).expect("multi-input triangles parse");
        let g = doc.geometry("g").unwrap();
        assert_eq!(g.polygons.len(), 2);
        assert_eq!(g.polygons[0].corners.iter().map(|c| c.position).collect::<Vec<_>>(), vec![0, 1, 2]);
        assert_eq!(g.polygons[1].corners.iter().map(|c| c.position).collect::<Vec<_>>(), vec![0, 2, 3]);
        assert_eq!(g.polygons[1].corners[2].uv_sets.get(&0).copied(), Some([0.0, 1.0]));
        assert!(g.polygons[0].corners.iter().all(|c| c.normal == Some([0.0, 0.0, 1.0])));
        assert!(!doc.warnings.iter().any(|w| w.contains("does not match a local <vertices id>")));
    }
}
