//! 只读场景合同：解析产品导出的 `ra3.sparkle-scene/v5` JSON（含真实不可通行地形位图与真实高程），
//! 并兼容 v4（只有不可通行位图）、v3（无地形位图）、v2（无玩法属性）与 v1（无高度朝向）。
//!
//! 场景只描述地图尺度、真实地形位图与高程、对象世界坐标与初始玩法状态；运行时生命、命令和移动结果由 ECS 实体持有，不回写场景。

use std::collections::BTreeMap;

use crate::terrain::{ELEVATION_ENCODING, TERRAIN_ENCODING, TerrainGrid};

/// 产品场景格式标识；v5 起必须带真实地形不可通行位图与真实高程。
pub const SCENE_SCHEMA: &str = "ra3.sparkle-scene/v5";

/// 上一版场景标识；带真实不可通行位图但没有高程。
pub const SCENE_SCHEMA_V4: &str = "ra3.sparkle-scene/v4";

/// 上一版场景标识；保留玩法属性但不提供地形位图，移动命令会被拒绝。
pub const SCENE_SCHEMA_V3: &str = "ra3.sparkle-scene/v3";

/// 上一版场景标识；仅用于兼容读取，对象初始玩法属性按空所有者与零生命处理。
pub const SCENE_SCHEMA_V2: &str = "ra3.sparkle-scene/v2";

/// 最旧版场景标识；仅用于兼容读取，未提供的高度、朝向与玩法属性按零值处理。
pub const SCENE_SCHEMA_V1: &str = "ra3.sparkle-scene/v1";

/// 地图对象导出的初始玩法属性。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SceneGameplay {
    /// 所有者（`originalOwner` 斜杠前段），空字符串表示无主。
    pub owner: String,
    /// 队伍（`originalOwner` 斜杠后段），空字符串表示无队伍。
    pub team: String,
    /// 地图对象唯一标识。
    pub unique_id: String,
    /// 初始生命值。
    pub initial_health: u32,
    /// 对象是否启用。
    pub enabled: bool,
    /// 对象是否供电。
    pub powered: bool,
    /// 对象是否可被设为攻击目标。
    pub targetable: bool,
    /// 对象是否处于休眠。
    pub sleeping: bool,
    /// 是否允许 AI 招募。
    pub recruitable_ai: bool,
    /// 是否不可摧毁。
    pub indestructible: bool,
    /// 是否不可出售。
    pub unsellable: bool,
    /// 基地优先级。
    pub base_priority: u32,
    /// 基地阶段。
    pub base_phase: u32,
}

impl Default for SceneGameplay {
    fn default() -> Self {
        Self {
            owner: String::new(),
            team: String::new(),
            unique_id: String::new(),
            initial_health: 0,
            enabled: false,
            powered: false,
            targetable: false,
            sleeping: false,
            recruitable_ai: false,
            indestructible: false,
            unsellable: false,
            base_priority: 0,
            base_phase: 0,
        }
    }
}

/// 坐标轴说明，与产品统一坐标合同保持同一文字。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SceneAxes {
    /// 地图格 X 轴。
    pub grid_x: String,
    /// 地图格 Y 轴。
    pub grid_y: String,
    /// 图像 X 轴。
    pub image_x: String,
    /// 图像 Y 轴。
    pub image_y: String,
    /// 纵轴换算规则。
    pub vertical_rule: String,
}

/// 地图尺度。
#[derive(Debug, Clone, PartialEq)]
pub struct MapExtent {
    /// 地图格宽度。
    pub width: u32,
    /// 地图格高度。
    pub height: u32,
    /// 边界圈格数。
    pub border_width: u32,
    /// 每格世界单位。
    pub cell_world_size: f32,
    /// 坐标轴说明。
    pub axes: SceneAxes,
}

