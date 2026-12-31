//! P1-D 可回放玩法纵切运行器：从产品传入的真实场景、原型目录与输入脚本推进 Sparkle 固定步长运行时，
//! 输出逐步快照、战斗事件与终局报告。所有规则来自场景与原型目录，运行器不注入默认玩法参数。

use std::collections::BTreeMap;
use std::fmt::Write as _;

use sparkle_runtime::{InputEventKind, RuntimeStatus};

use crate::logic::{GameEntity, ProductionState, Ra3GameRules, UnitOrder};
use crate::prototype::PrototypeCatalog;
use crate::scene::{Json, Parser, Ra3Scene, array, bool_field, number_field, object, string_field};
use crate::{AutoAcquireRule, Ra3EntityMap, Ra3State, build_runtime_with_rules, issue_production_order, state_of};

pub const SLICE_SPEC_SCHEMA: &str = "ra3.gameplay-slice-spec/v1";
pub const SLICE_REPORT_SCHEMA: &str = "ra3.gameplay-slice-report/v1";

#[derive(Debug, Clone, PartialEq)]
pub struct CombatEvent {
    pub step: u64,
    pub attacker_scene_index: usize,
    pub target_scene_index: usize,
    pub weapon_template_id: String,
    pub damage_type: String,
    pub armor_percent: f32,
    pub raw_damage: f32,
    pub damage: u32,
    pub health_before: u32,
    pub health_after: u32,
    pub killed: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CombatLog {
    pub events: Vec<CombatEvent>,
}

#[derive(Debug, Clone)]
enum ParsedInput {
    PointerMove { x: f32, y: f32 },
    PointerButton { button: u8, pressed: bool },
    Key { code: u32, pressed: bool },
    Produce { structure: u64, unit: String },
}

impl ParsedInput {
    fn to_runtime(&self) -> Option<InputEventKind> {
        match self {
            Self::PointerMove { x, y } => Some(InputEventKind::PointerMove { x: *x, y: *y }),
            Self::PointerButton { button, pressed } => Some(InputEventKind::PointerButton { button: *button, pressed: *pressed }),
            Self::Key { code, pressed } => Some(InputEventKind::Key { code: *code, pressed: *pressed }),
            Self::Produce { .. } => None,
        }
    }

