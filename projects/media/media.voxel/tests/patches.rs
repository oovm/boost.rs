use geometry::Rgba;
use media_voxel::{MaterialSpec, VoxelGrid, VoxelPatches};

fn red() -> Rgba {
    Rgba([255, 0, 0, 255])
}

fn blue() -> Rgba {
    Rgba([0, 0, 255, 255])
}

fn green() -> Rgba {
    Rgba([0, 255, 0, 255])
}

#[test]
fn disabling_early_patch_keeps_later_patch_and_frozen_copy_unchanged() {
    let mut patches = VoxelPatches::new("work-1").expect("patches");
    let first = patches.paint([0, 0, 0], Some("#ff0000"), None).expect("red");
    let second = patches.paint([0, 0, 0], Some("#0000ff"), None).expect("blue");
    let _other = patches.paint([1, 0, 0], Some("#00ff00"), None).expect("green");

    let base = VoxelGrid::new();
    let (before, _) = patches.apply(&base, &[]).expect("apply before");
    assert_eq!(before.get([0, 0, 0]), Some(blue()), "后提交覆盖先提交");
    assert_eq!(before.get([1, 0, 0]), Some(green()));

    patches.disable(first).expect("disable first");
    let (after, _) = patches.apply(&base, &[]).expect("apply after");
    assert_eq!(after.get([0, 0, 0]), Some(blue()), "停用早期贡献后，后续贡献仍有效");
    assert_eq!(after.get([1, 0, 0]), Some(green()));
    assert_eq!(before.get([0, 0, 0]), Some(blue()), "冻结副本不被后续求值改写");
    assert!(patches.diff(&patches.clone()).is_empty());

    patches.disable(second).expect("disable second");
    let (reverted, _) = patches.apply(&base, &[]).expect("apply reverted");
    assert_eq!(reverted.get([0, 0, 0]), None, "两条贡献都停用后回到空格");
    assert_eq!(before.get([0, 0, 0]), Some(blue()), "冻结副本保持原值");
}

#[test]
fn changing_one_cell_only_invalidates_that_cells_target() {
    let mut before = VoxelPatches::new("work-1").expect("patches");
    let a = before.paint([0, 0, 0], Some("#ff0000"), None).expect("a");
    let _b = before.paint([1, 0, 0], Some("#00ff00"), None).expect("b");

    let mut after = before.clone();
    after.disable(a).expect("disable");
    let impact = after.diff(&before);
    assert!(impact.contains_target(&after.cell_target([0, 0, 0]).unwrap()));
    assert!(!impact.contains_target(&after.cell_target([1, 0, 0]).unwrap()));
    assert_eq!(impact.targets().count(), 1);

    let mut other_work = VoxelPatches::new("work-2").expect("other");
    let _ = other_work.paint([0, 0, 0], Some("#ff0000"), None).expect("other patch");
    let frozen = other_work.clone();
    after.disable(a).expect("disable again is idempotent");
    assert!(after.diff(&before).derived().count() == 0);
    assert!(after.diff(&before).contains_target(&frozen.cell_target([0, 0, 0]).unwrap()) == false, "另一 Work 的同坐标目标不应命中");
}

#[test]
fn removed_patch_can_be_restored_and_rebound_to_another_cell() {
    let mut patches = VoxelPatches::new("work-1").expect("patches");
    let a = patches.paint([0, 0, 0], Some("#ff0000"), None).expect("a");
    let removed = patches.remove(a).expect("remove");
    let (empty, _) = patches.apply(&VoxelGrid::new(), &[]).expect("apply empty");
    assert!(empty.is_empty());
    patches.restore(removed).expect("restore");
    let (restored, _) = patches.apply(&VoxelGrid::new(), &[]).expect("apply restored");
    assert_eq!(restored.get([0, 0, 0]), Some(red()));

    patches.rebind(a, [2, 0, 0]).expect("rebind");
    let (moved, impact) = patches.apply(&VoxelGrid::new(), &[]).expect("apply moved");
    assert_eq!(moved.get([0, 0, 0]), None);
    assert_eq!(moved.get([2, 0, 0]), Some(red()));
    assert!(impact.contains_target(&patches.cell_target([2, 0, 0]).unwrap()));
}

#[test]
fn material_patch_uses_declared_material_and_clear_patch_removes() {
    let materials = vec![MaterialSpec { name: "glow".to_owned(), color: "#ff0000".to_owned(), emit: true }];
    let mut patches = VoxelPatches::new("work-1").expect("patches");
    let paint = patches.paint([0, 0, 0], None, Some("glow")).expect("paint by material");
    let (lit, _) = patches.apply(&VoxelGrid::new(), &materials).expect("apply");
    assert_eq!(lit.get([0, 0, 0]), Some(red()));
    assert!(lit.is_emissive([0, 0, 0]));

    let _clear = patches.clear([0, 0, 0]).expect("clear");
    let (cleared, _) = patches.apply(&VoxelGrid::new(), &materials).expect("apply clear");
    assert_eq!(cleared.get([0, 0, 0]), None);

    patches.disable(paint).expect("disable paint");
    let (still_cleared, _) = patches.apply(&VoxelGrid::new(), &materials).expect("apply");
    assert_eq!(still_cleared.get([0, 0, 0]), None, "清除贡献独立于涂色贡献");
}