/// 只读地图对象。
#[derive(Debug, Clone, PartialEq)]
pub struct SceneObject {
    /// 对象类型名。
    pub type_name: String,
    /// 世界横坐标。
    pub world_x: f32,
    /// 世界纵坐标。
    pub world_y: f32,
    /// 对象真实世界高度（地图 ObjectsList 的 position.z），未重算或平滑。
    pub world_z: f32,
    /// 对象朝向弧度（地图 ObjectsList 的 angle），绕世界 XY 平面旋转代理面片。
    pub angle: f32,
    /// 地图导出的初始玩法属性。
    pub gameplay: SceneGameplay,
}

/// 一份只读场景。
#[derive(Debug, Clone, PartialEq)]
pub struct Ra3Scene {
    /// 地图尺度。
    pub map: MapExtent,
    /// v4 及以后场景的真实地形；v3 及更旧场景为 `None`。v5 带高程，v4 无高程。
    pub terrain: Option<TerrainGrid>,
    /// 有效对象列表，保持产品导出顺序。
    pub objects: Vec<SceneObject>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Json {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<Json>),
    Object(BTreeMap<String, Json>),
}

pub(crate) struct Parser<'a> {
    bytes: &'a [u8],
    index: usize,
}

impl<'a> Parser<'a> {
    pub(crate) fn new(text: &'a str) -> Self {
        Self { bytes: text.as_bytes(), index: 0 }
    }

    pub(crate) fn parse(mut self) -> Result<Json, String> {
        self.skip_space();
        let value = self.value()?;
        self.skip_space();
        if self.index != self.bytes.len() {
            return Err(format!("JSON 末尾存在多余内容，位置 {}", self.index));
        }
        Ok(value)
    }

    fn skip_space(&mut self) {
        while let Some(byte) = self.bytes.get(self.index) {
            if matches!(byte, b' ' | b'\n' | b'\r' | b'\t') {
                self.index += 1;
            }
            else {
                break;
            }
        }
    }

    fn value(&mut self) -> Result<Json, String> {
        self.skip_space();
        match self.bytes.get(self.index) {
            Some(b'{') => self.object(),
            Some(b'[') => self.array(),
            Some(b'"') => self.string().map(Json::String),
            Some(b't') => self.literal(b"true", Json::Bool(true)),
            Some(b'f') => self.literal(b"false", Json::Bool(false)),
            Some(b'n') => self.literal(b"null", Json::Null),
            Some(b'-') | Some(b'0'..=b'9') => self.number(),
            Some(byte) => Err(format!("JSON 位置 {} 出现非法字节 {byte}", self.index)),
            None => Err("JSON 意外结束".to_string()),
        }
    }

    fn literal(&mut self, expected: &[u8], value: Json) -> Result<Json, String> {
        if self.bytes[self.index..].starts_with(expected) {
            self.index += expected.len();
            Ok(value)
        }
        else {
            Err(format!("JSON 位置 {} 字面量不匹配", self.index))
        }
    }

    fn number(&mut self) -> Result<Json, String> {
        let start = self.index;
        if self.bytes.get(self.index) == Some(&b'-') {
            self.index += 1;
        }
        let digits_start = self.index;
        while matches!(self.bytes.get(self.index), Some(b'0'..=b'9')) {
            self.index += 1;
        }
        if self.index == digits_start {
            return Err(format!("JSON 位置 {start} 数字缺少整数部分"));
        }
        if self.bytes.get(self.index) == Some(&b'.') {
            self.index += 1;
            let fraction_start = self.index;
            while matches!(self.bytes.get(self.index), Some(b'0'..=b'9')) {
                self.index += 1;
            }
            if self.index == fraction_start {
                return Err(format!("JSON 位置 {} 数字缺少小数部分", self.index));
            }
        }
        if matches!(self.bytes.get(self.index), Some(b'e') | Some(b'E')) {
            self.index += 1;
            if matches!(self.bytes.get(self.index), Some(b'+') | Some(b'-')) {
                self.index += 1;
            }
            let exponent_start = self.index;
            while matches!(self.bytes.get(self.index), Some(b'0'..=b'9')) {
                self.index += 1;
            }
            if self.index == exponent_start {
                return Err(format!("JSON 位置 {} 数字缺少指数部分", self.index));
            }
        }
        let text = std::str::from_utf8(&self.bytes[start..self.index]).map_err(|_| "JSON 数字不是 UTF-8".to_string())?;
        let value = text.parse::<f64>().map_err(|_| format!("JSON 数字无法解析：{text}"))?;
        if !value.is_finite() {
            return Err(format!("JSON 数字不是有限值：{text}"));
        }
        Ok(Json::Number(value))
    }

