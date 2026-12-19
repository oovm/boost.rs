//! 阶段 B：唯一的 Valkyrie → Wasm ABI 合同。
//!
//! 本模块为 `nyar.library_invoke` JSON section 提供**结构化、可序列化**的
//! ABI schema 枚举。
//!
//! 设计约束（架构师硬性要求）：
//! - 禁止按容器名称硬编码 ABI（`is_list_i64`、`is_arraylist` 一律禁止）
//! - 禁止按函数名判断导出入口
//! - 禁止缺 layout 时默认布局
//! - 每个 WasmTypeFact 必须生成语义 identity；不认识的变体显式返回 `Unsupported`
//!
//! 下游消费：
//! - `library_invoke.rs`：序列化为 `nyar.library_invoke` JSON section
//! - `wasm_js_glue`：按结构化 schema 生成 JS marshal/demarshal 代码
//! - 其他宿主（CLR / JVM / Native）：按同一份 schema 生成各自绑定

use compiler_types::combined_content_hash;
use serde::{Deserialize, Serialize};

use super::{
    WasmAbiStructure, WasmLayoutFact, WasmModuleInput, WasmSequenceLevel, WasmSumLayoutFact,
    WasmSumVariantLayoutFact, WasmTypeFact, abi_structure_for_type, canonical_type_spelling,
};

/// 结构化 Wasm ABI schema。
///
/// 这是**唯一**跨后端的库导出 ABI 合同。每个枚举变体对应一类可以
/// 出现在 Wasm 导出函数参数/返回值位置的语义类型，携带足够让下游
/// 宿主生成 marshal 代码的信息。
///
/// # 与 `WasmTypeFact` 的关系
///
/// `WasmTypeFact` 是 wasm 目标私有类型事实；`WasmAbiType` 是
/// **ABI 位置筛选**后的子集——有些 `WasmTypeFact` 变体（如 `Function`）
/// 根本不允许出现在库导出的参数/返回值上，会被映射
/// 成 `Unsupported`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "PascalCase")]
pub enum WasmAbiType {
    /// Nothing / void-as-value。Wasm 无 carrier，JS glue 侧 `undefined`。
    Unit,

    /// 32-bit integer（有符号或无符号统一映射为 I32 carrier）。
    I32,

    /// 64-bit integer（有符号或无符号统一映射为 I64 carrier）。
    I64,

    /// 32-bit float。Wasm physical carrier: f32。
    ///
    /// Wasm 原生支持 `f32` 参数和返回值（有独立的 `valtype F32` 和
    /// 完整的 f32 指令集）。当前某些底层发射库可能只暴露了 F64 变体，
    /// 那是实现细节；ABI schema 层必须按 Wasm 原生能力声明 carrier。
    F32,

    /// 64-bit float。
    F64,

    /// Boolean，Wasm carrier 为 I32（0 = false，非零 = true）。
    Bool,

    /// Unicode scalar character，Wasm carrier 为 I32。
    Char,

    /// UTF-8 string。
    ///
    /// Node/JS-glue 轨宿主字符串走 i32 句柄（`hostIntern`），
    /// WASI 轨可能走 ptr+len——schema 只声明语义身份，不声明物理布局。
    Utf8,

    /// UTF-16 string（当前 JS glue 轨尚未支持，显式标为 Unsupported 更安全——
    /// 下游宿主看到 Utf16 可以拒绝而不是默默按 Utf8 处理）。
    #[serde(skip)]
    Utf16,

    /// Heap array `[T]`。
    ///
    /// 在 Wasm GC backend 里对应 `arraytype`（若元素是 reference）
    /// 或线性内存 buffer（若元素是纯 value）。
    Array {
        /// 元素类型的 ABI schema。
        element: Box<WasmAbiType>,
        /// 物理数组读写操作（wasm 导出名，按元素类型确定性派生）。
        ops: WasmAbiArrayOps,
        /// `[host_projection]` 声明授权的容器构造合同；普通 `[T]` 为 `None`。
        ///
        /// 序列视图的投影只由冻结布局计划的声明事实触发，本层只把声明级
        /// `Sequence` 结构翻译成 wasm 构造/读回合同，绝不按形状授予序列性。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        container: Option<Box<WasmAbiSequence>>,
    },

    /// Fixed-length stack array `[T; N]`。
    FixedArray {
        /// 元素类型的 ABI schema。
        element: Box<WasmAbiType>,
        /// 元素数量。
        length: usize,
    },

    /// Option / nullable `T?`。
    ///
    /// Nyar 源层写作 `Nullable(T)`；schema 层统一命名为 Option
    /// （与 Valkyrie 表面语法 `T?`、`Option<T>` 对齐）。
    ///
    /// Wasm 物理降级是 **niche**：`None` = `ref.null`，`Some(引用)` 直接是该引用；
    /// `Some(标量)` 则需要把标量装进 `[i32]` / `[i64]` box 后再放进 anyref 槽。
    /// `box_contract` 只在标量载荷需要装箱时出现；引用载荷（容器 / 具名聚合 /
    /// 嵌套 Option）没有合同，宿主直接透传。宿主不得按 kind 猜哪一侧。
    Option {
        /// 内部非空值类型。
        inner: Box<WasmAbiType>,
        /// 标量载荷的 box/unbox 导出合同；引用载荷为 `None`。
        #[serde(default, skip_serializing_if = "Option::is_none", rename = "box")]
        box_contract: Option<Box<WasmAbiOptionBox>>,
    },

    /// Tuple / product aggregate `(T1, T2, ...)`。
    ///
    /// 位置与位置之间有结构含义（不同于匿名 union）。
    Tuple {
        /// 按声明顺序排列的字段类型。
        fields: Vec<WasmAbiType>,
    },

