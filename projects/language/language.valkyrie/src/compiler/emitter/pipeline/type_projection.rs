//! Resolve Valkyrie carrier types from the frozen language program.
use crate::compiler::valkyrie_mir::{
    ValkyrieMirProgram,
    linked::{CanonicalPrimitiveType, CanonicalTypeKind},
    types::{FunctionType, SemanticType},
};

type Result<T> = std::result::Result<T, String>;

/// 递归检查 canonical 类型（含嵌套）是否包含 Generic。
pub(super) fn type_contains_generic_deep(program: &ValkyrieMirProgram, id: compiler_types::TypeId) -> bool {
    let Some(row) = program.linked.types.get(&id)
    else {
        return false;
    };
    match &row.kind {
        CanonicalTypeKind::Generic { .. } => true,
        CanonicalTypeKind::Nominal { arguments, .. } => arguments.iter().any(|a| type_contains_generic_deep(program, *a)),
        CanonicalTypeKind::Tuple(items)
        | CanonicalTypeKind::Union(items)
        | CanonicalTypeKind::Intersection(items) => items.iter().any(|a| type_contains_generic_deep(program, *a)),
        CanonicalTypeKind::LabeledTuple { fields } => fields.iter().any(|(_, ty)| type_contains_generic_deep(program, *ty)),
        CanonicalTypeKind::Array { element, .. } => type_contains_generic_deep(program, *element),
        CanonicalTypeKind::Nullable(element) => type_contains_generic_deep(program, *element),
        CanonicalTypeKind::Function { parameters, return_type } => {
            parameters.iter().any(|a| type_contains_generic_deep(program, *a)) || type_contains_generic_deep(program, *return_type)
        }
        _ => false,
    }
}

/// canonical 标量基元 → 目标语义载体。
///
/// 载体来自 frontend 冻结的身份（`[primitive("…")]` 或 canonical `Primitive`），
/// 不是拼写：没有稳定目标宽度的形态（`f128` 等）失败闭合。
fn semantic_of_canonical_primitive(kind: CanonicalPrimitiveType) -> Result<SemanticType> {
    use CanonicalPrimitiveType as P;
    Ok(match kind {
        P::Void => SemanticType::Bottom,
        P::Unit => SemanticType::Unit,
        P::Bool => SemanticType::Boolean,
        P::Integer { bits: 8, signed } => SemanticType::Integer8 { signed },
        P::Integer { bits: 16, signed } => SemanticType::Integer16 { signed },
        P::Integer { bits: 32, signed } => SemanticType::Integer32 { signed },
        P::Integer { bits: 64, signed } => SemanticType::Integer64 { signed },
        P::Integer { bits: 128, signed } => SemanticType::Integer128 { signed },
        P::Float { bits: 32 } => SemanticType::Float32,
        P::Float { bits: 64 } => SemanticType::Float64,
        P::Character => SemanticType::Character,
        P::Utf8 => SemanticType::Utf8,
        P::Utf16 => SemanticType::Utf16,
        unsupported => return Err(format!("primitive 尚无目标合同: {unsupported:?}")),
    })
}

