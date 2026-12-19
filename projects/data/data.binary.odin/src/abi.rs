//! OVM 库导出 ABI 合同的共享格式定义。
//!
//! 合同是 `.odin` 产物旁的 `<artifact>.ovm-abi.json` sidecar 的唯一 schema。定义放在格式
//! crate 而不是编译器或运行时，是为了让**编译器派生的合同**与**宿主消费的合同**
//! 共用同一份类型：两边都不得各写一份镜像 schema。
//!
//! 失败闭合：
//! - 合同引用的每个布局下标都必须对应 `.odin` 布局表里的真实布局；
//! - 嵌套 Option 必须显式 box，`Some(None)` 与外层 `None` 不得塌陷；
//! - unite 的 tag / payload 槽位是显式事实，消费端不得按对象形状猜；
//! - sidecar 哈希覆盖产物全部字节，对不上即拒绝解释内存。

use std::collections::BTreeSet;

use data_checksum::sha2::{Digest, Sha256};
use data_text_json::ast::{JsonArray, JsonField, JsonObject, JsonString, JsonValueNode};

use crate::OdinLayout;

/// OVM 库导出 ABI schema revision 计数（产物格式修订，不是合同命名空间）。
///
/// 对外合同命名空间在 `1.0.0` 之前统一为 `/v0`；本常量只标识 sidecar 结构修订，
/// 新增/变更字段时递增，旧产物由消费端显式拒绝，不做兼容读取。
///
/// rev 2：导出条目新增 `source_name`（源码声明名冻结事实），与 `logical_name`
/// （`.odin` 模块物理导出符号）分轴。旧 rev 1 sidecar 缺少该字段，读取端在
/// 反序列化即失败闭合；`.odin` 二进制本身不变，但 sidecar 必须由新编译器重建。
pub const OVM_ABI_SCHEMA_VERSION: u32 = 2;

/// OVM 库导出 ABI 合同。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OvmAbiContract {
    /// schema 版本。
    pub schema_version: u32,
    /// 目标车道标识（固定 `ovm`）。
    pub lane: String,
    /// 按逻辑名排序的导出合同。
    pub exports: Vec<OvmAbiExport>,
    /// 覆盖 `schema_version` 与全部导出的稳定 digest（`sha256-<hex>`）。
    pub digest: String,
}

/// 单个库导出的 OVM ABI 合同。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OvmAbiExport {
    /// 逻辑导出名（`.odin` 模块导出表里的物理符号）。
    pub logical_name: String,
    /// 源码声明名：由目标计划在导出登记时冻结，消费端不得用 `logical_name`
    /// 或物理入口字符串复制冒充。
    pub source_name: String,
    /// 按声明顺序排列的参数。
    pub params: Vec<OvmAbiParam>,
    /// 返回值结构；无返回值时为 [`OvmAbiType::Unit`]。
    pub returns: OvmAbiType,
    /// 返回值物理载体（来自 plan 冻结合同）。
    pub returns_carrier: String,
}

/// 单个入口参数的 OVM ABI 合同。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OvmAbiParam {
    /// 声明下标（0 起连续）。
    pub index: usize,
    /// canonical 参数名。
    pub name: String,
    /// 参数结构。
    pub ty: OvmAbiType,
    /// 物理载体（来自 plan 冻结合同）。
    pub carrier: String,
}

/// OVM 物理投影后的 ABI 类型。
///
/// 标量保留语义身份，宿主按该身份编解码；值聚合携带模块布局下标与声明顺序槽位。
/// 引用实例保留不透明身份，宿主不得根据字段形状重建。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OvmAbiType {
    /// 无值（仅返回位）。
    Unit,
    /// 32-bit 整数。
    I32,
    /// 64-bit 整数。
    I64,
    /// 32-bit 浮点。
    F32,
    /// 64-bit 浮点。
    F64,
    /// 布尔。
    Bool,
    /// Unicode 标量字符。
    Char,
    /// 文本值（`utf8`）。文本不是标量，物理形态由冻结文本边界决定。
    Text {
        /// 文本边界表示。
        representation: OvmTextRepresentation,
    },
    /// 堆数组 `[T]`；宿主按元素结构装配等长槽位对象。
    Array {
        /// 元素结构。
        element: Box<OvmAbiType>,
    },
    /// 定长数组 `[T; N]`。
    FixedArray {
        /// 元素结构。
        element: Box<OvmAbiType>,
        /// 元素数量。
        length: usize,
    },
    /// `T?`：物理表示由 [`OvmOptionBoxing`] 显式声明，宿主不得按“空对象”推断。
    Option {
        /// 非空载荷结构。
        inner: Box<OvmAbiType>,
        /// 显式 box 语义：嵌套 Option 必须带判别 tag，禁止用 `null` 同时表示
        /// 外层 `None` 与内层 `None`。
        boxing: OvmOptionBoxing,
    },
    /// 位置有语义的产品聚合。
    Tuple {
        /// 按声明顺序排列的字段。
        fields: Vec<OvmAbiType>,
    },
    /// 值存储具名聚合：宿主按 `layout` + 槽位装配。
    Aggregate {
        /// 模块布局下标（`.odin` `layouts` 表下标）。
        layout: i32,
        /// 简单名。
        name: String,
        /// 完整命名空间路径。
        module_path: String,
        /// 按声明顺序排列的字段；字段在对象里的槽位等于其下标。
        fields: Vec<OvmAbiField>,
    },
    /// 引用存储名义实例的共享身份（不是字段快照）。
    InstanceHandle {
        /// 模块布局下标。
        layout: i32,
        /// 简单名。
        name: String,
        /// 完整命名空间路径。
        module_path: String,
    },
    /// unite：物理布局由模块 sum 布局下标定位；tag 与 payload 槽位都是 OVM
    /// lowering 已冻结的模块布局事实。
    Unite {
        /// 模块 sum 布局下标（`.odin` `layouts` 表下标）。
        layout: i32,
        /// sum 简单名。
        name: String,
        /// 判别 tag 槽位（OVM 冻结配方恒为 0）。
        tag_slot: usize,
        /// 载荷槽位（OVM 冻结配方恒为 1；零载荷变体在该槽放 `Value::Null`）。
        payload_slot: usize,
        /// 按声明顺序排列的变体。
        variants: Vec<OvmAbiVariant>,
    },
}

