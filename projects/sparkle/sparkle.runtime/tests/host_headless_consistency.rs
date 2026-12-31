//! TR-3A：窗口泵入口与无头入口共用唯一 Runtime 内核，多逻辑步结果必须一致。

use sparkle_ecs::World;
use sparkle_input::{ButtonState, Input, Key};
use sparkle_renderer::{FrameCtx, WindowPump2d};
use sparkle_runtime::{
    FrameLoopConfig, FrameReport, FrameSnapshot, InputEventKind, InputSnapshot, KEY_SPACE, Runtime, RuntimeHost2d, RustPhase, SparkRuntime,
    StepContext,
};

#[derive(Debug, Clone, PartialEq, Eq)]
struct GameState {
    steps: u64,
    pressed_events: u64,
    scene_switches: u64,
    scene: u8,
    digest: u64,
}

impl Default for GameState {
    fn default() -> Self {
        Self { steps: 0, pressed_events: 0, scene_switches: 0, scene: 0, digest: 0 }
    }
}

fn run_game_step(world: &mut World) {
    let step = world.resources.get::<StepContext>().copied().unwrap_or(StepContext { frame: 0, step: 0 });
    let input = world.resources.get::<InputSnapshot>().cloned().unwrap_or_default();
    let state = world.resources.get_mut::<GameState>().expect("GameState 已注册");
    state.steps += 1;
    state.pressed_events += input.pressed.len() as u64;
    if input.pressed.contains(&KEY_SPACE) {
        state.scene_switches += 1;
        state.scene ^= 1;
    }
    state.digest = state
        .digest
        .wrapping_mul(6364136223846793005)
        .wrapping_add(step.step ^ (u64::from(state.scene) << 32) ^ ((input.pressed.len() as u64) << 8));
}

fn schedule_inputs(runtime: &mut Runtime) {
    runtime.push_input_at_step(2, InputEventKind::Key { code: KEY_SPACE, pressed: true }).unwrap();
    runtime.push_input_at_step(3, InputEventKind::PointerMove { x: 320.0, y: 180.0 }).unwrap();
    runtime.push_input_at_step(4, InputEventKind::Key { code: KEY_SPACE, pressed: false }).unwrap();
    runtime.push_input_at_step(5, InputEventKind::PointerButton { button: 0, pressed: true }).unwrap();
    runtime.push_input_at_step(5, InputEventKind::PointerButton { button: 0, pressed: false }).unwrap();
}

fn frame_ctx(dt_ns: u64) -> FrameCtx<'static> {
    FrameCtx {
        input: Box::leak(Box::new(Input::default())),
        dt: dt_ns as f32 / 1_000_000_000.0,
        dt_ns,
        screen_w: 1280.0,
        screen_h: 720.0,
        dpi_scale: 1.0,
        timing: Default::default(),
    }
}

fn extract_state(world: &World) -> GameState {
    world.resources.get::<GameState>().cloned().expect("GameState 存在")
}

fn state_of(runtime: &Runtime) -> GameState {
    extract_state(runtime.world())
}

