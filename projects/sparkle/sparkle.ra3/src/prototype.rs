//! 原版原型目录：运行时只消费产品从官方 Uprising XML 生成的 `ra3.prototype-catalog/v1`。
//!
//! 这里不内置类型表、不按类型名猜兵种，也不为移动速度、生命或碰撞半径提供缺省值；
//! 目录缺字段或场景类型不在目录中时直接失败。

use std::collections::BTreeMap;

use crate::scene::{Json, Parser, array, bool_field, number_field, object, string_field};

/// 原型目录 schema。
pub const PROTOTYPE_CATALOG_SCHEMA: &str = "ra3.prototype-catalog/v1";

#[derive(Debug, Clone, PartialEq)]
pub struct FootprintShape {
    pub shape_type: String,
    pub major_radius: f32,
    pub minor_radius: f32,
    pub height: f32,
    pub offset_x: f32,
    pub offset_y: f32,
    pub offset_z: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PrototypeWeapon {
    pub template_id: String,
    pub attack_range: f32,
    pub clip_size: u32,
    pub firing_seconds: f32,
    pub firing_max_seconds: f32,
    pub reload_min_seconds: f32,
    pub reload_max_seconds: f32,
    pub can_fire_while_moving: bool,
    pub damage: f32,
    pub damage_type: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PrototypeArmor {
    pub armor_template_id: String,
    pub percent_by_damage_type: BTreeMap<String, f32>,
    pub default_percent: f32,
}

impl PrototypeArmor {
    pub fn percent_for(&self, damage_type: &str) -> f32 {
        self.percent_by_damage_type.get(damage_type).copied().unwrap_or(self.default_percent)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PrototypeBuildableUnit {
    pub unit_id: String,
    pub build_time_seconds: f32,
    pub cost_ore: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PrototypeProduction {
    pub queue_type: String,
    pub exit_offset_x: f32,
    pub exit_offset_y: f32,
    pub rally_offset_x: f32,
    pub rally_offset_y: f32,
    pub units: Vec<PrototypeBuildableUnit>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Prototype {
    pub id: String,
    pub kind_of: Vec<String>,
    pub mobile: bool,
    pub selectable: bool,
    pub can_attack: bool,
    pub max_health: u32,
    pub speed_world_per_sec: f32,
    pub locomotor_id: Option<String>,
    pub shapes: Vec<FootprintShape>,
    pub collision_radius: f32,
    pub footprint_offset_z: f32,
    pub weapon: Option<PrototypeWeapon>,
    pub armor: PrototypeArmor,
    pub production: Option<PrototypeProduction>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PrototypeCatalog {
    pub prototypes: BTreeMap<String, Prototype>,
}

fn finite_number(entries: &BTreeMap<String, Json>, field: &str, context: &str) -> Result<f32, String> {
    let value = number_field(entries, field, context)?;
    if !value.is_finite() || value < f32::MIN as f64 || value > f32::MAX as f64 {
        return Err(format!("{context}.{field} 超出有限 f32 范围"));
    }
    Ok(value as f32)
}

fn parse_u32(entries: &BTreeMap<String, Json>, field: &str, context: &str) -> Result<u32, String> {
    let value = number_field(entries, field, context)?;
    if value < 0.0 || value > f64::from(u32::MAX) || value.fract() != 0.0 {
        return Err(format!("{context}.{field} 必须是非负整数"));
    }
    Ok(value as u32)
}

fn parse_shape(value: &Json, context: &str) -> Result<FootprintShape, String> {
    let entries = object(value, context)?;
    let shape_type = string_field(entries, "type", context)?;
    let major_radius = finite_number(entries, "majorRadius", context)?;
    let minor_radius = finite_number(entries, "minorRadius", context)?;
    let height = finite_number(entries, "height", context)?;
    let offset_x = finite_number(entries, "offsetX", context)?;
    let offset_y = finite_number(entries, "offsetY", context)?;
    let offset_z = finite_number(entries, "offsetZ", context)?;
    if !(major_radius > 0.0 && minor_radius > 0.0 && height > 0.0) {
        return Err(format!("{context} 的尺寸必须为正"));
    }
    Ok(FootprintShape { shape_type, major_radius, minor_radius, height, offset_x, offset_y, offset_z })
}

fn parse_weapon(value: &Json, context: &str) -> Result<PrototypeWeapon, String> {
    let entries = object(value, context)?;
    let clip_size = parse_u32(entries, "clipSize", context)?;
    let firing_seconds = finite_number(entries, "firingSeconds", context)?;
    let firing_max_seconds = finite_number(entries, "firingMaxSeconds", context)?;
    let reload_min_seconds = finite_number(entries, "reloadMinSeconds", context)?;
    let reload_max_seconds = finite_number(entries, "reloadMaxSeconds", context)?;
    let damage = finite_number(entries, "damage", context)?;
    if clip_size == 0 || firing_seconds <= 0.0 || reload_min_seconds <= 0.0 || damage <= 0.0
        || firing_max_seconds < firing_seconds || reload_max_seconds < reload_min_seconds
    {
        return Err(format!("{context} 的武器时序/伤害参数无效"));
    }
    Ok(PrototypeWeapon {
        template_id: string_field(entries, "templateId", context)?,
        attack_range: finite_number(entries, "attackRange", context)?,
        clip_size,
        firing_seconds,
        firing_max_seconds,
        reload_min_seconds,
        reload_max_seconds,
        can_fire_while_moving: bool_field(entries, "canFireWhileMoving", context)?,
        damage,
        damage_type: string_field(entries, "damageType", context)?,
    })
}

fn parse_armor(value: &Json, context: &str) -> Result<PrototypeArmor, String> {
    let entries = object(value, context)?;
    let table = object(
        entries.get("armorPercentByDamageType").ok_or_else(|| format!("{context}.armorPercentByDamageType 缺失"))?,
        &format!("{context}.armorPercentByDamageType"),
    )?;
    let mut percent_by_damage_type = BTreeMap::new();
    for (damage_type, percent) in table {
        let Json::Number(value) = percent else {
            return Err(format!("{context}.armorPercentByDamageType.{damage_type} 必须是数字"));
        };
        if !value.is_finite() || *value < 0.0 {
            return Err(format!("{context}.armorPercentByDamageType.{damage_type} 必须是非负有限数"));
        }
        percent_by_damage_type.insert(damage_type.clone(), *value as f32);
    }
    Ok(PrototypeArmor {
        armor_template_id: string_field(entries, "armorTemplateId", context)?,
        percent_by_damage_type,
        default_percent: finite_number(entries, "defaultPercent", context)?,
    })
}

fn parse_production(value: &Json, context: &str) -> Result<PrototypeProduction, String> {
    let entries = object(value, context)?;
    let queue_type = string_field(entries, "queueType", context)?;
    if queue_type.trim().is_empty() {
        return Err(format!("{context}.queueType 不能为空"));
    }
    let items = array(entries.get("units").ok_or_else(|| format!("{context}.units 缺失"))?, &format!("{context}.units"))?;
    let mut units = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let item_context = format!("{context}.units[{index}]");
        let fields = object(item, &item_context)?;
        let unit_id = string_field(fields, "unitId", &item_context)?;
        let build_time_seconds = finite_number(fields, "buildTimeSeconds", &item_context)?;
        let cost_ore = parse_u32(fields, "costOre", &item_context)?;
        if build_time_seconds <= 0.0 {
            return Err(format!("{item_context}.buildTimeSeconds 必须为正"));
        }
        units.push(PrototypeBuildableUnit { unit_id, build_time_seconds, cost_ore });
    }
    Ok(PrototypeProduction {
        queue_type,
        exit_offset_x: finite_number(entries, "exitOffsetX", context)?,
        exit_offset_y: finite_number(entries, "exitOffsetY", context)?,
        rally_offset_x: finite_number(entries, "rallyOffsetX", context)?,
        rally_offset_y: finite_number(entries, "rallyOffsetY", context)?,
        units,
    })
}

impl PrototypeCatalog {
    /// 解析产品生成的目录 JSON；任何缺失或非法字段都会返回错误。
    pub fn from_json(text: &str) -> Result<Self, String> {
        let root = Parser::new(text).parse()?;
        let entries = object(&root, "catalog")?;
        let schema = string_field(entries, "schema", "catalog")?;
        if schema != PROTOTYPE_CATALOG_SCHEMA {
            return Err(format!("catalog.schema 必须是 {PROTOTYPE_CATALOG_SCHEMA}，实际 {schema}"));
        }
        let prototypes_json = object(
            entries.get("prototypes").ok_or_else(|| "catalog.prototypes 缺失".to_string())?,
            "catalog.prototypes",
        )?;
        let mut prototypes = BTreeMap::new();
        for (id, value) in prototypes_json {
            let context = format!("prototypes.{id}");
            let fields = object(value, &context)?;
            let shape_items = array(
                fields.get("geometry").and_then(|geometry| object(geometry, &format!("{context}.geometry")).ok())
                    .and_then(|geometry| geometry.get("shapes"))
                    .ok_or_else(|| format!("{context}.geometry.shapes 缺失"))?,
                &format!("{context}.geometry.shapes"),
            )?;
            if shape_items.is_empty() {
                return Err(format!("{context}.geometry.shapes 不能为空"));
            }
            let shapes = shape_items
                .iter()
                .enumerate()
                .map(|(index, shape)| parse_shape(shape, &format!("{context}.geometry.shapes[{index}]")))
                .collect::<Result<Vec<_>, _>>()?;
            let weapon = match fields.get("weapon") {
                Some(Json::Null) | None => None,
                Some(value) => Some(parse_weapon(value, &format!("{context}.weapon"))?),
            };
            let kind_of_value = fields.get("kindOf").ok_or_else(|| format!("{context}.kindOf 缺失"))?;
            let Json::Array(kind_items) = kind_of_value else {
                return Err(format!("{context}.kindOf 必须是数组"));
            };
            let mut kind_of = Vec::with_capacity(kind_items.len());
            for item in kind_items {
                let Json::String(token) = item else {
                    return Err(format!("{context}.kindOf 元素必须是字符串"));
                };
                kind_of.push(token.clone());
            }
            let mobile = bool_field(fields, "mobile", &context)?;
            let can_attack = bool_field(fields, "canAttack", &context)?;
            let max_health = parse_u32(fields, "maxHealth", &context)?;
            let speed = finite_number(fields, "speedWorldPerSec", &context)?;
            let collision_radius = finite_number(fields, "collisionRadius", &context)?;
            let footprint_offset_z = finite_number(fields, "footprintOffsetZ", &context)?;
            let locomotor_id = match fields.get("locomotorId") {
                Some(Json::Null) | None => None,
                Some(Json::String(text)) => Some(text.clone()),
                Some(_) => return Err(format!("{context}.locomotorId 必须是字符串或 null")),
            };
            if max_health == 0 || collision_radius <= 0.0 {
                return Err(format!("{context} 的 maxHealth/collisionRadius 必须为正"));
            }
            if mobile && speed <= 0.0 {
                return Err(format!("{context} 为机动单位但 speedWorldPerSec 非正"));
            }
            if can_attack && weapon.is_none() {
                return Err(format!("{context} 可攻击但缺少 weapon"));
            }
            if can_attack && weapon.as_ref().is_some_and(|weapon| weapon.attack_range <= 0.0) {
                return Err(format!("{context}.weapon.attackRange 必须为正"));
            }
            prototypes.insert(
                id.clone(),
                Prototype {
                    id: id.clone(),
                    kind_of,
                    mobile,
                    selectable: bool_field(fields, "selectable", &context)?,
                    can_attack,
                    max_health,
                    speed_world_per_sec: speed,
                    locomotor_id,
                    shapes,
                    collision_radius,
                    footprint_offset_z,
                    weapon,
                    armor: parse_armor(
                        fields.get("armor").ok_or_else(|| format!("{context}.armor 缺失"))?,
                        &format!("{context}.armor"),
                    )?,
                    production: match fields.get("production") {
                        Some(Json::Null) | None => None,
                        Some(value) => Some(parse_production(value, &format!("{context}.production"))?),
                    },
                },
            );
        }
        Ok(Self { prototypes })
    }

    pub fn get(&self, type_name: &str) -> Option<&Prototype> {
        self.prototypes.get(type_name)
    }

    /// 运行时按类型名查找原型；缺失时返回显式错误。
    pub fn require(&self, type_name: &str) -> Result<&Prototype, String> {
        self.prototypes.get(type_name).ok_or_else(|| format!("prototype.missing_for_scene_type:{type_name}"))
    }
}