    /// 布局引用解析出的具名聚合（用户自定义 struct、闭合泛型实例等）。
    ///
    /// 身份事实唯一来自适配器结算的冻结布局；泛型实例不再以拼写形态出现。
    ///
    /// # 稳定 nominal identity
    ///
    /// `name` 只是简单名；`module_path` 提供完整命名空间（例如
    /// `"std.collections"`）。下游宿主（JS glue / CLR / JVM）在 marshal
    /// 注册表中**必须同时检查两者**，才能区分同名但不同来源包的 aggregate。
    ///
    /// # 禁止硬编码
    ///
    /// 本变体**不**在 schema 生成阶段判断 `name` 是否等于 `"ArrayList"` /
    /// `"HashMap"`——那是下游宿主的 marshal 注册表要做的事。本模块只负责
    /// 忠实地传递语义身份。
    NamedAggregate {
        /// 名义类型的简单名（不含模块路径）。
        name: String,
        /// 类型所属的完整命名空间路径（例如 `"std::collections"`）。
        ///
        /// # 上游身份来源
        ///
        /// `name` / `module_path` 唯一来自冻结布局事实（`namespace` 的 `.`
        /// 规范为 `::`），不再从任何类型拼写拆分。
        ///
        /// 空字符串的场景只是**如实**的缺口：sum 声明目前没有 namespace 事实，
        /// 只有简单名；无名空间（顶层）布局本身也没有路径可拆。
        module_path: String,
        /// 实例化的泛型参数：布局引用词汇不携带泛型实参拼写，恒为空 vec，
        /// 保留字段只为兼容既有 JSON 消费者。
        generic_args: Vec<WasmAbiType>,
        /// 冻结布局派生的字段访问合同。
        ///
        /// 每个字段携带字段名、字段类型 schema 与从聚合句柄读出该字段的 wasm
        /// accessor 导出名。JS glue 等宿主据此按字段读回聚合；布局未注册时
        /// 整个 schema 结构化失败，宿主不会拿到只有身份、没有字段的桥。
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        fields: Vec<WasmAbiField>,
        /// 构造该聚合的 wasm 导出名（由布局身份确定性派生）；`None` 表示该布局
        /// 没有 GC struct 构造桥，宿主必须失败闭合而不是自行分配内存。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        constructor: Option<String>,
    },

    /// `class` 等引用存储名义实例的**不透明宿主句柄**。
    ///
    /// 冻结布局的存储类是 [`WasmStorageClass::Reference`] 且不是序列视图时，
    /// 该 nominal 在跨 ABI 位置是 GC 引用本身：语义是同一实例的共享身份，
    /// 不是字段快照。宿主必须原样保留该引用（JS glue 包装成不透明句柄对象），
    /// 不能按字段逐一复制；否则 `mut self` 方法会改在副本上，跨调用不可见。
    ///
    /// 实例由语言侧构造函数创建（例如 `[export]` 的 `new`），宿主不得按字段
    /// 现场重建；`name` / `module_path` 只作身份核对，字段合同不在本变体中。
    InstanceHandle {
        /// 名义类型的简单名（不含模块路径）。
        name: String,
        /// 类型所属的完整命名空间路径。
        module_path: String,
    },

    /// unite / sum 的变体身份合同。
    ///
    /// sum 在 Wasm 侧是 `[tag, payload]` GC struct；宿主拿到引用后经
    /// `tag_accessor` 读出判别值，再按 `variants` 的 tag→名字映射回读变体身份；
    /// 带载荷变体再用该变体的 `payload_accessor` 读出只属于匹配变体的载荷。
    /// 宿主不得把未匹配变体的 payload 槽当作本变体载荷解释。
    Sum {
        /// unite 的简单名（不含模块路径；canonical 目前没有 sum 的 namespace 事实）。
        name: String,
        /// 按声明顺序排列的变体身份。
        variants: Vec<WasmAbiSumVariant>,
        /// `(unite anyref) -> i32`：读出判别 tag 的 wasm 导出名。
        tag_accessor: String,
    },

    /// 不支持出现在库导出 ABI 位置的类型。
    ///
    /// # 何时产生
    ///
    /// - `WasmTypeFact::Function`：函数类型不能跨 ABI 边界
    /// - `WasmTypeFact::Integer128 { .. }`：Wasm 无原生 i128，需要 explicit 拆分合同
    /// - `WasmTypeFact::Bottom` / `void`：底部类型不应出现在参数位置
    Unsupported {
        /// 可读原因，供 ABI 合同校验失败时展示。
        reason: String,
    },
}

/// 具名聚合的字段访问合同：布局派生的 demarshal 元数据。
///
/// 字段顺序即声明顺序；`accessor` 是从布局身份确定性派生的 wasm 导出名，
/// 宿主按该名字从聚合句柄读出单个字段的物理载体，再按 `ty` 反编组。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WasmAbiField {
    /// 字段名（来自冻结布局，禁止按类型名或 metadata 猜测）。
    pub name: String,
    /// 字段类型的 ABI schema。
    #[serde(rename = "type")]
    pub ty: WasmAbiType,
    /// 字段 accessor 的 wasm 导出名（布局身份确定性派生）。
    pub accessor: String,
}

/// 变体身份与载荷合同：判别 tag、声明名、以及只属于该变体的载荷结构。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WasmAbiSumVariant {
    /// 变体名（冻结 sum 布局，禁止按下标或拼写猜测）。
    pub name: String,
    /// 判别 tag（与 Wasm GC struct 的 tag 字段同源）。
    pub tag: u32,
    /// 非零载荷结构；零载荷变体为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Box<WasmAbiType>>,
    /// `(unite anyref) -> payload carrier`：按 tag 匹配后读出该变体载荷的 wasm
    /// 导出名。与 `tag_accessor` 从同一份 sum 身份派生。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_accessor: Option<String>,
}

/// 物理 heap array 的读写操作导出名。
///
/// 名字按**元素类型**确定性派生，与 `gc_array_type_indices` 的注册键同源；
/// 宿主只按 schema 里的名字调度，不按容器名推断。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WasmAbiArrayOps {
    /// `(array anyref) -> i32`：`array.len`。
    pub length: String,
    /// `(array anyref, i32) -> element`：`array.get`。
    pub get: String,
    /// `(i32 len) -> array anyref`：`array.new_default`。
    #[serde(rename = "new")]
    pub new: String,
    /// `(array anyref, i32, element) -> ()`：`array.set`。
    pub set: String,
}