impl OvmAbiType {
    /// 返回该类型是否物理上是一个堆句柄。
    pub fn is_handle(&self) -> bool {
        matches!(
            self,
            Self::Array { .. }
                | Self::FixedArray { .. }
                | Self::Option { .. }
                | Self::Tuple { .. }
                | Self::Aggregate { .. }
                | Self::InstanceHandle { .. }
                | Self::Unite { .. }
        )
    }
}

/// 具名聚合字段合同。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OvmAbiField {
    /// 字段名（来自冻结布局）。
    pub name: String,
    /// 字段结构。
    pub ty: OvmAbiType,
}

/// `utf8` 文本值的 OVM 边界表示。
///
/// 判据：文本不是标量。`utf8` 的物理形态由目标计划为**该槽**冻结的文本布局
/// 决定，不由类型名或目标名猜测：
/// - 冻结了文本布局 → 托管文本对象（Reference 存储，单 `[u8]` 槽，UTF-8 字节）；
/// - 没冻结 → raw 宿主串（`Value::String` / JSON string）。
///
/// wasm 不存在这两个分支：JS glue 用 intern 表把字符串映射为 `i32` 句柄，
/// 因此 plan 的 `I32` 只是 wasm 物理事实，OVM 不得复用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OvmTextRepresentation {
    /// 直接过界：JSON string ↔ `Value::String`。
    Raw,
    /// 托管文本对象：`layout` 的 `byte_slot` 槽是 UTF-8 字节数组。
    Managed {
        /// 文本对象在 `.odin` 布局表里的下标。
        layout: i32,
        /// 文本对象字段总数（冻结配方恒为 1）。
        field_count: usize,
        /// UTF-8 字节数组所在槽位（冻结配方恒为 0）。
        byte_slot: usize,
    },
}

/// unite 变体身份。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OvmAbiVariant {
    /// 变体名。
    pub name: String,
    /// 判别 tag。
    pub tag: u32,
    /// 变体载荷结构；零载荷变体为 `None`。
    pub payload: Option<Box<OvmAbiType>>,
}

/// `Option` 的 OVM 物理 box 语义。
///
/// `Some(None)` 与外层 `None` 在“用 `null` 表示 None”的表示下物理同形——这是
/// 类型信息在边界上的真实丢失，不是序列化细节。因此合同必须显式声明：
///
/// - [`Niche`](Self::Niche)：内层不是 `Option`。`None` = `Value::Null`，
///   `Some(x)` = `x` 本身。
/// - [`Boxed`](Self::Boxed)：内层是 `Option`。三种形态的物理表示分别是
///   `None` = `Value::Null`、
///   `Some(None)` = 2 槽对象 `tag=1, payload=Value::Null`、
///   `Some(Some(x))` = 2 槽对象 `tag=1, payload=x`（`x` 再按内层合同解释）。
///
/// 判别 tag 的冻结配方向宿主暴露为 `tag_slot` / `payload_slot`：`0` 是 `None`，
/// `1` 是 `Some`。消费端只按合同取，禁止“是 null 就当 None”或“空对象当 None”
/// 的推断。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OvmOptionBoxing {
    /// 内层物理表示不含 `null` 歧义时使用。
    Niche,
    /// 内层本身是 `Option` 时强制显式 box。
    Boxed {
        /// box 对象在 `.odin` 布局表里的下标（冻结配方恒为 2 槽）。
        layout: i32,
        /// 判别 tag 槽位（冻结配方恒为 0；`0 = None`、`1 = Some`）。
        tag_slot: usize,
        /// 载荷槽位（冻结配方恒为 1）。
        payload_slot: usize,
    },
}

