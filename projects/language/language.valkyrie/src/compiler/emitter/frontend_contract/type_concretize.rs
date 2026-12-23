//! Concretize Valkyrie HIR types into platform [`SemanticType`].

use std::{collections::BTreeMap, fmt};

use crate::compiler::valkyrie_mir::types::{FunctionType, SemanticType, WitnessObject};

use crate::compiler::{
    mir::{MirFunction, MirValueRef},
    types::hir::ValkyrieType,
};

/// Failure while turning a frontend type into a platform type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConcretizeError {
    /// Human-readable reason.
    pub message: String,
}

impl ConcretizeError {
    fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }

    /// 附上布局/声明位置，供结构化诊断定位；不改错误类别，只补上下文。
    pub fn at(mut self, location: impl fmt::Display) -> Self {
        self.message = format!("{} (at {location})", self.message);
        self
    }
}

impl fmt::Display for ConcretizeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ConcretizeError {}

/// Strict concretize: rejects frontend-only constructs that must not reach backends.
pub fn concretize_type(ty: &ValkyrieType) -> Result<SemanticType, ConcretizeError> {
    match ty {
        // 原始指针在私有 MIR 里保留指向类型与访问权限，公共目标只消费物理地址载体。
        ValkyrieType::RawPointer { mutable, pointee } => Ok(SemanticType::RawPointer {
            mutable: *mutable,
            pointee: Box::new(concretize_type(pointee)?),
        }),
        ValkyrieType::Any => Ok(SemanticType::Any),
        ValkyrieType::Void => Ok(SemanticType::Bottom),
        ValkyrieType::Unit => Ok(SemanticType::Unit),
        ValkyrieType::Boolean => Ok(SemanticType::Boolean),
        ValkyrieType::Integer8 { signed } => Ok(SemanticType::Integer8 { signed: *signed }),
        ValkyrieType::Integer16 { signed } => Ok(SemanticType::Integer16 { signed: *signed }),
        ValkyrieType::Integer32 { signed } => Ok(SemanticType::Integer32 { signed: *signed }),
        ValkyrieType::Integer64 { signed } => Ok(SemanticType::Integer64 { signed: *signed }),
        ValkyrieType::Integer128 { signed } => Ok(SemanticType::Integer128 { signed: *signed }),
        ValkyrieType::Float32 => Ok(SemanticType::Float32),
        ValkyrieType::Float64 => Ok(SemanticType::Float64),
        ValkyrieType::Character => Ok(SemanticType::Character),
        ValkyrieType::Utf8 => Ok(SemanticType::Utf8),
        ValkyrieType::Utf16 => Ok(SemanticType::Utf16),
        // `Named("Self")` 是未代入污点，与 `SelfType` 同等失败关闭；禁止进 executable。
        ValkyrieType::Named(name) if name.as_str() == "Self" => {
            Err(ConcretizeError::new("Named(\"Self\") must be substituted before platform lowering"))
        }
        // 任何未绑定为结构类型的名字都不能由发射器按拼写猜载体；先由前端结算类型身份。
        ValkyrieType::Named(name) => Err(ConcretizeError::new(format!(
            "unbound named type `{name}` must be resolved to a bound TypeId before platform lowering"
        ))),
        ValkyrieType::QualifiedPath { namespace, name } => Err(ConcretizeError::new(format!(
            "qualified type path `{}` must bind to Nominal before platform lowering",
            ValkyrieType::qualified_path_label(namespace, name)
        ))),
        // 平台层尚未携带 ItemId 名义形状：成功路径不得把 declaration 压成短名 Named。
        ValkyrieType::Nominal { declaration, .. } => {
            Err(ConcretizeError::new(format!("Nominal declaration `{declaration:?}` 需要平台 SemanticType::Nominal，禁止降级为 Named 短名")))
        }
        ValkyrieType::Apply(base, args) => {
            // 禁止 `Named("Array")` 短名转结构数组；须已是 `ValkyrieType::Array` 或 Nominal 身份。
            if args.len() == 1 && matches!(base.as_ref(), ValkyrieType::Named(name) if name.as_str() == "Array") {
                return Err(ConcretizeError::new(
                    "Apply(Named(\"Array\"), …) 不得降为平台 Array；须使用结构化 Array 类型或 Nominal declaration",
                ));
            }
            Ok(SemanticType::Apply(Box::new(concretize_type(base)?), args.iter().map(concretize_type).collect::<Result<Vec<_>, _>>()?))
        }
        ValkyrieType::Function(func) => Ok(SemanticType::Function(Box::new(FunctionType {
            params: func.params.iter().map(concretize_type).collect::<Result<Vec<_>, _>>()?,
            return_type: concretize_type(&func.return_type)?,
        }))),
        ValkyrieType::Tuple(elems) => Ok(SemanticType::Tuple(elems.iter().map(concretize_type).collect::<Result<Vec<_>, _>>()?)),
        // 标签只在类型身份层存在：平台载体按位置擦除，带标签元组与等价无标签元组共用 `SemanticType::Tuple`。
        ValkyrieType::LabeledTuple(fields) => {
            Ok(SemanticType::Tuple(fields.iter().map(|field| concretize_type(&field.ty)).collect::<Result<Vec<_>, _>>()?))
        }
        ValkyrieType::Array(elem) => Ok(SemanticType::Array(Box::new(concretize_type(elem)?))),
        ValkyrieType::FixedArray { element, length } => {
            Ok(SemanticType::FixedArray { element: Box::new(concretize_type(element)?), length: *length })
        }
        ValkyrieType::TraitObject(object) => Ok(SemanticType::TraitObject(WitnessObject {
            trait_path: object.trait_path.clone(),
            type_arguments: object.type_arguments.iter().map(concretize_type).collect::<Result<Vec<_>, _>>()?,
        })),
        ValkyrieType::Nullable(payload) => Ok(SemanticType::Nullable(Box::new(concretize_type(payload)?))),
        ValkyrieType::Union(arms) => Ok(SemanticType::Union(arms.iter().map(concretize_type).collect::<Result<Vec<_>, _>>()?)),
        ValkyrieType::AutoType => Err(ConcretizeError::new("auto type must be resolved before platform lowering")),
        ValkyrieType::SelfType => Err(ConcretizeError::new("Self type must be substituted before platform lowering")),
        ValkyrieType::Generic(generic) => {
            Err(ConcretizeError::new(format!("generic parameter `{}` must be instantiated before platform lowering", generic.name)))
        }
        ValkyrieType::TypeLambda(_) => Err(ConcretizeError::new("type lambda must be erased before platform lowering")),
        ValkyrieType::Associated(_) => Err(ConcretizeError::new("associated type must be resolved before platform lowering")),
        ValkyrieType::Row(_) => Err(ConcretizeError::new("row type must be erased before platform lowering")),
        ValkyrieType::Intersection(_) => Err(ConcretizeError::new("intersection type must be erased before platform lowering")),
    }
}

/// Concretize MIR function type maps into platform types.
pub fn concretize_mir_function_types(
    function: &MirFunction,
) -> Result<(SemanticType, Vec<SemanticType>, BTreeMap<MirValueRef, SemanticType>), ConcretizeError> {
    let return_type = concretize_type(&function.return_type)?;
    let param_types = function.param_types.iter().map(concretize_type).collect::<Result<Vec<_>, _>>()?;
    let mut value_types = BTreeMap::new();
    for (key, ty) in &function.value_types {
        value_types.insert(*key, concretize_type(ty)?);
    }
    Ok((return_type, param_types, value_types))
}