/// `Option<标量>` 的装箱合同。
///
/// 派生自 Wasm 物理降级事实：标量载荷在 anyref 槽里的唯一合法表示是后端已注册的
/// `[i32]` / `[i64]` box struct。`new` / `get` 是模块导出的 `struct.new` /
/// `ref.cast` + `struct.get` 包装；名字由载荷载体确定性派生，不看类型名。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WasmAbiOptionBox {
    /// `(payload 载体) -> anyref`：`struct.new` 包装导出名。
    pub new: String,
    /// `(anyref) -> payload 载体`：`ref.cast` + `struct.get` 包装导出名。
    pub get: String,
    /// 载荷物理载体（`i32` / `i64`），同时是 box struct 的身份事实。
    pub payload: String,
}

/// `[host_projection]` 声明授权的序列容器构造/读回合同。
///
/// `levels` 按根→叶顺序给出逐层构造事实：宿主先把 JS 数组装配成物理
/// backing array，再从叶子层向根层逐层调用 `struct.new` 包装，把数组与
/// 计数填进声明给出的槽位；读回沿 `inner_slot` 链走到叶子层取数组、在
/// 根层取计数。所有名字由冻结布局身份确定性派生，宿主不按字段名猜测。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WasmAbiSequence {
    /// 根→叶的构造层级。
    pub levels: Vec<WasmAbiSequenceLevel>,
    /// 根层计数字段的 ABI schema（宿主按它编组计数）。
    pub length_type: Box<WasmAbiType>,
}

/// 序列容器单层构造合同。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WasmAbiSequenceLevel {
    /// 本层聚合的 `struct.new` 包装导出名（布局身份确定性派生）。
    pub constructor: String,
    /// 本层字段总数；构造参数按声明顺序组满。
    pub field_count: usize,
    /// 本层全部字段读回 accessor 导出名（声明顺序，与槽位下标对齐）。
    pub accessors: Vec<String>,
    /// backing array 槽位（仅叶子层）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items_slot: Option<usize>,
    /// 整数计数槽位（本层有唯一整数字段时）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub length_slot: Option<usize>,
    /// 嵌套存储字段槽位（仅非叶子层）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inner_slot: Option<usize>,
}

pub(crate) fn abi_type_json(schema: &WasmAbiType) -> data_text_json::ast::JsonValueNode {
    use crate::json_wire::{array, integer, object, string};

    let kind = |name: &str| object(vec![("kind", string(name))]);
    match schema {
        WasmAbiType::Unit => kind("Unit"),
        WasmAbiType::I32 => kind("I32"),
        WasmAbiType::I64 => kind("I64"),
        WasmAbiType::F32 => kind("F32"),
        WasmAbiType::F64 => kind("F64"),
        WasmAbiType::Bool => kind("Bool"),
        WasmAbiType::Char => kind("Char"),
        WasmAbiType::Utf8 => kind("Utf8"),
        WasmAbiType::Utf16 => kind("Utf16"),
        WasmAbiType::Array { element, ops, container } => {
            let mut fields = vec![
                ("kind", string("Array")),
                ("element", abi_type_json(element)),
                ("ops", array_ops_json(ops)),
            ];
            if let Some(container) = container {
                fields.push(("container", sequence_json(container)));
            }
            object(fields)
        }
        WasmAbiType::FixedArray { element, length } => object(vec![
            ("kind", string("FixedArray")),
            ("element", abi_type_json(element)),
            ("length", integer(*length as i128)),
        ]),
        WasmAbiType::Option { inner, box_contract } => {
            let mut fields = vec![("kind", string("Option")), ("inner", abi_type_json(inner))];
            if let Some(box_contract) = box_contract {
                fields.push(("box", option_box_json(box_contract)));
            }
            object(fields)
        }
        WasmAbiType::Tuple { fields } => object(vec![
            ("kind", string("Tuple")),
            ("fields", array(fields.iter().map(abi_type_json).collect())),
        ]),
        WasmAbiType::NamedAggregate { name, module_path, generic_args, fields, constructor } => {
            let mut entries = vec![
                ("kind", string("NamedAggregate")),
                ("name", string(name)),
                ("module_path", string(module_path)),
                ("generic_args", array(generic_args.iter().map(abi_type_json).collect())),
            ];
            if !fields.is_empty() {
                entries.push(("fields", array(fields.iter().map(abi_field_json).collect())));
            }
            if let Some(constructor) = constructor {
                entries.push(("constructor", string(constructor)));
            }
            object(entries)
        }
        WasmAbiType::InstanceHandle { name, module_path } => object(vec![
            ("kind", string("InstanceHandle")),
            ("name", string(name)),
            ("module_path", string(module_path)),
        ]),
        WasmAbiType::Sum { name, variants, tag_accessor } => object(vec![
            ("kind", string("Sum")),
            ("name", string(name)),
            ("variants", array(variants.iter().map(sum_variant_json).collect())),
            ("tag_accessor", string(tag_accessor)),
        ]),
        WasmAbiType::Unsupported { reason } => object(vec![("kind", string("Unsupported")), ("reason", string(reason))]),
    }
}

fn abi_field_json(field: &WasmAbiField) -> data_text_json::ast::JsonValueNode {
    use crate::json_wire::{object, string};
    object(vec![
        ("name", string(&field.name)),
        ("type", abi_type_json(&field.ty)),
        ("accessor", string(&field.accessor)),
    ])
}

fn sum_variant_json(variant: &WasmAbiSumVariant) -> data_text_json::ast::JsonValueNode {
    use crate::json_wire::{integer, object, string};
    let mut fields = vec![
        ("name", string(&variant.name)),
        ("tag", integer(i128::from(variant.tag))),
    ];
    if let Some(payload) = &variant.payload {
        fields.push(("payload", abi_type_json(payload)));
    }
    if let Some(accessor) = &variant.payload_accessor {
        fields.push(("payload_accessor", string(accessor)));
    }
    object(fields)
}

fn array_ops_json(ops: &WasmAbiArrayOps) -> data_text_json::ast::JsonValueNode {
    use crate::json_wire::{object, string};
    object(vec![
        ("length", string(&ops.length)),
        ("get", string(&ops.get)),
        ("new", string(&ops.new)),
        ("set", string(&ops.set)),
    ])
}

fn option_box_json(contract: &WasmAbiOptionBox) -> data_text_json::ast::JsonValueNode {
    use crate::json_wire::{object, string};
    object(vec![
        ("new", string(&contract.new)),
        ("get", string(&contract.get)),
        ("payload", string(&contract.payload)),
    ])
}