/// OVM 库导出 sidecar 的文件名后缀：每个物理产物各持一份。
pub const OVM_ABI_SIDECAR_SUFFIX: &str = ".ovm-abi.json";

/// 物理产物对应的 sidecar 文件名（`app.odin` → `app.odin.ovm-abi.json`）。
pub fn ovm_abi_sidecar_file(artifact: &str) -> String {
    format!("{artifact}{OVM_ABI_SIDECAR_SUFFIX}")
}

/// OVM 库导出 sidecar（`<artifact>.ovm-abi.json`）：合同 + 它所描述 `.odin` 产物的整体哈希。
///
/// 哈希覆盖产物**全部字节**，不挑字段计算：`.odin` 的布局表、常量池、代码段都
/// 参与 ABI 解释，挑字段迟早漏。宿主读取 sidecar 后必须先按整份产物重算哈希，
/// 对不上即失败闭合，禁止按未校验的布局解释内存。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OvmAbiSidecar {
    /// 导出 ABI 合同。
    pub contract: OvmAbiContract,
    /// 产物文件名（例如 `app.odin`）。
    pub artifact: String,
    /// 产物整体哈希（`sha256-<hex>`）。
    pub artifact_sha256: String,
}

impl OvmAbiSidecar {
    /// 以产物全部字节冻结 sidecar；哈希算法与 [`Self::verify_against`] 唯一。
    pub fn new(contract: OvmAbiContract, artifact: String, artifact_bytes: &[u8]) -> Self {
        Self { contract, artifact, artifact_sha256: artifact_sha256(artifact_bytes) }
    }

    /// 用实际产物字节校验 sidecar；不一致即失败闭合。
    pub fn verify_against(&self, artifact_bytes: &[u8]) -> Result<(), String> {
        let actual = artifact_sha256(artifact_bytes);
        if actual != self.artifact_sha256 {
            return Err(format!(
                "OVM ABI sidecar 与产物 `{}` 哈希不一致：合同 `{}`，实际 `{actual}`；\
                 拒绝按未校验的 ABI 布局解释内存",
                self.artifact, self.artifact_sha256
            ));
        }
        Ok(())
    }
}

/// `.odin` 产物整体 SHA-256（`sha256-<hex>`）。
pub fn artifact_sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    format!("sha256-{hex}")
}

fn json_string(value: &str) -> JsonValueNode {
    JsonValueNode::String(JsonString { value: value.to_string(), span: (0..0).into() })
}

fn json_number(value: i128) -> JsonValueNode {
    JsonValueNode::Number(data_text_json::ast::JsonNumber::from_i128(value))
}

fn json_array(items: Vec<JsonValueNode>) -> JsonValueNode {
    JsonValueNode::Array(JsonArray { elements: items, span: (0..0).into() })
}

fn json_object(fields: Vec<(&str, JsonValueNode)>) -> JsonValueNode {
    JsonValueNode::Object(JsonObject {
        fields: fields
            .into_iter()
            .map(|(name, value)| JsonField {
                name: JsonString { value: name.to_string(), span: (0..0).into() },
                value,
                span: (0..0).into(),
            })
            .collect(),
        span: (0..0).into(),
    })
}

fn encode_pretty(value: &JsonValueNode) -> String {
    let mut out = String::new();
    write_pretty(value, 0, &mut out);
    out
}