#[test]
fn window_pump_and_headless_entry_share_committed_steps_inputs_and_state() {
    let config = FrameLoopConfig::fixed_hz(60, 5);
    let frame_dts = [20_000_000u64, 35_000_000, 16_000_000, 40_000_000, 17_000_000, 50_000_000];

    // 无头入口：直接 Runtime::frame。
    let mut headless = Runtime::with_loop_config(config.clone()).unwrap();
    headless.world_mut().resources.insert(GameState::default());
    headless.add_system_fn("game_step", run_game_step);
    schedule_inputs(&mut headless);

    // 窗口泵入口：RuntimeHost2d 通过 WindowPump2d::simulate。
    let host_runtime = SparkRuntime::new().with_loop_config(config.clone());
    let mut host = RuntimeHost2d::new(host_runtime, config);
    host.runtime.insert_resource(GameState::default());
    host.runtime.add_system(RustPhase::FixedUpdate, "game_step", run_game_step);
    {
        let core = host.runtime.core_runtime_mut();
        core.push_input_at_step(2, InputEventKind::Key { code: KEY_SPACE, pressed: true }).unwrap();
        core.push_input_at_step(3, InputEventKind::PointerMove { x: 320.0, y: 180.0 }).unwrap();
        core.push_input_at_step(4, InputEventKind::Key { code: KEY_SPACE, pressed: false }).unwrap();
        core.push_input_at_step(5, InputEventKind::PointerButton { button: 0, pressed: true }).unwrap();
        core.push_input_at_step(5, InputEventKind::PointerButton { button: 0, pressed: false }).unwrap();
    }

    let mut headless_reports: Vec<FrameReport> = Vec::new();
    let mut host_reports: Vec<FrameReport> = Vec::new();
    for dt_ns in frame_dts {
        headless_reports.push(headless.frame(dt_ns).unwrap());
        let ctx = frame_ctx(dt_ns);
        host.simulate(&ctx);
        assert!(host.runtime.last_failure().is_none(), "宿主推进失败: {:?}", host.runtime.last_failure());
        host_reports.push(host.frame_loop().last_report());
    }

    assert_eq!(headless_reports, host_reports, "窗口泵与无头入口的每帧时钟/提交报告必须一致");

    let headless_state = state_of(&headless);
    let host_state = extract_state(host.runtime.world());
    assert_eq!(headless_state, host_state, "同一场景经两条入口推进后的状态摘要必须一致");
    assert_eq!(headless_state.scene_switches, 1);
    assert_eq!(headless_state.pressed_events, 1);
    assert!(headless_state.steps >= 6, "输入步必须都已推进到，实际 {} 步", headless_state.steps);
    assert_eq!(headless_state.scene, 1);

    let a = headless.counters();
    let b = host.runtime.core_runtime().counters();
    assert_eq!(a.steps_committed, b.steps_committed);
    assert_eq!(a.frames_completed, b.frames_completed);
    assert_eq!(a.inputs_delivered, b.inputs_delivered);
    assert_eq!(a.inputs_delivered, 5);
    assert_eq!(headless_state.steps, a.steps_committed);
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct BridgeCounts {
    pressed: u64,
    down_steps: u64,
    released: u64,
}

#[test]
fn core_driven_runtime_bridges_key_edges_into_product_frame_input() {
    let config = FrameLoopConfig::fixed_hz(60, 5);
    let runtime = SparkRuntime::new().with_loop_config(config);
    let mut core = runtime.into_core_runtime();
    core.world_mut().resources.insert(BridgeCounts::default());
    core.world_mut().resources.insert(FrameSnapshot::empty());
    core.add_system_fn("bridge_counter", |world| {
        let input = world.resources.get::<FrameSnapshot>().cloned().unwrap_or_else(FrameSnapshot::empty).input;
        let counts = world.resources.get_mut::<BridgeCounts>().expect("bridge counts");
        if input.key_pressed(Key::D) {
            counts.pressed += 1;
        }
        if input.key_down(Key::D) {
            counts.down_steps += 1;
        }
        if input.key_released(Key::D) {
            counts.released += 1;
        }
    });
    core.push_input_at_step(10, InputEventKind::Key { code: Key::D.code() as u32, pressed: true }).unwrap();
    core.push_input_at_step(13, InputEventKind::Key { code: Key::D.code() as u32, pressed: false }).unwrap();
    for _ in 0..15 {
        core.frame(16_666_667).unwrap();
    }
    let counts = core.world().resources.get::<BridgeCounts>().cloned().expect("bridge counts");
    assert_eq!(counts, BridgeCounts { pressed: 1, down_steps: 3, released: 1 });
}

#[derive(Debug, Clone, Default, PartialEq)]
struct HostStepInput {
    pressed: u64,
    down: u64,
    released: u64,
    wheel: f32,
    text: String,
    mouse_dx: f32,
}

fn record_host_input(runtime: &mut SparkRuntime) -> Vec<HostStepInput> {
    runtime.insert_resource(Vec::<HostStepInput>::new());
    runtime.add_system(RustPhase::FixedUpdate, "host_input_recorder", |world| {
        let input = world.resources.get::<FrameSnapshot>().cloned().unwrap_or_else(FrameSnapshot::empty).input;
        let log = world.resources.get_mut::<Vec<HostStepInput>>().expect("input log");
        log.push(HostStepInput {
            pressed: input.keys_pressed().count() as u64,
            down: [Key::D, Key::A, Key::W, Key::S].iter().filter(|key| input.key_down(**key)).count() as u64,
            released: input.keys_released().count() as u64,
            wheel: input.wheel(),
            text: input.text().to_string(),
            mouse_dx: input.mouse_delta().0,
        });
    });
    Vec::new()
}

fn drive(runtime: &mut SparkRuntime, input: &Input, dt_ns: u64) -> FrameReport {
    let ctx = FrameCtx {
        input,
        dt: dt_ns as f32 / 1_000_000_000.0,
        dt_ns,
        screen_w: 1280.0,
        screen_h: 720.0,
        dpi_scale: 1.0,
        timing: Default::default(),
    };
    runtime.advance_frame(&ctx).expect("advance frame")
}

fn host_log(runtime: &SparkRuntime) -> Vec<HostStepInput> {
    runtime.world().resources.get::<Vec<HostStepInput>>().cloned().unwrap_or_default()
}

#[test]
fn host_window_input_edges_are_delivered_once_per_logical_step() {
    let mut runtime = SparkRuntime::new().with_loop_config(FrameLoopConfig::fixed_hz(60, 5));
    record_host_input(&mut runtime);

    // I01：按下、保持、释放分别只出现一次，保持态跨步保留。
    let mut down = Input::default();
    down.on_key(Key::D, ButtonState::Pressed);
    drive(&mut runtime, &down, 20_000_000);
    down.begin_frame();
    drive(&mut runtime, &down, 20_000_000);
    down.begin_frame();
    drive(&mut runtime, &down, 20_000_000);
    down.begin_frame();
    down.on_key(Key::D, ButtonState::Released);
    drive(&mut runtime, &down, 20_000_000);
    let log = host_log(&runtime);
    assert_eq!(log.len(), 4);
    assert_eq!(log[0], HostStepInput { pressed: 1, down: 1, ..Default::default() });
    assert_eq!(log[1], HostStepInput { down: 1, ..Default::default() });
    assert_eq!(log[2], HostStepInput { down: 1, ..Default::default() });
    assert_eq!(log[3], HostStepInput { released: 1, ..Default::default() });
}

#[test]
fn zero_step_visual_frame_keeps_pressed_wheel_text_and_delta_for_next_step() {
    let mut runtime = SparkRuntime::new().with_loop_config(FrameLoopConfig::fixed_hz(60, 5));
    record_host_input(&mut runtime);

    // I02：1ms 视觉帧无逻辑步，事件不得在视觉帧结束被清除。
    let mut idle = Input::default();
    idle.on_key(Key::D, ButtonState::Pressed);
    idle.on_wheel(2.5);
    idle.on_text("a");
    idle.on_mouse_delta(4.0, 0.0);
    let report = drive(&mut runtime, &idle, 1_000_000);
    assert_eq!(report.committed_steps, 0);
    assert!(host_log(&runtime).is_empty());
    idle.begin_frame();
    let consumed = drive(&mut runtime, &idle, 20_000_000);
    assert_eq!(consumed.committed_steps, 1);
    let log = host_log(&runtime);
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].pressed, 1);
    assert_eq!(log[0].down, 1);
    assert_eq!(log[0].wheel, 2.5);
    assert_eq!(log[0].text, "a");
    assert_eq!(log[0].mouse_dx, 4.0);
    // 事件只消费一次：下一帧仅保持态。
    idle.begin_frame();
    drive(&mut runtime, &idle, 20_000_000);
    let log = host_log(&runtime);
    assert_eq!(log[1], HostStepInput { down: 1, ..Default::default() });
}

