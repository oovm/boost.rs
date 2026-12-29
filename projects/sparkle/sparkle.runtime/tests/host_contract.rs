use std::sync::{Arc, Mutex};

use sparkle_ecs::World;
use sparkle_input::Input;
use sparkle_renderer::{DrawList, FrameCtx, FrameTiming, UiRenderBatch, WindowPump2d};
use sparkle_runtime::{
    AppExit, FrameLoopConfig, NativeGamePlugin, RenderFrame2d, RuntimeHost2d, RustPhase, SparkRuntime,
    SystemContext, SystemOrder, UiBuffer2d,
};
use sparkle_types::Color;

fn frame<'a>(input: &'a Input, dt_ns: u64) -> FrameCtx<'a> {
    FrameCtx {
        input,
        dt: dt_ns as f32 / 1_000_000_000.0,
        dt_ns,
        screen_w: 1280.0,
        screen_h: 720.0,
        dpi_scale: 1.0,
        timing: FrameTiming::default(),
    }
}

#[derive(Default)]
struct Counts {
    steps: u32,
    fixed: u32,
    render: u32,
}

struct TestPlugin {
    log: Arc<Mutex<Vec<&'static str>>>,
}

impl NativeGamePlugin for TestPlugin {
    fn build(&self, runtime: &mut SparkRuntime) {
        let input_log = self.log.clone();
        let view_log = self.log.clone();
        let intent_log = self.log.clone();
        let fixed_log = self.log.clone();
        let render_log = self.log.clone();
        runtime.add_system_ctx_with_order(
            RustPhase::PreUpdate,
            "input",
            SystemOrder { before: vec!["native/view"], ..SystemOrder::default() },
            move |ctx: &mut SystemContext<'_>| {
                input_log.lock().unwrap().push("input");
                assert!(!ctx.input.key_down(sparkle_input::Key::A));
            },
        );
        runtime.add_system_ctx_with_order(
            RustPhase::PreUpdate,
            "view",
            SystemOrder {
                after: vec!["native/input"],
                before: vec!["native/intent"],
                reads: vec!["factorio.input.actions"],
                writes: vec!["factorio.view.state"],
                ..SystemOrder::default()
            },
            move |ctx: &mut SystemContext<'_>| {
                view_log.lock().unwrap().push("view");
                assert_eq!(ctx.screen_w, 1280.0);
                assert_eq!(ctx.dpi_scale, 1.0);
                ctx.world.resources.get_mut::<Counts>().unwrap().steps += 1;
            },
        );
        runtime.add_system_ctx_with_order(
            RustPhase::PreUpdate,
            "intent",
            SystemOrder { after: vec!["native/view"], ..SystemOrder::default() },
            move |_ctx: &mut SystemContext<'_>| {
                intent_log.lock().unwrap().push("intent");
            },
        );
        runtime.add_system_ctx_with_order(
            RustPhase::FixedUpdate,
            "authority",
            SystemOrder::default(),
            move |ctx: &mut SystemContext<'_>| {
                fixed_log.lock().unwrap().push("authority");
                ctx.world.resources.get_mut::<Counts>().unwrap().fixed += 1;
                if ctx.world.resources.get::<AppExit>().is_some_and(|exit| exit.requested) {
                    // 退出请求在下一帧由 should_exit 读取。
                }
            },
        );
        runtime.add_render_fn("test_draw", move |world: &mut World, _frame: &RenderFrame2d, draw: &mut DrawList| {
            render_log.lock().unwrap().push("draw");
            world.resources.get_mut::<Counts>().unwrap().render += 1;
            draw.clear = Color { r: 0.25, g: 0.5, b: 0.75, a: 1.0 };
            world.resources.insert(UiBuffer2d { batch: Some(UiRenderBatch::new()) });
        });
    }
}

#[test]
fn plugin_registration_and_ordered_systems_run_per_logic_step() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let plugin = TestPlugin { log: log.clone() };
    let config = FrameLoopConfig::fixed_hz(60, 16);
    let mut runtime = SparkRuntime::new().with_loop_config(config.clone());
    runtime.insert_resource(Counts::default());
    runtime.register_native(&plugin);
    let mut host = RuntimeHost2d::new(runtime, config);

    let input = Input::default();
    let one_step = 16_666_667;
    host.simulate(&frame(&input, one_step));

    assert_eq!(log.lock().unwrap().as_slice(), &["input", "view", "intent", "authority"]);
    let counts = host.runtime.world().resources.get::<Counts>().unwrap();
    assert_eq!(counts.steps, 1);
    assert_eq!(counts.fixed, 1);
    assert_eq!(host.frame_loop().last_report().planned_steps, 1);
    assert_eq!(host.frame_loop().last_report().committed_steps, 1);
}