fn write_pretty(value: &JsonValueNode, indent: usize, out: &mut String) {
    match value {
        JsonValueNode::Array(array) if array.elements.is_empty() => out.push_str("[]"),
        JsonValueNode::Array(array) => {
            out.push_str("[\n");
            for (index, item) in array.elements.iter().enumerate() {
                push_indent(out, indent + 2);
                write_pretty(item, indent + 2, out);
                if index + 1 < array.elements.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            push_indent(out, indent);
            out.push(']');
        }
        JsonValueNode::Object(object) if object.fields.is_empty() => out.push_str("{}"),
        JsonValueNode::Object(object) => {
            out.push_str("{\n");
            for (index, field) in object.fields.iter().enumerate() {
                push_indent(out, indent + 2);
                out.push_str(&json_string(&field.name.value).to_string());
                out.push_str(": ");
                write_pretty(&field.value, indent + 2, out);
                if index + 1 < object.fields.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            push_indent(out, indent);
            out.push('}');
        }
        other => out.push_str(&other.to_string()),
    }
}

fn push_indent(out: &mut String, indent: usize) {
    for _ in 0..indent {
        out.push(' ');
    }
}

fn ovm_text_representation_json(representation: &OvmTextRepresentation) -> JsonValueNode {
    match representation {
        OvmTextRepresentation::Raw => json_object(vec![
            ("kind", json_string("Raw")),
        ]),
        OvmTextRepresentation::Managed { layout, field_count, byte_slot } => json_object(vec![
            ("kind", json_string("Managed")),
            ("layout", json_number(i128::from(*layout))),
            ("field_count", json_number(*field_count as i128)),
            ("byte_slot", json_number(*byte_slot as i128)),
        ]),
    }
}

fn ovm_option_boxing_json(boxing: OvmOptionBoxing) -> JsonValueNode {
    match boxing {
        OvmOptionBoxing::Niche => json_object(vec![("kind", json_string("Niche"))]),
        OvmOptionBoxing::Boxed { layout, tag_slot, payload_slot } => json_object(vec![
            ("kind", json_string("Boxed")),
            ("layout", json_number(i128::from(layout))),
            ("tag_slot", json_number(tag_slot as i128)),
            ("payload_slot", json_number(payload_slot as i128)),
        ]),
    }
}

fn ovm_abi_field_json(field: &OvmAbiField) -> JsonValueNode {
    json_object(vec![
        ("name", json_string(&field.name)),
        ("type", ovm_abi_type_json(&field.ty)),
    ])
}

fn ovm_abi_variant_json(variant: &OvmAbiVariant) -> JsonValueNode {
    let mut fields = vec![
        ("name", json_string(&variant.name)),
        ("tag", json_number(i128::from(variant.tag))),
    ];
    if let Some(payload) = &variant.payload {
        fields.push(("payload", ovm_abi_type_json(payload)));
    }
    json_object(fields)
}

fn ovm_abi_type_json(schema: &OvmAbiType) -> JsonValueNode {
    let kind = |name: &str| json_object(vec![("kind", json_string(name))]);
    match schema {
        OvmAbiType::Unit => kind("Unit"),
        OvmAbiType::I32 => kind("I32"),
        OvmAbiType::I64 => kind("I64"),
        OvmAbiType::F32 => kind("F32"),
        OvmAbiType::F64 => kind("F64"),
        OvmAbiType::Bool => kind("Bool"),
        OvmAbiType::Char => kind("Char"),
        OvmAbiType::Text { representation } => json_object(vec![
            ("kind", json_string("Text")),
            ("representation", ovm_text_representation_json(representation)),
        ]),
        OvmAbiType::Array { element } => json_object(vec![
            ("kind", json_string("Array")),
            ("element", ovm_abi_type_json(element)),
        ]),
        OvmAbiType::FixedArray { element, length } => json_object(vec![
            ("kind", json_string("FixedArray")),
            ("element", ovm_abi_type_json(element)),
            ("length", json_number(*length as i128)),
        ]),
        OvmAbiType::Option { inner, boxing } => json_object(vec![
            ("kind", json_string("Option")),
            ("inner", ovm_abi_type_json(inner)),
            ("boxing", ovm_option_boxing_json(*boxing)),
        ]),
        OvmAbiType::Tuple { fields } => json_object(vec![
            ("kind", json_string("Tuple")),
            ("fields", json_array(fields.iter().map(ovm_abi_type_json).collect())),
        ]),
        OvmAbiType::Aggregate { layout, name, module_path, fields } => json_object(vec![
            ("kind", json_string("Aggregate")),
            ("layout", json_number(i128::from(*layout))),
            ("name", json_string(name)),
            ("module_path", json_string(module_path)),
            ("fields", json_array(fields.iter().map(ovm_abi_field_json).collect())),
        ]),
        OvmAbiType::InstanceHandle { layout, name, module_path } => json_object(vec![
            ("kind", json_string("InstanceHandle")),
            ("layout", json_number(i128::from(*layout))),
            ("name", json_string(name)),
            ("module_path", json_string(module_path)),
        ]),
        OvmAbiType::Unite { layout, name, tag_slot, payload_slot, variants } => json_object(vec![
            ("kind", json_string("Unite")),
            ("layout", json_number(i128::from(*layout))),
            ("name", json_string(name)),
            ("tag_slot", json_number(*tag_slot as i128)),
            ("payload_slot", json_number(*payload_slot as i128)),
            ("variants", json_array(variants.iter().map(ovm_abi_variant_json).collect())),
        ]),
    }
}

fn ovm_abi_param_json(param: &OvmAbiParam) -> JsonValueNode {
    json_object(vec![
        ("index", json_number(param.index as i128)),
        ("name", json_string(&param.name)),
        ("type", ovm_abi_type_json(&param.ty)),
        ("carrier", json_string(&param.carrier)),
    ])
}

fn ovm_abi_export_json(export: &OvmAbiExport) -> JsonValueNode {
    json_object(vec![
        ("logical_name", json_string(&export.logical_name)),
        ("source_name", json_string(&export.source_name)),
        ("params", json_array(export.params.iter().map(ovm_abi_param_json).collect())),
        ("returns", ovm_abi_type_json(&export.returns)),
        ("returns_carrier", json_string(&export.returns_carrier)),
    ])
}

fn ovm_abi_contract_json(contract: &OvmAbiContract) -> JsonValueNode {
    json_object(vec![
        ("schema_version", json_number(i128::from(contract.schema_version))),
        ("lane", json_string(&contract.lane)),
        ("exports", json_array(contract.exports.iter().map(ovm_abi_export_json).collect())),
        ("digest", json_string(&contract.digest)),
    ])
}

fn parse_object<'a>(node: &'a JsonValueNode, what: &str) -> Result<&'a JsonObject, String> {
    node.as_object().ok_or_else(|| format!("{what} 必须是 JSON 对象"))
}

