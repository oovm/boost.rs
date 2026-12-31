//! 玩法纵切基础组件：地图对象经原型目录进入 ECS，移动速度、碰撞半径、武器与护甲全部来自原型数据。
//!
//! 运行时不按类型名词干分类、不提供默认移动速度，也不以地图初始生命充当原型最大生命；
//! 缺原型或字段非法时由构建入口显式失败。

use std::collections::BTreeMap;

use sparkle_ecs::{Entity, World};

use crate::prototype::{Prototype, PrototypeWeapon};
use crate::scene::{Ra3Scene, SceneObject};

/// 到达判定容差（世界单位）。
pub const MOVE_ARRIVAL_EPSILON: f32 = 1e-4;

/// 单位当前命令。
#[derive(Debug, Clone, PartialEq)]
pub enum UnitOrder {
    /// 无命令。
    Idle,
    /// 沿真实地形寻路得到的路径点移动；`next` 为下一个待到达路径点下标。
    Move {
        /// 世界坐标路径点，最后一个为实际终点。
        waypoints: Vec<(f32, f32)>,
        /// 下一个待到达路径点下标。
        next: usize,
    },
    /// 攻击指定敌方实体；攻击冷却与伤害由固定步长系统推进。
    Attack {
        /// 目标实体句柄。
        target: Entity,
    },
}

/// 最近一次接受的移动路径摘要，供状态探针与验收核对。
#[derive(Debug, Clone, PartialEq)]
pub struct MovePathSummary {
    /// 实际目标世界横坐标。
    pub target_world_x: f32,
    /// 实际目标世界纵坐标。
    pub target_world_y: f32,
    /// 实际目标格横坐标。
    pub goal_cell_x: u32,
    /// 实际目标格纵坐标。
    pub goal_cell_y: u32,
    /// 路径点数量。
    pub waypoint_count: usize,
    /// 沿路径点累计的世界长度。
    pub path_length: f32,
    /// 路径进入的不可通行/动态阻挡格数量，必须为 0。
    pub blocked_entered_cells: u32,
}

/// 一个地图对象的可变运行时状态组件。
#[derive(Debug, Clone, PartialEq)]
pub struct GameEntity {
    /// 对应只读场景对象索引。
    pub scene_index: usize,
    /// 对象类型名（同时是原型目录键）。
    pub type_name: String,
    /// 原型目录中的原型标识。
    pub prototype_id: String,
    /// 所有者（斜杠前段）。
    pub owner: String,
    /// 队伍（斜杠后段）。
    pub team: String,
    /// 地图对象唯一标识。
    pub unique_id: String,
    /// 是否为可移动单位（来自原型 KindOf/Locomotor）。
    pub mobile: bool,
    /// 原型是否可攻击。
    pub can_attack: bool,
    /// 当前生命值（地图对象初始生命，不得超过原型最大生命）。
    pub health: u32,
    /// 原型最大生命。
    pub max_health: u32,
    /// 是否存活。
    pub alive: bool,
    /// 是否启用。
    pub enabled: bool,
    /// 是否供电。
    pub powered: bool,
    /// 是否可作为攻击目标。
    pub targetable: bool,
    /// 是否休眠。
    pub sleeping: bool,
    /// 是否不可摧毁。
    pub indestructible: bool,
    /// 世界横坐标。
    pub world_x: f32,
    /// 世界纵坐标。
    pub world_y: f32,
    /// 世界高度；接受命令和移动中按真实地形高程加原型几何 Z 偏移更新。
    pub world_z: f32,
    /// 朝向弧度。
    pub angle: f32,
    /// 原型碰撞半径（世界单位）。
    pub collision_radius: f32,
    /// 原型几何 Z 偏移。
    pub footprint_offset_z: f32,
    /// 原型移动速度（世界单位/秒）。
    pub speed_world_per_sec: f32,
    /// 原型武器；非攻击型为 `None`。
    pub weapon: Option<PrototypeWeapon>,
    /// 当前命令。
    pub order: UnitOrder,
    /// 最近一次接受的移动路径摘要；未下过移动命令为 `None`。
    pub last_move: Option<MovePathSummary>,
    /// 当前攻击目标；无攻击命令为 `None`。
    pub attack_target: Option<Entity>,
    /// 距下次开火的剩余逻辑秒数。
    pub weapon_timer: f32,
    /// 当前弹夹剩余发数；换弹后恢复为原型 ClipSize。
    pub clip_remaining: u32,
}