    fn write_json(&self, out: &mut String) {
        match self {
            Self::PointerMove { x, y } => {
                let _ = write!(out, "{{\"kind\":\"pointer_move\",\"x\":{x},\"y\":{y}}}");
            }
            Self::PointerButton { button, pressed } => {
                let _ = write!(out, "{{\"kind\":\"pointer_button\",\"button\":{button},\"pressed\":{pressed}}}");
            }
            Self::Key { code, pressed } => {
                let _ = write!(out, "{{\"kind\":\"key\",\"code\":{code},\"pressed\":{pressed}}}");
            }
            Self::Produce { structure, unit } => {
                let _ = write!(out, "{{\"kind\":\"produce\",\"structure\":{structure},\"unit\":{}}}", escape_json(unit));
            }
        }
    }
}

#[derive(Debug, Clone)]
struct SpecInput {
    step: u64,
    input: ParsedInput,
}

#[derive(Debug, Clone)]
struct SliceSpec {
    player_owner: String,
    step_hz: u32,
    steps: u64,
    inputs: Vec<SpecInput>,
    checkpoints: Vec<u64>,
    auto_acquire: bool,
    starting_ore: i64,
}

fn parse_u64(value: f64, context: &str) -> Result<u64, String> {
    if value >= 0.0 && value <= 9_007_199_254_740_991.0 && value.fract() == 0.0 {
        Ok(value as u64)
    }
    else {
        Err(format!("{context} 必须是非负整数"))
    }
}

fn parse_finite(entries: &BTreeMap<String, Json>, field: &str, context: &str) -> Result<f32, String> {
    let value = number_field(entries, field, context)?;
    if !value.is_finite() || value < f32::MIN as f64 || value > f32::MAX as f64 {
        return Err(format!("{context}.{field} 超出有限 f32 范围"));
    }
    Ok(value as f32)
}

fn parse_spec(text: &str) -> Result<SliceSpec, String> {
    let root = Parser::new(text).parse()?;
    let entries = object(&root, "sliceSpec")?;
    let schema = string_field(entries, "schema", "sliceSpec")?;
    if schema != SLICE_SPEC_SCHEMA {
        return Err(format!("sliceSpec.schema 必须是 {SLICE_SPEC_SCHEMA}，实际 {schema}"));
    }
    let player_owner = string_field(entries, "playerOwner", "sliceSpec")?;
    let step_hz = parse_u64(number_field(entries, "stepHz", "sliceSpec")?, "sliceSpec.stepHz")?;
    if step_hz == 0 || step_hz > 10_000 {
        return Err("sliceSpec.stepHz 必须在 1..=10000".to_string());
    }
    let steps = parse_u64(number_field(entries, "steps", "sliceSpec")?, "sliceSpec.steps")?;
    if steps == 0 {
        return Err("sliceSpec.steps 必须大于 0".to_string());
    }
    let inputs_json = array(entries.get("inputs").ok_or_else(|| "sliceSpec.inputs 缺失".to_string())?, "sliceSpec.inputs")?;
    let mut inputs = Vec::with_capacity(inputs_json.len());
    for (index, item) in inputs_json.iter().enumerate() {
        let context = format!("sliceSpec.inputs[{index}]");
        let fields = object(item, &context)?;
        let step = parse_u64(number_field(fields, "step", &context)?, &format!("{context}.step"))?;
        if step > steps {
            return Err(format!("{context}.step 超过 sliceSpec.steps"));
        }
        let kind = string_field(fields, "kind", &context)?;
        let input = match kind.as_str() {
            "pointer_move" => ParsedInput::PointerMove {
                x: parse_finite(fields, "x", &context)?,
                y: parse_finite(fields, "y", &context)?,
            },
            "pointer_button" => {
                let button = parse_u64(number_field(fields, "button", &context)?, &format!("{context}.button"))?;
                if button > u8::MAX as u64 {
                    return Err(format!("{context}.button 超出 u8"));
                }
                ParsedInput::PointerButton { button: button as u8, pressed: bool_field(fields, "pressed", &context)? }
            }
            "key" => {
                let code = parse_u64(number_field(fields, "code", &context)?, &format!("{context}.code"))?;
                if code > u32::MAX as u64 {
                    return Err(format!("{context}.code 超出 u32"));
                }
                ParsedInput::Key { code: code as u32, pressed: bool_field(fields, "pressed", &context)? }
            }
            "produce" => {
                let structure = parse_u64(number_field(fields, "structure", &context)?, &format!("{context}.structure"))?;
                let unit = string_field(fields, "unit", &context)?;
                if unit.trim().is_empty() {
                    return Err(format!("{context}.unit 不能为空"));
                }
                ParsedInput::Produce { structure, unit }
            }
            other => return Err(format!("{context}.kind 不支持：{other}")),
        };
        inputs.push(SpecInput { step, input });
    }
    let mut checkpoints = Vec::new();
    if let Some(value) = entries.get("checkpoints") {
        for (index, item) in array(value, "sliceSpec.checkpoints")?.iter().enumerate() {
            let Json::Number(number) = item else {
                return Err(format!("sliceSpec.checkpoints[{index}] 必须是数字"));
            };
            checkpoints.push(parse_u64(*number, &format!("sliceSpec.checkpoints[{index}]"))?);
        }
    }
    checkpoints.sort_unstable();
    checkpoints.dedup();
    let auto_acquire = match entries.get("autoAcquire") {
        None => false,
        Some(_) => bool_field(entries, "autoAcquire", "sliceSpec")?,
    };
    let starting_ore = match entries.get("startingOre") {
        None | Some(Json::Null) => 0,
        Some(_) => {
            let value = parse_u64(number_field(entries, "startingOre", "sliceSpec")?, "sliceSpec.startingOre")?;
            i64::try_from(value).map_err(|_| "sliceSpec.startingOre 超出 i64 范围".to_string())?
        }
    };
    Ok(SliceSpec { player_owner, step_hz: step_hz as u32, steps, inputs, checkpoints, auto_acquire, starting_ore })
}

fn escape_json(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other if other.is_control() => {
                let _ = write!(out, "\\u{:04x}", other as u32);
            }
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

fn write_state_fields(out: &mut String, state: &Ra3State) {
    let _ = write!(
        out,
        "\"step\":{},\"cursorX\":{},\"cursorY\":{},\"selectedIndex\":{},\"selectedType\":{},\"selectedHealth\":{},\"selectedWorldX\":{},\"selectedWorldY\":{},\"selectedWorldZ\":{},\"selectedTerrainZ\":{},\"selectedAngle\":{},\"selectedIndices\":[{}],\"selectedCount\":{},\"selectedOrder\":{},\"selectedPathLength\":{},\"selectedPathWaypoints\":{},\"selectedGoalCellX\":{},\"selectedGoalCellY\":{},\"selectedPathBlockedCells\":{},\"lastCommand\":{},\"playerOwner\":{},\"selectedTargetIndex\":{},\"selectedTargetHealth\":{},\"selectedTargetAlive\":{},\"alivePlayerUnits\":{},\"aliveHostileUnits\":{},\"combatEventCount\":{}",
        state.step,
        state.cursor_x,
        state.cursor_y,
        state.selected_index,
        escape_json(&state.selected_type),
        state.selected_health,
        state.selected_world_x,
        state.selected_world_y,
        state.selected_world_z,
        state.selected_terrain_z,
        state.selected_angle,
        state.selected_indices.iter().map(ToString::to_string).collect::<Vec<_>>().join(","),
        state.selected_count,
        escape_json(&state.selected_order),
        state.selected_path_length,
        state.selected_path_waypoints,
        state.selected_goal_cell_x,
        state.selected_goal_cell_y,
        state.selected_path_blocked_cells,
        escape_json(&state.last_command),
        escape_json(&state.player_owner),
        state.selected_target_index,
        state.selected_target_health,
        state.selected_target_alive,
        state.alive_player_units,
        state.alive_hostile_units,
        state.combat_event_count,
    );
}

fn entity_json(world: &sparkle_ecs::World, component: &GameEntity) -> String {
    let target_scene_index = component
        .attack_target
        .and_then(|entity| world.get::<GameEntity>(entity))
        .map_or(-1i64, |target| target.scene_index as i64);
    let order = match component.order {
        UnitOrder::Idle => "idle".to_string(),
        UnitOrder::Move { .. } => "move".to_string(),
        UnitOrder::Attack { .. } => "attack".to_string(),
    };
    format!(
        "{{\"sceneIndex\":{},\"typeName\":{},\"owner\":{},\"team\":{},\"uniqueId\":{},\"mobile\":{},\"alive\":{},\"health\":{},\"maxHealth\":{},\"worldX\":{},\"worldY\":{},\"worldZ\":{},\"angle\":{},\"collisionRadius\":{},\"footprintOffsetZ\":{},\"speedWorldPerSec\":{},\"order\":{},\"targetSceneIndex\":{},\"weaponTimer\":{},\"clipRemaining\":{}}}",
        component.scene_index,
        escape_json(&component.type_name),
        escape_json(&component.owner),
        escape_json(&component.team),
        escape_json(&component.unique_id),
        component.mobile,
        component.alive,
        component.health,
        component.max_health,
        component.world_x,
        component.world_y,
        component.world_z,
        component.angle,
        component.collision_radius,
        component.footprint_offset_z,
        component.speed_world_per_sec,
        escape_json(&order),
        target_scene_index,
        component.weapon_timer,
        component.clip_remaining,
    )
}

fn write_entities_json(world: &sparkle_ecs::World, out: &mut String) {
    let Some(map) = world.resources.get::<Ra3EntityMap>() else {
        out.push_str("[]");
        return;
    };
    let mut items: Vec<(usize, String)> = map
        .entities
        .iter()
        .filter_map(|&entity| world.get::<GameEntity>(entity).map(|component| (component.scene_index, entity_json(world, component))))
        .collect();
    items.sort_by_key(|(index, _)| *index);
    out.push('[');
    for (position, (_, text)) in items.iter().enumerate() {
        if position > 0 {
            out.push(',');
        }
        out.push_str(text);
    }
    out.push(']');
}

fn snapshot_json(world: &sparkle_ecs::World, label: &str) -> String {
    let state = state_of(world);
    let mut out = String::new();
    let _ = write!(out, "{{\"label\":{},\"state\":{{", escape_json(label));
    write_state_fields(&mut out, &state);
    out.push_str("},\"entities\":");
    write_entities_json(world, &mut out);
    out.push('}');
    out
}

fn events_json(log: &CombatLog) -> String {
    let mut out = String::from("[");
    for (index, event) in log.events.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        let _ = write!(
            out,
            "{{\"step\":{},\"attackerSceneIndex\":{},\"targetSceneIndex\":{},\"weaponTemplateId\":{},\"damageType\":{},\"armorPercent\":{},\"rawDamage\":{},\"damage\":{},\"healthBefore\":{},\"healthAfter\":{},\"killed\":{}}}",
            event.step,
            event.attacker_scene_index,
            event.target_scene_index,
            escape_json(&event.weapon_template_id),
            escape_json(&event.damage_type),
            event.armor_percent,
            event.raw_damage,
            event.damage,
            event.health_before,
            event.health_after,
            event.killed,
        );
    }
    out.push(']');
    out
}

/// 执行一个可回放纵切脚本并返回完整 JSON 报告；任何输入/场景/原型错误都显式返回 `Err`。
pub fn run_gameplay_slice(scene_json: &str, catalog_json: &str, spec_json: &str) -> Result<String, String> {
    let scene = Ra3Scene::from_json(scene_json)?;
    let catalog = PrototypeCatalog::from_json(catalog_json)?;
    let spec = parse_spec(spec_json)?;
    let mut rules = Ra3GameRules::default();
    rules.player_owner = spec.player_owner.clone();
    let mut runtime = build_runtime_with_rules(&scene, &catalog, spec.step_hz, 1, rules)
        .map_err(|error| format!("slice.build_failed:{error}"))?;
    if spec.auto_acquire {
        if let Some(rule) = runtime.world_mut().resources.get_mut::<AutoAcquireRule>() {
            rule.enabled = true;
        }
    }
    if let Some(state) = runtime.world_mut().resources.get_mut::<ProductionState>() {
        state.ore.insert(spec.player_owner.clone(), spec.starting_ore);
    }
    let mut scheduled_sequences: Vec<Option<u64>> = Vec::with_capacity(spec.inputs.len());
    let mut scheduled_production = Vec::new();
    for (index, input) in spec.inputs.iter().enumerate() {
        match &input.input {
            ParsedInput::Produce { structure, unit } => {
                let structure = usize::try_from(*structure)
                    .map_err(|_| format!("sliceSpec.inputs[{index}].structure 超出 usize"))?;
                scheduled_production.push((input.step, index, structure, unit.clone()));
                scheduled_sequences.push(None);
            }
            runtime_input => {
                let sequence = runtime
                    .push_input_at_step(input.step, runtime_input.to_runtime().expect("non-produce input"))
                    .map_err(|error| format!("slice.input_schedule_failed:{}:{error}", input.step))?;
                scheduled_sequences.push(Some(sequence));
            }
        }
    }
    scheduled_production.sort_by_key(|(step, index, _, _)| (*step, *index));

    let start_snapshot = snapshot_json(runtime.world(), "start");
    let mut checkpoints: Vec<String> = Vec::new();
    let mut resolved_outcome: Option<(String, u64)> = None;
    let mut executed_steps = 0u64;
    let mut next_production = 0usize;
    for _ in 0..spec.steps {
        let upcoming_step = state_of(runtime.world()).step + 1;
        while next_production < scheduled_production.len() && scheduled_production[next_production].0 == upcoming_step {
            let (_, _, structure, unit) = &scheduled_production[next_production];
            issue_production_order(runtime.world_mut(), &catalog, *structure, unit)
                .map_err(|error| format!("slice.production_order_failed:{upcoming_step}:{error}"))?;
            next_production += 1;
        }
        let dt = runtime.step_nanos_ceil();
        runtime.frame(dt).map_err(|error| format!("slice.frame_failed:{error}"))?;
        let state = state_of(runtime.world());
        executed_steps = state.step;
        let outcome = if state.alive_player_units == 0 && state.alive_hostile_units == 0 {
            Some("stalemate")
        }
        else if state.alive_player_units == 0 {
            Some("player_defeat")
        }
        else if state.alive_hostile_units == 0 {
            Some("player_victory")
        }
        else {
            None
        };
        if resolved_outcome.is_none() {
            if let Some(name) = outcome {
                resolved_outcome = Some((name.to_string(), state.step));
            }
        }
        if spec.checkpoints.contains(&state.step) || resolved_outcome.as_ref().is_some_and(|(_, step)| *step == state.step) {
            let label = if resolved_outcome.as_ref().is_some_and(|(_, step)| *step == state.step) {
                format!("step-{}-terminal", state.step)
            }
            else {
                format!("step-{}", state.step)
            };
            checkpoints.push(snapshot_json(runtime.world(), &label));
        }
        if *runtime.status() != RuntimeStatus::Running || resolved_outcome.is_some() {
            break;
        }
    }
    let final_state = state_of(runtime.world());
    let (outcome, resolved_at_step) = resolved_outcome.unwrap_or_else(|| ("ongoing".to_string(), 0));
    let log = runtime.world().resources.get::<CombatLog>().cloned().unwrap_or_default();
    let mut out = String::new();
    let _ = write!(
        out,
        "{{\"schema\":{},\"requestedSteps\":{},\"executedSteps\":{},\"stepHz\":{},\"playerOwner\":{},\"outcome\":{},\"resolvedAtStep\":{},\"terminalState\":{{",
        escape_json(SLICE_REPORT_SCHEMA),
        spec.steps,
        executed_steps,
        spec.step_hz,
        escape_json(&spec.player_owner),
        escape_json(&outcome),
        resolved_at_step,
    );
    write_state_fields(&mut out, &final_state);
    out.push_str("},\"start\":");
    out.push_str(&start_snapshot);
    out.push_str(",\"checkpoints\":[");
    out.push_str(&checkpoints.join(","));
    out.push_str("],\"replayInputs\":[");
    for (index, input) in spec.inputs.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        let _ = write!(out, "{{\"step\":{},\"sequence\":", input.step);
        match scheduled_sequences[index] {
            Some(sequence) => {
                let _ = write!(out, "{sequence},");
            }
            None => out.push_str("null,"),
        }
        out.push_str("\"input\":");
        input.input.write_json(&mut out);
        out.push('}');
    }
    out.push_str("],\"events\":");
    out.push_str(&events_json(&log));
    let production = runtime.world().resources.get::<ProductionState>().cloned().unwrap_or_default();
    out.push_str(",\"productionEvents\":[");
    for (index, event) in production.events.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        let _ = write!(
            out,
            "{{\"step\":{},\"structureSceneIndex\":{},\"owner\":{},\"unitType\":{},\"kind\":{},\"oreAfter\":{},\"spawnedSceneIndex\":",
            event.step,
            event.structure_scene_index,
            escape_json(&event.owner),
            escape_json(&event.unit_type),
            escape_json(&event.kind),
            event.ore_after,
        );
        match event.spawned_scene_index {
            Some(value) => {
                let _ = write!(out, "{value}");
            }
            None => out.push_str("null"),
        }
        out.push('}');
    }
    out.push_str("],\"ore\":{");
    for (index, (owner, ore)) in production.ore.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        let _ = write!(out, "{}:{ore}", escape_json(owner));
    }
    out.push_str("}}");
    Ok(out)
}

#[allow(dead_code)]
fn _snapshot_for_tests(world: &sparkle_ecs::World) -> String {
    snapshot_json(world, "unit")
}

#[allow(dead_code)]
fn _bool_field_for_tests(fields: &BTreeMap<String, Json>, field: &str, context: &str) -> Result<bool, String> {
    bool_field(fields, field, context)
}