fn parse_array<'a>(node: &'a JsonValueNode, what: &str) -> Result<&'a JsonArray, String> {
    node.as_array().ok_or_else(|| format!("{what} 必须是 JSON 数组"))
}

fn parse_required_string(object: &JsonObject, key: &str, what: &str) -> Result<String, String> {
    object
        .get(key)
        .and_then(JsonValueNode::as_str)
        .map(str::to_string)
        .ok_or_else(|| format!("{what} 缺少字符串字段 `{key}`"))
}

fn parse_required_i128(object: &JsonObject, key: &str, what: &str) -> Result<i128, String> {
    let value = object.get(key).ok_or_else(|| format!("{what} 缺少字段 `{key}`"))?;
    value.as_i128().ok_or_else(|| format!("{what} 字段 `{key}` 必须是整数"))
}

fn parse_required_usize(object: &JsonObject, key: &str, what: &str) -> Result<usize, String> {
    let value = parse_required_i128(object, key, what)?;
    usize::try_from(value).map_err(|_| format!("{what} 字段 `{key}` 超出非负整数范围"))
}

fn parse_i32(object: &JsonObject, key: &str, what: &str) -> Result<i32, String> {
    let value = parse_required_i128(object, key, what)?;
    i32::try_from(value).map_err(|_| format!("{what} 字段 `{key}` 超出 32 位整数范围"))
}

fn parse_tag_kind<'a>(node: &'a JsonValueNode, what: &str) -> Result<(&'a JsonObject, &'a str), String> {
    let object = parse_object(node, what)?;
    let kind = object
        .get("kind")
        .and_then(JsonValueNode::as_str)
        .ok_or_else(|| format!("{what} 缺少字符串字段 `kind`"))?;
    Ok((object, kind))
}

fn parse_ovm_text_json(node: &JsonValueNode) -> Result<OvmTextRepresentation, String> {
    let (object, kind) = parse_tag_kind(node, "OvmTextRepresentation")?;
    match kind {
        "Raw" => Ok(OvmTextRepresentation::Raw),
        "Managed" => Ok(OvmTextRepresentation::Managed {
            layout: parse_i32(object, "layout", "OvmTextRepresentation::Managed")?,
            field_count: parse_required_usize(object, "field_count", "OvmTextRepresentation::Managed")?,
            byte_slot: parse_required_usize(object, "byte_slot", "OvmTextRepresentation::Managed")?,
        }),
        other => Err(format!("OvmTextRepresentation 未知 kind `{other}`")),
    }
}

fn parse_ovm_boxing_json(node: &JsonValueNode) -> Result<OvmOptionBoxing, String> {
    let (object, kind) = parse_tag_kind(node, "OvmOptionBoxing")?;
    match kind {
        "Niche" => Ok(OvmOptionBoxing::Niche),
        "Boxed" => Ok(OvmOptionBoxing::Boxed {
            layout: parse_i32(object, "layout", "OvmOptionBoxing::Boxed")?,
            tag_slot: parse_required_usize(object, "tag_slot", "OvmOptionBoxing::Boxed")?,
            payload_slot: parse_required_usize(object, "payload_slot", "OvmOptionBoxing::Boxed")?,
        }),
        other => Err(format!("OvmOptionBoxing 未知 kind `{other}`")),
    }
}