    fn string(&mut self) -> Result<String, String> {
        if self.bytes.get(self.index) != Some(&b'"') {
            return Err(format!("JSON 位置 {} 需要字符串", self.index));
        }
        self.index += 1;
        let mut output = String::new();
        while let Some(&byte) = self.bytes.get(self.index) {
            self.index += 1;
            match byte {
                b'"' => return Ok(output),
                b'\\' => {
                    let escaped = *self.bytes.get(self.index).ok_or_else(|| "JSON 字符串转义意外结束".to_string())?;
                    self.index += 1;
                    match escaped {
                        b'"' => output.push('"'),
                        b'\\' => output.push('\\'),
                        b'/' => output.push('/'),
                        b'b' => output.push('\u{0008}'),
                        b'f' => output.push('\u{000c}'),
                        b'n' => output.push('\n'),
                        b'r' => output.push('\r'),
                        b't' => output.push('\t'),
                        b'u' => {
                            let code = self.hex4()?;
                            let ch = if (0xD800..=0xDBFF).contains(&code) {
                                if self.bytes.get(self.index) != Some(&b'\\') || self.bytes.get(self.index + 1) != Some(&b'u') {
                                    return Err("JSON 高代理项后缺少低代理项".to_string());
                                }
                                self.index += 2;
                                let low = self.hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&low) {
                                    return Err("JSON 低代理项范围非法".to_string());
                                }
                                let combined = 0x10000 + (((code - 0xD800) << 10) | (low - 0xDC00));
                                char::from_u32(combined).ok_or_else(|| "JSON 代理对无法解码".to_string())?
                            }
                            else if (0xDC00..=0xDFFF).contains(&code) {
                                return Err("JSON 出现孤立低代理项".to_string());
                            }
                            else {
                                char::from_u32(code).ok_or_else(|| "JSON Unicode 转义非法".to_string())?
                            };
                            output.push(ch);
                        }
                        other => return Err(format!("JSON 位置 {} 未知转义字节 {other}", self.index - 1)),
                    }
                }
                0x00..=0x1F => return Err(format!("JSON 字符串位置 {} 出现未转义控制字符", self.index - 1)),
                0x20..=0x7F => output.push(byte as char),
                _ => {
                    // 非 ASCII UTF-8 字节序列：从起始字节回退后按完整字符解析。
                    self.index -= 1;
                    let rest = std::str::from_utf8(&self.bytes[self.index..]).map_err(|_| "JSON 字符串不是合法 UTF-8".to_string())?;
                    let ch = rest.chars().next().ok_or_else(|| "JSON 字符串意外结束".to_string())?;
                    output.push(ch);
                    self.index += ch.len_utf8();
                }
            }
        }
        Err("JSON 字符串缺少结尾引号".to_string())
    }

    fn hex4(&mut self) -> Result<u32, String> {
        let slice = self.bytes.get(self.index..self.index + 4).ok_or_else(|| "JSON Unicode 转义不完整".to_string())?;
        let text = std::str::from_utf8(slice).map_err(|_| "JSON Unicode 转义不是 ASCII".to_string())?;
        let value = u32::from_str_radix(text, 16).map_err(|_| format!("JSON Unicode 转义非法：{text}"))?;
        self.index += 4;
        Ok(value)
    }

    fn array(&mut self) -> Result<Json, String> {
        self.index += 1;
        let mut items = Vec::new();
        self.skip_space();
        if self.bytes.get(self.index) == Some(&b']') {
            self.index += 1;
            return Ok(Json::Array(items));
        }
        loop {
            items.push(self.value()?);
            self.skip_space();
            match self.bytes.get(self.index) {
                Some(b',') => self.index += 1,
                Some(b']') => {
                    self.index += 1;
                    return Ok(Json::Array(items));
                }
                _ => return Err(format!("JSON 数组位置 {} 需要逗号或右中括号", self.index)),
            }
        }
    }

    fn object(&mut self) -> Result<Json, String> {
        self.index += 1;
        let mut entries = BTreeMap::new();
        self.skip_space();
        if self.bytes.get(self.index) == Some(&b'}') {
            self.index += 1;
            return Ok(Json::Object(entries));
        }
        loop {
            self.skip_space();
            let key = self.string()?;
            self.skip_space();
            if self.bytes.get(self.index) != Some(&b':') {
                return Err(format!("JSON 对象位置 {} 需要冒号", self.index));
            }
            self.index += 1;
            let value = self.value()?;
            if entries.insert(key.clone(), value).is_some() {
                return Err(format!("JSON 对象出现重复键 `{key}`"));
            }
            self.skip_space();
            match self.bytes.get(self.index) {
                Some(b',') => self.index += 1,
                Some(b'}') => {
                    self.index += 1;
                    return Ok(Json::Object(entries));
                }
                _ => return Err(format!("JSON 对象位置 {} 需要逗号或右大括号", self.index)),
            }
        }
    }
}

