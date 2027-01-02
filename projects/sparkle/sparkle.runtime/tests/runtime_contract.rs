//! 运行时合同单测：计数插件、输入按步交付、相位顺序、帧末刷新、追帧与退出语义。

use sparkle_ecs::World;
use sparkle_runtime::{
    Advance, DEFAULT_MAX_STEPS_PER_FRAME, DEFAULT_STEP_HZ, InputError, InputEventKind, InputSnapshot, KEY_SPACE, KeyCode, Phase, Runtime,
    RuntimeCommand, RuntimeError, RuntimeStatus, ScriptEvent, StepContext, StepMailbox,
};

#[derive(Debug, Clone, Default, PartialEq)]
struct CounterState {
    pressed_edges: u64,
    held_steps: u64,
    released_edges: u64,
    same_step_edges: u64,
    ping: u64,
    log: Vec<(u64, u64, u64, u64)>,
}

fn counter_system(world: &mut World) {
    let snapshot = world.resources.get::<InputSnapshot>().cloned().unwrap_or_default();
    let step = world.resources.get::<StepContext>().map(|context| context.step).unwrap_or(0);
    let state = world.resources.get_mut::<CounterState>().expect("counter state");
    if snapshot.pressed.contains(&KEY_SPACE) {
        state.pressed_edges += 1;
    }
    if snapshot.is_held(KEY_SPACE) {
        state.held_steps += 1;
    }
    if snapshot.released.contains(&KEY_SPACE) {
        state.released_edges += 1;
    }
    if snapshot.pressed.contains(&KEY_SPACE) && snapshot.released.contains(&KEY_SPACE) {
        state.same_step_edges += 1;
    }
    if step != 0 && (!snapshot.pressed.is_empty() || !snapshot.released.is_empty() || snapshot.is_held(KEY_SPACE)) {
        state.log.push((step, state.pressed_edges, state.held_steps, state.released_edges));
    }
}

fn press(code: KeyCode) -> InputEventKind {
    InputEventKind::Key { code, pressed: true }
}

fn release(code: KeyCode) -> InputEventKind {
    InputEventKind::Key { code, pressed: false }
}

fn runtime_with_counter(hz: u32, max_steps_per_frame: u32) -> Runtime {
    let mut runtime = Runtime::with_clock(hz, max_steps_per_frame).expect("clock");
    runtime.world_mut().resources.insert(CounterState::default());
    runtime.add_system_fn("counter", counter_system);
    runtime
}

fn counter_of(runtime: &Runtime) -> CounterState {
    runtime.world().resources.get::<CounterState>().cloned().expect("counter state")
}

fn frame_dts(presentation_hz: u64) -> Vec<u64> {
    let frames = 10 * presentation_hz;
    let mut out = Vec::with_capacity(frames as usize);
    for i in 1..=frames {
        let before = (i - 1) * 1_000_000_000u64 / presentation_hz;
        let after = i * 1_000_000_000u64 / presentation_hz;
        out.push(after - before);
    }
    out
}

#[test]
fn counting_plugin_edges_and_held_steps_at_step_10_and_13() {
    let mut runtime = runtime_with_counter(DEFAULT_STEP_HZ, DEFAULT_MAX_STEPS_PER_FRAME);
    runtime.push_input_at_step(10, press(KEY_SPACE)).unwrap();
    runtime.push_input_at_step(13, release(KEY_SPACE)).unwrap();
    let dt = runtime.step_nanos_ceil();
    for _ in 0..9 {
        runtime.frame(dt).unwrap();
    }
    assert_eq!(runtime.counters().steps_committed, 9);
    assert_eq!(counter_of(&runtime), CounterState::default());

    runtime.frame(dt).unwrap();
    let after_10 = counter_of(&runtime);
    assert_eq!((after_10.pressed_edges, after_10.held_steps, after_10.released_edges), (1, 1, 0));
    assert_eq!(runtime.counters().steps_committed, 10, "press is delivered to Systems of step 10 before commit");

    runtime.frame(dt).unwrap();
    runtime.frame(dt).unwrap();
    let after_12 = counter_of(&runtime);
    assert_eq!((after_12.pressed_edges, after_12.held_steps, after_12.released_edges), (1, 3, 0));

    runtime.frame(dt).unwrap();
    let after_13 = counter_of(&runtime);
    assert_eq!((after_13.pressed_edges, after_13.held_steps, after_13.released_edges), (1, 3, 1));
    assert_eq!(after_13.log, vec![(10, 1, 1, 0), (11, 1, 2, 0), (12, 1, 3, 0), (13, 1, 3, 1)]);

    for _ in 0..47 {
        runtime.frame(dt).unwrap();
    }
    assert_eq!(runtime.counters().steps_committed, 60);
    let final_state = counter_of(&runtime);
    assert_eq!((final_state.pressed_edges, final_state.held_steps, final_state.released_edges), (1, 3, 1));
}

