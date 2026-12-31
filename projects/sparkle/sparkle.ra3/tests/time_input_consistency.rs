//! P1-A / U3a：固定 1/60 秒、600 步在 30/60/144 Hz 呈现下的同一逻辑结果、输入单次消费、暂停不推进与关闭后旧句柄失效。

use sparkle_ecs::HandleStore;
use sparkle_ra3::{PrototypeCatalog, Ra3GameRules, Ra3State, build_runtime_with_rules, state_of};
use sparkle_runtime::{InputEventKind, KEY_ESCAPE, RuntimeError, RuntimeStatus};

const SCENE_JSON: &str = r#"{
  "schema": "ra3.sparkle-scene/v4",
  "map": {
    "width": 4,
    "height": 4,
    "borderWidth": 1,
    "cellWorldSize": 10,
    "axes": {
      "gridX": "向右递增，0 为最左格边界",
      "gridY": "向上递增，0 为最下格边界",
      "imageX": "向右递增，0 为 PNG 左边缘",
      "imageY": "向下递增，0 为 PNG 上边缘",
      "verticalRule": "imageY = (gridHeight - gridY) * scale"
    }
  },
  "terrain": {"encoding": "hex-rows-lsb", "width": 4, "height": 4, "rowStride": 1, "impassability": "00000000", "trueCount": 0},
  "objects": [
    {"typeName": "TestTank", "worldX": 10, "worldY": 20, "worldZ": 12.5, "angle": 0.5, "gameplay": {"owner": "Allied01", "team": "teamAllied01", "uniqueId": "TestTank 1", "initialHealth": 120, "enabled": true, "powered": true, "targetable": true, "sleeping": false, "recruitableAI": true, "indestructible": false, "unsellable": false, "basePriority": 40, "basePhase": 1}},
    {"typeName": "PowerPlant", "worldX": -5, "worldY": -5, "worldZ": -3.25, "angle": -1.25, "gameplay": {"owner": "Allied01", "team": "teamAllied01", "uniqueId": "PowerPlant 1", "initialHealth": 100, "enabled": true, "powered": true, "targetable": false, "sleeping": false, "recruitableAI": true, "indestructible": false, "unsellable": false, "basePriority": 40, "basePhase": 1}}
  ]
}"#;

/// 预先声明的输入步号：1 光标移到坦克，2/3 左键按下/抬起选中坦克；10 移向目标格，11/12 右键按下/抬起下令移动；
/// 13 在暂停期间排队的光标移动（恢复后只消费一次）；600 Escape 请求退出。
fn predeclared_inputs() -> Vec<(u64, InputEventKind)> {
    vec![
        (1, InputEventKind::PointerMove { x: 2.0, y: 1.0 }),
        (2, InputEventKind::PointerButton { button: 0, pressed: true }),
        (3, InputEventKind::PointerButton { button: 0, pressed: false }),
        (10, InputEventKind::PointerMove { x: 3.0, y: 1.0 }),
        (11, InputEventKind::PointerButton { button: 2, pressed: true }),
        (12, InputEventKind::PointerButton { button: 2, pressed: false }),
        (13, InputEventKind::PointerMove { x: 2.5, y: 1.0 }),
        (600, InputEventKind::Key { code: KEY_ESCAPE, pressed: true }),
    ]
}

/// 10 秒内按呈现频率生成帧间隔；所有频率累计墙钟恰为 10_000_000_000 ns。
fn frame_dt(presentation_hz: u64, frame_index: u64) -> u64 {
    let before = frame_index * 1_000_000_000 / presentation_hz;
    let after = (frame_index + 1) * 1_000_000_000 / presentation_hz;
    after - before
}

