//! Valkyrie concrete types used to settle target carriers.
//!
//! These types belong to the language. Emitters consume their target-specific projections.

use compiler_types::{Identifier, LayoutId};
use std::fmt;

/// Function type `fn(params...) -> ret`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FunctionType {
    /// Parameter types in declaration order.
    pub params: Vec<SemanticType>,
    /// Return type.
    pub return_type: SemanticType,
}

/// Dynamic trait-object / witness-table type.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct WitnessObject {
    /// Trait identity (simple name aligned with current MIR witness lowering).
    pub trait_path: Identifier,
    /// Instantiated type arguments for the trait, if any.
    pub type_arguments: Vec<SemanticType>,
}

/// Concrete Valkyrie type carried by language-side representation and layout plans.
///
/// This is intentionally a *concrete* subset: values that survive frontend
/// lowering and can be mapped to WASM / CLR / JVM / native representations.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum SemanticType {
    /// Bottom type in the compiler type System, never-returning.
    Bottom,
    /// Unit / void-as-value.
    Unit,
    /// Boolean.
    Boolean,
    /// 8-bit integer.
    Integer8 {
        /// Signedness.
        signed: bool,
    },
    /// 16-bit integer.
    Integer16 {
        /// Signedness.
        signed: bool,
    },
    /// 32-bit integer.
    Integer32 {
        /// Signedness.
        signed: bool,
    },
    /// 64-bit integer.
    Integer64 {
        /// Signedness.
        signed: bool,
    },
    /// 128-bit integer (backends may narrow).
    Integer128 {
        /// Signedness.
        signed: bool,
    },
    /// 32-bit float.
    Float32,
    /// 64-bit float.
    Float64,
    /// Unicode scalar / character.
    Character,
    /// UTF-8 string.
    Utf8,
    /// UTF-16 string.
    Utf16,
    /// Nominal type; layout resolved via aggregate / class side tables.
    Named(Identifier),
    /// 携带身份的名义类型：`layout` 是 canonical 冻结的实例级布局身份，存储类、
    /// GC 字段与 ABI 一律按该身份解析；`spelling` 仅作诊断与 schema 显示，
    /// 禁止参与匹配。裸 `Named` 短名残差仍被可执行合同预发射门禁拒绝。
    Nominal {
        /// canonical 冻结的实例级布局身份。
        layout: LayoutId,
        /// 冻结的声明拼写（诊断/显示用途，不是身份）。
        spelling: Identifier,
    },
    /// Instantiated application `Base<Args...>`.
    Apply(Box<SemanticType>, Vec<SemanticType>),
    /// Function type.
    Function(Box<FunctionType>),
    /// Product / tuple.
    Tuple(Vec<SemanticType>),
    /// Heap array `[T]`.
    Array(Box<SemanticType>),
    /// Fixed-length array `[T; N]` on stack.
    FixedArray {
        /// Element type.
        element: Box<SemanticType>,
        /// Element count.
        length: usize,
    },
    /// Dynamic dispatch via witness tables.
    TraitObject(WitnessObject),
    /// Explicit nullable value `T?`. This is distinct from an anonymous union
    /// and cannot be recovered from a nominal `null` spelling.
    Nullable(Box<SemanticType>),
    /// Anonymous runtime-distinguishable union.
    Union(Vec<SemanticType>),
    /// 原始指针：私有语义类型保留指向类型与访问权限；目标层只按地址宽度承载。
    RawPointer {
        /// 是否允许经该指针写入。
        mutable: bool,
        /// 被指类型。
        pointee: Box<SemanticType>,
    },
    /// 顶类型 `any`：不透明宿主值/句柄载体。
    Any,
}

impl Default for SemanticType {
    fn default() -> Self {
        SemanticType::Unit
    }
}

impl SemanticType {
    /// `Void` or `Unit`.
    pub fn is_unitish(&self) -> bool {
        matches!(self, SemanticType::Bottom | SemanticType::Unit)
    }

    /// `Float32` or `Float64`.
    pub fn is_float(&self) -> bool {
        matches!(self, SemanticType::Float32 | SemanticType::Float64)
    }

    /// Integer types that backends typically widen to 64-bit slots.
    pub fn is_i64_width(&self) -> bool {
        matches!(self, SemanticType::Integer64 { .. } | SemanticType::Integer128 { .. })
    }

