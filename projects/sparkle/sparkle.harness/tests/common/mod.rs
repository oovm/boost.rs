//! 测试夹具：计数插件、场景适配器与调试驱动器构造。
#![allow(dead_code)]

use sparkle_ecs::World;
use sparkle_harness::{
    Capabilities, Expectation, FramePlan, HarnessError, HeadlessDriver, Inspectors, ProbeValue, Scenario, ScenarioSpec, TestMode, Tolerance,
};
use sparkle_runtime::{
    InputEventKind, InputSnapshot, InputSource, KEY_SPACE, KeyCode, Runtime, RuntimeCommand, ScriptEvent, StepContext, StepMailbox,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CounterState {
    pub pressed_edges: u64,
    pub held_steps: u64,
    pub released_edges: u64,
    pub commands_seen: u64,
    pub ping_count: u64,
}

pub fn press(code: KeyCode) -> InputEventKind {
    InputEventKind::Key { code, pressed: true }
}

pub fn release(code: KeyCode) -> InputEventKind {
    InputEventKind::Key { code, pressed: false }
}

pub fn counter_of(world: &World) -> CounterState {
    world.resources.get::<CounterState>().cloned().unwrap_or_default()
}

pub fn counter_system(world: &mut World) {
    let snapshot = world.resources.get::<InputSnapshot>().cloned().unwrap_or_default();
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
    state.commands_seen += snapshot.commands.len() as u64;
}

pub fn register_counter_probes(inspectors: &mut Inspectors) {
    inspectors.insert("pressed_edges", |world| ProbeValue::Int(counter_of(world).pressed_edges as i64));
    inspectors.insert("held_steps", |world| ProbeValue::Int(counter_of(world).held_steps as i64));
    inspectors.insert("released_edges", |world| ProbeValue::Int(counter_of(world).released_edges as i64));
    inspectors.insert("commands_seen", |world| ProbeValue::Int(counter_of(world).commands_seen as i64));
    inspectors.insert("ping_count", |world| ProbeValue::Int(counter_of(world).ping_count as i64));
}

pub fn counter_runtime(hz: u32, max_steps_per_frame: u32) -> Result<Runtime, HarnessError> {
    let mut runtime = Runtime::with_clock(hz, max_steps_per_frame).map_err(|err| HarnessError::Scenario(err.to_string()))?;
    runtime.world_mut().resources.insert(CounterState::default());
    runtime.add_system_fn("counter", counter_system);
    runtime.register_script_handler("ping", |world: &mut World, _event: &ScriptEvent| {
        world.resources.get_mut::<CounterState>().expect("counter state").ping_count += 1;
        Ok(())
    });
    runtime.register_script_handler("boom", |_world: &mut World, _event: &ScriptEvent| Err("kaboom".to_string()));
    Ok(runtime)
}

pub fn debug_driver(spec: &ScenarioSpec) -> HeadlessDriver {
    let runtime = counter_runtime(spec.step_hz, spec.max_steps_per_frame).expect("runtime");
    let mut driver = HeadlessDriver::new(runtime);
    driver.runtime_mut().enable_trace(8192);
    register_counter_probes(driver.inspectors_mut());
    driver.prepare_inputs(spec).expect("prepare inputs");
    driver
}

pub fn press_release_spec(case: &str) -> ScenarioSpec {
    let mut spec = ScenarioSpec::new("counter", case, TestMode::Sim);
    spec.seed = 42;
    spec.plan = FramePlan::Steps(60);
    spec.inputs = vec![(10, press(KEY_SPACE)), (13, release(KEY_SPACE))];
    spec
}

pub fn exact(value: i64) -> (ProbeValue, Tolerance) {
    (ProbeValue::Int(value), Tolerance::exact())
}

pub fn field_at_step(step: u64, field: &str, expected: ProbeValue) -> Expectation {
    Expectation::FieldAtStep { step, field: field.to_string(), expected, tolerance: Tolerance::exact() }
}

pub fn field_at_end(field: &str, expected: ProbeValue) -> Expectation {
    Expectation::FieldAtEnd { field: field.to_string(), expected, tolerance: Tolerance::exact() }
}

pub struct CounterScenario {
    pub spec: ScenarioSpec,
    pub expectations: Vec<Expectation>,
    pub capabilities: Capabilities,
    pub clock_override: Option<(u32, u32)>,
}

impl CounterScenario {
    pub fn new(case: &str) -> Self {
        Self {
            spec: ScenarioSpec::new("counter", case, TestMode::Sim),
            expectations: Vec::new(),
            capabilities: Capabilities::default(),
            clock_override: None,
        }
    }

    pub fn with_spec(spec: ScenarioSpec) -> Self {
        Self { spec, expectations: Vec::new(), capabilities: Capabilities::default(), clock_override: None }
    }
}

impl Scenario for CounterScenario {
    fn spec(&self) -> &ScenarioSpec {
        &self.spec
    }

    fn build(&self) -> Result<Runtime, HarnessError> {
        let (hz, max) = self.clock_override.unwrap_or((self.spec.step_hz, self.spec.max_steps_per_frame));
        counter_runtime(hz, max)
    }

    fn register_probes(&self, inspectors: &mut Inspectors) {
        register_counter_probes(inspectors);
    }

    fn expectations(&self) -> Vec<Expectation> {
        self.expectations.clone()
    }

    fn capabilities(&self) -> Capabilities {
        self.capabilities
    }
}

pub struct ExitScenario {
    pub spec: ScenarioSpec,
}

impl ExitScenario {
    pub fn new() -> Self {
        let mut spec = ScenarioSpec::new("counter", "exit-at-step-3", TestMode::Sim);
        spec.seed = 9;
        spec.plan = FramePlan::Steps(10);
        spec.inputs = vec![(10, press(KEY_SPACE))];
        Self { spec }
    }
}

impl Scenario for ExitScenario {
    fn spec(&self) -> &ScenarioSpec {
        &self.spec
    }

    fn build(&self) -> Result<Runtime, HarnessError> {
        let mut runtime = counter_runtime(self.spec.step_hz, self.spec.max_steps_per_frame)?;
        runtime.add_system_fn("exit-request", |world: &mut World| {
            if world.resources.get::<StepContext>().map(|context| context.step) == Some(3) {
                if let Some(mailbox) = world.resources.get_mut::<StepMailbox>() {
                    mailbox.commands.push(RuntimeCommand::Exit { code: 7 });
                }
            }
        });
        Ok(runtime)
    }

    fn register_probes(&self, inspectors: &mut Inspectors) {
        register_counter_probes(inspectors);
    }

    fn expectations(&self) -> Vec<Expectation> {
        vec![Expectation::ExitCode(7), Expectation::NoRuntimeFailure]
    }
}

pub struct ProductCommandScenario {
    pub spec: ScenarioSpec,
}

impl ProductCommandScenario {
    pub fn new() -> Self {
        let mut spec = ScenarioSpec::new("counter", "product-command", TestMode::Sim);
        spec.seed = 5;
        spec.plan = FramePlan::Steps(4);
        spec.input_channel = sparkle_harness::InputChannel::ProductCommand;
        spec.inputs = vec![(2, InputEventKind::Command { name: "spawn".into(), payload: "unit".into() })];
        Self { spec }
    }
}

impl Scenario for ProductCommandScenario {
    fn spec(&self) -> &ScenarioSpec {
        &self.spec
    }

    fn build(&self) -> Result<Runtime, HarnessError> {
        counter_runtime(self.spec.step_hz, self.spec.max_steps_per_frame)
    }

    fn register_probes(&self, inspectors: &mut Inspectors) {
        register_counter_probes(inspectors);
    }

    fn expectations(&self) -> Vec<Expectation> {
        vec![field_at_step(2, "commands_seen", ProbeValue::Int(1))]
    }
}

pub fn is_raw(kind: &InputEventKind) -> bool {
    kind.source() == InputSource::RawInput
}