#[test]
fn authoritative_result_identical_across_30_60_144hz_frame_organization() {
    let mut reports = Vec::new();
    for presentation_hz in [30u64, 60, 144] {
        let mut runtime = runtime_with_counter(DEFAULT_STEP_HZ, DEFAULT_MAX_STEPS_PER_FRAME);
        runtime.enable_trace(32);
        runtime.push_input_at_step(10, press(KEY_SPACE)).unwrap();
        runtime.push_input_at_step(13, release(KEY_SPACE)).unwrap();
        let dts = frame_dts(presentation_hz);
        for dt in &dts {
            let report = runtime.frame(*dt).unwrap();
            let _ = report;
        }
        let counters = runtime.counters().clone();
        assert_eq!(counters.steps_committed, 600, "presentation {} Hz", presentation_hz);
        assert_eq!(counters.frames_completed, 10 * presentation_hz);
        assert_eq!(counters.frame_end_runs, counters.frames_completed, "zero-step frames still run FrameEnd");
        assert_eq!(counters.script_query_refreshes, counters.frames_completed, "every frame refreshes script queries");
        assert_eq!(counters.draw_prepares, counters.frames_completed);
        assert_eq!(counters.late_inputs, 0);
        assert_eq!(runtime.delivered_inputs().len(), 2);
        if presentation_hz == 30 {
            assert!(counters.max_steps_in_frame >= 2, "30 Hz frames carry multiple 60 Hz steps, got max {}", counters.max_steps_in_frame);
            assert_eq!(counters.zero_step_frames, 0);
        }
        if presentation_hz == 144 {
            assert!(counters.zero_step_frames > 0, "144 Hz frames include zero-step frames");
            assert!(counters.max_steps_in_frame >= 1);
        }
        let state = counter_of(&runtime);
        assert_eq!((state.pressed_edges, state.held_steps, state.released_edges), (1, 3, 1));
        let last = runtime.last_phase_record().expect("last record");
        assert_eq!(last.phase, Phase::DrawPrepare);
        assert_eq!(runtime.status(), &RuntimeStatus::Running);
        reports.push((presentation_hz, counters.steps_committed, state.pressed_edges, state.held_steps, state.released_edges));
    }
    let authoritative: Vec<_> = reports.iter().map(|(_, steps, p, h, r)| (*steps, *p, *h, *r)).collect();
    assert_eq!(authoritative, vec![(600, 1, 3, 1); 3]);
}

