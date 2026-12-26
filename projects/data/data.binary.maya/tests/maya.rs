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
    assert_eq!(doc.nodes[1].parent.as_deref(), Some("|pCube1"));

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
    let Err(error) = result
    else {
        panic!("binary must be rejected")
    };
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

// Maya 2023 FOR8 uses 16-byte chunk headers and different child alignment
// inside node groups. Each polygon is an oriented, closed edge cycle.
fn for8(tag: &[u8; 4], data: &[u8], align: usize) -> Vec<u8> {
    let mut out = tag.to_vec();
    out.extend([0; 4]);
    out.extend((data.len() as u64).to_be_bytes());
    out.extend(data);
    out.resize(out.len() + (align - data.len() % align) % align, 0);
    out
}
fn binary_triangle() -> Vec<u8> {
    let mut head = b"HEAD".to_vec();
    head.extend(for8(b"VERS", b"2023\0", 8));
    let mut shape = b"DMSH".to_vec();
    shape.extend(for8(b"CREA", b"\x80shape\0", 8));
    let mut mesh = b"o\0\0".to_vec();
    mesh.extend(9u32.to_be_bytes());
    for x in [0.0f32, 0., 0., 1., 0., 0., 0., 1., 0.] {
        mesh.extend(x.to_be_bytes());
    }
    for n in [6u32, 0, 1, 2, 1, 2, 0, 3, 0, 0x8000_0001, 0x4000_0002, 0, 0] {
        mesh.extend(n.to_be_bytes());
    }
    shape.extend(for8(b"MESH", &mesh, 8));
    let mut scene = b"Maya".to_vec();
    scene.extend(for8(b"FOR8", &head, 4));
    scene.extend(for8(b"FOR8", &shape, 4));
    for8(b"FOR8", &scene, 4)
}
#[test]
fn binary_for8_keeps_oriented_face_and_rejects_truncated_container() {
    let mut bytes = binary_triangle();
    let doc = import_maya(&bytes, BuildMode::Strict).expect("FOR8 geometry");
    assert_eq!(doc.version, "2023");
    assert_eq!(doc.nodes[0].mesh.as_ref().unwrap().faces, [vec![0, 1, 2]]);
    bytes.pop();
    assert!(import_maya(&bytes, BuildMode::Soft).is_err());
}

#[test]
fn face_groups_follow_exact_intermediate_chain_and_keep_source_face_order() {
    let text = r#"//Maya ASCII 2023 scene
createNode mesh -n "orig";
setAttr ".vrts" -type "float3" -size 4 0 0 0 1 0 0 0 1 0 1 1 0;
setAttr ".ed[0:4]" 0 1 0 1 2 0 2 0 0 1 3 0 3 2 0;
setAttr ".fc[0:1]" -type "polyFaces" f 3 0 1 2 f 3 3 4 -2;
createNode mesh -n "shape";
createNode groupParts -n "linked";
setAttr ".ic" -type "componentList" 1 "f[0]";
createNode groupParts -n "unrelated";
setAttr ".ic" -type "componentList" 1 "f[1]";
createNode groupId -n "id";
createNode shadingEngine -n "assigned";
createNode shadingEngine -n "defaultSG";
createNode skinCluster -n "skin";
connectAttr "orig.w[0]" "linked.ig";
connectAttr "linked.og" "skin.ip[2].ig";
connectAttr "skin.og[2]" "shape.i";
connectAttr "id.id" "linked.gi";
connectAttr "id.id" "unrelated.gi";
connectAttr "id.id" "shape.iog.og[3].gid";
connectAttr "shape.iog.og[3]" "assigned.dsm" -na;
connectAttr "shape.iog[0]" "defaultSG.dsm" -na;
"#;
    let get = |source: &str| {
        let scene = import_maya(source.as_bytes(), BuildMode::Strict).unwrap();
        scene.face_shading_groups(&scene.nodes[1], &scene.nodes[0])
    };
    assert_eq!(get(text).unwrap(), vec![Some(5), Some(6)]);
    assert_eq!(get(&text.replace("skin.og[2]", "skin.og[0]")).unwrap_err(), "missing or ambiguous cage geometry input");
    assert_eq!(get(&text.replace("f[0]", "f[0:2]")).unwrap_err(), "face assignment outside saved polygon array");
    assert_eq!(get(&text.replace("shape.iog.og[3]\" \"assigned", "shape.iog[1].og[3]\" \"assigned")).unwrap_err(), "unsupported shading membership or nonzero mesh instance");
    let direct = text.replace("createNode groupParts -n \"linked\";", "setAttr \".iog[0].og[3].gcl\" -type \"componentList\" 1 \"f[1]\";\ncreateNode groupParts -n \"linked\";");
    assert_eq!(get(&direct).unwrap(), vec![Some(6), Some(5)]);
    let overlap = format!("{text}\nconnectAttr \"shape.iog.og[3]\" \"defaultSG.dsm\" -na;");
    assert_eq!(get(&overlap).unwrap_err(), "overlapping face assignments disagree");
}