/// 规则参数；`player_owner` 是从地图真实所有者中选定的受控阵营。
#[derive(Debug, Clone, PartialEq)]
pub struct Ra3GameRules {
    /// 玩家控制的所有者名称。
    pub player_owner: String,
    /// 逻辑步频率（由运行机构建入口按实际时钟写入）。
    pub step_hz: u32,
}

/// 生产队列与资源状态；由运行时的固定步长系统推进，所有数值来自原型目录与脚本场景输入。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProductionState {
    /// 各所有者当前矿石余额。
    pub ore: BTreeMap<String, i64>,
    /// 每个生产建筑当前活动队列（键为建筑场景索引；同一建筑一次只生产一个单位）。
    pub queues: BTreeMap<usize, ProductionQueue>,
    /// 生产事件日志（开始、拒绝、完成）。
    pub events: Vec<ProductionEvent>,
}

/// 一个建筑当前正在生产的单位。
#[derive(Debug, Clone, PartialEq)]
pub struct ProductionQueue {
    pub owner: String,
    pub unit_type: String,
    pub total_seconds: f32,
    pub remaining_seconds: f32,
    pub cost_ore: u32,
}

/// 一条可审计的生产事件。
#[derive(Debug, Clone, PartialEq)]
pub struct ProductionEvent {
    pub step: u64,
    pub structure_scene_index: usize,
    pub owner: String,
    pub unit_type: String,
    pub kind: String,
    pub ore_after: i64,
    pub spawned_scene_index: Option<usize>,
}

/// 自动索敌开关（由玩法纵切脚本显式开启；默认关闭以保持纯手动输入脚本可回放）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AutoAcquireRule {
    /// 是否让空闲武装单位自动选择射程内最近敌对机动单位。
    pub enabled: bool,
}

impl Default for Ra3GameRules {
    fn default() -> Self {
        Self { player_owner: String::new(), step_hz: 60 }
    }
}

/// 场景对象索引到 ECS 实体的稳定映射。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ra3EntityMap {
    /// 按场景索引排列的实体句柄。
    pub entities: Vec<Entity>,
}

/// 空所有者、民居与中立景物不属于可被玩家指挥的阵营。
pub fn is_commandable_owner(owner: &str) -> bool {
    !owner.is_empty() && owner != "PlyrCivilian" && owner != "PlyrNeutral"
}

impl GameEntity {
    /// 由生产完成从原型目录创建新实体；初始生命、武器和碰撞半径全部取原型数据。
    pub fn from_production(
        scene_index: usize,
        prototype: &Prototype,
        owner: String,
        team: String,
        unique_id: String,
        world_x: f32,
        world_y: f32,
        world_z: f32,
        angle: f32,
    ) -> Self {
        let clip_remaining = prototype.weapon.as_ref().map_or(0, |weapon| weapon.clip_size);
        Self {
            scene_index,
            type_name: prototype.id.clone(),
            prototype_id: prototype.id.clone(),
            owner,
            team,
            unique_id,
            mobile: prototype.mobile,
            can_attack: prototype.can_attack,
            health: prototype.max_health,
            max_health: prototype.max_health,
            alive: prototype.max_health > 0,
            enabled: true,
            powered: true,
            targetable: true,
            sleeping: false,
            indestructible: false,
            world_x,
            world_y,
            world_z,
            angle,
            collision_radius: prototype.collision_radius,
            footprint_offset_z: prototype.footprint_offset_z,
            speed_world_per_sec: prototype.speed_world_per_sec,
            weapon: prototype.weapon.clone(),
            order: UnitOrder::Idle,
            last_move: None,
            attack_target: None,
            weapon_timer: 0.0,
            clip_remaining,
        }
    }