fn run_at_presentation_rate(presentation_hz: u64) -> (Vec<Ra3State>, u64, usize) {
    let scene = sparkle_ra3::Ra3Scene::from_json(SCENE_JSON).expect("valid scene");
    let catalog = PrototypeCatalog::from_json(include_str!("fixtures/test-catalog.json")).expect("valid test catalog");
    let rules = Ra3GameRules { player_owner: "Allied01".to_string(), ..Ra3GameRules::default() };
    let mut runtime = build_runtime_with_rules(&scene, &catalog, 60, 8, rules).expect("runtime");
    let inputs = predeclared_inputs();
    let mut scheduled_sequences = Vec::with_capacity(inputs.len());
    for (step, event) in &inputs {
        scheduled_sequences.push(runtime.push_input_at_step(*step, event.clone()).expect("schedule input"));
    }
    runtime.world_mut().resources.insert(Vec::<(u64, Ra3State)>::new());
    runtime.add_system_fn("ra3-step-snapshot-recorder", |world| {
        let state = state_of(world);
        let log = world.resources.get_mut::<Vec<(u64, Ra3State)>>().expect("snapshot log");
        if log.last().is_none_or(|(step, _)| *step != state.step) {
            log.push((state.step, state));
        }
    });

    let mut active_frames = 0u64;
    let mut pause_frames_done = 0u64;
    let mut pause_triggered = false;
    let mut paused_state: Option<Ra3State> = None;
    while *runtime.status() == RuntimeStatus::Running {
        // 第 12 步是三组呈现频率共同的帧边界；在此冻结 1 秒呈现帧，暂停期间不得推进或交付输入。
        if !pause_triggered && runtime.counters().steps_committed == 12 {
            runtime.clock_mut().set_paused(true);
            paused_state = Some(state_of(runtime.world()));
            pause_triggered = true;
        }
        if runtime.clock().paused() {
            let report = runtime.frame(1_000_000_000 / presentation_hz).expect("paused frame");
            assert!(report.paused, "{presentation_hz} Hz paused frame must report paused");
            assert_eq!(report.planned_steps, 0, "{presentation_hz} Hz paused frame planned steps");
            assert_eq!(report.committed_steps, 0, "{presentation_hz} Hz paused frame committed steps");
            assert_eq!(runtime.counters().steps_committed, 12, "{presentation_hz} Hz pause advanced logical steps");
            assert_eq!(state_of(runtime.world()), paused_state.clone().expect("paused state"), "{presentation_hz} Hz pause mutated state");
            assert_eq!(runtime.world().resources.get::<Vec<(u64, Ra3State)>>().expect("snapshot log").len(), 12);
            assert_eq!(runtime.delivered_inputs().len(), 6, "{presentation_hz} Hz pause delivered input");
            assert_eq!(runtime.pending_inputs().len(), 2, "{presentation_hz} Hz pause must keep step-13 and exit inputs pending");
            pause_frames_done += 1;
            if pause_frames_done == presentation_hz {
                runtime.clock_mut().set_paused(false);
            }
            continue;
        }
        let dt = frame_dt(presentation_hz, active_frames);
        active_frames += 1;
        runtime.frame(dt).expect("active frame");
    }

    assert!(pause_triggered, "{presentation_hz} Hz never reached step 12 at a frame boundary");
    assert_eq!(pause_frames_done, presentation_hz, "{presentation_hz} Hz pause must cover one second of presentation frames");
    assert_eq!(active_frames, 10 * presentation_hz, "{presentation_hz} Hz active frame count");
    assert_eq!(runtime.counters().steps_committed, 600, "{presentation_hz} Hz committed steps");
    assert_eq!(runtime.counters().frames_completed, 11 * presentation_hz, "{presentation_hz} Hz total frames");
    assert_eq!(runtime.status(), &RuntimeStatus::Exited { code: 0 });
    assert_eq!(runtime.exit_code(), Some(0));
    assert_eq!(runtime.delivered_inputs().len(), inputs.len(), "{presentation_hz} Hz input delivery count");
    assert!(runtime.pending_inputs().is_empty(), "{presentation_hz} Hz pending inputs remain");
    for &sequence in &scheduled_sequences {
        assert_eq!(
            runtime.delivered_inputs().iter().filter(|delivered| delivered.seq == sequence).count(),
            1,
            "{presentation_hz} Hz input seq {sequence} must be consumed exactly once"
        );
    }
    let step_13 = runtime.delivered_inputs().iter().find(|delivered| delivered.step == 13).expect("step 13 input delivered");
    assert_eq!(step_13.kind, InputEventKind::PointerMove { x: 2.5, y: 1.0 });
    let next_frame = runtime.frame(1_000_000_000 / presentation_hz);
    assert_eq!(next_frame, Err(RuntimeError::NotRunning), "{presentation_hz} Hz closed runtime must reject frames");

    let log = runtime.world().resources.get::<Vec<(u64, Ra3State)>>().expect("snapshot log").clone();
    assert_eq!(log.len(), 600, "{presentation_hz} Hz must record every logical step");
    let states: Vec<Ra3State> = log
        .into_iter()
        .map(|(recorded_step, state)| {
            assert_eq!(recorded_step, state.step, "{presentation_hz} Hz snapshot step mismatch");
            state
        })
        .collect();
    for (index, state) in states.iter().enumerate() {
        assert_eq!(state.step, index as u64 + 1, "{presentation_hz} Hz snapshot sequence gap at index {index}");
    }
    (states, active_frames, scheduled_sequences.len())
}