pub(crate) fn lower_type(program: &ValkyrieMirProgram, id: compiler_types::TypeId) -> Result<SemanticType> {
    let kind = &program.linked.types.get(&id).ok_or_else(|| format!("canonical 类型事实缺失"))?.kind;
    if let Some(provider) = program.linked.closed_host_representations.get(&id) {
        let layout = program.linked.aggregate_layout_by_type.get(provider).copied()
            .ok_or_else(|| format!("selected representation {provider:?} has no physical layout"))?;
        let spelling = match kind {
            CanonicalTypeKind::Nominal { declaration, .. } => program.linked.type_surface_spellings.get(&id)
                .or_else(|| program.linked.type_surface_spellings.get(declaration)),
            _ => program.linked.type_surface_spellings.get(provider),
        }.cloned().unwrap_or_default();
        return Ok(SemanticType::Nominal { layout, spelling });
    }
    match kind {
        CanonicalTypeKind::Primitive(kind) => match kind {
            CanonicalPrimitiveType::Void => Ok(SemanticType::Bottom),
            CanonicalPrimitiveType::Unit => Ok(SemanticType::Unit),
            CanonicalPrimitiveType::Bool => Ok(SemanticType::Boolean),
            // 窄整数保留宽度与符号，不能在计划层提前抹成 i32：表示转换的扩展/截断
            // 配方由两端语义类型决定，抹平宽度后无法区分 `i32.and 0xFF` 与 `i32.extend8_s`。
            CanonicalPrimitiveType::Integer { bits: 8, signed } => Ok(SemanticType::Integer8 { signed: *signed }),
            CanonicalPrimitiveType::Integer { bits: 16, signed } => Ok(SemanticType::Integer16 { signed: *signed }),
            CanonicalPrimitiveType::Integer { bits: 32, signed } => Ok(SemanticType::Integer32 { signed: *signed }),
            CanonicalPrimitiveType::Integer { bits: 64, signed } => Ok(SemanticType::Integer64 { signed: *signed }),
            // 浮点各自保留独立载体：`Value` 有 `F64` 与 `F32` 两个变体，
            // `bits: 32` 不得落到 64 位槽（那会让「32 位类型」实际承载 64 位载荷）。
            CanonicalPrimitiveType::Float { bits: 32 } => Ok(SemanticType::Float32),
            CanonicalPrimitiveType::Float { bits: 64 } => Ok(SemanticType::Float64),
            CanonicalPrimitiveType::Character => Ok(SemanticType::Character),
            CanonicalPrimitiveType::Utf8 => Ok(SemanticType::Utf8),
            CanonicalPrimitiveType::Utf16 => Ok(SemanticType::Utf16),
            unsupported => Err(format!("primitive 尚无目标合同: {unsupported:?}")),
        },
        CanonicalTypeKind::Tuple(items) => Ok(SemanticType::Tuple(items.iter().map(|id| lower_type(program, *id)).collect::<Result<_>>()?)),
        // 唯一标签擦除点：标签只属于 canonical 身份，目标层按位置布局，`SemanticType`
        // 与 `LayoutKey` 保持无标签。类型身份不等但布局相同的元组在 ABI 上允许。
        CanonicalTypeKind::LabeledTuple { fields } => {
            Ok(SemanticType::Tuple(fields.iter().map(|(_, ty)| lower_type(program, *ty)).collect::<Result<_>>()?))
        }
        CanonicalTypeKind::Array { element, length: None } => Ok(SemanticType::Array(Box::new(lower_type(program, *element)?))),
        CanonicalTypeKind::Array { element, length: Some(length) } => Ok(SemanticType::FixedArray {
            element: Box::new(lower_type(program, *element)?),
            length: usize::try_from(*length).map_err(|_| format!("固定数组长度溢出"))?,
        }),
        CanonicalTypeKind::Nullable(element) => Ok(SemanticType::Nullable(Box::new(lower_type(program, *element)?))),
        CanonicalTypeKind::RawPointer { mutable, pointee } => Ok(SemanticType::RawPointer {
            mutable: *mutable,
            pointee: Box::new(lower_type(program, *pointee)?),
        }),
        CanonicalTypeKind::Any => Ok(SemanticType::Any),
        CanonicalTypeKind::Nominal { declaration, arguments } => {
            if !arguments.is_empty() {
                // 实例级布局已由 canonical 冻结时，泛型实例必须在计划边界结算为携带
                // 布局身份的 `Nominal`：存储类、字段与载体由实例布局解析，后端不得把
                // “看起来像引用”的泛型实例一律擦成引用。未冻结实例布局的泛型形状保持
                // `Apply`（宿主句柄形态），由后端在值槽上按缺合同失败闭合。
                if let Some(layout) = program.linked.aggregate_layout_by_type.get(&id).copied() {
                    let spelling = program
                        .linked
                        .type_surface_spellings
                        .get(&id)
                        .or_else(|| program.linked.type_surface_spellings.get(declaration))
                        .cloned()
                        .unwrap_or_else(|| compiler_types::Identifier::new("Apply"));
                    return Ok(SemanticType::Nominal { layout, spelling });
                }
                let applied = SemanticType::Apply(
                    Box::new(lower_type(program, *declaration)?),
                    arguments.iter().map(|argument| lower_type(program, *argument)).collect::<Result<Vec<_>>>()?,
                );
                if let Some(layout) = program.linked.aggregate_layouts.layout_by_semantic_type.get(&applied).copied() {
                    let spelling = program
                        .linked
                        .type_surface_spellings
                        .get(&id)
                        .or_else(|| program.linked.type_surface_spellings.get(declaration))
                        .cloned()
                        .unwrap_or_else(|| compiler_types::Identifier::new("Apply"));
                    return Ok(SemanticType::Nominal { layout, spelling });
                }
                return Ok(applied);
            }
            // 文本载体身份只来自 canonical 冻结的编码身份，不按拼写（`Utf8Text` 等）
            // 回查；折叠后的 `Utf8`/`Utf16` 是后续托管布局与宿主边界的共同键。
            if let Some(encoding) = program.linked.text_encoding_types.get(&id).copied() {
                return match encoding {
                    CanonicalPrimitiveType::Utf8 => Ok(SemanticType::Utf8),
                    CanonicalPrimitiveType::Utf16 => Ok(SemanticType::Utf16),
                    other => Err(format!("文本载体 `TypeId` 登记了非文本编码身份: {other:?}")),
                };
            }
            // `[primitive("…")]` 自举身份直接绑定标量载体：载体是身份事实，不按
            // 声明拼写或短名回查。同名但没有该身份的普通 nominal 必须继续走布局，
            // 不得因为名字叫 `i64` 就被静默折叠成标量。
            if let Some(primitive) = program
                .primitive_identities
                .get(&id)
                .or_else(|| program.primitive_identities.get(declaration))
                .copied()
            {
                return semantic_of_canonical_primitive(primitive);
            }
            let spelling = program
                .linked
                .type_surface_spellings
                .get(if *declaration == id { &id } else { declaration })
                .or_else(|| program.linked.type_surface_spellings.get(&id));
            // 零实参 nominal 的布局可能登记在声明 `TypeId` 上（`Self` 别名与声明
            // 使用不同 `TypeId`），只能按声明身份回退，禁止按短名回查。
            let layout =
                program.linked.aggregate_layout_by_type.get(&id).or_else(|| program.linked.aggregate_layout_by_type.get(declaration)).copied();
            if let Some(name) = spelling {
                // 已冻结实例级布局的零实参 nominal 铸造为携带身份的 `Nominal`：
                // 存储类/GC 字段/ABI 由 `layout` 身份解析，拼写仅诊断显示。
                // 泛型声明本身没有物理布局，只作为 `Apply` 基的构造器拼写保留；
                // 闭合 nominal 有实例记录却无任何布局绑定时必须失败关闭，
                // 不得压回裸 `Named` 让下游按名字猜实现。
                if let Some(layout) = layout {
                    return Ok(SemanticType::Nominal { layout, spelling: name.clone() });
                }
                if is_generic_declaration(program, *declaration) {
                    return Ok(SemanticType::Named(name.clone()));
                }
                return Err(format!("nominal type `{name}` 缺少目标 layout 或 carrier 合同"));
            }
            if *declaration != id {
                return lower_type(program, *declaration);
            }
            // canonical 合成名义记录（多字段变体 payload）没有源面拼写：源码里不存在
            // 这个名字，只有变体声明身份。布局已冻结时目标身份由布局决定，拼写从布局
            // 限定名派生，仅作诊断显示；不得为它要求一条不存在的 surface spelling。
            if let Some(layout_id) = layout {
                let spelling = match program.linked.aggregate_layouts.layouts.iter().find(|layout| layout.id == layout_id) {
                    Some(layout) if !layout.namespace.is_empty() => {
                        format!("{}::{}", layout.namespace.replace('.', "::"), layout.name)
                    }
                    Some(layout) => layout.name.clone(),
                    None => format!("Nominal({id:?})"),
                };
                return Ok(SemanticType::Nominal { layout: layout_id, spelling: compiler_types::Identifier::new(&spelling) });
            }
            Err(format!(
                "canonical 类型尚无目标合同: Nominal {{ declaration: {declaration:?}, arguments: [], {} }}",
                nominal_contract_context(program, id, *declaration)
            ))
        }
        CanonicalTypeKind::Function { parameters, return_type } => Ok(SemanticType::Function(Box::new(FunctionType {
            params: parameters.iter().map(|parameter| lower_type(program, *parameter)).collect::<Result<Vec<_>>>()?,
            return_type: lower_type(program, *return_type)?,
        }))),
        CanonicalTypeKind::Union(items) => {
            Ok(SemanticType::Union(items.iter().map(|item| lower_type(program, *item)).collect::<Result<Vec<_>>>()?))
        }
        // `Intersection` 必须在进入平台表示计划前由 frontend 擦除（见
        // `frontend_contract::type_concretize` 的 `ConcretizeError`）。把它静默降成 `Union`
        // 会改变语义（`A & B` 不等于 `A | B`），属于错误成功路径，因此失败闭合。
        CanonicalTypeKind::Intersection(items) => {
            Err(format!("canonical 类型 Intersection 尚未在 frontend 擦除，不能进入平台表示计划: {items:?}"))
        }
        unsupported => {
            // Generic 类型只能出现在泛型函数的签名里——如果某个泛型函数被错误地留在了
            // 可达集并尝试编码，这里就会触发。打印引用 Generic 的闭合函数帮助定位。
            let canonical = program;
            let mut refs_debug = String::new();
            for (inst, func) in &program.mir.functions {
                // 跳过泛型声明函数
                let has_generic_sig = func.parameters.iter().any(|(_, tid)| {
                    canonical.linked.types.get(tid).is_some_and(|row| matches!(row.kind, CanonicalTypeKind::Generic { .. }))
                }) || canonical
                    .linked
                    .types
                    .get(&func.return_type)
                    .is_some_and(|row| matches!(row.kind, CanonicalTypeKind::Generic { .. }));
                if has_generic_sig {
                    continue;
                }
                // 递归检查 value_types 里有没有嵌套 Generic
                let mut found = false;
                for (_, tid) in &func.value_types {
                    if type_contains_generic_deep(canonical, *tid) {
                        found = true;
                        break;
                    }
                }
                if found {
                    let name = program.linked.callable_names.get(inst).cloned().unwrap_or_default();
                    refs_debug.push_str(&format!("function `{name}` instance {inst:?}; "));
                }
            }
            let mut type_debug = String::new();
            for (tid, row) in &program.linked.types {
                if matches!(row.kind, CanonicalTypeKind::Generic { .. }) {
                    type_debug.push_str(&format!("TypeId({:?})={:?}; ", tid, row.kind));
                }
            }
            return Err(format!(
                "canonical 类型尚无目标合同: {unsupported:?} (module={}, refs=[{}], generic_types=[{}])",
                program.mir.module_name, refs_debug, type_debug
            ));
        }
    }
}