fn sequence_json(sequence: &WasmAbiSequence) -> data_text_json::ast::JsonValueNode {
    use crate::json_wire::{array, object};
    object(vec![
        ("levels", array(sequence.levels.iter().map(sequence_level_json).collect())),
        ("length_type", abi_type_json(&sequence.length_type)),
    ])
}

fn sequence_level_json(level: &WasmAbiSequenceLevel) -> data_text_json::ast::JsonValueNode {
    use crate::json_wire::{integer, object, string, string_array};
    let mut fields = vec![
        ("constructor", string(&level.constructor)),
        ("field_count", integer(level.field_count as i128)),
        ("accessors", string_array(&level.accessors)),
    ];
    if let Some(slot) = level.items_slot {
        fields.push(("items_slot", integer(slot as i128)));
    }
    if let Some(slot) = level.length_slot {
        fields.push(("length_slot", integer(slot as i128)));
    }
    if let Some(slot) = level.inner_slot {
        fields.push(("inner_slot", integer(slot as i128)));
    }
    object(fields)
}

impl WasmAbiType {
    /// 返回值是否有 Wasm 物理 carrier。
    ///
    /// `Unit` 和 `Unsupported` 都不产生 Wasm 参数/返回槽——
    /// 区别在于 `Unsupported` 应该被**拒绝**而不是静默忽略。
    pub fn has_wasm_carrier(&self) -> bool {
        !matches!(self, WasmAbiType::Unit | WasmAbiType::Unsupported { .. })
    }

    /// 从 schema 提取 `Unsupported::reason`（若存在）。
    pub fn unsupported_reason(&self) -> Option<&str> {
        match self {
            WasmAbiType::Unsupported { reason } => Some(reason),
            _ => None,
        }
    }
}

/// 将 `WasmTypeFact` 映射为结构化的 `WasmAbiType`。
///
/// # 映射规则
///
/// | WasmTypeFact                     | WasmAbiType                                    | 备注                                           |
/// |------------------------------|------------------------------------------------|------------------------------------------------|
/// | `Unit` / `Bottom`            | `Unit` / `Unsupported`                         | Bottom 不应出现在导出参数                      |
/// | `Integer8/16/32 {..}`        | `I32`                                          | Wasm 参数统一 i32 carrier                      |
/// | `Integer64 {..}`             | `I64`                                          |                                                |
/// | `Integer128 {..}`            | `Unsupported`                                  | 需显式拆分合同                                 |
/// | `Float32` / `Float64`        | `F32` / `F64`                                  |                                                |
/// | `Boolean`                    | `Bool`                                         |                                                |
/// | `Character`                  | `Char`                                         |                                                |
/// | `Utf8`                       | `Utf8`                                         |                                                |
/// | `Utf16`                      | `Utf16`（当前视为 Unsupported）                | JS glue 轨暂无支持                             |
/// | `Array(T)`                   | `Array { element: schema(T) }`                 |                                                |
/// | `FixedArray { element, n }`  | `FixedArray { element: schema(element), n }`   |                                                |
/// | `Nullable(T)`                | `Option { inner: schema(T), box?: ... }`        | 标量载荷带装箱合同 |
/// | `Tuple([...])`               | `Tuple { fields: [...] }`                      |                                                |
/// | `Layout(id)`                 | `InstanceHandle` / `NamedAggregate` / `Sequence` / `Sum` / `Unsupported` | 由冻结布局 / sum 身份解析 |
/// | `Function`                   | `Unsupported`                                  | 不能跨 ABI 边界                                |
///
/// 这是结算服务：由语言侧适配器在结算期调用并冻结进 `WasmModuleInput::export_abis`，
/// 编码层只消费冻结 schema，不再现场调用本函数。`Layout` 引用的布局未注册时
/// 结构化失败——门禁已拒绝那种形态，这里不从无身份事实派生桥。
pub fn abi_schema_for_type(input: &WasmModuleInput, ty: &WasmTypeFact) -> WasmAbiType {
    project_structure(&abi_structure_for_type(input, ty), input)
}