#[test]
fn zero_step_frame_runs_frame_end_and_refreshes_script_queries() {
    let mut runtime = runtime_with_counter(DEFAULT_STEP_HZ, DEFAULT_MAX_STEPS_PER_FRAME);
    runtime.enable_trace(16);
    let info = runtime.begin_frame(1_000_000).unwrap();
    assert_eq!(info.planned_steps, 0);
    let mut phases = Vec::new();
    loop {
        match runtime.run_next_phase() {
            Advance::Phase { step, phase, .. } => {
                assert!(step.is_none(), "frame boundary phases carry no step");
                phases.push(phase);
            }
            Advance::FrameComplete { committed_steps, .. } => {
                assert_eq!(committed_steps, 0);
                break;
            }
            other => panic!("unexpected advance: {other:?}"),
        }
    }
    // DrawPrepare 是帧的最后一个相位，其完成直接以 FrameComplete 返回，但仍记录在 trace 与 last_phase_record。
    assert_eq!(phases, vec![Phase::FrameEnd]);
    let trace_phases: Vec<Phase> = runtime.trace().iter().map(|record| record.phase).collect();
    assert_eq!(trace_phases, vec![Phase::FrameEnd, Phase::DrawPrepare]);
    let counters = runtime.counters();
    assert_eq!(counters.steps_committed, 0);
    assert_eq!(counters.zero_step_frames, 1);
    assert_eq!(counters.frame_end_runs, 1);
    assert_eq!(counters.script_query_refreshes, 1);
    assert_eq!(counters.draw_prepares, 1);
    assert_eq!(counters.frame_end_scene_commands, 0);
    assert_eq!(runtime.trace().len(), 2);
    assert_eq!(runtime.trace()[0].phase, Phase::FrameEnd);
    assert_eq!(runtime.trace()[0].step, None);
    assert_eq!(runtime.last_phase_record().unwrap().phase, Phase::DrawPrepare);
}

#[test]
fn multi_step_frame_delivers_each_substep_input_before_its_systems() {
    let mut runtime = runtime_with_counter(DEFAULT_STEP_HZ, DEFAULT_MAX_STEPS_PER_FRAME);
    runtime.push_input_at_step(1, press(KEY_SPACE)).unwrap();
    runtime.push_input_at_step(2, release(KEY_SPACE)).unwrap();
    runtime.push_input_at_step(3, press(KEY_SPACE)).unwrap();
    let report = runtime.frame(50_000_000).expect("three planned steps");
    assert_eq!(report.planned_steps, 3);
    assert_eq!(report.committed_steps, 3);
    assert!(!report.clamped);
    assert_eq!(runtime.counters().steps_committed, 3);
    assert_eq!(runtime.counters().frames_completed, 1);
    assert_eq!(runtime.counters().frame_end_runs, 1, "FrameEnd runs once per visual frame");
    let state = counter_of(&runtime);
    assert_eq!((state.pressed_edges, state.held_steps, state.released_edges), (2, 2, 1));
    assert_eq!(state.log, vec![(1, 1, 1, 0), (2, 1, 1, 1), (3, 2, 2, 1)]);
    assert_eq!(runtime.delivered_inputs().len(), 3);
    assert_eq!(runtime.pending_inputs().len(), 0);
}

#[test]
fn clamp_drops_excess_steps_and_keeps_later_inputs_for_the_real_step() {
    let mut runtime = runtime_with_counter(DEFAULT_STEP_HZ, 2);
    runtime.push_input_at_step(3, press(KEY_SPACE)).unwrap();
    let report = runtime.frame(100_000_000).expect("six elapsed steps clamped to two");
    assert_eq!(report.planned_steps, 2);
    assert_eq!(report.committed_steps, 2);
    assert!(report.clamped);
    assert_eq!(report.dropped_steps, 4);
    let counters = runtime.counters().clone();
    assert_eq!(counters.steps_committed, 2);
    assert_eq!(counters.clamped_frames, 1);
    assert_eq!(counters.dropped_steps_total, 4);
    assert_eq!(counters.max_steps_in_frame, 2);
    assert_eq!(runtime.pending_inputs().len(), 1, "step 3 input is not delivered for dropped steps");
    assert_eq!(counter_of(&runtime).pressed_edges, 0);

    let next = runtime.frame(16_666_667).expect("next frame reaches step 3");
    assert_eq!(next.planned_steps, 1);
    assert_eq!(runtime.counters().steps_committed, 3);
    assert_eq!(counter_of(&runtime).pressed_edges, 1);
    assert_eq!(runtime.pending_inputs().len(), 0);
}

