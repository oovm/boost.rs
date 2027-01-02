//! 自 `src/lib.rs` 迁出的原 `#[cfg(test)] mod tests`。
use sparkle_ecs::*;

#[derive(Debug, Clone, Copy, PartialEq)]
struct Pos(f32);
#[derive(Debug, Clone, Copy, PartialEq)]
struct Vel(f32);

#[test]
fn spawn_get_despawn() {
    let mut w = World::new();
    let e = w.spawn(Pos(1.0));
    assert_eq!(w.get::<Pos>(e).unwrap().0, 1.0);
    assert!(w.despawn(e));
    assert!(!w.is_alive(e));
    assert!(w.get::<Pos>(e).is_none());
}

#[test]
fn spawn2_and_foreach() {
    let mut w = World::new();
    let e = w.spawn2(Pos(1.0), Vel(2.0));
    w.for_each2_mut::<Pos, Vel>(|_, p, v| {
        p.0 += v.0;
    });
    assert_eq!(w.get::<Pos>(e).unwrap().0, 3.0);
}

#[test]
fn mutable_query_rejects_aliasing_before_visiting_entities() {
    let mut world = World::new();
    assert_eq!(world.try_for_each2_mut::<Pos, Pos>(|_, _, _| panic!("unexpected visit")), Err(QueryBorrowError::AliasedComponent));
    let entity = world.spawn(Pos(1.0));
    assert_eq!(world.try_for_each2_mut::<Pos, Pos>(|_, _, _| panic!("unexpected visit")), Err(QueryBorrowError::AliasedComponent));
    assert_eq!(world.get::<Pos>(entity).unwrap().0, 1.0);
}

#[test]
fn mutable_query_supports_reversed_columns_and_archetype_migrations() {
    let mut world = World::new();
    let first = world.spawn2(Pos(1.0), Vel(2.0));
    let second = world.spawn(Pos(3.0));
    assert!(world.insert(second, Vel(4.0)));
    let unmatched = world.spawn(Pos(8.0));
    world.try_for_each2_mut::<Pos, Vel>(|_, position, velocity| position.0 += velocity.0).unwrap();
    world.try_for_each2_mut::<Vel, Pos>(|_, velocity, position| velocity.0 += position.0).unwrap();
    assert_eq!(world.get::<Pos>(first).unwrap().0, 3.0);
    assert_eq!(world.get::<Vel>(first).unwrap().0, 5.0);
    assert_eq!(world.get::<Pos>(second).unwrap().0, 7.0);
    assert_eq!(world.get::<Vel>(second).unwrap().0, 11.0);
    assert_eq!(world.get::<Pos>(unmatched).unwrap().0, 8.0);
}

#[test]
fn readonly_two_component_query_visits_matching_archetypes() {
    let mut world = World::new();
    let matching = world.spawn2(Pos(1.0), Vel(2.0));
    world.spawn(Pos(9.0));
    let mut values = Vec::new();
    world.for_each2::<Pos, Vel>(|entity, position, velocity| values.push((entity, position.0 + velocity.0)));
    assert_eq!(values, vec![(matching, 3.0)]);
    let mut repeated_values = Vec::new();
    world.for_each2::<Pos, Pos>(|entity, first, second| {
        assert!(std::ptr::eq(first, second));
        repeated_values.push(entity);
    });
    assert_eq!(repeated_values.len(), 2);
}

#[test]
fn insert_migrates_archetype() {
    let mut w = World::new();
    let e = w.spawn(Pos(1.0));
    assert!(w.insert(e, Vel(5.0)));
    assert_eq!(w.get::<Vel>(e).unwrap().0, 5.0);
    assert_eq!(w.get::<Pos>(e).unwrap().0, 1.0);
}

#[test]
fn remove_component() {
    let mut w = World::new();
    let e = w.spawn2(Pos(1.0), Vel(2.0));
    let v = w.remove::<Vel>(e).unwrap();
    assert_eq!(v.0, 2.0);
    assert!(w.get::<Vel>(e).is_none());
    assert_eq!(w.get::<Pos>(e).unwrap().0, 1.0);
}

