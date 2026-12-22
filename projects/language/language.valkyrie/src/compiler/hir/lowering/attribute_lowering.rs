use std::ops::Range;

use crate::compiler::{
    hir::{lower_type_expression, render_type_expression},
    mir::{SINGLETON_CONSTRUCTOR_NAME, SINGLETON_FINALIZER_NAME},
    semantic::operator_members,
    syntax::surface::{
        self as frontend,
        ast::{
            AssociatedType, Attribute, ClassDeclaration, EnumVariant, Enums, FieldDeclaration, Flags, GenericParam, ImplyDeclaration,
            MethodDeclaration, NamePath as AstNamePath, NamespaceDeclaration, Param, Parent, SingletonDeclaration, StatementNode,
            StructureDeclaration, TermExpression, Trait, TypeExpression, TypeFunction, UsingDeclaration, WidgetDeclaration,
        },
    },
    types::{
        Identifier, NamePath, SourceID, SourceSpan,
        hir::{
            GenericType, HirArgument, HirAssociatedType, HirAttribute, HirBlock, HirDocumentation, HirEnum, HirExpr, HirExprKind, HirField,
            HirFlagMember, HirFunction, HirImport, HirImportBinding, HirLiteral, HirParam, HirParameterBindingKind, HirParent, HirSingleton,
            HirStatement, HirStatementKind, HirTraitBound, HirTypeAlias, HirTypeFunction, HirVariadicKind, HirVariant, HirVisibility,
            HirWhereConstraint,
        },
    },
};

use crate::compiler::hir::lowering::{diagnostics::plan_source, errors::HirError, expr_lowering::extract_name_path};

use crate::compiler::types::hir::{HirKind, ValkyrieType};

/// Extract `[tag(N)]` / `[tag(N, default)]` into a discriminator literal for `unite` layouts.
pub fn tag_attribute_discriminator(annotations: &[Attribute], source_id: SourceID, span: Range<usize>) -> Option<HirExpr> {
    for attribute in annotations {
        if attribute.name.name != "tag" {
            continue;
        }
        let first = attribute.args.first()?;
        return crate::compiler::hir::lowering::expr_lowering::lower_term_expression(&first.value, source_id, span).ok();
    }
    None
}

pub fn lower_trait_associated_type(item: &AssociatedType, source_id: SourceID) -> Result<HirAssociatedType, HirError> {
    Ok(HirAssociatedType {
        name: Identifier::new(&item.name.name),
        doc: lower_documentation(&item.annotations),
        type_params: Vec::new(),
        bounds: item.bounds.iter().map(lower_type_expression).collect::<Result<Vec<_>, _>>()?,
        default: item.default.as_ref().map(lower_type_expression).transpose()?,
        span: with_source(&frontend::std_range(&item.span), source_id),
    })
}