#[test]
fn multi_substep_frame_delivers_transient_edges_only_to_first_substep() {
    let mut runtime = SparkRuntime::new().with_loop_config(FrameLoopConfig::fixed_hz(60, 5));
    record_host_input(&mut runtime);

    // I03/I04：40ms 一帧产生两个子步，按下沿仅第一步可见；五步追帧同理。
    let mut input = Input::default();
    input.on_key(Key::D, ButtonState::Pressed);
    input.on_wheel(1.0);
    input.on_text("x");
    let report = drive(&mut runtime, &input, 40_000_000);
    assert_eq!(report.committed_steps, 2);
    let log = host_log(&runtime);
    assert_eq!(log[0].pressed, 1);
    assert_eq!(log[0].wheel, 1.0);
    assert_eq!(log[0].text, "x");
    assert_eq!(log[1], HostStepInput { down: 1, ..Default::default() });

    input.begin_frame();
    input.on_key(Key::A, ButtonState::Pressed);
    input.on_wheel(3.0);
    input.on_text("j");
    let report = drive(&mut runtime, &input, 100_000_000);
    assert_eq!(report.committed_steps, 5);
    let log = host_log(&runtime);
    assert_eq!(log[2].pressed, 1);
    assert_eq!(log[2].wheel, 3.0);
    assert_eq!(log[2].text, "j");
    for step in &log[3..] {
        assert_eq!(step.pressed, 0);
        assert_eq!(step.wheel, 0.0);
        assert!(step.text.is_empty());
    }
}

#[test]
fn same_frame_press_and_release_keeps_both_edges_and_pause_drops_stale_input() {
    let mut runtime = SparkRuntime::new().with_loop_config(FrameLoopConfig::fixed_hz(60, 5));
    record_host_input(&mut runtime);

    // I05：同帧按下并释放，两者都可追溯，最终保持态为抬起。
    let mut tap = Input::default();
    tap.on_key(Key::D, ButtonState::Pressed);
    tap.on_key(Key::D, ButtonState::Released);
    drive(&mut runtime, &tap, 20_000_000);
    let log = host_log(&runtime);
    assert_eq!(log[0].pressed, 1);
    assert_eq!(log[0].released, 1);
    assert_eq!(log[0].down, 0);

    // I06：暂停期间不缓存、不重放旧事件。
    runtime.core_runtime_mut().clock_mut().set_paused(true);
    let mut stale = Input::default();
    stale.on_key(Key::W, ButtonState::Pressed);
    let report = drive(&mut runtime, &stale, 20_000_000);
    assert!(report.paused);
    runtime.core_runtime_mut().clock_mut().set_paused(false);
    drive(&mut runtime, &Input::default(), 20_000_000);
    let log = host_log(&runtime);
    assert_eq!(log.last().unwrap().pressed, 0, "恢复后不得重放暂停期间事件");
}