fn parse_ovm_type_json(node: &JsonValueNode) -> Result<OvmAbiType, String> {
    let (object, kind) = parse_tag_kind(node, "OvmAbiType")?;
    let what = format!("OvmAbiType::{kind}");
    Ok(match kind {
        "Unit" => OvmAbiType::Unit,
        "I32" => OvmAbiType::I32,
        "I64" => OvmAbiType::I64,
        "F32" => OvmAbiType::F32,
        "F64" => OvmAbiType::F64,
        "Bool" => OvmAbiType::Bool,
        "Char" => OvmAbiType::Char,
        "Text" => OvmAbiType::Text {
            representation: parse_ovm_text_json(
                object.get("representation").ok_or_else(|| format!("{what} 缺少字段 `representation`"))?,
            )?,
        },
        "Array" => OvmAbiType::Array {
            element: Box::new(parse_ovm_type_json(
                object.get("element").ok_or_else(|| format!("{what} 缺少字段 `element`"))?,
            )?),
        },
        "FixedArray" => OvmAbiType::FixedArray {
            element: Box::new(parse_ovm_type_json(
                object.get("element").ok_or_else(|| format!("{what} 缺少字段 `element`"))?,
            )?),
            length: parse_required_usize(object, "length", &what)?,
        },
        "Option" => OvmAbiType::Option {
            inner: Box::new(parse_ovm_type_json(
                object.get("inner").ok_or_else(|| format!("{what} 缺少字段 `inner`"))?,
            )?),
            boxing: parse_ovm_boxing_json(
                object.get("boxing").ok_or_else(|| format!("{what} 缺少字段 `boxing`"))?,
            )?,
        },
        "Tuple" => {
            let fields = parse_array(
                object.get("fields").ok_or_else(|| format!("{what} 缺少字段 `fields`"))?,
                "OvmAbiType::Tuple.fields",
            )?;
            OvmAbiType::Tuple {
                fields: fields
                    .elements
                    .iter()
                    .map(parse_ovm_type_json)
                    .collect::<Result<Vec<_>, _>>()?,
            }
        }
        "Aggregate" => {
            let fields = parse_array(
                object.get("fields").ok_or_else(|| format!("{what} 缺少字段 `fields`"))?,
                "OvmAbiType::Aggregate.fields",
            )?;
            OvmAbiType::Aggregate {
                layout: parse_i32(object, "layout", &what)?,
                name: parse_required_string(object, "name", &what)?,
                module_path: parse_required_string(object, "module_path", &what)?,
                fields: fields
                    .elements
                    .iter()
                    .map(|field| {
                        let field = parse_object(field, "OvmAbiField")?;
                        Ok(OvmAbiField {
                            name: parse_required_string(field, "name", "OvmAbiField")?,
                            ty: parse_ovm_type_json(
                                field.get("type").ok_or_else(|| "OvmAbiField 缺少字段 `type`".to_string())?,
                            )?,
                        })
                    })
                    .collect::<Result<Vec<_>, String>>()?,
            }
        }
        "InstanceHandle" => OvmAbiType::InstanceHandle {
            layout: parse_i32(object, "layout", &what)?,
            name: parse_required_string(object, "name", &what)?,
            module_path: parse_required_string(object, "module_path", &what)?,
        },
        "Unite" => {
            let variants = parse_array(
                object.get("variants").ok_or_else(|| format!("{what} 缺少字段 `variants`"))?,
                "OvmAbiType::Unite.variants",
            )?;
            OvmAbiType::Unite {
                layout: parse_i32(object, "layout", &what)?,
                name: parse_required_string(object, "name", &what)?,
                tag_slot: parse_required_usize(object, "tag_slot", &what)?,
                payload_slot: parse_required_usize(object, "payload_slot", &what)?,
                variants: variants
                    .elements
                    .iter()
                    .map(|variant| {
                        let variant = parse_object(variant, "OvmAbiVariant")?;
                        let payload = match variant.get("payload") {
                            None | Some(JsonValueNode::Null(_)) => None,
                            Some(value) => Some(Box::new(parse_ovm_type_json(value)?)),
                        };
                        let tag = parse_required_i128(variant, "tag", "OvmAbiVariant")?;
                        Ok(OvmAbiVariant {
                            name: parse_required_string(variant, "name", "OvmAbiVariant")?,
                            tag: u32::try_from(tag).map_err(|_| "OvmAbiVariant tag 超出 u32 范围".to_string())?,
                            payload,
                        })
                    })
                    .collect::<Result<Vec<_>, String>>()?,
            }
        }
        other => return Err(format!("OvmAbiType 未知 kind `{other}`")),
    })
}