#[test]
fn input_queue_rejects_zero_step_and_mixed_sources() {
    let mut runtime = Runtime::new();
    assert_eq!(runtime.push_input_at_step(0, press(KEY_SPACE)), Err(RuntimeError::Input(InputError::ZeroStep)));
    runtime.push_input_at_step(1, press(KEY_SPACE)).unwrap();
    assert_eq!(
        runtime.push_input_at_step(1, InputEventKind::Command { name: "spawn".into(), payload: "unit".into() }),
        Err(RuntimeError::Input(InputError::MixedSource))
    );

    let mut commands_first = Runtime::new();
    commands_first.push_input_at_step(1, InputEventKind::Command { name: "spawn".into(), payload: "unit".into() }).unwrap();
    assert_eq!(commands_first.push_input_at_step(1, press(KEY_SPACE)), Err(RuntimeError::Input(InputError::MixedSource)));
}

#[test]
fn script_event_handlers_run_and_missing_handler_fails_the_step() {
    let mut runtime = runtime_with_counter(DEFAULT_STEP_HZ, DEFAULT_MAX_STEPS_PER_FRAME);
    runtime.register_script_handler("ping", |world: &mut World, event: &ScriptEvent| {
        let state = world.resources.get_mut::<CounterState>().expect("counter state");
        state.ping += 1;
        assert_eq!(event.payload, "payload");
        Ok(())
    });
    runtime.queue_script_event("ping", "payload");
    let dt = runtime.step_nanos_ceil();
    runtime.frame(dt).unwrap();
    assert_eq!(counter_of(&runtime).ping, 1);
    assert_eq!(runtime.committed_events().len(), 1);
    assert_eq!(runtime.last_script_events().len(), 1);
    assert_eq!(runtime.counters().script_handler_runs, 1);
    assert_eq!(runtime.counters().script_events_committed, 1);

    runtime.queue_script_event("missing", "");
    let err = runtime.frame(dt).expect_err("unhandled event must fail");
    assert!(matches!(&err, RuntimeError::Failed(message) if message.contains("no script handler for event `missing`")), "{err:?}");
    assert_eq!(
        runtime.status(),
        &RuntimeStatus::Failed { phase: Phase::ScriptEvents, step: Some(2), message: "no script handler for event `missing`".to_string() }
    );
    assert!(!runtime.is_running());
    assert_eq!(runtime.begin_frame(dt), Err(RuntimeError::NotRunning));
    assert_eq!(runtime.counters().frame_end_runs, 1, "failed frame does not run FrameEnd");

    let mut failing = runtime_with_counter(DEFAULT_STEP_HZ, DEFAULT_MAX_STEPS_PER_FRAME);
    failing.register_script_handler("boom", |_world: &mut World, _event: &ScriptEvent| Err("kaboom".to_string()));
    failing.queue_script_event("boom", "");
    let err = failing.frame(dt).expect_err("handler error must fail");
    assert!(matches!(&err, RuntimeError::Failed(message) if message.contains("boom") && message.contains("kaboom")), "{err:?}");
    assert!(matches!(failing.status(), RuntimeStatus::Failed { phase: Phase::ScriptEvents, step: Some(1), .. }));
}

#[test]
fn exit_command_finishes_current_frame_then_rejects_next_frame() {
    let mut runtime = runtime_with_counter(DEFAULT_STEP_HZ, DEFAULT_MAX_STEPS_PER_FRAME);
    runtime.enable_trace(32);
    runtime.push_input_at_step(2, press(KEY_SPACE)).unwrap();
    runtime.queue_command(RuntimeCommand::Exit { code: 7 });
    let report = runtime.frame(50_000_000).expect("exit still completes the frame");
    assert_eq!(report.planned_steps, 3);
    assert_eq!(report.committed_steps, 1, "remaining planned steps are skipped after exit");
    assert_eq!(runtime.counters().steps_committed, 1);
    assert_eq!(runtime.status(), &RuntimeStatus::Exited { code: 7 });
    assert_eq!(runtime.exit_code(), Some(7));
    assert_eq!(runtime.counters().frame_end_runs, 1);
    assert_eq!(runtime.counters().draw_prepares, 1);
    assert_eq!(runtime.last_phase_record().unwrap().phase, Phase::DrawPrepare);
    assert_eq!(runtime.pending_inputs().len(), 1, "step 2 input never delivered");
    assert_eq!(runtime.committed_commands(), &[RuntimeCommand::Exit { code: 7 }]);
    let phases: Vec<Phase> = runtime.trace().iter().map(|record| record.phase).collect();
    assert_eq!(phases, vec![Phase::Input, Phase::Systems, Phase::ScriptEvents, Phase::CommandCommit, Phase::FrameEnd, Phase::DrawPrepare]);
    assert_eq!(runtime.frame(runtime_step_nanos()), Err(RuntimeError::NotRunning));
    assert_eq!(runtime.counters().steps_committed, 1);
}