#[test]
fn ra3_scene_600_steps_match_at_30_60_144_hz_with_single_input_pause_and_close() {
    let mut baseline: Option<Vec<Ra3State>> = None;
    for presentation_hz in [30u64, 60, 144] {
        let (states, active_frames, input_count) = run_at_presentation_rate(presentation_hz);
        assert_eq!(active_frames, 10 * presentation_hz);
        assert_eq!(input_count, 8);

        let at = |step: u64| &states[(step - 1) as usize];
        assert_eq!((at(1).cursor_x, at(1).cursor_y), (2.0, 1.0));
        assert_eq!(at(1).selected_index, -1);
        assert_eq!((at(2).selected_index, at(2).selected_type.as_str()), (0, "TestTank"));
        assert_eq!(at(2).last_command, "select_owned");
        assert_eq!(at(11).last_command, "move_accepted");
        assert_eq!((at(11).selected_order.as_str(), at(11).selected_world_x), ("move", 11.0));
        assert_eq!(at(12).selected_world_x, 12.0);
        assert_eq!((at(13).cursor_x, at(13).selected_world_x), (2.5, 13.0), "step-13 input must be delivered once after pause");
        assert_eq!(at(14).selected_world_x, 14.0);
        assert_eq!(at(15).selected_world_x, 15.0);
        assert_eq!((at(20).selected_order.as_str(), at(20).selected_world_x), ("idle", 20.0));
        assert_eq!(at(100).selected_world_x, 20.0);
        assert_eq!(at(300).selected_world_x, 20.0);
        assert!(at(600).exit_requested);
        assert_eq!(at(600).step, 600);

        match &baseline {
            None => baseline = Some(states),
            Some(reference) => {
                assert_eq!(states.len(), reference.len(), "{presentation_hz} Hz state count diverged");
                if let Some((index, (left, right))) =
                    reference.iter().zip(states.iter()).enumerate().find(|(_, (left, right))| left != right)
                {
                    panic!(
                        "{presentation_hz} Hz first state divergence at step {}: reference={left:?} actual={right:?}",
                        index + 1
                    );
                }
            }
        }
    }
}

#[test]
fn closed_session_handle_and_entity_slot_reject_stale_use() {
    let mut sessions: HandleStore<u64> = HandleStore::new();
    let old_handle = sessions.insert(7);
    assert_eq!(sessions.get(old_handle), Some(&7));
    assert_eq!(sessions.remove(old_handle), Some(7));
    assert_eq!(sessions.get(old_handle), None, "closed session handle must be invalid");
    assert_eq!(sessions.get_mut(old_handle), None, "closed session handle must not be mutable");
    assert_eq!(sessions.remove(old_handle), None, "closed session handle must not remove twice");
    let new_handle = sessions.insert(8);
    assert_eq!(new_handle.index(), old_handle.index(), "slot is reusable");
    assert_ne!(new_handle.generation(), old_handle.generation(), "reopen must advance generation");
    assert_eq!(sessions.get(old_handle), None, "stale generation must never alias reopened slot");
    assert_eq!(sessions.get(new_handle), Some(&8));

    let mut world = sparkle_ecs::World::new();
    let old_entity = world.spawn(1u32);
    assert!(world.despawn(old_entity));
    assert!(!world.is_alive(old_entity));
    assert!(world.get::<u32>(old_entity).is_none());
    let new_entity = world.spawn(2u32);
    assert_eq!(new_entity.index(), old_entity.index());
    assert_ne!(new_entity.generation(), old_entity.generation());
    assert!(world.get::<u32>(old_entity).is_none(), "stale entity handle must not resolve to recycled slot");
    assert_eq!(world.get::<u32>(new_entity), Some(&2));
}
