//! P1-D 玩法纵切合同测试：原型目录严格解析、建筑占地阻挡、单位碰撞避让、武器冷却/护甲伤害/死亡/终局、贴地高度与可回放报告。

use sparkle_harness::Scenario;
use sparkle_ra3::{
    GameEntity, PrototypeCatalog, Ra3AdapterScenario, Ra3EntityMap, Ra3GameRules, Ra3Scene, UnitOrder,
    build_runtime_with_rules, run_gameplay_slice,
};

const TEST_CATALOG: &str = include_str!("fixtures/test-catalog.json");

fn object(type_name: &str, owner: &str, team: &str, id: &str, health: u32, x: f32, y: f32) -> String {
    format!(
        r#"{{"typeName":"{type_name}","worldX":{x},"worldY":{y},"worldZ":0,"angle":0,"gameplay":{{"owner":"{owner}","team":"{team}","uniqueId":"{id}","initialHealth":{health},"enabled":true,"powered":true,"targetable":true,"sleeping":false,"recruitableAI":true,"indestructible":false,"unsellable":false,"basePriority":40,"basePhase":1}}}}"#
    )
}

fn scene(objects: &[String], elevation: Option<&str>) -> String {
    let terrain = match elevation {
        None => r#""terrain": {"encoding": "hex-rows-lsb", "width": 8, "height": 8, "rowStride": 1, "impassability": "0000000000000000", "trueCount": 0}"#.to_string(),
        Some(_) => {
            let mut hex = String::new();
            for value in 1u16..=64 {
                hex.push_str(&format!("{:02x}{:02x}", value & 0xff, value >> 8));
            }
            format!(r#""terrain": {{"encoding": "hex-rows-lsb", "width": 8, "height": 8, "rowStride": 1, "impassability": "0000000000000000", "trueCount": 0, "elevationEncoding": "u16le-hex-rows", "elevationHex": "{hex}", "elevationVerticalScale": 0.0390625, "elevationWorldHeightOffset": 256, "minElevation": 1, "maxElevation": 64}}"#)
        }
    };
    let schema = if elevation.is_some() { "ra3.sparkle-scene/v5" } else { "ra3.sparkle-scene/v4" };
    format!(
        r#"{{"schema":"{schema}","map":{{"width":8,"height":8,"borderWidth":1,"cellWorldSize":10,"axes":{{"gridX":"x","gridY":"y","imageX":"x","imageY":"y","verticalRule":"imageY=(gridHeight-gridY)*scale"}}}},{terrain},"objects":[{}]}}"#,
        objects.join(",")
    )
}

/// 世界坐标到图像坐标（与 Ra3Scene::world_to_image 同式，8x8 地图）。
fn image(world_x: f32, world_y: f32) -> (f32, f32) {
    (world_x / 10.0 + 1.0, 8.0 - (world_y / 10.0 + 1.0))
}

fn click_inputs(select: Option<((f32, f32), (f32, f32))>, target: (f32, f32), button: u8) -> String {
    let mut inputs = Vec::new();
    let mut step = 1u64;
    match select {
        Some((start, end)) => {
            inputs.push(format!(r#"{{"step":{step},"kind":"pointer_move","x":{},"y":{}}}"#, start.0, start.1));
            step += 1;
            inputs.push(format!(r#"{{"step":{step},"kind":"pointer_button","button":0,"pressed":true}}"#));
            step += 1;
            inputs.push(format!(r#"{{"step":{step},"kind":"pointer_move","x":{},"y":{}}}"#, end.0, end.1));
            step += 1;
            inputs.push(format!(r#"{{"step":{step},"kind":"pointer_button","button":0,"pressed":false}}"#));
            step += 1;
        }
        None => {
            inputs.push(format!(r#"{{"step":{step},"kind":"pointer_move","x":{},"y":{}}}"#, target.0, target.1));
            step += 1;
        }
    }
    if select.is_some() {
        inputs.push(format!(r#"{{"step":{step},"kind":"pointer_move","x":{},"y":{}}}"#, target.0, target.1));
        step += 1;
    }
    inputs.push(format!(r#"{{"step":{step},"kind":"pointer_button","button":{button},"pressed":true}}"#));
    step += 1;
    inputs.push(format!(r#"{{"step":{step},"kind":"pointer_button","button":{button},"pressed":false}}"#));
    inputs.join(",")
}

fn click_select_then(select_point: (f32, f32), target: (f32, f32), button: u8) -> String {
    let mut step = 1u64;
    let mut inputs = Vec::new();
    inputs.push(format!(r#"{{"step":{step},"kind":"pointer_move","x":{},"y":{}}}"#, select_point.0, select_point.1));
    step += 1;
    inputs.push(format!(r#"{{"step":{step},"kind":"pointer_button","button":0,"pressed":true}}"#));
    step += 1;
    inputs.push(format!(r#"{{"step":{step},"kind":"pointer_button","button":0,"pressed":false}}"#));
    step += 1;
    inputs.push(format!(r#"{{"step":{step},"kind":"pointer_move","x":{},"y":{}}}"#, target.0, target.1));
    step += 1;
    inputs.push(format!(r#"{{"step":{step},"kind":"pointer_button","button":{button},"pressed":true}}"#));
    step += 1;
    inputs.push(format!(r#"{{"step":{step},"kind":"pointer_button","button":{button},"pressed":false}}"#));
    inputs.join(",")
}

fn spec(player_owner: &str, steps: u64, inputs: &str, checkpoints: &str) -> String {
    format!(
        r#"{{"schema":"ra3.gameplay-slice-spec/v1","playerOwner":"{player_owner}","stepHz":60,"steps":{steps},"inputs":[{inputs}],"checkpoints":[{checkpoints}]}}"#
    )
}

#[test]
fn prototype_catalog_is_strict_and_missing_data_fails_explicitly() {
    let catalog = PrototypeCatalog::from_json(TEST_CATALOG).expect("valid catalog");
    let tank = catalog.get("TestTank").expect("TestTank");
    assert_eq!(tank.max_health, 120);
    assert_eq!(tank.speed_world_per_sec, 60.0);
    assert_eq!(tank.weapon.as_ref().expect("weapon").template_id, "TestTankWeapon");
    assert_eq!(tank.armor.percent_for("CANNON"), 20.0);
    assert_eq!(catalog.require("TestTank").expect("require").id, "TestTank");
    assert_eq!(catalog.require("Unknown").unwrap_err(), "prototype.missing_for_scene_type:Unknown");

    // 缺 canAttack 字段必须解析失败。
    let missing_field = TEST_CATALOG.replacen(r#""canAttack": true,"#, "", 1);
    assert!(PrototypeCatalog::from_json(&missing_field).is_err(), "missing canAttack must fail");
    // 可攻击但缺 weapon 必须解析失败。
    let missing_weapon = {
        let start = TEST_CATALOG.find(r#""weapon": {"#).expect("weapon block");
        let end = TEST_CATALOG[start..].find(r#""armor": {"#).expect("armor after weapon") + start;
        format!("{}{}{}", &TEST_CATALOG[..start], r#""weapon": null, "# , &TEST_CATALOG[end..])
    };
    assert!(PrototypeCatalog::from_json(&missing_weapon).is_err(), "canAttack without weapon must fail");

    let unknown_scene = scene(&[object("UnknownType", "Allied01", "teamAllied01", "u1", 100, 15.0, 35.0)], None);
    let parsed = Ra3Scene::from_json(&unknown_scene).expect("scene");
    let error = build_runtime_with_rules(&parsed, &catalog, 60, 1, Ra3GameRules { player_owner: "Allied01".into(), step_hz: 60 })
        .err()
        .expect("missing prototype must fail");
    let error = error.to_string();
    assert!(error.contains("prototype.missing_for_scene_type:UnknownType"), "error={error}");

    let too_much_health = scene(&[object("TestTank", "Allied01", "teamAllied01", "u1", 121, 15.0, 35.0)], None);
    let parsed = Ra3Scene::from_json(&too_much_health).expect("scene");
    let error = build_runtime_with_rules(&parsed, &catalog, 60, 1, Ra3GameRules { player_owner: "Allied01".into(), step_hz: 60 })
        .err()
        .expect("initial health over prototype max must fail");
    let error = error.to_string();
    assert!(error.contains("scene.health_exceeds_prototype_max:TestTank:121:120"), "error={error}");

    let scenario = Ra3AdapterScenario::simulation("no-catalog", Ra3Scene::from_json(&unknown_scene).unwrap(), 1);
    assert!(scenario.build().is_err(), "scenario without catalog must fail");
}

#[test]
fn slice_rejects_missing_prototype_and_malformed_spec() {
    let catalog = TEST_CATALOG;
    let unknown_scene = scene(&[object("UnknownType", "Allied01", "teamAllied01", "u1", 100, 15.0, 35.0)], None);
    let valid_inputs = click_inputs(None, (2.5, 3.5), 0);
    let valid_spec = spec("Allied01", 10, &valid_inputs, "4");
    let error = run_gameplay_slice(&unknown_scene, catalog, &valid_spec).unwrap_err();
    assert!(error.contains("prototype.missing_for_scene_type:UnknownType"), "error={error}");

    let good_scene = scene(&[object("TestTank", "Allied01", "teamAllied01", "u1", 120, 15.0, 35.0)], None);
    let bad_schema = valid_spec.replace("ra3.gameplay-slice-spec/v1", "ra3.gameplay-slice-spec/v0");
    assert!(run_gameplay_slice(&good_scene, catalog, &bad_schema).is_err());
    let zero_steps = valid_spec.replace(r#""steps":10"#, r#""steps":0"#);
    assert!(run_gameplay_slice(&good_scene, catalog, &zero_steps).is_err());
    let future_input = valid_spec.replace(r#""step":1,"#, r#""step":99,"#);
    assert!(run_gameplay_slice(&good_scene, catalog, &future_input).is_err());
    let bad_catalog = TEST_CATALOG.replacen(r#""collisionRadius": 5,"#, "", 1);
    assert!(PrototypeCatalog::from_json(&bad_catalog).is_err());
}

#[test]
fn building_footprint_blocks_cells_and_unit_routes_around_to_requested_side() {
    let objects = vec![
        object("TestTank", "Allied01", "teamAllied01", "tank-1", 120, 15.0, 35.0),
        object("PowerPlant", "Allied01", "teamAllied01", "plant-1", 1000, 35.0, 35.0),
        object("TestTank", "Empire01", "teamEmpire01", "enemy-1", 120, 65.0, 55.0),
    ];
    let scene_json = scene(&objects, None);
    let start = image(15.0, 35.0);
    let target = image(55.0, 35.0);
    let inputs = click_select_then(start, target, 2);
    let spec_json = spec("Allied01", 200, &inputs, "3,200");
    let report = run_gameplay_slice(&scene_json, TEST_CATALOG, &spec_json).expect("slice runs");
    assert!(report.contains(r#""lastCommand":"move_accepted""#), "{report}");
    assert!(report.contains(r#""selectedOrder":"idle""#), "{report}");
    // 直线距离 40，建筑 3x3 格阻挡使路径必须绕行（长度 > 40）。
    let marker = r#""selectedPathLength":"#;
    let value_start = report.find(marker).expect("path length in report") + marker.len();
    let value: f32 = report[value_start..value_start + 12]
        .split(|c: char| !c.is_ascii_digit() && c != '.')
        .next()
        .unwrap()
        .parse()
        .expect("path length number");
    assert!(value > 40.5, "path must detour around building, length={value}");
    assert!(report.contains(r#""selectedPathBlockedCells":0"#), "{report}");
    assert!(report.contains(r#""outcome":"ongoing""#), "{report}");
}

#[test]
fn units_separate_when_idle_and_moving_unit_does_not_overlap_stationary_unit() {
    let scene_json = scene(
        &[
            object("TestTank", "Allied01", "teamAllied01", "a", 120, 25.0, 35.0),
            object("TestTank", "Allied01", "teamAllied01", "b", 120, 29.0, 35.0),
        ],
        None,
    );
    let catalog = PrototypeCatalog::from_json(TEST_CATALOG).unwrap();
    let scene_parsed = Ra3Scene::from_json(&scene_json).unwrap();
    let mut runtime = build_runtime_with_rules(
        &scene_parsed,
        &catalog,
        60,
        1,
        Ra3GameRules { player_owner: "Allied01".into(), step_hz: 60 },
    )
    .unwrap();
    runtime.frame(runtime.step_nanos_ceil()).unwrap();
    let entities = runtime.world().resources.get::<Ra3EntityMap>().unwrap().entities.clone();
    let (a, b) = {
        let world = runtime.world();
        let a = world.get::<GameEntity>(entities[0]).unwrap();
        let b = world.get::<GameEntity>(entities[1]).unwrap();
        ((a.world_x, a.world_y), (b.world_x, b.world_y))
    };
    let distance = ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt();
    assert!(distance >= 9.999, "idle overlapping units must separate, distance={distance}");

    // 让 a 直接执行朝 b 当前位置（停留）的移动命令，一帧后两者仍需保持至少碰撞直径间距。
    let b_pos = b;
    {
        let world = runtime.world_mut();
        let a_entity = entities[0];
        let component = world.get_mut::<GameEntity>(a_entity).unwrap();
        component.world_x = 15.0;
        component.world_y = 35.0;
        component.order = UnitOrder::Move { waypoints: vec![b_pos], next: 0 };
    }
    for _ in 0..40 {
        runtime.frame(runtime.step_nanos_ceil()).unwrap();
    }
    let world = runtime.world();
    let a = world.get::<GameEntity>(entities[0]).unwrap();
    let b = world.get::<GameEntity>(entities[1]).unwrap();
    let distance = ((a.world_x - b.world_x).powi(2) + (a.world_y - b.world_y).powi(2)).sqrt();
    assert!(distance >= 9.999, "moving unit must not overlap stationary unit, distance={distance}");
}

#[test]
fn slice_combat_uses_prototype_weapon_armor_clip_reload_and_reports_terminal_victory() {
    let scene_json = scene(
        &[
            object("TestTank", "Allied01", "teamAllied01", "tank-1", 120, 15.0, 35.0),
            object("TestTank", "Allied01", "teamAllied01", "tank-2", 120, 25.0, 35.0),
            object("TestTank", "Empire01", "teamEmpire01", "enemy-1", 120, 35.0, 35.0),
        ],
        None,
    );
    let start = image(15.0, 35.0);
    let end = image(25.0, 35.0);
    let enemy = image(35.0, 35.0);
    let drag_start = (start.0 - 1.5, start.1 - 1.0);
    let drag_end = (end.0 + 0.7, end.1 + 1.0);
    let inputs = click_inputs(Some((drag_start, drag_end)), enemy, 2);
    let spec_json = spec("Allied01", 400, &inputs, "4,30");
    let report = run_gameplay_slice(&scene_json, TEST_CATALOG, &spec_json).expect("slice runs");
    assert!(report.contains(r#""lastCommand":"attack_accepted""#), "{report}");
    assert!(report.contains(r#""outcome":"player_victory""#), "{report}");
    assert!(report.contains(r#""aliveHostileUnits":0"#), "{report}");
    assert!(report.contains(r#""alivePlayerUnits":2"#), "{report}");
    assert!(report.contains(r#""label":"step-4""#), "{report}");
    assert!(report.contains(r#""label":"step-30""#), "{report}");
    assert!(report.contains("-terminal"), "{report}");
    assert!(report.contains(r#""replayInputs":["#), "{report}");
    assert!(report.contains(r#""sequence":0"#), "{report}");
    assert!(report.contains(r#""kind":"pointer_button""#), "{report}");

    // 独立预期：伤害 8 / GUN 对 TestTank 护甲 100% / 120 生命 => 15 发致死；两单位同发、5 发换弹 1.8 秒。
    let events_marker = r#""events":["#;
    let events_text = &report[report.find(events_marker).expect("events")..];
    let event_count = events_text.matches(r#""attackerSceneIndex":"#).count();
    assert_eq!(event_count, 15, "expected exactly 15 shots to kill 120 hp at 8 damage: {events_text}");
    assert!(events_text.contains(r#""weaponTemplateId":"TestTankWeapon""#), "{events_text}");
    assert!(events_text.contains(r#""damageType":"GUN""#), "{events_text}");
    assert!(events_text.contains(r#""armorPercent":100,"#), "{events_text}");
    assert!(events_text.contains(r#""rawDamage":8,"#), "{events_text}");
    assert!(events_text.contains(r#""damage":8"#), "{events_text}");
    assert!(events_text.contains(r#""killed":true"#), "{events_text}");

    // 第二次开火应在 0.2s 冷却后（12~13 个 60Hz 步），不是每步开火。
    let step_positions: Vec<u64> = events_text
        .match_indices(r#""step":"#)
        .map(|(at, _)| {
            let rest = &events_text[at + 7..];
            rest[..rest.find(|c: char| !c.is_ascii_digit()).unwrap()].parse::<u64>().unwrap()
        })
        .collect();
    assert_eq!(step_positions.len(), 15);
    let gap = step_positions[2] - step_positions[0];
    assert!((12..=13).contains(&gap), "same-attacker firing gap must be 12..=13 steps, gap={gap}");
    // 第 5 发后换弹 1.8s ≈ 108 步：第 10、11 条事件处于换弹后的下一轮首轮。
    let reload_gap = step_positions[10] - step_positions[8];
    assert!(reload_gap >= 100, "clip reload gap after fifth round must be ~108 steps, gap={reload_gap}");

    // 同输入重跑必须逐字节一致（稳定快照与回放）。
    let rerun = run_gameplay_slice(&scene_json, TEST_CATALOG, &spec_json).expect("rerun");
    assert_eq!(report, rerun, "same inputs must produce identical slice report");
}

#[test]
fn auto_acquire_is_opt_in_and_selects_nearest_hostile_by_scene_index() {
    let scene_json = scene(
        &[
            object("TestTank", "Allied01", "teamAllied01", "tank-1", 8, 15.0, 35.0),
            object("TestTank", "Allied01", "teamAllied01", "tank-2", 8, 25.0, 35.0),
            object("TestTank", "Empire01", "teamEmpire01", "enemy-1", 8, 35.0, 35.0),
        ],
        None,
    );
    // 默认（无 autoAcquire）必须保持纯手动输入脚本行为：无订单则不开火。
    let idle_spec = spec("Allied01", 10, "", "");
    let idle_report = run_gameplay_slice(&scene_json, TEST_CATALOG, &idle_spec).expect("idle slice");
    assert!(idle_report.contains(r#""outcome":"ongoing""#), "{idle_report}");
    assert!(!idle_report.contains(r#""attackerSceneIndex":"#), "autoAcquire default must not fire: {idle_report}");

    let auto_spec = r#"{"schema":"ra3.gameplay-slice-spec/v1","playerOwner":"Allied01","stepHz":60,"steps":10,"inputs":[],"checkpoints":[],"autoAcquire":true}"#;
    let report = run_gameplay_slice(&scene_json, TEST_CATALOG, auto_spec).expect("auto slice");
    assert!(report.contains(r#""outcome":"player_victory""#), "{report}");
    let events_text = &report[report.find(r#""events":["#).expect("events")..];
    assert_eq!(events_text.matches(r#""attackerSceneIndex":"#).count(), 1, "{events_text}");
    // 场景索引 0 的玩家单位先击杀敌人；后续单位不再对已死亡目标开火，敌人也无法还击。
    assert!(events_text.contains(r#""attackerSceneIndex":0,"targetSceneIndex":2"#), "{events_text}");
    assert!(events_text.contains(r#""killed":true"#), "{events_text}");
    assert!(report.contains(r#""aliveHostileUnits":0"#), "{report}");
    assert!(report.contains(r#""alivePlayerUnits":2"#), "{report}");
    assert!(report.contains(r#""label":"step-1-terminal""#), "{report}");

    // 敌方目标选择射程内最近敌对单位，而不是只按场景索引最小者。
    let nearest_scene = scene(
        &[
            object("TestTank", "Allied01", "teamAllied01", "tank-1", 8, 15.0, 35.0),
            object("TestTank", "Allied01", "teamAllied01", "tank-2", 8, 35.0, 35.0),
            object("TestTank", "Empire01", "teamEmpire01", "enemy-1", 120, 45.0, 35.0),
        ],
        None,
    );
    let one_step = r#"{"schema":"ra3.gameplay-slice-spec/v1","playerOwner":"Allied01","stepHz":60,"steps":1,"inputs":[],"checkpoints":[],"autoAcquire":true}"#;
    let report = run_gameplay_slice(&nearest_scene, TEST_CATALOG, one_step).expect("nearest slice");
    let events_text = &report[report.find(r#""events":["#).expect("events")..];
    assert!(events_text.contains(r#""attackerSceneIndex":2,"targetSceneIndex":1"#), "{events_text}");
    assert!(report.contains(r#""alivePlayerUnits":1"#), "{report}");
    assert!(report.contains(r#""outcome":"ongoing""#), "{report}");

    // 单个低生命玩家单位对满生命敌人：敌人可还击并击杀，报告必须给出 player_defeat。
    let losing_scene = scene(
        &[
            object("TestTank", "Allied01", "teamAllied01", "tank-1", 8, 15.0, 35.0),
            object("TestTank", "Empire01", "teamEmpire01", "enemy-1", 120, 25.0, 35.0),
        ],
        None,
    );
    let report = run_gameplay_slice(&losing_scene, TEST_CATALOG, one_step).expect("defeat slice");
    assert!(report.contains(r#""outcome":"player_defeat""#), "{report}");
    assert!(report.contains(r#""attackerSceneIndex":1,"targetSceneIndex":0"#), "{report}");
    assert!(report.contains(r#""label":"step-1-terminal""#), "{report}");

    let bad_bool = auto_spec.replace(r#""autoAcquire":true"#, r#""autoAcquire":"yes""#);
    assert!(run_gameplay_slice(&scene_json, TEST_CATALOG, &bad_bool).is_err());
}

#[test]
fn production_order_spends_ore_completes_after_build_time_and_spawns_unit_entity() {
    let catalog_text = TEST_CATALOG.replacen(
        r#""weapon": null,"#,
        r#""weapon": null,"production":{"queueType":"INFANTRY","exitOffsetX":15,"exitOffsetY":0,"rallyOffsetX":20,"rallyOffsetY":0,"units":[{"unitId":"TestTank","buildTimeSeconds":0.5,"costOre":100}]},"#,
        1,
    );
    let scene_json = scene(
        &[
            object("TestTank", "Allied01", "teamAllied01", "tank-1", 120, 15.0, 35.0),
            object("PowerPlant", "Allied01", "teamAllied01", "plant-1", 1000, 35.0, 35.0),
            object("TestTank", "Allied01", "teamAllied01", "tank-2", 120, 15.0, 55.0),
            object("TestTank", "Empire01", "teamEmpire01", "enemy-1", 120, 65.0, 55.0),
        ],
        None,
    );
    let spec_json = r#"{"schema":"ra3.gameplay-slice-spec/v1","playerOwner":"Allied01","stepHz":60,"steps":60,"inputs":[{"step":2,"kind":"produce","structure":1,"unit":"TestTank"}],"checkpoints":[],"startingOre":250}"#;
    let report = run_gameplay_slice(&scene_json, &catalog_text, spec_json).expect("production slice");
    assert!(report.contains(r#""kind":"started""#), "{report}");
    assert!(report.contains(r#""step":2,"structureSceneIndex":1,"owner":"Allied01","unitType":"TestTank","kind":"started","oreAfter":150"#), "{report}");
    assert!(report.contains(r#""kind":"completed""#), "{report}");
    assert!(report.contains(r#""spawnedSceneIndex":4"#), "{report}");
    assert!(report.contains(r#""ore":{"Allied01":150}"#), "{report}");
    assert!(report.contains(r#""alivePlayerUnits":3"#), "{report}");
    assert!(report.contains(r#""outcome":"ongoing""#), "{report}");

    let busy = r#"{"schema":"ra3.gameplay-slice-spec/v1","playerOwner":"Allied01","stepHz":60,"steps":4,"inputs":[{"step":2,"kind":"produce","structure":1,"unit":"TestTank"},{"step":3,"kind":"produce","structure":1,"unit":"TestTank"}],"checkpoints":[],"startingOre":150}"#;
    let busy_report = run_gameplay_slice(&scene_json, &catalog_text, busy).expect("busy rejection");
    assert!(busy_report.contains(r#""kind":"rejected_queue_busy""#), "{busy_report}");
    assert!(busy_report.contains(r#""ore":{"Allied01":50}"#), "{busy_report}");

    let poor = r#"{"schema":"ra3.gameplay-slice-spec/v1","playerOwner":"Allied01","stepHz":60,"steps":4,"inputs":[{"step":2,"kind":"produce","structure":1,"unit":"TestTank"}],"checkpoints":[],"startingOre":50}"#;
    let poor_report = run_gameplay_slice(&scene_json, &catalog_text, poor).expect("ore rejection");
    assert!(poor_report.contains(r#""kind":"rejected_insufficient_ore""#), "{poor_report}");
    assert!(poor_report.contains(r#""spawnedSceneIndex":null"#), "{poor_report}");

    // 缺生产字段（旧目录但显式下生产命令）必须显式失败，不能静默忽略。
    let no_production = run_gameplay_slice(&scene_json, TEST_CATALOG, spec_json).unwrap_err();
    assert!(no_production.contains("production.structure_not_producer:PowerPlant"), "{no_production}");
}

#[test]
fn gameplay_world_z_is_terrain_height_plus_prototype_footprint_offset() {
    let catalog_text = TEST_CATALOG.replacen(r#""footprintOffsetZ": 0,"#, r#""footprintOffsetZ": 3,"#, 1);
    let catalog = PrototypeCatalog::from_json(&catalog_text).expect("catalog with offset");
    let scene_json = scene(&[object("TestTank", "Allied01", "teamAllied01", "tank-1", 120, 15.0, 35.0)], Some("elev"));
    let parsed = Ra3Scene::from_json(&scene_json).expect("scene");
    let terrain = parsed.terrain.as_ref().expect("terrain");
    let border = parsed.map.border_width as f32;
    let cell = parsed.map.cell_world_size;
    let mut runtime = build_runtime_with_rules(
        &parsed,
        &catalog,
        60,
        1,
        Ra3GameRules { player_owner: "Allied01".into(), step_hz: 60 },
    )
    .unwrap();
    let entity = runtime.world().resources.get::<Ra3EntityMap>().unwrap().entities[0];
    let initial = runtime.world().get::<GameEntity>(entity).unwrap().clone();
    assert!((initial.world_z - 3.0).abs() < 1e-5, "initial world_z must include footprint offset 3, got {}", initial.world_z);
    {
        let world = runtime.world_mut();
        let component = world.get_mut::<GameEntity>(entity).unwrap();
        component.order = UnitOrder::Move { waypoints: vec![(35.0, 35.0)], next: 0 };
    }
    runtime.frame(runtime.step_nanos_ceil()).unwrap();
    let moved = runtime.world().get::<GameEntity>(entity).unwrap().clone();
    let terrain_z = terrain.world_z(border, cell, moved.world_x, moved.world_y).expect("terrain z");
    assert!(moved.world_x > 15.0, "entity should move with prototype speed");
    assert!((moved.world_z - (terrain_z + 3.0)).abs() <= 1e-4, "world_z={} expected terrain_z+3={}", moved.world_z, terrain_z + 3.0);
}