fn runtime_step_nanos() -> u64 {
    16_666_667
}

#[test]
fn system_mailbox_command_commits_in_same_step() {
    let mut runtime = Runtime::with_clock(DEFAULT_STEP_HZ, DEFAULT_MAX_STEPS_PER_FRAME).unwrap();
    runtime.add_system_fn("spawn-request", |world: &mut World| {
        let step = world.resources.get::<StepContext>().map(|context| context.step);
        if step == Some(2) {
            if let Some(mailbox) = world.resources.get_mut::<StepMailbox>() {
                mailbox.commands.push(RuntimeCommand::Custom { name: "spawn".into(), payload: "unit".into() });
            }
        }
    });
    runtime.enable_trace(64);
    let dt = runtime.step_nanos_ceil();
    for _ in 0..3 {
        runtime.frame(dt).unwrap();
    }
    assert_eq!(runtime.committed_commands(), &[RuntimeCommand::Custom { name: "spawn".into(), payload: "unit".into() }]);
    assert_eq!(runtime.counters().commands_committed, 1);
    assert_eq!(runtime.counters().steps_committed, 3);
    let commit_records: Vec<_> = runtime.trace().iter().filter(|record| record.phase == Phase::CommandCommit).collect();
    assert_eq!(commit_records.len(), 3);
    assert_eq!(commit_records[0].commands, 0);
    assert_eq!(commit_records[1].commands, 1);
    assert_eq!(commit_records[2].commands, 0);
}

#[test]
fn script_event_from_systems_runs_same_step_and_can_commit_command() {
    let mut runtime = runtime_with_counter(DEFAULT_STEP_HZ, DEFAULT_MAX_STEPS_PER_FRAME);
    runtime.add_system_fn("emit", |world: &mut World| {
        if let Some(mailbox) = world.resources.get_mut::<StepMailbox>() {
            mailbox.script_events.push(ScriptEvent::new("ping", "from-system"));
        }
    });
    runtime.register_script_handler("ping", |world: &mut World, _event: &ScriptEvent| {
        if let Some(state) = world.resources.get_mut::<CounterState>() {
            state.ping += 1;
        }
        if let Some(mailbox) = world.resources.get_mut::<StepMailbox>() {
            mailbox.commands.push(RuntimeCommand::Custom { name: "from_event".into(), payload: "ok".into() });
        }
        Ok(())
    });
    runtime.enable_trace(32);
    let dt = runtime.step_nanos_ceil();
    runtime.frame(dt).unwrap();
    assert_eq!(counter_of(&runtime).ping, 1);
    assert_eq!(runtime.committed_events().len(), 1);
    assert_eq!(runtime.committed_commands(), &[RuntimeCommand::Custom { name: "from_event".into(), payload: "ok".into() }]);
    let phases: Vec<Phase> = runtime.trace().iter().map(|record| record.phase).collect();
    assert_eq!(phases, vec![Phase::Input, Phase::Systems, Phase::ScriptEvents, Phase::CommandCommit, Phase::FrameEnd, Phase::DrawPrepare]);
    assert_eq!(runtime.last_phase_record().unwrap().phase, Phase::DrawPrepare);

    runtime.begin_frame(dt).unwrap();
    assert_eq!(runtime.last_phase_record().unwrap().phase, Phase::DrawPrepare, "begin_frame does not clear last record");
    match runtime.run_next_phase() {
        Advance::Phase { phase: Phase::Input, step: Some(2), .. } => {}
        other => panic!("unexpected advance: {other:?}"),
    }
    assert_eq!(runtime.last_phase_record().unwrap().phase, Phase::Input);
}

