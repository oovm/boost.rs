//! Synthetic Maya `.ma` fixture parsed back against the source node graph.

use data_binary_asset::BuildMode;
use data_binary_maya::{MayaKind, import_maya};

const SCENE: &str = "\
//Maya ASCII 2018 scene
requires -nodeType \"transform\" \"maya\";
createNode transform -n \"pCube1\";
createNode mesh -n \"pCubeShape1\" -parent \"pCube1\";
createNode file -n \"file1\";
connectAttr \"pCube1.rotate\" \"pCubeShape1.inverseMatrix\";
file -type \"image\" -name \"Textures/hero.png\";
";

#[test]
fn ascii_scene_parses_nodes_connections_and_texture() {
    let doc = import_maya(SCENE.as_bytes(), BuildMode::Soft).expect("ascii scene");
    assert_eq!(doc.kind, MayaKind::Ascii);
    assert_eq!(doc.version, "2018");

    assert_eq!(doc.nodes.len(), 3);
    assert_eq!(doc.nodes[0].kind, "transform");
    assert_eq!(doc.nodes[0].name, "pCube1");
    assert_eq!(doc.nodes[1].kind, "mesh");
    assert_eq!(doc.nodes[1].parent.as_deref(), Some("pCube1"));

    assert_eq!(doc.connections.len(), 1);
    assert_eq!(doc.connections[0].source, "pCube1.rotate");
    assert_eq!(doc.connections[0].destination, "pCubeShape1.inverseMatrix");

    assert_eq!(doc.textures.len(), 1);
    assert_eq!(doc.textures[0].stored_path, "Textures/hero.png");
    assert_eq!(doc.textures[0].normalized_uri, "Textures/hero.png");

    assert_eq!(doc.mapping.meshes, vec![1]);
    assert_eq!(doc.mapping.textures, vec![0]);

    // Mesh vertices / skeleton / skin / animation are deferred, not claimed.
    let names: Vec<&str> = doc.losses.unevaluated.iter().map(|s| s.name.as_str()).collect();
    assert!(names.contains(&"mesh-vertices"));
    assert!(names.contains(&"skeleton"));
    assert!(names.contains(&"skin"));
    assert!(names.contains(&"animation"));
}

#[test]
fn binary_mb_is_rejected_as_unsupported_not_fake_parsed() {
    let mut binary = Vec::from(b"MAYB");
    binary.push(0u8);
    binary.extend_from_slice(&[1, 2, 3, 4]);
    let result = import_maya(&binary, BuildMode::Soft);
    let Err(error) = result else { panic!("binary must be rejected") };
    assert!(error.wire_code().contains("unsupported-version"));
}

#[test]
fn random_text_is_not_a_maya_scene() {
    assert!(import_maya(b"not a maya scene at all", BuildMode::Soft).is_err());
}

#[test]
fn texture_traversal_path_is_rejected() {
    let scene = "file -name \"../../escape.png\";";
    let result = import_maya(scene.as_bytes(), BuildMode::Soft);
    assert!(result.is_err());
}

const GEOMETRY_SCENE: &str = "\
//Maya ASCII 2020 scene
createNode transform -n \"root\";
createNode mesh -n \"cube\" -parent \"root\";
createNode lambert -n \"mat1\";
createNode file -n \"file1\";
setAttr \"cube.translate\" 1 2 3;
setAttr \"cube.rotate\" 0 0 0;
setAttr \"cube.scale\" 1 1 1;
setAttr \"cube.vrts\" -type \"float3\" -size 3 0 0 0 1 0 0 0 1 0;
setAttr \"cube.faces\" -type \"int3\" -size 1 0 1 2 2;
connectAttr \"mat1.outColor\" \"cube.shadingEngine\";
file -type \"image\" -name \"Textures/hero.png\";
";

#[test]
fn ascii_scene_extracts_transform_vertices_faces_and_material_ref() {
    let doc = import_maya(GEOMETRY_SCENE.as_bytes(), BuildMode::Soft).expect("geometry scene");
    assert_eq!(doc.version, "2020");

    let cube = &doc.nodes[1];
    assert_eq!(cube.kind, "mesh");
    let mesh = cube.mesh.as_ref().expect("mesh geometry");
    assert_eq!(mesh.vertices.len(), 3);
    assert_eq!(mesh.vertices[0], [0.0, 0.0, 0.0]);
    assert_eq!(mesh.vertices[1], [1.0, 0.0, 0.0]);
    assert_eq!(mesh.vertices[2], [0.0, 1.0, 0.0]);
    assert_eq!(mesh.faces, vec![vec![0, 1, 2, 2]]);

    let transform = cube.transform.as_ref().expect("transform");
    assert_eq!(transform.translation, Some([1.0, 2.0, 3.0]));
    assert_eq!(transform.rotation, Some([0.0, 0.0, 0.0]));
    assert_eq!(transform.scale, Some([1.0, 1.0, 1.0]));

    assert_eq!(cube.material_refs, vec![2]);
    assert_eq!(doc.mapping.materials, vec![2]);
}

#[test]
fn face_vertex_index_out_of_range_is_rejected() {
    let scene = "\
//Maya ASCII 2020 scene
createNode mesh -n \"cube\";
setAttr \"cube.vrts\" -type \"float3\" -size 3 0 0 0 1 0 0 0 1 0;
setAttr \"cube.faces\" -type \"int3\" -size 1 0 1 9 2;
";
    let err = import_maya(scene.as_bytes(), BuildMode::Soft).expect_err("face index must be rejected");
    assert_eq!(err.code, data_binary_asset::AssetCode::IndexOutOfRange);
}

#[test]
fn vertex_array_not_multiple_of_three_is_rejected() {
    let scene = "\
//Maya ASCII 2020 scene
createNode mesh -n \"cube\";
setAttr \"cube.vrts\" -type \"float3\" -size 2 0 0 0 1 0;
";
    let err = import_maya(scene.as_bytes(), BuildMode::Soft).expect_err("vertex count must be rejected");
    assert_eq!(err.code, data_binary_asset::AssetCode::MalformedSegment);
}