pub(crate) fn object<'a>(value: &'a Json, context: &str) -> Result<&'a BTreeMap<String, Json>, String> {
    match value {
        Json::Object(entries) => Ok(entries),
        _ => Err(format!("{context} 必须是对象")),
    }
}

pub(crate) fn array<'a>(value: &'a Json, context: &str) -> Result<&'a [Json], String> {
    match value {
        Json::Array(items) => Ok(items),
        _ => Err(format!("{context} 必须是数组")),
    }
}

pub(crate) fn string_field(entries: &BTreeMap<String, Json>, field: &str, context: &str) -> Result<String, String> {
    match entries.get(field) {
        Some(Json::String(text)) => Ok(text.clone()),
        _ => Err(format!("{context}.{field} 必须是非空字符串")),
    }
}

pub(crate) fn number_field(entries: &BTreeMap<String, Json>, field: &str, context: &str) -> Result<f64, String> {
    match entries.get(field) {
        Some(Json::Number(value)) if value.is_finite() => Ok(*value),
        _ => Err(format!("{context}.{field} 必须是有限数字")),
    }
}

fn unsigned_integer(value: f64, context: &str) -> Result<u32, String> {
    if value >= 0.0 && value <= f64::from(u32::MAX) && value.fract() == 0.0 {
        Ok(value as u32)
    }
    else {
        Err(format!("{context} 必须是非负整数"))
    }
}

pub(crate) fn string_value(entries: &BTreeMap<String, Json>, field: &str, context: &str) -> Result<String, String> {
    match entries.get(field) {
        Some(Json::String(text)) => Ok(text.clone()),
        _ => Err(format!("{context}.{field} 必须是字符串")),
    }
}

pub(crate) fn bool_field(entries: &BTreeMap<String, Json>, field: &str, context: &str) -> Result<bool, String> {
    match entries.get(field) {
        Some(Json::Bool(value)) => Ok(*value),
        _ => Err(format!("{context}.{field} 必须是布尔值")),
    }
}