/// wasm 物理投影：把目标中立结构投影成 `WasmAbiType`。
///
/// 目标差异只在这里体现：字段 accessor / `struct.new` / 数组操作导出名由冻结
/// 布局身份派生；结构本身（字段、槽位、变体 tag）来自共享结构层。
fn project_structure(structure: &WasmAbiStructure, input: &WasmModuleInput) -> WasmAbiType {
    use super::WasmAbiStructure as S;
    match structure {
        S::Unit => WasmAbiType::Unit,
        S::I32 => WasmAbiType::I32,
        S::I64 => WasmAbiType::I64,
        S::F32 => WasmAbiType::F32,
        S::F64 => WasmAbiType::F64,
        S::Bool => WasmAbiType::Bool,
        S::Char => WasmAbiType::Char,
        S::Utf8 => WasmAbiType::Utf8,
        S::Array { element, element_key } => WasmAbiType::Array {
            element: Box::new(project_structure(element, input)),
            ops: array_ops_export_names_from_key(element_key),
            container: None,
        },
        S::FixedArray { element, length } => {
            WasmAbiType::FixedArray { element: Box::new(project_structure(element, input)), length: *length }
        }
        S::Option { inner } => {
            let inner = Box::new(project_structure(inner, input));
            // wasm 物理降级只有「空引用 = None」这一种 niche；嵌套 Option 没有
            // 冻结的 box 配方，`Some(None)` 与外层 `None` 会塌陷成同一空引用。
            // 这里结构化失败，禁止把不可区分的物理形态交给宿主猜。
            if matches!(*inner, WasmAbiType::Option { .. }) {
                return WasmAbiType::Unsupported {
                    reason: "嵌套 Option 没有 wasm 物理 box 合同：`Some(None)` 与外层 `None` 会塌陷成同一空引用".to_string(),
                };
            }
            let box_contract = option_box_contract(&inner).map(Box::new);
            WasmAbiType::Option { inner, box_contract }
        }
        S::Tuple { fields } => WasmAbiType::Tuple { fields: fields.iter().map(|field| project_structure(field, input)).collect() },
        S::Aggregate(aggregate) => {
            let Some(aggregate_layout) = input.layout_by_id(aggregate.layout)
            else {
                return WasmAbiType::Unsupported { reason: format!("layout `{}` 未注册，无法派生字段访问合同", aggregate.layout) };
            };
            let mut fields = Vec::with_capacity(aggregate.fields.len());
            for (index, field) in aggregate.fields.iter().enumerate() {
                let field_schema = project_structure(&field.ty, input);
                if let Some(reason) = field_schema.unsupported_reason() {
                    return WasmAbiType::Unsupported {
                        reason: format!(
                            "聚合 `{}::{}` 字段 `{}` 没有 Wasm ABI 合同: {reason}",
                            aggregate_layout.namespace, aggregate_layout.name, field.name
                        ),
                    };
                }
                fields.push(WasmAbiField {
                    name: field.name.clone(),
                    ty: field_schema,
                    accessor: field_accessor_export_name(aggregate_layout, index),
                });
            }
            WasmAbiType::NamedAggregate {
                name: aggregate.name.clone(),
                module_path: aggregate.module_path.clone(),
                generic_args: Vec::new(),
                fields,
                constructor: Some(aggregate_constructor_export_name(aggregate_layout)),
            }
        }
        S::Sequence(sequence) => {
            // 声明级序列视图：投影为 `Array` + 逐层容器构造合同。每层的
            // `struct.new` / 字段 accessor 导出名由该层冻结布局身份派生。
            let project_level = |level: &WasmSequenceLevel| -> std::result::Result<WasmAbiSequenceLevel, String> {
                let Some(aggregate_layout) = input.layout_by_id(level.layout)
                else {
                    return Err(format!("序列层布局 `{}` 未注册", level.layout));
                };
                let accessors =
                    (0..aggregate_layout.fields.len()).map(|index| field_accessor_export_name(aggregate_layout, index)).collect::<Vec<_>>();
                Ok(WasmAbiSequenceLevel {
                    constructor: aggregate_constructor_export_name(aggregate_layout),
                    field_count: level.field_count,
                    accessors,
                    items_slot: level.items_slot,
                    length_slot: level.length_slot,
                    inner_slot: level.inner_slot,
                })
            };
            let mut levels = Vec::with_capacity(sequence.levels.len());
            for level in &sequence.levels {
                match project_level(level) {
                    Ok(level) => levels.push(level),
                    Err(reason) => return WasmAbiType::Unsupported { reason },
                }
            }
            let element = project_structure(&sequence.element, input);
            if let Some(reason) = element.unsupported_reason() {
                return WasmAbiType::Unsupported {
                    reason: format!("序列容器 `{}::{}` 的元素类型没有 Wasm ABI 合同: {reason}", sequence.module_path, sequence.name),
                };
            }
            let length_type = project_structure(&sequence.length_ty, input);
            if let Some(reason) = length_type.unsupported_reason() {
                return WasmAbiType::Unsupported {
                    reason: format!("序列容器 `{}::{}` 的计数字段没有 Wasm ABI 合同: {reason}", sequence.module_path, sequence.name),
                };
            }
            WasmAbiType::Array {
                element: Box::new(element),
                ops: array_ops_export_names_from_key(&sequence.element_key),
                container: Some(Box::new(WasmAbiSequence { levels, length_type: Box::new(length_type) })),
            }
        }
        S::InstanceHandle { name, module_path, .. } => WasmAbiType::InstanceHandle { name: name.clone(), module_path: module_path.clone() },
        S::Unite { identity, name, variants, payloads, .. } => {
            let mut projected = Vec::with_capacity(variants.len());
            for (variant, payload) in variants.iter().zip(payloads.iter()) {
                let Some(payload_structure) = payload
                else {
                    projected.push(WasmAbiSumVariant { name: variant.name.clone(), tag: variant.tag, payload: None, payload_accessor: None });
                    continue;
                };
                let payload_schema = project_structure(payload_structure, input);
                if let Some(reason) = payload_schema.unsupported_reason() {
                    return WasmAbiType::Unsupported {
                        reason: format!("sum `{name}` 变体 `{}` 的载荷没有 Wasm ABI 合同: {reason}", variant.name),
                    };
                }
                projected.push(WasmAbiSumVariant {
                    name: variant.name.clone(),
                    tag: variant.tag,
                    payload: Some(Box::new(payload_schema)),
                    payload_accessor: Some(sum_payload_accessor_name(name, identity, &variant.name, variant.tag)),
                });
            }
            WasmAbiType::Sum { name: name.clone(), variants: projected, tag_accessor: sum_tag_accessor_name(name, identity) }
        }
        S::Unsupported { reason } => WasmAbiType::Unsupported { reason: reason.clone() },
    }
}

/// `struct.new` 包装导出的确定性名字：由冻结布局身份派生。
pub fn aggregate_constructor_export_name(layout: &WasmLayoutFact) -> String {
    let digest = combined_content_hash(&[&layout_identity_facts(layout)]);
    let suffix = digest.get(..16).unwrap_or(&digest);
    let sanitize = |text: &str| text.chars().map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' }).collect::<String>();
    format!("nyar$new${}${}", sanitize(&layout.name), suffix)
}

/// `Option<标量>` 的 grain 合同派生：只按**载荷物理载体**决定，不看类型名。
///
/// 与后端已注册的 box struct 一一对应（`entry.rs` 的 `[i32]` / `[i64]` / `[f64]`）：
/// - `i32` 载体：`I32` / `Bool` / `Char` / `Utf8`（JS glue 里 UTF-8 是宿主 i32 句柄）；
/// - `i64` 载体：`I64`；
/// - `f64` 载体：`F64`。
///
/// 引用载体（`Array` / `FixedArray` / `Tuple` / `NamedAggregate` / `Sum` / 嵌套 `Option`）
/// 本身就是可空 anyref 槽里的值，不需要合同；其余标量载体（`F32`）没有目标合同，
/// 后端也没有注册对应 box struct，返回 `None`，由宿主结构化失败而不是现场造表示。
pub fn option_box_contract(inner: &WasmAbiType) -> Option<WasmAbiOptionBox> {
    let payload = match inner {
        WasmAbiType::I32 | WasmAbiType::Bool | WasmAbiType::Char | WasmAbiType::Utf8 => "i32",
        WasmAbiType::I64 => "i64",
        WasmAbiType::F64 => "f64",
        _ => return None,
    };
    let digest = combined_content_hash(&[&format!("option-box:{payload}")]);
    let suffix = digest.get(..16).unwrap_or(&digest).to_string();
    Some(WasmAbiOptionBox {
        new: format!("nyar$option$new${payload}${suffix}"),
        get: format!("nyar$option$get${payload}${suffix}"),
        payload: payload.to_string(),
    })
}

