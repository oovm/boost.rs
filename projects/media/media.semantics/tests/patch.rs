use media_semantics::{ChannelKey, ImpactSet, PatchTable, SemanticsErrorCode, TargetKey};

fn target(text: &str) -> TargetKey {
    TargetKey::try_new(text).expect("target")
}

fn channel(text: &str) -> ChannelKey {
    ChannelKey::try_new(text).expect("channel")
}

fn compose(table: &PatchTable<&'static str>) -> Vec<&'static str> {
    table.enabled().map(|entry| entry.payload).collect()
}

#[test]
fn disabling_an_early_contribution_keeps_later_contributions_active() {
    let mut table = PatchTable::new();
    let first = table.add(target("cell/0,0,0"), channel("voxel.cell"), "red").expect("first");
    let second = table.add(target("cell/0,0,0"), channel("voxel.cell"), "blue").expect("second");
    let third = table.add(target("cell/1,0,0"), channel("voxel.cell"), "green").expect("third");

    assert_eq!(compose(&table), vec!["red", "blue", "green"]);

    table.disable(first).expect("disable first");
    assert_eq!(compose(&table), vec!["blue", "green"], "后续贡献不受停用影响");
    assert_eq!(table.get(second).unwrap().enabled, true);
    assert_eq!(table.get(third).unwrap().enabled, true);
    assert_eq!(table.len(), 3, "停用不删除记录");

    table.enable(first).expect("re-enable");
    assert_eq!(compose(&table), vec!["red", "blue", "green"]);
}

#[test]
fn removing_and_restoring_preserves_identity_sequence_and_order() {
    let mut table = PatchTable::new();
    let first = table.add(target("a"), channel("c"), 1).expect("first");
    let second = table.add(target("a"), channel("c"), 2).expect("second");
    let removed = table.remove(first).expect("remove");
    assert_eq!(removed.id, first);
    assert_eq!(table.get(first), None);

    table.restore(removed.clone()).expect("restore");
    assert_eq!(table.get(first), Some(&removed));
    let order: Vec<u64> = table.enabled().map(|entry| entry.payload).collect();
    assert_eq!(order, vec![1, 2], "恢复后仍在第二贡献之前");
    assert_eq!(table.restore(removed).unwrap_err().code(), SemanticsErrorCode::InvalidPatch);

    let next = table.add(target("a"), channel("c"), 3).expect("next");
    assert!(next.get() > second.get());
}

#[test]
fn rebinding_moves_only_the_chosen_contribution() {
    let mut table = PatchTable::new();
    let a = table.add(target("work/1"), channel("voxel.cell"), "red").expect("a");
    let b = table.add(target("work/1"), channel("voxel.cell"), "blue").expect("b");
    let old = table.rebind(a, target("work/2")).expect("rebind");
    assert_eq!(old.as_str(), "work/1");
    assert_eq!(table.get(a).unwrap().target.as_str(), "work/2");
    assert_eq!(table.get(b).unwrap().target.as_str(), "work/1");
}

#[test]
fn diff_reports_only_changed_targets_and_channels() {
    let mut before = PatchTable::new();
    let _ = before.add(target("cell/0,0,0"), channel("voxel.cell"), "red").expect("a");
    let _ = before.add(target("cell/1,0,0"), channel("voxel.cell"), "green").expect("b");

    let mut after = before.clone();
    let _ = after.add(target("cell/0,0,0"), channel("voxel.cell"), "blue").expect("c");
    let impact = after.diff(&before);
    assert!(impact.contains_target(&target("cell/0,0,0")));
    assert!(!impact.contains_target(&target("cell/1,0,0")), "未改的格不受影响");
    assert_eq!(impact.targets().count(), 1);

    let mut emptied = ImpactSet::new();
    emptied.record(target("x"), channel("c"));
    emptied.record_read("camera");
    emptied.invalidate("work/1/ticket");
    assert!(!emptied.is_empty());
    assert_eq!(emptied.derived().count(), 1);
}

#[test]
fn same_effective_result_is_not_reported_as_changed() {
    let mut before = PatchTable::new();
    let _ = before.add(target("cell/0,0,0"), channel("voxel.cell"), "red").expect("a");
    let mut after = before.clone();
    let first = after.enabled().next().unwrap().id;
    after.disable(first).expect("disable");
    let _ = after.add(target("cell/0,0,0"), channel("voxel.cell"), "red").expect("readd");
    // 有效序列从 [red] 变成 [red]，目标通道不变；停用后再新增不改变已有结果。
    let impact = after.diff(&before);
    assert!(!impact.contains_target(&target("cell/0,0,0")));
}