#[test]
fn trace_is_bounded_and_keeps_last_phase_record() {
    let mut runtime = runtime_with_counter(DEFAULT_STEP_HZ, DEFAULT_MAX_STEPS_PER_FRAME);
    runtime.enable_trace(3);
    let dt = runtime.step_nanos_ceil();
    runtime.frame(dt).unwrap();
    assert_eq!(runtime.trace().len(), 3);
    let phases: Vec<Phase> = runtime.trace().iter().map(|record| record.phase).collect();
    assert_eq!(phases, vec![Phase::CommandCommit, Phase::FrameEnd, Phase::DrawPrepare]);
    assert_eq!(runtime.trace().back(), runtime.last_phase_record());
    runtime.frame(dt).unwrap();
    assert_eq!(runtime.trace().len(), 3);
    assert_eq!(runtime.trace().back().unwrap().frame, 2);
    runtime.disable_trace();
    runtime.frame(dt).unwrap();
    assert_eq!(runtime.trace().len(), 3, "disabled trace does not grow");
    assert_eq!(runtime.last_phase_record().unwrap().frame, 3);
}

#[test]
fn live_record_visible_between_phases_without_step_commit() {
    let mut runtime = runtime_with_counter(DEFAULT_STEP_HZ, DEFAULT_MAX_STEPS_PER_FRAME);
    runtime.push_input_at_step(1, press(KEY_SPACE)).unwrap();
    let dt = runtime.step_nanos_ceil();
    runtime.begin_frame(dt).unwrap();
    assert_eq!(runtime.run_next_phase(), Advance::Phase { frame: 1, step: Some(1), phase: Phase::Input });
    assert_eq!(runtime.run_next_phase(), Advance::Phase { frame: 1, step: Some(1), phase: Phase::Systems });
    let record = runtime.last_phase_record().expect("systems record");
    assert_eq!(record.phase, Phase::Systems);
    assert_eq!(record.step, Some(1));
    assert_eq!(record.pressed, vec![KEY_SPACE]);
    assert_eq!(record.committed_step, 0);
    assert_eq!(runtime.counters().steps_committed, 0);
    assert_eq!(runtime.input_snapshot().held, vec![KEY_SPACE]);
    assert_eq!(counter_of(&runtime).pressed_edges, 1);
    assert_eq!(runtime.run_next_phase(), Advance::Phase { frame: 1, step: Some(1), phase: Phase::ScriptEvents });
    assert_eq!(runtime.counters().steps_committed, 0);
    assert_eq!(runtime.run_next_phase(), Advance::Phase { frame: 1, step: Some(1), phase: Phase::CommandCommit });
    assert_eq!(runtime.counters().steps_committed, 1);
}

#[test]
fn duplicate_press_and_release_do_not_add_extra_edges() {
    let mut runtime = runtime_with_counter(DEFAULT_STEP_HZ, DEFAULT_MAX_STEPS_PER_FRAME);
    runtime.push_input_at_step(1, press(KEY_SPACE)).unwrap();
    runtime.push_input_at_step(2, press(KEY_SPACE)).unwrap();
    runtime.push_input_at_step(3, release(KEY_SPACE)).unwrap();
    runtime.push_input_at_step(4, release(KEY_SPACE)).unwrap();
    let dt = runtime.step_nanos_ceil();
    for _ in 0..4 {
        runtime.frame(dt).unwrap();
    }
    let state = counter_of(&runtime);
    assert_eq!(state.pressed_edges, 1);
    assert_eq!(state.released_edges, 1);
    assert_eq!(state.held_steps, 2);
    assert_eq!(state.log, vec![(1, 1, 1, 0), (2, 1, 2, 0), (3, 1, 2, 1)]);
}