    /// 用真实地图对象属性与明确原型数据创建初始实体；缺原型或初始生命超上限时失败。
    pub fn from_scene_object(scene_index: usize, object: &SceneObject, prototype: &Prototype) -> Result<Self, String> {
        if object.type_name != prototype.id {
            return Err(format!(
                "prototype.id_mismatch:{}:{}",
                object.type_name, prototype.id
            ));
        }
        let gameplay = &object.gameplay;
        if gameplay.initial_health == 0 {
            return Err(format!("scene.initial_health_must_be_positive:{}", object.type_name));
        }
        if gameplay.initial_health > prototype.max_health {
            return Err(format!(
                "scene.health_exceeds_prototype_max:{}:{}:{}",
                object.type_name, gameplay.initial_health, prototype.max_health
            ));
        }
        let clip_remaining = prototype.weapon.as_ref().map_or(0, |weapon| weapon.clip_size);
        Ok(Self {
            scene_index,
            type_name: object.type_name.clone(),
            prototype_id: prototype.id.clone(),
            owner: gameplay.owner.clone(),
            team: gameplay.team.clone(),
            unique_id: gameplay.unique_id.clone(),
            mobile: prototype.mobile,
            can_attack: prototype.can_attack,
            health: gameplay.initial_health,
            max_health: prototype.max_health,
            alive: gameplay.initial_health > 0,
            enabled: gameplay.enabled,
            powered: gameplay.powered,
            targetable: gameplay.targetable,
            sleeping: gameplay.sleeping,
            indestructible: gameplay.indestructible,
            world_x: object.world_x,
            world_y: object.world_y,
            world_z: object.world_z + prototype.footprint_offset_z,
            angle: object.angle,
            collision_radius: prototype.collision_radius,
            footprint_offset_z: prototype.footprint_offset_z,
            speed_world_per_sec: prototype.speed_world_per_sec,
            weapon: prototype.weapon.clone(),
            order: UnitOrder::Idle,
            last_move: None,
            attack_target: None,
            weapon_timer: 0.0,
            clip_remaining,
        })
    }