/// 解析 `<artifact>.ovm-abi.json` sidecar 文本。
pub fn parse_ovm_abi_sidecar_json(text: &str) -> Result<OvmAbiSidecar, String> {
    let root_node = data_text_json::parse(text)?;
    let root = parse_object(&root_node, "OvmAbiSidecar")?;
    let contract_node = root.get("contract").ok_or_else(|| "OvmAbiSidecar 缺少字段 `contract`".to_string())?;
    let contract = parse_object(contract_node, "OvmAbiContract")?;
    let exports = parse_array(
        contract.get("exports").ok_or_else(|| "OvmAbiContract 缺少字段 `exports`".to_string())?,
        "OvmAbiContract.exports",
    )?;
    let exports = exports
        .elements
        .iter()
        .map(|export| {
            let export = parse_object(export, "OvmAbiExport")?;
            let params = parse_array(
                export.get("params").ok_or_else(|| "OvmAbiExport 缺少字段 `params`".to_string())?,
                "OvmAbiExport.params",
            )?;
            Ok(OvmAbiExport {
                logical_name: parse_required_string(export, "logical_name", "OvmAbiExport")?,
                source_name: parse_required_string(export, "source_name", "OvmAbiExport")?,
                params: params
                    .elements
                    .iter()
                    .map(|param| {
                        let param = parse_object(param, "OvmAbiParam")?;
                        Ok(OvmAbiParam {
                            index: parse_required_usize(param, "index", "OvmAbiParam")?,
                            name: parse_required_string(param, "name", "OvmAbiParam")?,
                            ty: parse_ovm_type_json(
                                param.get("type").ok_or_else(|| "OvmAbiParam 缺少字段 `type`".to_string())?,
                            )?,
                            carrier: parse_required_string(param, "carrier", "OvmAbiParam")?,
                        })
                    })
                    .collect::<Result<Vec<_>, String>>()?,
                returns: parse_ovm_type_json(
                    export.get("returns").ok_or_else(|| "OvmAbiExport 缺少字段 `returns`".to_string())?,
                )?,
                returns_carrier: parse_required_string(export, "returns_carrier", "OvmAbiExport")?,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    let schema_version = parse_required_i128(contract, "schema_version", "OvmAbiContract")?;
    let contract = OvmAbiContract {
        schema_version: u32::try_from(schema_version)
            .map_err(|_| "OvmAbiContract schema_version 超出 u32 范围".to_string())?,
        lane: parse_required_string(contract, "lane", "OvmAbiContract")?,
        exports,
        digest: parse_required_string(contract, "digest", "OvmAbiContract")?,
    };
    Ok(OvmAbiSidecar {
        contract,
        artifact: parse_required_string(root, "artifact", "OvmAbiSidecar")?,
        artifact_sha256: parse_required_string(root, "artifact_sha256", "OvmAbiSidecar")?,
    })
}

impl OvmAbiType {
    /// 紧凑确定性 JSON 文本，可作为类型身份键使用。
    pub fn to_json_string(&self) -> String {
        ovm_abi_type_json(self).to_string()
    }
}

/// 合同 digest 的规范输入 JSON（`schema_version` / `lane` / `exports`）。
pub fn ovm_abi_digest_input_json(schema_version: u32, lane: &str, exports: &[OvmAbiExport]) -> String {
    json_object(vec![
        ("schema_version", json_number(i128::from(schema_version))),
        ("lane", json_string(lane)),
        ("exports", json_array(exports.iter().map(ovm_abi_export_json).collect())),
    ])
    .to_string()
}

impl OvmAbiSidecar {
    /// 确定性 pretty JSON sidecar 内容（字段名与旧 serde 输出一致）。
    pub fn to_json_pretty(&self) -> String {
        encode_pretty(&json_object(vec![
            ("contract", ovm_abi_contract_json(&self.contract)),
            ("artifact", json_string(&self.artifact)),
            ("artifact_sha256", json_string(&self.artifact_sha256)),
        ]))
    }
}

impl OvmAbiContract {
    /// 按逻辑名查询导出合同。
    pub fn export(&self, logical_name: &str) -> Option<&OvmAbiExport> {
        self.exports.iter().find(|export| export.logical_name == logical_name)
    }

    /// 校验合同引用的每个布局下标都对应 `.odin` 的真实布局，且物理 recipe 可判。
    ///
    /// 这是“合同与运行时实际布局一致”的机械检查：
    /// - 托管文本的 `layout` / `field_count` / `byte_slot` 必须落在真实布局内；
    /// - 嵌套 Option 必须显式 box（`Niche` 会把 `Some(None)` 与 `None` 塌陷）；
    /// - box 布局必须是 2 槽且 `tag_slot` / `payload_slot` 为冻结配方；
    /// - 聚合 / 序列声明的字段数必须与真实布局一致；
    /// - unite 布局必须是 2 槽且 tag / payload 槽位为冻结配方。
    ///
    /// 任何一项不满足都失败闭合，禁止宿主按另一种解释继续。
    pub fn verify_against_layouts(&self, layouts: &[OdinLayout]) -> Result<(), String> {
        if self.schema_version != OVM_ABI_SCHEMA_VERSION {
            return Err(format!("OVM ABI 合同 schema 版本 {} 与当前支持的 {OVM_ABI_SCHEMA_VERSION} 不一致", self.schema_version));
        }
        for export in &self.exports {
            for param in &export.params {
                verify_type(&param.ty, layouts, &format!("导出 `{}` 参数 {}", export.logical_name, param.name))?;
            }
            verify_type(&export.returns, layouts, &format!("导出 `{}` 返回", export.logical_name))?;
        }
        Ok(())
    }
}

/// 合同结构对 `.odin` 布局表的机械校验（见 [`OvmAbiContract::verify_against_layouts`]）。
fn verify_type(ty: &OvmAbiType, layouts: &[OdinLayout], site: &str) -> Result<(), String> {
    let check_layout = |index: i32, expected: usize, role: &str| -> Result<(), String> {
        let position = usize::try_from(index).map_err(|_| format!("{site} 的 {role} 布局下标 `{index}` 为负"))?;
        let layout =
            layouts.get(position).ok_or_else(|| format!("{site} 的 {role} 布局下标 `{index}` 超出 `.odin` 布局表（{} 项）", layouts.len()))?;
        if usize::try_from(layout.field_count) != Ok(expected) {
            return Err(format!("{site} 的 {role} 声明字段数 {expected} 与 `.odin` 布局 `{index}` 的字段数 {} 不一致", layout.field_count));
        }
        Ok(())
    };
    match ty {
        OvmAbiType::Unit | OvmAbiType::I32 | OvmAbiType::I64 | OvmAbiType::F32 | OvmAbiType::F64 | OvmAbiType::Bool | OvmAbiType::Char => {
            Ok(())
        }
        OvmAbiType::Text { representation: OvmTextRepresentation::Raw } => Ok(()),
        OvmAbiType::Text { representation: OvmTextRepresentation::Managed { layout, field_count, byte_slot } } => {
            check_layout(*layout, *field_count, "托管文本")?;
            if *byte_slot >= *field_count {
                return Err(format!("{site} 的托管文本字节槽 {byte_slot} 超出声明字段数 {field_count}"));
            }
            Ok(())
        }
        OvmAbiType::Array { element } => verify_type(element, layouts, site),
        OvmAbiType::FixedArray { element, .. } => verify_type(element, layouts, site),
        OvmAbiType::Option { inner, boxing } => {
            if matches!(inner.as_ref(), OvmAbiType::Option { .. }) && matches!(boxing, OvmOptionBoxing::Niche) {
                return Err(format!(
                    "{site} 的嵌套 Option 使用 `Niche` 表示：`Some(None)` 与外层 `None` 会塌陷成同一物理值；\
                     嵌套 Option 必须显式 box（tag + payload 槽）"
                ));
            }
            if let OvmOptionBoxing::Boxed { layout, tag_slot, payload_slot } = boxing {
                check_layout(*layout, 2, "Option box")?;
                if *tag_slot != 0 || *payload_slot != 1 {
                    return Err(format!(
                        "{site} 的 Option box 配方必须是 tag_slot=0 / payload_slot=1，实际 tag_slot={tag_slot} / payload_slot={payload_slot}"
                    ));
                }
            }
            verify_type(inner, layouts, site)
        }
        OvmAbiType::Tuple { fields } => {
            for (index, field) in fields.iter().enumerate() {
                verify_type(field, layouts, &format!("{site}::tuple[{index}]"))?;
            }
            Ok(())
        }
        OvmAbiType::Aggregate { layout, fields, name, .. } => {
            check_layout(*layout, fields.len(), &format!("聚合 `{name}`"))?;
            for field in fields {
                verify_type(&field.ty, layouts, &format!("{site}::{}", field.name))?;
            }
            Ok(())
        }
        OvmAbiType::InstanceHandle { layout, name, .. } => {
            let position = usize::try_from(*layout).map_err(|_| format!("{site} 的引用实例 `{name}` 布局下标 `{layout}` 为负"))?;
            layouts.get(position).ok_or_else(|| format!("{site} 的引用实例 `{name}` 布局下标 `{layout}` 超出 `.odin` 布局表"))?;
            Ok(())
        }
        OvmAbiType::Unite { layout, name, tag_slot, payload_slot, variants } => {
            check_layout(*layout, 2, &format!("unite `{name}`"))?;
            if *tag_slot != 0 || *payload_slot != 1 {
                return Err(format!(
                    "{site} 的 unite 配方必须是 tag_slot=0 / payload_slot=1，实际 tag_slot={tag_slot} / payload_slot={payload_slot}"
                ));
            }
            let mut tags = BTreeSet::new();
            for variant in variants {
                if !tags.insert(variant.tag) {
                    return Err(format!("{site} 的 unite `{name}` 变体 `{}` 判别 tag {} 重复", variant.name, variant.tag));
                }
                if let Some(payload) = &variant.payload {
                    verify_type(payload, layouts, &format!("{site}::{}", variant.name))?;
                }
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_sidecar() -> OvmAbiSidecar {
        OvmAbiSidecar {
            contract: OvmAbiContract {
                schema_version: OVM_ABI_SCHEMA_VERSION,
                lane: "ovm".to_string(),
                exports: vec![OvmAbiExport {
                    logical_name: "twoSum".to_string(),
                    source_name: "two_sum".to_string(),
                    params: vec![OvmAbiParam {
                        index: 0,
                        name: "nums".to_string(),
                        ty: OvmAbiType::Array { element: Box::new(OvmAbiType::I64) },
                        carrier: "handle".to_string(),
                    }],
                    returns: OvmAbiType::Option {
                        inner: Box::new(OvmAbiType::Tuple {
                            fields: vec![OvmAbiType::I32, OvmAbiType::Text { representation: OvmTextRepresentation::Raw }],
                        }),
                        boxing: OvmOptionBoxing::Boxed { layout: 2, tag_slot: 0, payload_slot: 1 },
                    },
                    returns_carrier: "handle".to_string(),
                }],
                digest: "sha256-deadbeef".to_string(),
            },
            artifact: "app.odin".to_string(),
            artifact_sha256: "sha256-feedface".to_string(),
        }
    }

    #[test]
    fn sidecar_pretty_json_roundtrips_through_parser() {
        let sidecar = sample_sidecar();
        let text = sidecar.to_json_pretty();
        let parsed = parse_ovm_abi_sidecar_json(&text).expect("sidecar json");
        assert_eq!(parsed, sidecar);
    }

    #[test]
    fn type_compact_json_string_is_stable() {
        let schema = OvmAbiType::Option {
            inner: Box::new(OvmAbiType::I64),
            boxing: OvmOptionBoxing::Niche,
        };
        assert_eq!(
            schema.to_json_string(),
            r#"{"kind":"Option","inner":{"kind":"I64"},"boxing":{"kind":"Niche"}}"#
        );
    }
}