fn parse_gameplay(entry: &BTreeMap<String, Json>, context: &str) -> Result<SceneGameplay, String> {
    let gameplay = object(entry.get("gameplay").ok_or_else(|| format!("{context} 缺少 gameplay"))?, &format!("{context}.gameplay"))?;
    let gameplay_context = format!("{context}.gameplay");
    let initial_health =
        unsigned_integer(number_field(gameplay, "initialHealth", &gameplay_context)?, &format!("{gameplay_context}.initialHealth"))?;
    let base_priority =
        unsigned_integer(number_field(gameplay, "basePriority", &gameplay_context)?, &format!("{gameplay_context}.basePriority"))?;
    let base_phase = unsigned_integer(number_field(gameplay, "basePhase", &gameplay_context)?, &format!("{gameplay_context}.basePhase"))?;
    Ok(SceneGameplay {
        owner: string_value(gameplay, "owner", &gameplay_context)?,
        team: string_value(gameplay, "team", &gameplay_context)?,
        unique_id: string_value(gameplay, "uniqueId", &gameplay_context)?,
        initial_health,
        enabled: bool_field(gameplay, "enabled", &gameplay_context)?,
        powered: bool_field(gameplay, "powered", &gameplay_context)?,
        targetable: bool_field(gameplay, "targetable", &gameplay_context)?,
        sleeping: bool_field(gameplay, "sleeping", &gameplay_context)?,
        recruitable_ai: bool_field(gameplay, "recruitableAI", &gameplay_context)?,
        indestructible: bool_field(gameplay, "indestructible", &gameplay_context)?,
        unsellable: bool_field(gameplay, "unsellable", &gameplay_context)?,
        base_priority,
        base_phase,
    })
}