/// 判定 `declaration` 是否为泛型声明：存在以该声明为 owner 的具实参 nominal 实例。
///
/// 泛型声明本身没有物理布局，只能作为 `Apply` 基的构造器拼写保留；闭合 nominal
/// 缺少布局是合同缺口，必须失败闭合，二者不能共用裸 `Named` 回落。
fn is_generic_declaration(program: &ValkyrieMirProgram, declaration: compiler_types::TypeId) -> bool {
    program.linked.types.values().any(|record| {
        matches!(
            &record.kind,
            CanonicalTypeKind::Nominal { declaration: owner, arguments } if *owner == declaration && !arguments.is_empty()
        )
    })
}

/// 失败闭合诊断的定位信息：声明拼写、名义实例与字段槽位。
///
/// 只打印 `TypeId` 无法区分「哪个声明/哪个字段」缺合同；这里优先用已冻结的
/// surface spelling，其次用名义实例的字段槽位名（布局已登记时），最后才退回
/// `FieldId`。
fn nominal_contract_context(program: &ValkyrieMirProgram, id: compiler_types::TypeId, declaration: compiler_types::TypeId) -> String {
    let mut parts = Vec::new();
    if let Some(name) = program.linked.type_surface_spellings.get(&declaration) {
        parts.push(format!("spelling={name}"));
    }
    if let Some((nominal, record)) = program.linked.nominal_instances.iter().find(|(_, record)| record.ty == id) {
        parts.push(format!("nominal={nominal:?}"));
        if !record.fields.is_empty() {
            let fields = record
                .fields
                .iter()
                .map(|field| {
                    program
                        .linked
                        .aggregate_layout_by_field
                        .get(field)
                        .and_then(|(layout_id, index)| {
                            program
                                .linked
                                .aggregate_layouts
                                .layouts
                                .iter()
                                .find(|layout| layout.id == *layout_id)
                                .and_then(|layout| layout.fields.get(*index as usize))
                                .map(|slot| slot.name.clone())
                        })
                        .unwrap_or_else(|| format!("FieldId({})", field.index()))
                })
                .collect::<Vec<_>>();
            parts.push(format!("fields=[{}]", fields.join(", ")));
        }
    }
    if parts.is_empty() { "无已登记拼写或布局".to_string() } else { parts.join(", ") }
}
