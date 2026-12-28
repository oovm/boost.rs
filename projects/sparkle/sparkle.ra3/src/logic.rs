//! 实际玩法纵切：地图真实属性进入 ECS 组件，固定步长系统处理归属校验、移动/停止命令与伤害。
//!
//! 这里只实现可被真实 A01 数据验证的最小规则，不冒充原版完整数值平衡：移动速度是显式常量；
//! 单位/建筑分类目前按真实类型名中的兵种词干识别，后续接入原型数据后替换。

use sparkle_ecs::{Entity, World};

use crate::scene::{Ra3Scene, SceneObject};

/// 每个逻辑步移动的世界单位数。10 世界单位 = 1 地图格，60Hz 下为 3 格/秒。
pub const DEFAULT_MOVE_SPEED_WORLD_PER_TICK: f32 = 0.5;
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
    /// 路径进入的不可通行格数量，必须为 0。
    pub blocked_entered_cells: u32,
}

/// 一个地图对象的可变运行时状态组件。
#[derive(Debug, Clone, PartialEq)]
pub struct GameEntity {
    /// 对应只读场景对象索引。
    pub scene_index: usize,
    /// 对象类型名。
    pub type_name: String,
    /// 所有者（斜杠前段）。
    pub owner: String,
    /// 队伍（斜杠后段）。
    pub team: String,
    /// 地图对象唯一标识。
    pub unique_id: String,
    /// 是否为可移动单位。
    pub mobile: bool,
    /// 当前生命值。
    pub health: u32,
    /// 初始生命值。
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
    /// 真实世界高度；v5 场景下单位接受移动命令及移动中按真实地形高程采样更新。
    pub world_z: f32,
    /// 朝向弧度。
    pub angle: f32,
    /// 当前命令。
    pub order: UnitOrder,
    /// 最近一次接受的移动路径摘要；未下过移动命令为 `None`。
    pub last_move: Option<MovePathSummary>,
}

/// 规则参数；`player_owner` 是从地图真实所有者中选定的受控阵营。
#[derive(Debug, Clone, PartialEq)]
pub struct Ra3GameRules {
    /// 玩家控制的所有者名称。
    pub player_owner: String,
    /// 每步移动速度。
    pub move_speed_world_per_tick: f32,
}

impl Default for Ra3GameRules {
    fn default() -> Self {
        Self { player_owner: String::new(), move_speed_world_per_tick: DEFAULT_MOVE_SPEED_WORLD_PER_TICK }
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

/// 根据 A01 真实类型名中的兵种词干识别可移动单位；建筑名不含这些词干。
pub fn is_mobile_type_name(type_name: &str) -> bool {
    const MOBILE_TOKENS: [&str; 10] = ["Infantry", "Vehicle", "Engineer", "Aircraft", "Ship", "Boat", "Submarine", "MCV", "Scout", "Tank"];
    MOBILE_TOKENS.iter().any(|token| type_name.contains(token))
}

impl GameEntity {
    /// 用真实地图对象属性创建初始实体；不伪造缺失的生命或所有者。
    pub fn from_scene_object(scene_index: usize, object: &SceneObject) -> Self {
        let gameplay = &object.gameplay;
        let mobile = is_mobile_type_name(&object.type_name);
        Self {
            scene_index,
            type_name: object.type_name.clone(),
            owner: gameplay.owner.clone(),
            team: gameplay.team.clone(),
            unique_id: gameplay.unique_id.clone(),
            mobile,
            health: gameplay.initial_health,
            max_health: gameplay.initial_health,
            alive: gameplay.initial_health > 0,
            enabled: gameplay.enabled,
            powered: gameplay.powered,
            targetable: gameplay.targetable,
            sleeping: gameplay.sleeping,
            indestructible: gameplay.indestructible,
            world_x: object.world_x,
            world_y: object.world_y,
            world_z: object.world_z,
            angle: object.angle,
            order: UnitOrder::Idle,
            last_move: None,
        }
    }

    /// 当前命令的稳定文本名，供探针输出。
    pub fn order_name(&self) -> &'static str {
        match &self.order {
            UnitOrder::Idle => "idle",
            UnitOrder::Move { .. } => "move",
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

    /// 推进一个逻辑步；非法或失效状态下自动清空命令。沿路径点逐段推进并结转剩余步长。
    pub fn tick(&mut self, move_speed: f32) {
        if matches!(self.order, UnitOrder::Idle) {
            return;
        }
        if self.move_rejection_for_tick(move_speed).is_some() {
            self.order = UnitOrder::Idle;
            return;
        }
        let finished = {
            let UnitOrder::Move { waypoints, next } = &mut self.order
            else {
                return;
            };
            let mut remaining = move_speed;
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

    fn move_rejection_for_tick(&self, move_speed: f32) -> Option<&'static str> {
        if self.owner.is_empty() || !self.alive || !self.enabled || !self.powered || self.sleeping || !self.mobile {
            Some("inactive")
        }
        else if !move_speed.is_finite() || move_speed <= 0.0 {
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

/// 为全部地图对象建立 ECS 实体组件。
pub fn spawn_gameplay_entities(world: &mut World, scene: &Ra3Scene) -> Ra3EntityMap {
    let mut entities = Vec::with_capacity(scene.objects.len());
    for (index, object) in scene.objects.iter().enumerate() {
        entities.push(world.spawn(GameEntity::from_scene_object(index, object)));
    }
    Ra3EntityMap { entities }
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
    }
    Some(component.health)
}
