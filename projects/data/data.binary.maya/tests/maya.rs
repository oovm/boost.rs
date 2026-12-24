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
