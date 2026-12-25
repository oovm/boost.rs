use media_semantics::{Evolution, EvolutionStep, RunState, TimeCheckpoint};
use media_voxel::{EditOp, EditSpec, VoxelEntry, VoxelScene};

fn timed_scene() -> VoxelScene {
    let mut scene = VoxelScene::new();
    scene.voxels.push(VoxelEntry { at: [0, 0, 0], color: Some("#ff0000".to_owned()), material: None });
    scene.edits.push(EditSpec {
        at: 1.0,
        op: EditOp::Fill { min: [1, 0, 0], max: [1, 0, 0], color: Some("#00ff00".to_owned()), material: None },
    });
    scene
}

#[test]
fn pure_observation_from_run_state_does_not_advance_evolution() {
    let scene = timed_scene();
    let mut evolution = Evolution::new(RunState::initial());
    let first = scene.grid_for_state(evolution.observe()).expect("grid t0");
    let second = scene.grid_for_state(evolution.observe()).expect("grid t0 again");
    assert_eq!(first.get([1, 0, 0]), None, "操作尚未到生效时刻");
    assert_eq!(first.get([0, 0, 0]), Some(geometry::Rgba([255, 0, 0, 255])));
    assert_eq!(evolution.observe().tick, 0, "观察不推进状态");
    assert_eq!(first.get([0, 0, 0]), second.get([0, 0, 0]));

    evolution.advance(EvolutionStep::AdvanceTime { to_millis: 1000 }).expect("advance time");
    let later = scene.grid_for_state(evolution.observe()).expect("grid t1");
    assert_eq!(later.get([1, 0, 0]), Some(geometry::Rgba([0, 255, 0, 255])));

    assert!(evolution.undo());
    let restored = scene.grid_for_state(evolution.observe()).expect("grid undone");
    assert_eq!(restored.get([1, 0, 0]), None, "撤销推进后回到先前观察");

    let expected_final = media_semantics::replay(
        &RunState::initial(),
        &[
            EvolutionStep::AdvanceTime { to_millis: 1000 },
            EvolutionStep::SetWeight { channel: "glow".into(), value: 0.5 },
        ],
    )
    .expect("replay");
    let state = RunState {
        tick: 2,
        time: TimeCheckpoint::from_millis(1000).expect("time"),
        weights: [("glow".to_owned(), 0.5)].into_iter().collect(),
    };
    assert_eq!(state, expected_final);
}