impl Ra3Scene {
    /// 解析并校验场景 JSON；任何字段缺失或类型不符都返回可读错误。
    pub fn from_json(text: &str) -> Result<Self, String> {
        let parsed = Parser::new(text).parse()?;
        let root = object(&parsed, "根节点")?;
        let schema = string_field(root, "schema", "根节点")?;
        let (has_height_and_heading, has_gameplay, terrain_kind) = match schema.as_str() {
            SCENE_SCHEMA => (true, true, Some(true)),
            SCENE_SCHEMA_V4 => (true, true, Some(false)),
            SCENE_SCHEMA_V3 => (true, true, None),
            SCENE_SCHEMA_V2 => (true, false, None),
            SCENE_SCHEMA_V1 => (false, false, None),
            other => {
                return Err(format!(
                    "不支持的场景 schema `{other}`，需要 `{SCENE_SCHEMA}`、`{SCENE_SCHEMA_V4}`、`{SCENE_SCHEMA_V3}`、`{SCENE_SCHEMA_V2}` 或 `{SCENE_SCHEMA_V1}`"
                ));
            }
        };
        let map = object(root.get("map").ok_or_else(|| "缺少 map".to_string())?, "map")?;
        let width = unsigned_integer(number_field(map, "width", "map")?, "map.width")?;
        let height = unsigned_integer(number_field(map, "height", "map")?, "map.height")?;
        if width == 0 || height == 0 {
            return Err("map.width 与 map.height 必须大于零".to_string());
        }
        let border_width = unsigned_integer(number_field(map, "borderWidth", "map")?, "map.borderWidth")?;
        let cell_world_size = number_field(map, "cellWorldSize", "map")?;
        if cell_world_size <= 0.0 {
            return Err("map.cellWorldSize 必须大于零".to_string());
        }
        let axes = object(map.get("axes").ok_or_else(|| "缺少 map.axes".to_string())?, "map.axes")?;
        let axes = SceneAxes {
            grid_x: string_field(axes, "gridX", "map.axes")?,
            grid_y: string_field(axes, "gridY", "map.axes")?,
            image_x: string_field(axes, "imageX", "map.axes")?,
            image_y: string_field(axes, "imageY", "map.axes")?,
            vertical_rule: string_field(axes, "verticalRule", "map.axes")?,
        };
        let terrain = if let Some(requires_elevation) = terrain_kind {
            let entry = object(root.get("terrain").ok_or_else(|| format!("{schema} 场景缺少 terrain"))?, "terrain")?;
            let encoding = string_field(entry, "encoding", "terrain")?;
            if encoding != TERRAIN_ENCODING {
                return Err(format!("terrain.encoding 不支持 `{encoding}`，需要 `{TERRAIN_ENCODING}`"));
            }
            let terrain_width = unsigned_integer(number_field(entry, "width", "terrain")?, "terrain.width")?;
            let terrain_height = unsigned_integer(number_field(entry, "height", "terrain")?, "terrain.height")?;
            if terrain_width != width || terrain_height != height {
                return Err(format!(
                    "terrain 尺寸 {terrain_width}×{terrain_height} 与 map 尺寸 {width}×{height} 不一致"
                ));
            }
            let row_stride = unsigned_integer(number_field(entry, "rowStride", "terrain")?, "terrain.rowStride")?;
            let impassability = string_field(entry, "impassability", "terrain")?;
            let true_count = unsigned_integer(number_field(entry, "trueCount", "terrain")?, "terrain.trueCount")?;
            let mut grid = TerrainGrid::from_hex(terrain_width, terrain_height, row_stride, &impassability, true_count)?;
            if requires_elevation {
                let elevation_encoding = string_field(entry, "elevationEncoding", "terrain")?;
                if elevation_encoding != ELEVATION_ENCODING {
                    return Err(format!(
                        "terrain.elevationEncoding 不支持 `{elevation_encoding}`，需要 `{ELEVATION_ENCODING}`"
                    ));
                }
                let elevation_hex = string_field(entry, "elevationHex", "terrain")?;
                let vertical_scale = number_field(entry, "elevationVerticalScale", "terrain")?;
                let world_height_offset = number_field(entry, "elevationWorldHeightOffset", "terrain")?;
                let min_elevation = unsigned_integer(number_field(entry, "minElevation", "terrain")?, "terrain.minElevation")?;
                let max_elevation = unsigned_integer(number_field(entry, "maxElevation", "terrain")?, "terrain.maxElevation")?;
                grid = grid.with_elevation_hex(
                    &elevation_encoding,
                    &elevation_hex,
                    vertical_scale,
                    world_height_offset,
                    min_elevation,
                    max_elevation,
                )?;
            }
            Some(grid)
        }
        else {
            None
        };
        let raw_objects = array(root.get("objects").ok_or_else(|| "缺少 objects".to_string())?, "objects")?;
        let mut objects = Vec::with_capacity(raw_objects.len());
        for (index, item) in raw_objects.iter().enumerate() {
            let context = format!("objects[{index}]");
            let entry = object(item, &context)?;
            let type_name = string_field(entry, "typeName", &context)?;
            if type_name.is_empty() {
                return Err(format!("{context}.typeName 不能为空"));
            }
            let world_x = number_field(entry, "worldX", &context)?;
            let world_y = number_field(entry, "worldY", &context)?;
            let (world_z, angle) = if has_height_and_heading {
                (number_field(entry, "worldZ", &context)?, number_field(entry, "angle", &context)?)
            }
            else {
                (0.0, 0.0)
            };
            for (name, value) in [("worldX", world_x), ("worldY", world_y), ("worldZ", world_z), ("angle", angle)] {
                if !(-f64::from(f32::MAX)..=f64::from(f32::MAX)).contains(&value) {
                    return Err(format!("{context}.{name} 超出 f32 范围"));
                }
            }
            let gameplay = if has_gameplay { parse_gameplay(entry, &context)? } else { SceneGameplay::default() };
            objects.push(SceneObject {
                type_name,
                world_x: world_x as f32,
                world_y: world_y as f32,
                world_z: world_z as f32,
                angle: angle as f32,
                gameplay,
            });
        }
        Ok(Self { map: MapExtent { width, height, border_width, cell_world_size: cell_world_size as f32, axes }, terrain, objects })
    }
}
