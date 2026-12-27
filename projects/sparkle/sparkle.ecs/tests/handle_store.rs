use sparkle_ecs::HandleStore;
use sparkle_types::ResourceHandle;

#[test]
fn generational_handle_rejects_stale_slot_reuse() {
    let mut store = HandleStore::new();
    let h1: ResourceHandle = store.insert(String::from("alpha"));
    assert_eq!(store.get(h1).map(String::as_str), Some("alpha"));
    let removed = store.remove(h1);
    assert_eq!(removed.as_deref(), Some("alpha"));
    assert!(store.get(h1).is_none());

    let h2 = store.insert(String::from("beta"));
    assert_eq!(h1.index(), h2.index());
    assert_ne!(h1.generation(), h2.generation());
    assert!(store.get(h1).is_none());
    assert_eq!(store.get_mut(h2).map(|s| s.len()), Some(4));
}