    /// 抹掉诊断拼写、只保留布局/结构身份的合同键。
    ///
    /// 同一实例类型可能以携带不同拼写的形态出现（SSA 结算形态与布局计划的
    /// 构造器形态）；合同比对必须用同一键，不能比较拼写文本。
    pub fn contract_key(&self) -> SemanticType {
        match self {
            SemanticType::Nominal { layout, .. } => SemanticType::Nominal { layout: *layout, spelling: compiler_types::Identifier::new("") },
            SemanticType::Apply(base, arguments) => {
                SemanticType::Apply(Box::new(base.contract_key()), arguments.iter().map(SemanticType::contract_key).collect())
            }
            SemanticType::Array(element) => SemanticType::Array(Box::new(element.contract_key())),
            SemanticType::FixedArray { element, length } => {
                SemanticType::FixedArray { element: Box::new(element.contract_key()), length: *length }
            }
            SemanticType::Tuple(items) => SemanticType::Tuple(items.iter().map(SemanticType::contract_key).collect()),
            SemanticType::Nullable(element) => SemanticType::Nullable(Box::new(element.contract_key())),
            SemanticType::Union(items) => SemanticType::Union(items.iter().map(SemanticType::contract_key).collect()),
            SemanticType::RawPointer { mutable, pointee } => {
                SemanticType::RawPointer { mutable: *mutable, pointee: Box::new(pointee.contract_key()) }
            }
            other => other.clone(),
        }
    }
}

impl fmt::Display for SemanticType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SemanticType::Bottom => f.write_str("void"),
            SemanticType::Unit => f.write_str("unit"),
            SemanticType::Boolean => f.write_str("bool"),
            SemanticType::Integer8 { signed: true } => f.write_str("i8"),
            SemanticType::Integer8 { signed: false } => f.write_str("u8"),
            SemanticType::Integer16 { signed: true } => f.write_str("i16"),
            SemanticType::Integer16 { signed: false } => f.write_str("u16"),
            SemanticType::Integer32 { signed: true } => f.write_str("i32"),
            SemanticType::Integer32 { signed: false } => f.write_str("u32"),
            SemanticType::Integer64 { signed: true } => f.write_str("i64"),
            SemanticType::Integer64 { signed: false } => f.write_str("u64"),
            SemanticType::Integer128 { signed: true } => f.write_str("i128"),
            SemanticType::Integer128 { signed: false } => f.write_str("u128"),
            SemanticType::Float32 => f.write_str("f32"),
            SemanticType::Float64 => f.write_str("f64"),
            SemanticType::Character => f.write_str("char"),
            SemanticType::Utf8 => f.write_str("utf8"),
            SemanticType::Utf16 => f.write_str("utf16"),
            SemanticType::Named(name) => write!(f, "{name}"),
            SemanticType::Nominal { spelling, .. } => write!(f, "{spelling}"),
            SemanticType::Apply(base, args) => {
                write!(f, "{base}<")?;
                for (i, arg) in args.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{arg}")?;
                }
                f.write_str(">")
            }
            SemanticType::Function(func) => {
                f.write_str("fn(")?;
                for (i, param) in func.params.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{param}")?;
                }
                write!(f, ") -> {}", func.return_type)
            }
            SemanticType::Tuple(elems) => {
                f.write_str("(")?;
                for (i, elem) in elems.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{elem}")?;
                }
                f.write_str(")")
            }
            SemanticType::Array(elem) => write!(f, "[{elem}]"),
            SemanticType::FixedArray { element, length } => write!(f, "[{element}; {length}]"),
            SemanticType::TraitObject(object) => {
                write!(f, "dyn {}", object.trait_path)?;
                if object.type_arguments.is_empty() {
                    return Ok(());
                }
                f.write_str("<")?;
                for (i, arg) in object.type_arguments.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{arg}")?;
                }
                f.write_str(">")
            }
            SemanticType::Nullable(payload) => write!(f, "{payload}?"),
            SemanticType::Union(arms) => {
                for (i, arm) in arms.iter().enumerate() {
                    if i > 0 {
                        f.write_str(" | ")?;
                    }
                    write!(f, "{arm}")?;
                }
                Ok(())
            }
            SemanticType::RawPointer { mutable, pointee } => write!(f, "{}{pointee}", if *mutable { '◆' } else { '◇' }),
            SemanticType::Any => f.write_str("any"),
        }
    }
}
