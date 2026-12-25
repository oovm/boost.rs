use media_semantics::{Evolution, EvolutionStep, RunState, SemanticsErrorCode, replay};

#[test]
fn repeated_observation_never_advances_state() {
    let evolution = Evolution::new(RunState::initial());
    let a = evolution.observe().clone();
    let b = evolution.observe().clone();
    assert_eq!(a, b);
    assert_eq!(a.tick, 0, "重复观察不推进 tick");
}

#[test]
fn advance_undo_redo_and_replay_are_deterministic() {
    let initial = RunState::initial();
    let steps = vec![
        EvolutionStep::SetWeight { channel: "smile".into(), value: 0.5 },
        EvolutionStep::AdvanceTime { to_millis: 1000 },
        EvolutionStep::SetWeight { channel: "smile".into(), value: 0.75 },
        EvolutionStep::ClearWeight { channel: "smile".into() },
    ];
    let mut evolution = Evolution::new(initial.clone());
    for step in &steps {
        evolution.advance(step.clone()).expect("advance");
    }
    assert_eq!(evolution.observe().tick, 4);
    assert_eq!(evolution.observe().time.millis(), 1000);
    assert_eq!(evolution.observe().weight("smile"), 0.0, "清除后回到零权重");

    let expected = replay(&initial, &steps).expect("replay");
    assert_eq!(evolution.observe(), &expected, "显式推进与纯重放结果一致");

    assert!(evolution.undo());
    assert_eq!(evolution.observe().weight("smile"), 0.75);
    assert_eq!(evolution.observe().tick, 3, "撤销回到上一步的运行状态");
    assert!(evolution.undo());
    assert_eq!(evolution.observe().tick, 2);
    assert!(evolution.redo());
    assert_eq!(evolution.observe().tick, 3);
    assert_eq!(evolution.undo_depth(), 3);
    assert_eq!(evolution.redo_depth(), 1);

    evolution.undo();
    evolution
        .advance(EvolutionStep::AdvanceTime { to_millis: 2000 })
        .expect("new branch");
    assert_eq!(evolution.redo_depth(), 0, "新分支丢弃未重做步骤");
}

#[test]
fn invalid_steps_leave_state_untouched() {
    let mut evolution = Evolution::new(RunState::initial());
    evolution.advance(EvolutionStep::AdvanceTime { to_millis: 500 }).expect("time");
    let before = evolution.observe().clone();
    assert_eq!(
        evolution.advance(EvolutionStep::AdvanceTime { to_millis: 100 }).unwrap_err().code(),
        SemanticsErrorCode::InvalidEvolution
    );
    assert_eq!(
        evolution.advance(EvolutionStep::SetWeight { channel: " ".into(), value: 1.0 }).unwrap_err().code(),
        SemanticsErrorCode::InvalidEvolution
    );
    assert_eq!(
        evolution.advance(EvolutionStep::SetWeight { channel: "x".into(), value: f32::NAN }).unwrap_err().code(),
        SemanticsErrorCode::InvalidEvolution
    );
    assert_eq!(evolution.observe(), &before);
    assert_eq!(evolution.undo_depth(), 1);
}

#[test]
fn run_state_round_trips_through_json() {
    let state = RunState {
        tick: 2,
        time: media_semantics::TimeCheckpoint::from_millis(250).expect("time"),
        weights: [("blink".to_owned(), 1.0)].into_iter().collect(),
    };
    let text = serde_json::to_string(&state).expect("encode");
    let decoded: RunState = serde_json::from_str(&text).expect("decode");
    assert_eq!(decoded, state);
}