use media_semantics::{
    CacheEntry, DerivedCache, ImpactSet, RepresentationKey, RepresentationKind, TargetKey,
};

fn key(subject: &str, kind: RepresentationKind) -> RepresentationKey {
    RepresentationKey::new(TargetKey::try_new(subject).expect("subject"), kind)
}

fn entry(revision: u32, value: &str) -> CacheEntry<String> {
    CacheEntry { revision, ticket: None, backend: "cpu".to_owned(), value: value.to_owned() }
}

#[test]
fn one_cell_invalidation_leaves_other_work_and_frozen_copy_untouched() {
    let mut cache: DerivedCache<String> = DerivedCache::new();
    let work1 = key("work-1/cell/0,0,0", RepresentationKind::Preview);
    let work1_other = key("work-1/cell/1,0,0", RepresentationKind::Preview);
    let work2 = key("work-2/cell/0,0,0", RepresentationKind::Preview);
    cache.insert(work1.clone(), entry(4, "work1-cell0-r4"));
    cache.insert(work1_other.clone(), entry(4, "work1-cell1-r4"));
    cache.insert(work2.clone(), entry(4, "work2-cell0-r4"));
    let frozen = cache.clone();

    let mut impact = ImpactSet::new();
    impact.record(TargetKey::try_new("work-1/cell/0,0,0").expect("target"), media_semantics::ChannelKey::try_new("voxel.cell").expect("channel"));
    assert_eq!(cache.invalidate(&impact), 1, "只作废同一 Work 的受影响格");
    assert!(cache.get(&work1, 4, "cpu").is_none());
    assert_eq!(cache.get(&work1_other, 4, "cpu").expect("sibling").value, "work1-cell1-r4");
    assert_eq!(cache.get(&work2, 4, "cpu").expect("other work").value, "work2-cell0-r4");
    assert_eq!(frozen.get(&work1, 4, "cpu").expect("frozen copy").value, "work1-cell0-r4");
}

#[test]
fn stale_revision_or_ticket_backend_is_never_returned_as_hit() {
    let mut cache: DerivedCache<String> = DerivedCache::new();
    let preview = key("work-1/cell/0,0,0", RepresentationKind::Preview);
    cache.insert(preview.clone(), entry(5, "rev5"));
    assert!(cache.get(&preview, 5, "cpu").is_some());
    assert!(cache.get(&preview, 6, "cpu").is_none(), "新修订不得命中旧缓存");
    assert!(cache.get(&preview, 5, "d3d12").is_none(), "不同后端不得命中 CPU 条目");
}

#[test]
fn derived_key_invalidation_matches_kind_specific_entries() {
    let mut cache: DerivedCache<String> = DerivedCache::new();
    let depth = key("work-1", RepresentationKind::Depth);
    let ids = key("work-1", RepresentationKind::IntegerId);
    cache.insert(depth.clone(), entry(2, "depth"));
    cache.insert(ids.clone(), entry(2, "ids"));
    let mut impact = ImpactSet::new();
    impact.invalidate("work-1/depth");
    assert_eq!(cache.invalidate(&impact), 1);
    assert!(cache.get(&depth, 2, "cpu").is_none());
    assert!(cache.get(&ids, 2, "cpu").is_some());
}