pub fn lower_attribute(attribute: &Attribute, source_id: SourceID, fallback_span: Range<usize>) -> Result<HirAttribute, HirError> {
    let arguments = attribute
        .args
        .iter()
        .map(|argument| -> Result<_, HirError> {
            Ok(HirArgument {
                key: argument.key.as_ref().map(|key| Identifier::new(&key.name)),
                value: Box::new(lower_attribute_argument_expression(&argument.value, source_id, fallback_span.clone())?),
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(HirAttribute::with_arguments(NamePath::new(vec![text_identifier(&attribute.name)]), arguments))
}

/// 原样下降整组特性标注：不筛选、不解释语义，未知属性一并保留，
/// 目标映射属性的形态合法性由 backend contract 阶段统一校验。
pub fn lower_attributes(annotations: &[Attribute], source_id: SourceID, fallback_span: Range<usize>) -> Result<Vec<HirAttribute>, HirError> {
    annotations.iter().map(|attribute| lower_attribute(attribute, source_id, fallback_span.clone())).collect()
}

pub fn lower_attribute_argument_expression(
    expr: &TermExpression,
    source_id: SourceID,
    fallback_span: Range<usize>,
) -> Result<HirExpr, HirError> {
    match expr {
        TermExpression::NamePath(path) => {
            Ok(HirExpr { kind: HirExprKind::Path(lower_name_path(path)), span: with_source(&frontend::std_range(&path.span), source_id) })
        }
        _ => crate::compiler::hir::lowering::expr_lowering::lower_term_expression(expr, source_id, fallback_span),
    }
}

pub fn lower_documentation(_annotations: &[Attribute]) -> HirDocumentation {
    HirDocumentation::default()
}

pub fn lower_visibility(annotations: &[Attribute]) -> HirVisibility {
    if has_modifier(annotations, "private") {
        HirVisibility::private()
    }
    else if has_modifier(annotations, "protected") {
        HirVisibility::protected()
    }
    else if has_modifier(annotations, "internal") {
        HirVisibility::internal()
    }
    else {
        HirVisibility::public()
    }
}

pub fn has_modifier(annotations: &[Attribute], name: &str) -> bool {
    annotations.iter().any(|attribute| attribute.name.name == name)
}

/// 统计变体声明上 `[constructor]` 的出现次数；重复标注由 AST 校验 fail-closed。
pub fn auto_constructor_attribute_count(annotations: &[Attribute]) -> usize {
    annotations.iter().filter(|attribute| attribute.name.name == "constructor").count()
}

pub fn lower_derives(annotations: &[Attribute]) -> Vec<NamePath> {
    annotations
        .iter()
        .find(|attribute| attribute.name.name == "derive")
        .map(|attribute| attribute.args.iter().filter_map(|argument| extract_name_path(&argument.value)).collect())
        .unwrap_or_default()
}

pub fn lower_parent(parent: &Parent) -> HirParent {
    HirParent::full(lower_name_path(&parent.name), parent.alias.as_ref().map(|alias| Identifier::new(&alias.name)), Vec::new())
}

pub fn lower_field(field: &FieldDeclaration) -> Result<HirField, HirError> {
    Ok(HirField {
        id: None,
        name: Identifier::new(&field.name.name),
        doc: lower_documentation(&field.annotations),
        ty: lower_type_expression(&field.typing)?,
        visibility: lower_visibility(&field.annotations),
        is_mutable: has_modifier(&field.annotations, "mut"),
    })
}

pub fn lower_generic_parameters(parameters: &[GenericParam]) -> Vec<GenericType> {
    parameters.iter().map(lower_generic_parameter).collect()
}

/// 声明域拥有的泛型形参短名；用于 [`GenericBinderScope`] 的可见性事实。
pub fn generic_parameter_names(parameters: &[GenericParam]) -> Vec<String> {
    parameters.iter().map(|parameter| parameter.name.name.clone()).collect()
}

/// `imply Option<T>` 的 `<T>` 是 impl 的类型形参声明位置。
pub fn imply_generic_parameter_names(imply: &ImplyDeclaration) -> Vec<String> {
    fn collect(ty: &TypeExpression, out: &mut Vec<String>) {
        match ty {
            TypeExpression::Namepath(path) if path.parts.len() == 1 => {
                let name = path.parts[0].name.as_str();
                if !crate::compiler::hir::is_bound_type_name(name) && !out.iter().any(|existing| existing == name) {
                    out.push(name.to_string());
                }
            }
            TypeExpression::Apply(apply) => {
                for argument in &apply.arguments {
                    collect(argument, out);
                }
            }
            _ => {}
        }
    }
    let mut names = generic_parameter_names(&imply.generics);
    if let TypeExpression::Apply(apply) = &imply.target_type {
        for argument in &apply.arguments {
            collect(argument, &mut names);
        }
    }
    names
}

pub fn lower_generic_parameter(parameter: &GenericParam) -> GenericType {
    GenericType {
        binder: None,
        name: Identifier::new(&parameter.name.name),
        kind: HirKind::Type,
        bounds: parameter.constraints.iter().map(lower_bound_identifier).collect(),
    }
}

pub fn lower_bound_identifier(bound: &frontend::ast::TypeExpression) -> Identifier {
    Identifier::new(&render_type_expression(bound))
}

pub fn lower_param(param: &Param, source_id: SourceID, fallback_span: Range<usize>) -> Result<HirParam, HirError> {
    let span_range = if param.span.is_empty() { fallback_span } else { frontend::std_range(&param.span) };
    Ok(HirParam {
        name: crate::compiler::types::hir::HirIdentifier {
            name: Identifier::new(&param.name.name),
            shadow_index: 0,
            span: with_source(&span_range, source_id),
        },
        ty: param.ty.as_ref().map(lower_type_expression).transpose()?.unwrap_or(ValkyrieType::AutoType),
        binding_kind: HirParameterBindingKind::PositionalOrKeyword,
        is_mutable: has_modifier(&param.annotations, "mut"),
        default: param
            .default
            .as_ref()
            .map(|expr| crate::compiler::hir::lowering::expr_lowering::lower_term_expression(expr, source_id, span_range.clone()))
            .transpose()?,
        variadic: HirVariadicKind::None,
    })
}

pub fn lower_method_params(method: &MethodDeclaration, source_id: SourceID) -> Result<Vec<HirParam>, HirError> {
    let span = frontend::std_range(&method.span);
    method.parameters.iter().map(|param| lower_param(param, source_id, span.clone())).collect()
}

pub fn lower_using(using: &UsingDeclaration) -> Result<HirImport, HirError> {
    // 只有真正缺 path 的畸形 `using` 在这里 fail-closed；`using!` 是主空间导入，
    // 由 `data.text` 正常产出非空 path，并通过 `primary` 身份进入 HIR，不再走这条拒绝路径。
    if using.path.parts.is_empty() {
        return Err(HirError::UnrecognizedImport {
            source: compiler_types::DiagnosticSource { id: "<ast>".into(), revision: None },
            span: compiler_types::DiagnosticSpan { start: using.span.start, end: using.span.end },
        });
    }
    // 裸命名空间导入（`using std.text;`，无绑定、无别名）等价于 glob：
    // 该命名空间下所有声明获得短名可见性。
    let glob = using.imports.is_empty() && using.alias.is_none();
    Ok(HirImport {
        primary: using_is_primary(using),
        path: lower_name_path(&using.path),
        alias: using.alias.as_ref().map(|alias| Identifier::new(&alias.name)),
        bindings: using.imports.iter().map(|item| HirImportBinding { name: Identifier::new(&item.name), alias: None }).collect(),
        glob,
    })
}

/// `using!` 的主空间身份由 `data.text` 的 `UsingDeclaration.primary` 决定。
///
/// 所有身份读取集中在这里，不散落字段访问。
#[inline]
pub fn using_is_primary(using: &UsingDeclaration) -> bool {
    using.primary
}

/// `namespace!` 的主空间身份由 `data.text` 的 `NamespaceDeclaration.primary` 决定。
#[inline]
pub fn namespace_is_primary(namespace: &NamespaceDeclaration) -> bool {
    namespace.primary
}

/// 主空间声明的规范名字，只用于结构化诊断文本。
pub fn lower_namespace_name(namespace: &NamespaceDeclaration) -> String {
    namespace.name.parts.iter().map(|part| part.name.clone()).collect::<Vec<_>>().join("::")
}

/// 收集 `namespace { ... }` 体内的导入，并校验 `using!` 的放置。
///
/// `in_primary` 只表示当前 body 由 `namespace!` 引入；嵌套普通 namespace 不会继承主空间身份。
/// 主空间 `using!` 进入 `primary_imports`，文件局部 `using` 进入 `imports`。
pub fn lower_namespace_body_imports(
    items: &[StatementNode],
    in_primary: bool,
    imports: &mut Vec<HirImport>,
    primary_imports: &mut Vec<HirImport>,
) -> Result<(), HirError> {
    for item in items {
        match item {
            StatementNode::Using(using) => {
                if using_is_primary(using) && !in_primary {
                    return Err(HirError::PrimaryImportOutsidePrimaryNamespace {
                        source: compiler_types::DiagnosticSource { id: "<ast>".into(), revision: None },
                        span: compiler_types::DiagnosticSpan { start: using.span.start, end: using.span.end },
                    });
                }
                let lowered = lower_using(using)?;
                if using_is_primary(using) {
                    primary_imports.push(lowered);
                }
                else {
                    imports.push(lowered);
                }
            }
            StatementNode::Namespace(namespace) if namespace.body.is_some() => {
                lower_namespace_body_imports(
                    crate::compiler::syntax::surface::namespace_items(namespace),
                    namespace_is_primary(namespace),
                    imports,
                    primary_imports,
                )?;
            }
            _ => {}
        }
    }
    Ok(())
}

pub fn lower_trait_path_from_type(ty: &TypeExpression) -> NamePath {
    match ty {
        TypeExpression::Namepath(path) => lower_name_path(path),
        TypeExpression::Apply(node) => lower_trait_path_from_type(&node.base),
        other => NamePath::new(vec![Identifier::new(&render_type_expression(other))]),
    }
}

pub fn lower_name_path(path: &AstNamePath) -> NamePath {
    let parts = path.parts.iter().flat_map(|part| part.name.split('.').filter(|segment| !segment.is_empty())).map(Identifier::new).collect();
    NamePath::new(parts)
}

pub fn default_module_name() -> NamePath {
    NamePath::new(vec![Identifier::new("main")])
}

pub fn with_source(span: &Range<usize>, source_id: SourceID) -> SourceSpan {
    SourceSpan::new(source_id, span.start as u32, span.end as u32)
}

pub fn text_identifier(id: &frontend::ast::Identifier) -> Identifier {
    Identifier::new(&id.name)
}

/// 运算符声明（`infix \`+\`` / `prefix \`-\`` / `suffix \`[]\``）的结构化成员选择条件。
pub fn operator_member_selector(declared: &frontend::ast::Identifier, annotations: &[Attribute]) -> operator_members::MemberSelector {
    operator_members::declared_selector(&declared.name, annotations)
}

/// 运算符声明的 HIR 成员名：唯一物化边界，来自结构化选择条件。
pub fn operator_member_name(declared: &frontend::ast::Identifier, annotations: &[Attribute]) -> Identifier {
    Identifier::new(&operator_member_selector(declared, annotations).canonical_member_name())
}

pub fn lower_where_constraints(
    constraints: &[data_text_valkyrie::ast::type_nodes::WhereConstraint],
    source_id: SourceID,
) -> Result<Vec<HirWhereConstraint>, HirError> {
    constraints
        .iter()
        .map(|constraint| {
            let target = lower_type_expression(&constraint.target)?;
            let bounds = constraint
                .bounds
                .iter()
                .map(|bound| {
                    let type_arguments = bound.type_arguments.iter().map(lower_type_expression).collect::<Result<Vec<_>, _>>()?;
                    let associated_types = bound
                        .associated_types
                        .iter()
                        .map(|equation| -> Result<_, HirError> {
                            Ok(crate::compiler::types::hir::HirAssociatedTypeBinding {
                                name: text_identifier(&equation.name),
                                ty: lower_type_expression(&equation.ty)?,
                            })
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    Ok::<_, HirError>(HirTraitBound {
                        declaration: None,
                        trait_path: NamePath::new(bound.trait_path.parts.iter().map(text_identifier).collect()),
                        type_arguments,
                        associated_types,
                    })
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok(HirWhereConstraint { target, bounds, span: with_source(&frontend::std_range(&constraint.span), source_id) })
        })
        .collect()
}