/// 物理数组操作导出的确定性名字：由元素类型的结构化拼写派生。
pub fn array_ops_export_names(element: &WasmTypeFact) -> WasmAbiArrayOps {
    array_ops_export_names_from_key(&canonical_type_spelling(element))
}

/// 同 [`array_ops_export_names`]，但使用共享结构层的 canonical 元素拼写种子。
fn array_ops_export_names_from_key(key: &str) -> WasmAbiArrayOps {
    let digest = combined_content_hash(&[key]);
    let suffix = digest.get(..16).unwrap_or(&digest).to_string();
    WasmAbiArrayOps {
        length: format!("nyar$array$length${suffix}"),
        get: format!("nyar$array$get${suffix}"),
        new: format!("nyar$array$new${suffix}"),
        set: format!("nyar$array$set${suffix}"),
    }
}

fn layout_identity_facts(layout: &WasmLayoutFact) -> String {
    let mut facts = String::new();
    facts.push_str(&layout.namespace);
    facts.push('\n');
    facts.push_str(&layout.name);
    facts.push('\n');
    for item in &layout.fields {
        facts.push_str(&format!("{}:{:?}\n", item.name, item.ty));
    }
    facts
}

/// 字段 accessor 的确定性导出名：只由冻结语义布局身份（命名空间、类型名、
/// 全部字段的名与型）派生，不按类型名识别，不查询任何注解，也不混入目标
/// 物理偏移——偏移属于平台表示，不参与跨目标导出身份。
///
/// 同一布局在任意导出位置派生同一名字；字段形状不同的布局永不撞名。
pub fn field_accessor_export_name(layout: &WasmLayoutFact, field_index: usize) -> String {
    let field = &layout.fields[field_index];
    let mut facts = String::new();
    facts.push_str(&layout.namespace);
    facts.push('\n');
    facts.push_str(&layout.name);
    facts.push('\n');
    for item in &layout.fields {
        facts.push_str(&format!("{}:{:?}\n", item.name, item.ty));
    }
    let digest = combined_content_hash(&[&facts]);
    let suffix = digest.get(..16).unwrap_or(&digest);
    let sanitize = |text: &str| text.chars().map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' }).collect::<String>();
    format!("nyar$field${}${}${}", sanitize(&layout.name), sanitize(&field.name), suffix)
}

/// unite 变体 tag accessor 的确定性导出名：只由冻结 sum 身份（类型名、
/// `is_unite`、全部变体名与判别 tag）派生，不按类型名或下标猜测。
///
/// 同一 sum 在任意导出位置派生同一名字；变体形状不同的 unite 永不撞名。
pub fn sum_tag_accessor_export_name(sum: &WasmSumLayoutFact) -> String {
    // 与 `WasmAbiStructure::Unite` 构造点共用同一身份事实（settle 预结算），tag
    // accessor 与（阶段三的）variant payload accessor 都从这条事实派生。
    sum_tag_accessor_name(&sum.name, &sum.identity)
}

/// 由共享结构身份派生 unite tag accessor 名字；wasm 是唯一需要这个物理名字的目标。
fn sum_tag_accessor_name(name: &str, identity: &str) -> String {
    let digest = combined_content_hash(&[identity]);
    let suffix = digest.get(..16).unwrap_or(&digest);
    let sanitize = |text: &str| text.chars().map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' }).collect::<String>();
    format!("nyar$sum$tag${}${}", sanitize(name), suffix)
}

/// 由**同一份** sum 身份（外加变体名与 tag）派生 variant payload accessor 名字。
///
/// 与 [`sum_tag_accessor_name`] 同源：两者都只读 `identity` 与变体事实，绝不
/// 一路读布局、另一路按名字拼。
pub fn sum_payload_accessor_name(name: &str, identity: &str, variant_name: &str, tag: u32) -> String {
    let digest = combined_content_hash(&[identity, &format!("{variant_name}:{tag}")]);
    let suffix = digest.get(..16).unwrap_or(&digest);
    let sanitize = |text: &str| text.chars().map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' }).collect::<String>();
    format!("nyar$sum$payload${}${}", sanitize(name), suffix)
}