#[test]
fn resources_and_schedule() {
    let mut w = World::new();
    w.resources.insert(7u32);
    let e = w.spawn(Pos(0.0));
    let mut sched = Schedule::new();
    sched.add_fn("bump", |world| {
        let add = *world.resources.get::<u32>().unwrap();
        world.for_each_mut::<Pos>(|_, p| p.0 += add as f32);
    });
    sched.run(&mut w);
    assert_eq!(w.get::<Pos>(e).unwrap().0, 7.0);
}

#[test]
fn generation_rejects_stale() {
    let mut w = World::new();
    let e = w.spawn_empty();
    w.despawn(e);
    let e2 = w.spawn_empty();
    assert_ne!(e, e2);
    assert!(!w.is_alive(e));
    assert!(w.is_alive(e2));
}

#[test]
#[should_panic(expected = "spawn2 requires two distinct component types")]
fn spawn2_rejects_duplicate_component_type() {
    let mut world = World::new();
    world.spawn2(Pos(1.0), Pos(2.0));
}

#[test]
fn rejected_spawn2_preserves_existing_world() {
    let mut world = World::new();
    let entity = world.spawn(Pos(7.0));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        world.spawn2(Pos(1.0), Pos(2.0));
    }));
    assert!(result.is_err());
    assert_eq!(world.entity_count(), 1);
    assert_eq!(world.get::<Pos>(entity), Some(&Pos(7.0)));
    let next = world.spawn(Pos(3.0));
    assert_eq!(next.index(), entity.index() + 1);
    let mut values = Vec::new();
    world.for_each::<Pos>(|handle, value| values.push((handle, value.0)));
    assert_eq!(values, vec![(entity, 7.0), (next, 3.0)]);
}

#[test]
fn swapped_rows_remain_addressable_after_migration_and_despawn() {
    let mut world = World::new();
    let first = world.spawn2(Pos(1.0), Vel(10.0));
    let middle = world.spawn2(Pos(2.0), Vel(20.0));
    let last = world.spawn2(Pos(3.0), Vel(30.0));
    assert_eq!(world.remove::<Vel>(first), Some(Vel(10.0)));
    assert_eq!(world.get::<Pos>(last), Some(&Pos(3.0)));
    assert_eq!(world.get::<Vel>(last), Some(&Vel(30.0)));
    assert!(world.despawn(last));
    assert_eq!(world.get::<Pos>(middle), Some(&Pos(2.0)));
    assert_eq!(world.get::<Vel>(middle), Some(&Vel(20.0)));
    assert!(world.insert(first, Vel(11.0)));
    assert_eq!(world.get::<Pos>(first), Some(&Pos(1.0)));
    assert_eq!(world.get::<Vel>(first), Some(&Vel(11.0)));
    assert_eq!(world.remove::<Pos>(middle), Some(Pos(2.0)));
    assert_eq!(world.get::<Vel>(middle), Some(&Vel(20.0)));
    assert_eq!(world.get::<Vel>(first), Some(&Vel(11.0)));
    assert_eq!(world.entity_count(), 2);
}

#[test]
fn recycled_slot_rejects_every_stale_component_operation() {
    let mut world = World::new();
    let stale = world.spawn2(Pos(1.0), Vel(2.0));
    assert!(world.despawn(stale));
    assert!(!world.despawn(stale));
    let current = world.spawn2(Pos(3.0), Vel(4.0));
    assert_eq!(stale.index(), current.index());
    assert_ne!(stale.generation(), current.generation());
    assert!(world.get::<Pos>(stale).is_none());
    assert!(world.get_mut::<Pos>(stale).is_none());
    assert!(!world.insert(stale, Pos(9.0)));
    assert!(world.remove::<Vel>(stale).is_none());
    assert!(!world.despawn(stale));
    assert_eq!(world.get::<Pos>(current), Some(&Pos(3.0)));
    assert_eq!(world.get::<Vel>(current), Some(&Vel(4.0)));
    assert_eq!(world.entity_count(), 1);
}