#[test]
fn frame_report_exposes_requested_steps_remainder_and_drop_policy() {
    let mut runtime = Runtime::with_clock(60, 16).expect("clock");
    let reports = frame_dts(60);
    let mut total_committed = 0u64;
    for (index, dt) in reports.into_iter().enumerate() {
        let report = runtime.frame(dt).unwrap();
        assert_eq!(report.frame, index as u64 + 1);
        assert_eq!(report.input_ns, dt);
        assert_eq!(report.max_substeps, 16);
        assert_eq!(report.drop_policy.as_str(), "drop_excess_whole_steps");
        assert!(!report.clamped);
        assert_eq!(report.dropped_steps, 0);
        total_committed += u64::from(report.committed_steps);
        assert_eq!(report.requested_steps, u64::from(report.planned_steps));
    }
    assert_eq!(total_committed, 600, "one second at 60 Hz keeps exact logical steps");
    assert_eq!(runtime.counters().steps_committed, 600);
    assert_eq!(runtime.counters().clamped_frames, 0);
    assert_eq!(runtime.counters().dropped_steps_total, 0);
}

#[test]
fn frame_report_records_truncation_and_keeps_substep_remainder() {
    let mut runtime = Runtime::with_clock(60, 2).expect("clock");
    let report = runtime.frame(100_000_000).unwrap();
    assert_eq!(report.requested_steps, 6);
    assert_eq!(report.planned_steps, 2);
    assert_eq!(report.committed_steps, 2);
    assert_eq!(report.max_substeps, 2);
    assert!(report.clamped);
    assert_eq!(report.dropped_steps, 4);
    assert_eq!(report.remainder_ns, 0);
    assert_eq!(report.drop_policy.as_str(), "drop_excess_whole_steps");

    let next = runtime.frame(16_666_667).unwrap();
    assert_eq!(next.requested_steps, 1);
    assert_eq!(next.planned_steps, 1);
    assert_eq!(next.committed_steps, 1);
    assert!(!next.clamped);
    assert_eq!(next.remainder_ns, 0, "1/60 s ceil leaves 20 scaled units = 0 ns floor");
    assert_eq!(next.remainder_scaled, 20);
    assert_eq!(next.input_ns, 16_666_667);
}

#[test]
fn explicit_steps_plan_runs_host_decided_steps_and_keeps_fixed_clock_remainder() {
    let mut runtime = runtime_with_counter(60, 8);
    // 宿主权威时钟决定本帧步数：固定时钟的余量不参与步数决策。
    let info = runtime.begin_frame_with_steps(3, 50_000_000).unwrap();
    assert_eq!(info.planned_steps, 3);
    assert_eq!(info.requested_steps, 3);
    assert!(!info.clamped);
    assert_eq!(info.dropped_steps, 0);
    let mut committed = 0u32;
    loop {
        match runtime.run_next_phase() {
            Advance::Phase { .. } => committed += 1,
            Advance::FrameComplete { committed_steps, planned_steps, .. } => {
                assert_eq!(planned_steps, 3);
                assert_eq!(committed_steps, 3);
                break;
            }
            other => panic!("unexpected advance {other:?}"),
        }
    }
    assert_eq!(runtime.counters().steps_committed, 3);
    assert_eq!(counter_of(&runtime).held_steps, 0);

    // 零步帧仍走 FrameEnd/DrawPrepare 并发布帧末刷新。
    let end = runtime.frame(0).unwrap();
    let _ = end;
    let zero = runtime.begin_frame_with_steps(0, 16_000_000).unwrap();
    assert_eq!(zero.planned_steps, 0);
    loop {
        match runtime.run_next_phase() {
            Advance::Phase { .. } => {}
            Advance::FrameComplete { planned_steps, committed_steps, .. } => {
                assert_eq!(planned_steps, 0);
                assert_eq!(committed_steps, 0);
                break;
            }
            other => panic!("unexpected advance {other:?}"),
        }
    }
    assert_eq!(runtime.counters().steps_committed, 3);

    // 暂停的运行时即使宿主给出步数也规划零步。
    runtime.clock_mut().set_paused(true);
    let paused = runtime.begin_frame_with_steps(4, 16_000_000).unwrap();
    assert_eq!(paused.planned_steps, 0);
    loop {
        match runtime.run_next_phase() {
            Advance::Phase { .. } => {}
            Advance::FrameComplete { .. } => break,
            other => panic!("unexpected advance {other:?}"),
        }
    }
    assert_eq!(runtime.counters().steps_committed, 3);
}
