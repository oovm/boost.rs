use geometry::Rgba;
use media_voxel::{VoxelEntry, VoxelPlacement, VoxelScene};

fn entry(x: i32, y: i32, z: i32, color: &str) -> VoxelEntry {
    VoxelEntry { at: [x, y, z], color: Some(color.to_owned()), material: None }
}

fn red() -> Rgba {
    Rgba([255, 0, 0, 255])
}

fn blue() -> Rgba {
    Rgba([0, 0, 255, 255])
}

#[test]
fn shared_definition_rebind_of_a_leaves_b_unchanged() {
    let mut scene = VoxelScene::new();
    let brick = scene.define("brick", vec![entry(0, 0, 0, "#ff0000")]).expect("define brick");
    let alt = scene.define("brick-alt", vec![entry(0, 0, 0, "#0000ff")]).expect("define alt");

    let a = scene.place("A", &brick, VoxelPlacement::default()).expect("place A");
    let b = scene
        .place("B", &brick, VoxelPlacement { at: [10, 0, 0], ..VoxelPlacement::default() })
        .expect("place B");
    assert_ne!(a, b);

    let before = scene.grid().expect("grid before");
    assert_eq!(before.get([0, 0, 0]), Some(red()));
    assert_eq!(before.get([10, 0, 0]), Some(red()));

    scene.rebind(a, &alt).expect("rebind A");
    let after = scene.grid().expect("grid after");
    assert_eq!(after.get([0, 0, 0]), Some(blue()));
    assert_eq!(after.get([10, 0, 0]), Some(red()), "B 必须仍共享旧定义修订");
    assert_eq!(scene.uses.len(), 2);
}

#[test]
fn duplicate_use_shares_revision_and_remove_never_reuses_identity() {
    let mut scene = VoxelScene::new();
    let brick = scene.define("brick", vec![entry(0, 0, 0, "#ff0000")]).expect("define");
    let a = scene.place("A", &brick, VoxelPlacement::default()).expect("place");
    let copy = scene.duplicate(a).expect("duplicate");
    assert!(copy.get() > a.get());
    assert_eq!(scene.uses.get(a).unwrap().definition, scene.uses.get(copy).unwrap().definition);

    scene.remove(copy).expect("remove leaf");
    let fresh = scene.place("C", &brick, VoxelPlacement::default()).expect("place C");
    assert!(fresh.get() > copy.get(), "删除后的身份不得复用");
    assert!(scene.uses.get(copy).is_none());
}

#[test]
fn scene_reopens_with_same_identities_and_grid() {
    let mut scene = VoxelScene::new();
    let brick = scene.define("brick", vec![entry(0, 0, 0, "#ff0000")]).expect("define");
    let a = scene.place("A", &brick, VoxelPlacement::default()).expect("place A");
    let b = scene
        .place("B", &brick, VoxelPlacement { at: [2, 0, 0], ..VoxelPlacement::default() })
        .expect("place B");

    let text = serde_json::to_string(&scene).expect("encode");
    let reopened: VoxelScene = serde_json::from_str(&text).expect("decode");
    assert_eq!(reopened.uses.get(a).unwrap().definition, scene.uses.get(a).unwrap().definition);
    assert_eq!(reopened.uses.get(b).unwrap().definition, scene.uses.get(b).unwrap().definition);
    assert_eq!(reopened.grid().expect("grid").get([0, 0, 0]), Some(red()));
    assert_eq!(reopened.grid().expect("grid").get([2, 0, 0]), Some(red()));
}

#[test]
fn missing_definition_is_diagnosed_and_refused_not_guessed() {
    let mut scene = VoxelScene::new();
    let brick = scene.define("brick", vec![entry(0, 0, 0, "#ff0000")]).expect("define");
    let a = scene.place("A", &brick, VoxelPlacement::default()).expect("place A");
    scene.catalog = media_semantics::DefinitionCatalog::new();
    let report = scene.diagnose();
    assert!(!report.is_clean());
    assert_eq!(report.missing().count(), 1);
    assert!(scene.grid().is_err(), "缺定义修订必须显式失败");
    assert!(scene.uses.get(a).is_some(), "诊断不改动使用表");
}

#[test]
fn open_legacy_spec_assigns_stable_use_identities() {
    let json = r##"{
        "width": 320,
        "voxels": [{"at": [0, 0, 0], "color": "#ff0000"}],
        "instances": [
            {"at": [1, 0, 0], "voxels": [{"at": [0, 0, 0], "color": "#0000ff"}]},
            {"at": [2, 0, 0], "voxels": [{"at": [0, 0, 0], "color": "#0000ff"}]}
        ]
    }"##;
    let spec = serde_json::from_str(json).expect("legacy spec");
    let scene = VoxelScene::open(spec).expect("open");
    assert_eq!(scene.uses.len(), 2);
    assert!(scene.diagnose().is_clean());
    let grid = scene.grid().expect("grid");
    assert_eq!(grid.get([0, 0, 0]), Some(red()));
    assert_eq!(grid.get([1, 0, 0]), Some(blue()));
    assert_eq!(grid.get([2, 0, 0]), Some(blue()));
}