    /// 当前命令的稳定文本名，供探针输出。
    pub fn order_name(&self) -> &'static str {
        match &self.order {
            UnitOrder::Idle => "idle",
            UnitOrder::Move { .. } => "move",
            UnitOrder::Attack { .. } => "attack",
        }
    }

    /// 返回拒绝移动命令的原因；`None` 表示可接受移动命令。
    pub fn move_rejection(&self, player_owner: &str) -> Option<&'static str> {
        if self.owner != player_owner {
            Some("not_owned")
        }
        else if !self.alive {
            Some("dead")
        }
        else if !self.enabled {
            Some("disabled")
        }
        else if !self.powered {
            Some("unpowered")
        }
        else if self.sleeping {
            Some("sleeping")
        }
        else if !self.mobile {
            Some("immobile")
        }
        else {
            None
        }
    }

    /// 返回拒绝攻击命令的原因；`None` 表示可接受攻击命令。
    pub fn attack_rejection(&self, player_owner: &str) -> Option<&'static str> {
        if let Some(reason) = self.move_rejection(player_owner) {
            return Some(reason);
        }
        if !self.can_attack || self.weapon.is_none() {
            return Some("no_weapon");
        }
        None
    }

    /// 推进一个逻辑步；非法或失效状态下自动清空命令。沿路径点逐段推进并结转剩余秒数。
    pub fn tick(&mut self, dt: f32) {
        if self.weapon_timer > 0.0 {
            self.weapon_timer = (self.weapon_timer - dt).max(0.0);
        }
        if matches!(self.order, UnitOrder::Idle) {
            return;
        }
        if self.move_rejection_for_tick(dt).is_some() {
            self.order = UnitOrder::Idle;
            self.attack_target = None;
            return;
        }
        if matches!(self.order, UnitOrder::Attack { .. }) {
            return;
        }
        let finished = {
            let UnitOrder::Move { waypoints, next } = &mut self.order
            else {
                return;
            };
            let mut remaining = self.speed_world_per_sec * dt;
            while remaining > 0.0 {
                let Some(&(target_x, target_y)) = waypoints.get(*next)
                else {
                    break;
                };
                let dx = target_x - self.world_x;
                let dy = target_y - self.world_y;
                let segment = (dx * dx + dy * dy).sqrt();
                if !segment.is_finite() {
                    break;
                }
                if segment <= MOVE_ARRIVAL_EPSILON {
                    self.world_x = target_x;
                    self.world_y = target_y;
                    *next += 1;
                    continue;
                }
                self.angle = dy.atan2(dx);
                if segment <= remaining {
                    self.world_x = target_x;
                    self.world_y = target_y;
                    remaining -= segment;
                    *next += 1;
                }
                else {
                    self.world_x += dx / segment * remaining;
                    self.world_y += dy / segment * remaining;
                    remaining = 0.0;
                }
            }
            *next >= waypoints.len()
        };
        if finished {
            self.order = UnitOrder::Idle;
        }
    }

    /// 追击移动一步：朝目标直线靠近且不进入武器射程内；返回是否实际发生位移。
    pub fn advance_chase(&mut self, target_x: f32, target_y: f32, dt: f32) -> bool {
        let Some(weapon) = &self.weapon else {
            return false;
        };
        let dx = target_x - self.world_x;
        let dy = target_y - self.world_y;
        let distance = (dx * dx + dy * dy).sqrt();
        if !distance.is_finite() || distance <= weapon.attack_range || distance <= MOVE_ARRIVAL_EPSILON {
            return false;
        }
        let step = (self.speed_world_per_sec * dt).min(distance - weapon.attack_range * 0.95);
        if step <= 0.0 {
            return false;
        }
        self.world_x += dx / distance * step;
        self.world_y += dy / distance * step;
        self.angle = dy.atan2(dx);
        true
    }

    fn move_rejection_for_tick(&self, dt: f32) -> Option<&'static str> {
        if self.owner.is_empty() || !self.alive || !self.enabled || !self.powered || self.sleeping || !self.mobile {
            Some("inactive")
        }
        else if !dt.is_finite() || dt <= 0.0 || !self.speed_world_per_sec.is_finite() || self.speed_world_per_sec <= 0.0 {
            Some("invalid_speed")
        }
        else {
            None
        }
    }
}

/// 从真实场景中选择默认受控所有者：按导出顺序取首个可指挥的非空阵营。
pub fn default_player_owner(scene: &Ra3Scene) -> String {
    scene
        .objects
        .iter()
        .find(|object| is_commandable_owner(&object.gameplay.owner))
        .map(|object| object.gameplay.owner.clone())
        .unwrap_or_default()
}

/// 为全部地图对象建立 ECS 实体组件；任一对象缺少原型时失败。
pub fn spawn_gameplay_entities(
    world: &mut World,
    scene: &Ra3Scene,
    catalog: &crate::prototype::PrototypeCatalog,
) -> Result<Ra3EntityMap, String> {
    let mut entities = Vec::with_capacity(scene.objects.len());
    for (index, object) in scene.objects.iter().enumerate() {
        let prototype = catalog.require(&object.type_name)?;
        let entity = GameEntity::from_scene_object(index, object, prototype)?;
        entities.push(world.spawn(entity));
    }
    Ok(Ra3EntityMap { entities })
}

/// 对指定场景对象造成伤害并返回剩余生命；不可摧毁或已死亡对象保持不变。
pub fn apply_damage(world: &mut World, scene_index: usize, amount: u32) -> Option<u32> {
    let entity = world.resources.get::<Ra3EntityMap>()?.entities.get(scene_index).copied()?;
    let component = world.get_mut::<GameEntity>(entity)?;
    if !component.alive || component.indestructible {
        return Some(component.health);
    }
    component.health = component.health.saturating_sub(amount);
    if component.health == 0 {
        component.alive = false;
        component.order = UnitOrder::Idle;
        component.attack_target = None;
    }
    Some(component.health)
}