#[test]
fn linear_binding_merges_split_rows_and_resolves_exact_cage() {
    let scene = r#"//Maya ASCII 2023 scene
createNode joint -n "root";
setAttr ".bps" -type "matrix" 1 0 0 0 0 1 0 0 0 0 1 0 0 2 0 1;
createNode joint -n "tip" -p "root";
createNode mesh -n "cage";
setAttr ".vt[0:2]" -type "float3" 0 0 0 1 0 0 0 1 0;
setAttr ".ed[0:2]" 0 1 0 2 1 0 2 0 0;
setAttr ".fc[0]" -type "polyFaces" f 3 0 -2 2;
createNode skinCluster -n "skin";
setAttr ".gm" -type "matrix" 1 0 0 0 0 1 0 0 0 0 1 0 3 0 0 1;
setAttr ".pm[4]" -type "matrix" 1 0 0 0 0 1 0 0 0 0 1 0 0 -2 0 1;
setAttr ".pm[19]" -type "matrix" 1 0 0 0 0 1 0 0 0 0 1 0 0 0 0 1;
setAttr ".wl[0:1].w" 1 4 1 1 4 0.25;
setAttr ".wl[1:2].w" 1 19 0.75 0;
setAttr ".weightList[2].weights[19]" 1;
createNode tweak -n "edit";
createNode mesh -n "drawn";
connectAttr "cage.o" "edit.ip[0].ig";
connectAttr "edit.og[0]" "skin.ip[0].ig";
connectAttr "skin.og[0]" "drawn.i";
connectAttr "root.wm[0]" "skin.ma[4]";
connectAttr "tip.worldMatrix[0]" "skin.matrix[19]";
"#;
    let check = |source: &str| {
        let doc = import_maya(source.as_bytes(), BuildMode::Soft).unwrap();
        doc.linear_binding(&doc.nodes[5], &doc.nodes[2]).map(|binding| {
            let binding = binding.unwrap();
            assert_eq!(binding.cluster.name, "skin");
            assert_eq!(binding.data.weights[&1].iter().map(|(&i, &w)| (i,w)).collect::<Vec<_>>(), [(4,0.25), (19,0.75)]);
            assert_eq!(binding.data.weights[&2][&19], 1.);
            assert_eq!(binding.data.links[&19], 1);
            assert_eq!(binding.data.prebind[&4][13], -2.);
            assert_eq!(binding.data.geometry_matrix.unwrap()[12], 3.);
            assert_eq!(doc.nodes[0].joint_bind.unwrap()[13], 2.);
        })
    };
    check(scene).unwrap();
    check(&scene.replace("setAttr \".gm\"", "setAttr \".skm\" -1; setAttr \".gm\"")).unwrap();
    check(&scene.replace("setAttr \".gm\"", "setAttr \".skm\" 0; setAttr \".gm\"")).unwrap();
    for (old, new, wanted) in [
        ("1 19 0.75 0", "1 4 0.75 0", "invalid or connected skin binding values"),
        ("1 19 0.75 0", "1 19 0.5 0", "Maya vertex weights do not sum to one"),
        ("tip.worldMatrix[0]", "missing.worldMatrix[0]", "invalid or connected skin binding values"),
        ("skin.og[0]", "skin.og[1]", "missing or ambiguous cage geometry input"),
        ("createNode tweak -n \"edit\";", "createNode tweak -n \"edit\"; setAttr \".vl[0].vt[0]\" 1 0 0;", "Maya history has saved or driven tweaks"),
        ("setAttr \".gm\"", "setAttr \".skm\" 1; setAttr \".gm\"", "declared Maya skinning method is not classical linear"),
        ("setAttr \".gm\"", "setAttr \".skm\" 2; setAttr \".gm\"", "declared Maya skinning method is not classical linear"),
        ("setAttr \".gm\"", "setAttr \".skm\" 7; setAttr \".gm\"", "unrecognized Maya skinning method"),
    ] {
        assert!(scene.contains(old));
        assert_eq!(check(&scene.replace(old, new)).unwrap_err(), wanted);
    }
}