/// 从冻结 sum 布局派生 variant payload accessor 的确定性导出名。
///
/// 与 [`sum_tag_accessor_export_name`] 共用同一份 `WasmSumLayoutFact` 身份：发射端
/// （`entry.rs`）与合同端（`abi_schema::WasmAbiSumVariant::payload_accessor`）
/// 都只调用本函数，禁止各自拼名字。
pub fn sum_payload_accessor_export_name(sum: &WasmSumLayoutFact, variant: &WasmSumVariantLayoutFact) -> String {
    sum_payload_accessor_name(&sum.name, &sum.identity, &variant.name, variant.tag)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lowering::backends::wasm::mir::{WasmFieldFact, WasmFunctionType, WasmStorageClass};

    fn named_type(s: &str) -> WasmTypeFact {
        match s {
            "bool" => WasmTypeFact::Boolean,
            "i32" => WasmTypeFact::Integer32 { signed: true },
            "i64" => WasmTypeFact::Integer64 { signed: true },
            "u64" => WasmTypeFact::Integer64 { signed: false },
            "i128" => WasmTypeFact::Integer128 { signed: true },
            "f32" => WasmTypeFact::Float32,
            "f64" => WasmTypeFact::Float64,
            "utf8" => WasmTypeFact::Utf8,
            other => panic!("测试只支持 canonical 原语拼写: {other}"),
        }
    }

    #[test]
    fn scalar_round_trip() {
        let input = WasmModuleInput::testing_empty();
        assert_eq!(abi_schema_for_type(&input, &WasmTypeFact::Unit), WasmAbiType::Unit);
        assert_eq!(abi_schema_for_type(&input, &named_type("bool")), WasmAbiType::Bool);
        assert_eq!(abi_schema_for_type(&input, &named_type("i32")), WasmAbiType::I32);
        assert_eq!(abi_schema_for_type(&input, &named_type("i64")), WasmAbiType::I64);
        assert_eq!(abi_schema_for_type(&input, &named_type("u64")), WasmAbiType::I64);
        assert_eq!(abi_schema_for_type(&input, &named_type("f64")), WasmAbiType::F64);
        assert_eq!(abi_schema_for_type(&input, &named_type("f32")), WasmAbiType::F32);
        assert_eq!(abi_schema_for_type(&input, &named_type("utf8")), WasmAbiType::Utf8);
    }

    #[test]
    fn array_element_preserved() {
        let input = WasmModuleInput::testing_empty();
        let element = named_type("i64");
        let arr = WasmTypeFact::Array(Box::new(element.clone()));
        assert_eq!(
            abi_schema_for_type(&input, &arr),
            WasmAbiType::Array { element: Box::new(WasmAbiType::I64), ops: array_ops_export_names(&element), container: None }
        );
    }

    #[test]
    fn nullable_becomes_option() {
        let input = WasmModuleInput::testing_empty();
        let opt = WasmTypeFact::Nullable(Box::new(named_type("i32")));
        let WasmAbiType::Option { inner, box_contract } = abi_schema_for_type(&input, &opt)
        else {
            panic!("Nullable(i32) 必须投影为 Option")
        };
        assert_eq!(*inner, WasmAbiType::I32);
        let contract = box_contract.expect("标量载荷必须带装箱合同");
        assert_eq!(contract.payload, "i32");
        assert!(contract.new.starts_with("nyar$option$new$i32$"));
        assert!(contract.get.starts_with("nyar$option$get$i32$"));
    }

    #[test]
    fn nullable_handle_payload_has_no_box_contract() {
        let input = WasmModuleInput::testing_empty();
        let opt = WasmTypeFact::Nullable(Box::new(WasmTypeFact::Array(Box::new(named_type("i64")))));
        let WasmAbiType::Option { box_contract, .. } = abi_schema_for_type(&input, &opt)
        else {
            panic!("Nullable([i64]) 必须投影为 Option")
        };
        assert!(box_contract.is_none(), "引用载荷直接复用可空槽引用，不得要求装箱");
    }

    #[test]
    fn nullable_i64_payload_uses_i64_box_contract() {
        let contract = option_box_contract(&WasmAbiType::I64).expect("i64 载荷可装箱");
        assert_eq!(contract.payload, "i64");
        assert!(contract.new.starts_with("nyar$option$new$i64$"));
    }

    #[test]
    fn nullable_f64_payload_uses_f64_box_contract() {
        let contract = option_box_contract(&WasmAbiType::F64).expect("f64 载荷有 `[f64]` box 合同");
        assert_eq!(contract.payload, "f64");
        assert!(contract.new.starts_with("nyar$option$new$f64$"));
        assert!(contract.get.starts_with("nyar$option$get$f64$"));
    }

    #[test]
    fn nullable_f32_payload_has_no_box_contract() {
        assert!(option_box_contract(&WasmAbiType::F32).is_none(), "后端未注册 [f32] box，不得发明合同");
    }

    #[test]
    fn two_sum_closed_instance_resolves_through_layout_reference() {
        // two-sum 参数 ArrayList<i64>：闭合泛型实例在适配器结算点已绑定布局引用，
        // schema 的身份与命名空间事实唯一来源是冻结布局（namespace 的 `.` 规范为 `::`）。
        let layout = WasmLayoutFact {
            id: 7,
            name: "ArrayList".to_string(),
            namespace: "std.collections".to_string(),
            key: None,
            storage: WasmStorageClass::Value,
            size: 8,
            align: 4,
            fields: vec![
                WasmFieldFact { name: "items".to_string(), ty: WasmTypeFact::Array(Box::new(named_type("i64"))), offset: 0, size: 4, align: 4 },
                WasmFieldFact { name: "len".to_string(), ty: named_type("i32"), offset: 4, size: 4, align: 4 },
            ],
        };
        let input = input_with_layouts(vec![layout]);
        let schema = abi_schema_for_type(&input, &WasmTypeFact::Layout(7));
        match schema {
            WasmAbiType::NamedAggregate { name, module_path, fields, .. } => {
                assert_eq!(name, "ArrayList");
                assert_eq!(module_path, "std::collections");
                assert_eq!(fields.len(), 2);
                assert_eq!(fields[0].name, "items");
            }
            other => panic!("Expected NamedAggregate, got {other:?}"),
        }
    }

    #[test]
    fn same_named_aggregates_in_different_namespaces_stay_distinct() {
        // 同名但 namespace 不同的两个 aggregate 必须产生不同 NamedAggregate：
        // 宿主注册表按 module_path + name 区分，module_path 相同会把两者错误地
        // 命中同一条 marshal 合同。
        let alpha = testing_value_layout(7, "Box", "alpha");
        let beta = testing_value_layout(8, "Box", "beta");
        let input = input_with_layouts(vec![alpha, beta]);
        let left = abi_schema_for_type(&input, &WasmTypeFact::Layout(7));
        let right = abi_schema_for_type(&input, &WasmTypeFact::Layout(8));
        match (&left, &right) {
            (
                WasmAbiType::NamedAggregate { name: left_name, module_path: left_path, .. },
                WasmAbiType::NamedAggregate { name: right_name, module_path: right_path, .. },
            ) => {
                assert_eq!(left_name, right_name);
                assert_eq!(left_path, "alpha");
                assert_eq!(right_path, "beta");
                assert_ne!(left_path, right_path);
            }
            other => panic!("Expected two NamedAggregate, got {other:?}"),
        }
        assert_ne!(left, right);
    }

    fn testing_value_layout(id: u32, name: &str, namespace: &str) -> WasmLayoutFact {
        WasmLayoutFact {
            id,
            name: name.to_string(),
            namespace: namespace.to_string(),
            key: None,
            storage: WasmStorageClass::Value,
            size: 4,
            align: 4,
            fields: vec![WasmFieldFact { name: "v".to_string(), ty: named_type("i32"), offset: 0, size: 4, align: 4 }],
        }
    }

    #[test]
    fn unsupported_variants_rejected() {
        let input = WasmModuleInput::testing_empty();
        let void = abi_schema_for_type(&input, &WasmTypeFact::Bottom);
        assert!(void.unsupported_reason().is_some());

        let fn_ty = abi_schema_for_type(&input, &WasmTypeFact::Function(Box::new(nyar_fn())));
        assert!(fn_ty.unsupported_reason().is_some());
    }

    #[test]
    fn serde_roundtrip_scalar() {
        let schema = WasmAbiType::I64;
        let json = serde_json::to_string(&schema).unwrap();
        assert!(json.contains("\"kind\":\"I64\""), "got: {json}");
        let back: WasmAbiType = serde_json::from_str(&json).unwrap();
        assert_eq!(back, schema);
    }

    #[test]
    fn serde_roundtrip_array() {
        let schema =
            WasmAbiType::Array { element: Box::new(WasmAbiType::I64), ops: array_ops_export_names(&named_type("i64")), container: None };
        let json = serde_json::to_string(&schema).unwrap();
        let back: WasmAbiType = serde_json::from_str(&json).unwrap();
        assert_eq!(back, schema);
    }

    #[test]
    fn serde_roundtrip_named_aggregate() {
        let schema = WasmAbiType::NamedAggregate {
            name: "ArrayList".to_string(),
            module_path: "std::collections".to_string(),
            generic_args: vec![WasmAbiType::I64],
            fields: Vec::new(),
            constructor: None,
        };
        let json = serde_json::to_string(&schema).unwrap();
        assert!(json.contains("ArrayList"), "got: {json}");
        // 空字段合同不进入 JSON：旧形状消费者不受影响。
        assert!(!json.contains("fields"), "got: {json}");
        let back: WasmAbiType = serde_json::from_str(&json).unwrap();
        assert_eq!(back, schema);
    }

    fn config_layout() -> WasmLayoutFact {
        WasmLayoutFact {
            id: 7,
            name: "ConfigArtifact".to_string(),
            namespace: "app".to_string(),
            key: None,
            storage: WasmStorageClass::Value,
            size: 8,
            align: 4,
            fields: vec![
                WasmFieldFact { name: "target".to_string(), ty: named_type("i32"), offset: 0, size: 4, align: 4 },
                WasmFieldFact { name: "entry".to_string(), ty: named_type("i32"), offset: 4, size: 4, align: 4 },
            ],
        }
    }

    fn input_with_layouts(layouts: Vec<WasmLayoutFact>) -> WasmModuleInput {
        let mut input = WasmModuleInput::testing_empty();
        input.layouts = layouts;
        input
    }

    #[test]
    fn nominal_with_registered_layout_derives_field_accessors() {
        let layout = config_layout();
        let input = input_with_layouts(vec![layout]);
        let ty = WasmTypeFact::Layout(7);
        let schema = abi_schema_for_type(&input, &ty);
        match schema {
            WasmAbiType::NamedAggregate { name, module_path, fields, .. } => {
                assert_eq!(name, "ConfigArtifact");
                assert_eq!(module_path, "app");
                assert_eq!(fields.len(), 2);
                assert_eq!(fields[0].name, "target");
                assert_eq!(fields[0].ty, WasmAbiType::I32);
                assert_eq!(fields[1].name, "entry");
                assert!(fields[0].accessor.starts_with("nyar$field$ConfigArtifact$target$"), "got: {}", fields[0].accessor);
                assert_ne!(fields[0].accessor, fields[1].accessor);
            }
            other => panic!("Expected NamedAggregate, got {other:?}"),
        }
    }

    #[test]
    fn reference_nominal_with_registered_layout_derives_instance_handle() {
        // `class` 是引用存储：宿主拿到的是同一 GC 引用，不是字段快照。
        // schema 只保留名义身份，不导出字段访问合同；字段级复制会让
        // `mut self` 方法改在副本上，跨调用丢状态。
        let mut layout = config_layout();
        layout.name = "Counter".to_string();
        layout.namespace = "demo".to_string();
        layout.storage = WasmStorageClass::Reference;
        let input = input_with_layouts(vec![layout]);
        let ty = WasmTypeFact::Layout(7);
        let schema = abi_schema_for_type(&input, &ty);
        assert_eq!(
            schema,
            WasmAbiType::InstanceHandle { name: "Counter".to_string(), module_path: "demo".to_string() },
            "引用存储名义实例必须投影为不透明实例句柄"
        );
        let json = serde_json::to_string(&schema).unwrap();
        assert!(json.contains("\"kind\":\"InstanceHandle\""), "got: {json}");
        assert!(!json.contains("fields"), "实例句柄不得携带字段合同: {json}");
    }

    #[test]
    fn field_accessor_names_are_deterministic_and_layout_bound() {
        let layout = config_layout();
        let first = field_accessor_export_name(&layout, 0);
        let second = field_accessor_export_name(&config_layout(), 0);
        assert_eq!(first, second, "同一布局身份必须派生同一 accessor 名");
    }

    #[test]
    fn nominal_with_unregistered_layout_fails_closed() {
        let input = WasmModuleInput::testing_empty();
        let ty = WasmTypeFact::Layout(99);
        let schema = abi_schema_for_type(&input, &ty);
        assert!(schema.unsupported_reason().is_some(), "未注册 layout 不得派生字段桥");
    }

    #[test]
    fn aggregate_field_without_abi_contract_fails_the_whole_aggregate() {
        // i128 字段没有 Wasm 载体：整个聚合 schema 降级为 Unsupported，
        // 结构化失败，不静默跳过字段。
        let layout = WasmLayoutFact {
            id: 8,
            name: "Heavy".to_string(),
            namespace: "app".to_string(),
            key: None,
            storage: WasmStorageClass::Value,
            size: 16,
            align: 8,
            fields: vec![WasmFieldFact { name: "big".to_string(), ty: named_type("i128"), offset: 0, size: 16, align: 8 }],
        };
        let input = input_with_layouts(vec![layout]);
        let ty = WasmTypeFact::Layout(8);
        let schema = abi_schema_for_type(&input, &ty);
        let reason = schema.unsupported_reason().expect("i128 字段必须使整个聚合失败闭合");
        assert!(reason.contains("big"), "got: {reason}");
    }

    fn nyar_fn() -> WasmFunctionType {
        WasmFunctionType { params: vec![named_type("i32")], return_type: named_type("i32") }
    }
}