#[test]
fn fixed_hz_substeps_and_zero_step_frames_keep_explicit_reports() {
    let config = FrameLoopConfig::fixed_hz(60, 16);
    let runtime = SparkRuntime::new().with_loop_config(config.clone());
    let mut host = RuntimeHost2d::new(runtime, config);
    let input = Input::default();

    // 120 Hz 第一帧：墙钟不足一个 60 Hz 逻辑步，应产生零步帧。
    host.simulate(&frame(&input, 8_333_334));
    let first = host.frame_loop().last_report();
    assert_eq!(first.frame, 1);
    assert_eq!(first.planned_steps, 0);
    assert_eq!(first.committed_steps, 0);
    assert_eq!(first.requested_steps, 0);

    // 第二帧累计越过一个逻辑步。
    host.simulate(&frame(&input, 8_333_334));
    let second = host.frame_loop().last_report();
    assert_eq!(second.frame, 2);
    assert_eq!(second.planned_steps, 1);
    assert_eq!(second.committed_steps, 1);

    // 1 秒墙钟触达 16 子步上限，丢弃 44 步。
    host.simulate(&frame(&input, 1_000_000_000));
    let clamped = host.frame_loop().last_report();
    assert_eq!(clamped.requested_steps, 60);
    assert_eq!(clamped.planned_steps, 16);
    assert_eq!(clamped.dropped_steps, 44);
    assert!(clamped.clamped);
}

#[test]
fn paused_and_scaled_clock_plan_zero_or_scaled_steps() {
    let config = FrameLoopConfig { time_scale: 0.5, ..FrameLoopConfig::fixed_hz(60, 16) };
    let runtime = SparkRuntime::new().with_loop_config(config.clone());
    let mut host = RuntimeHost2d::new(runtime, config);
    let input = Input::default();

    host.simulate(&frame(&input, 1_000_000_000 / 30));
    let running = host.frame_loop().last_report();
    assert_eq!(running.planned_steps, 1);
    assert!(!running.paused);

    host.frame_loop_mut().set_paused(true);
    host.simulate(&frame(&input, 1_000_000_000));
    let paused = host.frame_loop().last_report();
    assert_eq!(paused.planned_steps, 0);
    assert_eq!(paused.requested_steps, 0);
    assert!(paused.paused);
    assert!(!paused.clamped);
}

#[test]
fn render_world_runs_render_schedule_and_present_ui_consumes_buffer() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let plugin = TestPlugin { log: log.clone() };
    let config = FrameLoopConfig::fixed_hz(60, 16);
    let mut runtime = SparkRuntime::new().with_loop_config(config.clone());
    runtime.insert_resource(Counts::default());
    runtime.register_native(&plugin);
    let mut host = RuntimeHost2d::new(runtime, config);

    let input = Input::default();
    host.simulate(&frame(&input, 16_666_667));
    let mut draw = DrawList::new(Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 });
    host.present_world(&mut draw);
    assert_eq!(draw.clear, Color { r: 0.25, g: 0.5, b: 0.75, a: 1.0 });
    assert_eq!(host.runtime.world().resources.get::<Counts>().unwrap().render, 1);
    assert!(host.runtime.world().resources.get::<UiBuffer2d>().unwrap().batch.is_some());

    let mut ui = UiRenderBatch::new();
    host.present_ui(&mut ui);
    assert!(host.runtime.world().resources.get::<UiBuffer2d>().unwrap().batch.is_none());
}

#[test]
fn exit_request_is_visible_to_window_pump() {
    let mut runtime = SparkRuntime::new();
    runtime.add_system(RustPhase::PreUpdate, "exit_now", |world| {
        if let Some(exit) = world.resources.get_mut::<AppExit>() {
            exit.request();
        }
    });
    let config = FrameLoopConfig::fixed_hz(60, 16);
    let mut host = RuntimeHost2d::new(runtime.with_loop_config(config.clone()), config);
    assert!(!host.should_exit());
    let input = Input::default();
    host.simulate(&frame(&input, 16_666_667));
    assert!(host.should_exit());
}

#[test]
fn generic_fixed_step_mode_accumulates_step_duration() {
    let config = FrameLoopConfig::fixed(1.0 / 120.0, 8);
    let runtime = SparkRuntime::new().with_loop_config(config.clone());
    let mut host = RuntimeHost2d::new(runtime, config);
    let input = Input::default();
    host.simulate(&frame(&input, 8_333_334));
    assert_eq!(host.frame_loop().last_report().planned_steps, 1);
    host.simulate(&frame(&input, 8_333_334));
    assert_eq!(host.frame_loop().last_report().planned_steps, 1);
}
