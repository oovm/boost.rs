use data_text_valkyrie::lexer::token_type::ValkyrieTokenType;

use compiler_types::compiler_input::{DeclarationKind, DeclarationLink, EntryPointKind, ReferencePath};

use crate::compiler::{semantic::operator_members, syntax::surface::ast};

use super::{
    index_file::{FileBuilder, References},
    name_path_segments,
    primitive_identity::{PrimitiveAnnotation, primitive_annotation},
};

/// 把声明的 `[primitive(...)]` 形态事实登记给闭包；非法形态用空路径占位，
/// 让建表阶段的统一校验以 `MalformedPrimitiveIdentity` 拒绝，而不是静默忽略。
fn register_primitive_annotation(builder: &mut FileBuilder, key: compiler_types::compiler_input::DeclarationKey, annotations: &[ast::Attribute]) {
    match primitive_annotation(annotations) {
        PrimitiveAnnotation::Absent => {}
        PrimitiveAnnotation::Valid(identity) => builder.register_primitive_identity(key, identity),
        PrimitiveAnnotation::Malformed => {
            builder.register_primitive_identity(key, super::primitive_identity::PrimitiveIdentityPath::unresolved(Vec::new()))
        }
    }
}

pub fn collect_items(builder: &mut FileBuilder, current_namespace: &[String], items: &[ast::StatementNode]) {
    let mut namespace = current_namespace.to_vec();
    for item in items {
        match item {
            ast::StatementNode::Namespace(namespace_decl) => {
                let declared = name_path_segments(&namespace_decl.name);
                if crate::compiler::syntax::surface::namespace_is_declaration_only(namespace_decl) {
                    namespace = declared;
                }
                else {
                    collect_items(builder, &declared, crate::compiler::syntax::surface::namespace_items(namespace_decl));
                }
            }
            other => collect_item(builder, &namespace, other),
        }
    }
}

fn collect_item(builder: &mut FileBuilder, namespace: &[String], item: &ast::StatementNode) {
    match item {
        ast::StatementNode::Using(using) => {
            let mut references = References::default();
            collect_using(using, &mut references);
            builder.register_module_references(namespace, references);
        }
        ast::StatementNode::Class(class) => {
            let mut signature = References::default();
            collect_generic_params(&class.generics, &mut signature);
            collect_signature_fields(&class.body.fields, &mut signature);
            for associated in &class.body.associated_types {
                for bound in &associated.bounds {
                    collect_type_expression(bound, &mut signature);
                }
                if let Some(default) = &associated.default {
                    collect_type_expression(default, &mut signature);
                }
            }
            for parent in &class.parents {
                collect_name_path(&parent.name, &mut signature);
            }
            let key = builder.register(namespace, DeclarationKind::Class, &class.name.name, None, None, None, signature);
            // `[primitive("…")]` 自举身份与 `structure` 同通道：class 声明同样要在可见性
            // 展开前登记，身份表的同组唯一性校验才对两种声明一视同仁。
            register_primitive_annotation(builder, key, &class.annotations);
            collect_members(builder, namespace, &class.name.name, &class.body.methods);
        }
        ast::StatementNode::Structure(structure) => {
            let mut signature = References::default();
            collect_generic_params(&structure.generics, &mut signature);
            collect_signature_fields(&structure.body.fields, &mut signature);
            for associated in &structure.body.associated_types {
                for bound in &associated.bounds {
                    collect_type_expression(bound, &mut signature);
                }
                if let Some(default) = &associated.default {
                    collect_type_expression(default, &mut signature);
                }
            }
            for parent in &structure.parents {
                collect_name_path(&parent.name, &mut signature);
            }
            let key = builder.register(namespace, DeclarationKind::Structure, &structure.name.name, None, None, None, signature);
            // `[primitive("…")]` 是自举身份的唯一来源：在可见性展开之前按声明身份登记，
            // 让 std 尚未可见时编译器仍能识别这些类型。注解形态校验在建表时统一执行。
            register_primitive_annotation(builder, key, &structure.annotations);
            collect_members(builder, namespace, &structure.name.name, &structure.body.methods);
        }
        ast::StatementNode::Trait(trait_decl) => {
            let mut signature = References::default();
            collect_generic_params(&trait_decl.generics, &mut signature);
            collect_signature_fields(&trait_decl.body.fields, &mut signature);
            // 关联类型的约束与默认值同样是声明面引用：`type Iter: Iterator<Item=Self::Item>`
            // 必须把 `Iterator` 纳入闭包，否则部分裁剪的闭包里该约束在 HIR 侧成为未知类型。
            for associated in &trait_decl.body.associated_types {
                for bound in &associated.bounds {
                    collect_type_expression(bound, &mut signature);
                }
                if let Some(default) = &associated.default {
                    collect_type_expression(default, &mut signature);
                }
            }
            builder.register(namespace, DeclarationKind::Trait, &trait_decl.name.name, None, None, None, signature);
            collect_members(builder, namespace, &trait_decl.name.name, &trait_decl.body.methods);
        }
        ast::StatementNode::Union(union_def) => {
            let mut signature = References::default();
            collect_generic_params(&union_def.generics, &mut signature);
            collect_signature_fields(&union_def.body.fields, &mut signature);
            let key = builder.register(namespace, DeclarationKind::Union, &union_def.name.name, None, None, None, signature);
            register_primitive_annotation(builder, key, &union_def.annotations);
        }
        ast::StatementNode::Flags(flags) => {
            let mut signature = References::default();
            for variant in &flags.variants {
                collect_signature_fields(&variant.fields, &mut signature);
                if let Some(value) = &variant.value {
                    collect_term(value, &mut signature);
                }
            }
            let key = builder.register(namespace, DeclarationKind::Flags, &flags.name.name, None, None, None, signature);
            register_primitive_annotation(builder, key, &flags.annotations);
        }
        ast::StatementNode::Enums(enums) => {
            // 变体载荷字段是声明面引用：`Failed { diagnostics: i64 }` 的 `i64` 必须进入闭包，
            // 否则依赖组里的 primitive 声明会被需求裁剪掉，消费组在声明绑定期拿不到载体。
            let mut signature = References::default();
            collect_generic_params(&enums.generics, &mut signature);
            for variant in &enums.variants {
                collect_signature_fields(&variant.fields, &mut signature);
                if let Some(value) = &variant.value {
                    collect_term(value, &mut signature);
                }
            }
            let key = builder.register(namespace, DeclarationKind::Enum, &enums.name.name, None, None, None, signature);
            register_primitive_annotation(builder, key.clone(), &enums.annotations);
            for variant in &enums.variants {
                builder.variant_members.push((variant.name.name.clone(), key.clone()));
            }
        }
        ast::StatementNode::Imply(imply) => collect_imply(builder, namespace, imply),
        ast::StatementNode::Micro(micro) => {
            let mut references = References::default();
            collect_micro(micro, &mut references);
            let entry_point = entry_point_annotation(&micro.annotations);
            let key = builder.register(namespace, DeclarationKind::Micro, &micro.name.name, None, None, entry_point, references);
            for attribute in &micro.annotations {
                let roles = match attribute.name.name.as_str() {
                    "win64_node_utf8_input" => &mut builder.utf8_roles,
                    "array_from_elements" => &mut builder.array_construction_roles,
                    _ => continue,
                };
                let owner = match attribute.args.as_slice() {
                    [argument] if argument.key.is_none() => match &argument.value {
                        ast::TermExpression::NamePath(path) if path.parts.len() > 1 => Some(name_path_segments(path)),
                        _ => None,
                    },
                    _ => None,
                };
                roles.push((key.clone(), owner));
            }
            if micro.params.first().is_some_and(|param| param.name.name == "self") {
                builder.register_extension_function(key);
            }
        }
        ast::StatementNode::TypeAlias(alias) => {
            let mut references = References::default();
            collect_type_expression(&alias.target, &mut references);
            let link = type_target_reference(&alias.target).map(DeclarationLink::AliasTarget);
            builder.register(namespace, DeclarationKind::TypeAlias, &alias.name.name, None, link, None, references);
        }
        ast::StatementNode::TypeFunction(type_function) => {
            let mut references = References::default();
            collect_type_function(type_function, &mut references);
            builder.register(namespace, DeclarationKind::TypeFunction, &type_function.name.name, None, None, None, references);
        }
        ast::StatementNode::Statement(inner) => collect_item(builder, namespace, inner),
        ast::StatementNode::Let(let_stmt) => {
            let mut references = References::default();
            collect_let(let_stmt, &mut references);
            builder.register_module_references(namespace, references);
        }
        ast::StatementNode::ExprStmt(expr_stmt) => {
            let mut references = References::default();
            collect_term(&expr_stmt.expr, &mut references);
            builder.register_module_references(namespace, references);
        }
        _ => {}
    }
}

fn collect_members(builder: &mut FileBuilder, namespace: &[String], owner: &str, methods: &[ast::MethodDeclaration]) {
    for method in methods {
        let mut references = References::default();
        collect_method(method, &mut references);
        // 成员选择条件使用与 HIR 同一份声明侧结构：`[infix] micro \`+\`` 的条件是
        // `Operator { Infix, "+" }`，否则调用点（`a + b`）的请求永远选不中声明。
        let selector = operator_members::declared_selector(&method.name.name, &method.annotations);
        // 拥有者引用相对成员自身 namespace：聚合与该成员同文件同 namespace 时按 namespace 链命中。
        let link = Some(DeclarationLink::MemberOwner(vec![owner.to_string()]));
        // 成员与自由 `micro` 用同一条入口注解规则：声明体方法上的 `[export]` 本身就是导出根，
        // 不能在闭包收集阶段把它当成普通成员丢掉。
        let entry_point = entry_point_annotation(&method.annotations);
        builder.register_member(namespace, DeclarationKind::Method, selector, Some(owner), link, entry_point, references);
    }
}

fn collect_imply(builder: &mut FileBuilder, namespace: &[String], imply: &ast::ImplyDeclaration) {
    let mut signature = References::default();
    collect_generic_params(&imply.generics, &mut signature);
    collect_type_expression(&imply.target_type, &mut signature);
    if let Some(trait_type) = &imply.trait_type {
        collect_type_expression(trait_type, &mut signature);
    }
    for associated in &imply.associated_types {
        for bound in &associated.bounds {
            collect_type_expression(bound, &mut signature);
        }
        if let Some(default) = &associated.default {
            collect_type_expression(default, &mut signature);
        }
    }
    // impl 外壳本身是 evidence 身份：空体 impl（或 witness 全被裁掉的 impl）没有任何
    // 方法可供「聚合 + trait 双需求」提升，外壳必须独立登记，否则 HIR 里不存在该 impl。
    let shell_owner = imply_owner_name(imply);
    builder.register(
        namespace,
        DeclarationKind::Imply,
        imply_trait_name(imply).as_deref().unwrap_or_default(),
        shell_owner.as_deref(),
        type_target_reference(&imply.target_type).map(DeclarationLink::MemberOwner),
        None,
        signature.clone(),
    );
    if imply.methods.is_empty() {
        // 没有 witness 方法的 imply 只有外壳，作为文件级引用保存。
        builder.register_module_references(namespace, signature);
        return;
    }
    // witness 方法挂在被扩展聚合的**声明身份**上：拥有者是 imply 目标类型的引用路径，
    // 由索引在整个 inventory 完成后按可见性解析（可以跨依赖组），不按短名认亲。
    let owner = imply_owner_name(imply);
    let owner_reference = type_target_reference(&imply.target_type);
    for method in &imply.methods {
        // imply 的目标类型与 trait 引用附在每个 witness 方法上：需求任一 witness 都需要它们可解析。
        let mut references = signature.clone();
        collect_method(method, &mut references);
        let selector = operator_members::declared_selector(&method.name.name, &method.annotations);
        let link = owner_reference.clone().map(DeclarationLink::MemberOwner);
        // witness 方法与声明体成员共用同一条入口注解规则：`[export]`/`[main]`/`[test]`
        // 挂在 witness 上同样是入口根，闭包收集不得因外层是 `imply` 就把它降成普通 witness。
        let entry_point = entry_point_annotation(&method.annotations);
        builder.register_member(namespace, DeclarationKind::ImplyMethod, selector, owner.as_deref(), link, entry_point, references);
    }
}

/// imply 目标类型的聚合短名：`imply HashMap<K, V>` / `imply std::collection::HashMap<K, V>` → `HashMap`。
pub fn imply_owner_name(imply: &ast::ImplyDeclaration) -> Option<String> {
    type_target_reference(&imply.target_type).and_then(|segments| segments.last().cloned())
}

/// imply 实施的 trait 短名：`imply Person: Same` → `Same`；无 trait 的 impl 返回 `None`。
pub fn imply_trait_name(imply: &ast::ImplyDeclaration) -> Option<String> {
    imply.trait_type.as_ref().and_then(type_target_reference).and_then(|segments| segments.last().cloned())
}

/// 类型表达式被引用的名字路径：`Utf8Text` → `["Utf8Text"]`，`std::collection::HashMap<K, V>` → `["std","collection","HashMap"]`。
///
/// 只剥掉泛型应用取名字路径，不解释类型本身：声明身份由索引按整个 inventory 与可见性解析。
fn type_target_reference(ty: &ast::TypeExpression) -> Option<ReferencePath> {
    match ty {
        ast::TypeExpression::Namepath(path) => Some(name_path_segments(path)),
        ast::TypeExpression::Apply(apply) => type_target_reference(&apply.base),
        _ => None,
    }
}

fn collect_using(using: &ast::UsingDeclaration, references: &mut References) {
    references.imports.insert(using.path.parts.iter().map(|part| part.name.as_str()).collect::<Vec<_>>().join("::"));
    references.paths.insert(name_path_segments(&using.path));
    for import in &using.imports {
        references.paths.insert(vec![import.name.clone()]);
    }
    if let Some(alias) = &using.alias {
        references.paths.insert(vec![alias.name.clone()]);
    }
}

fn collect_signature_fields(fields: &[ast::FieldDeclaration], references: &mut References) {
    for field in fields {
        collect_type_expression(&field.typing, references);
        if let Some(default) = &field.default {
            collect_term(default, references);
        }
    }
}

/// 声明的显式入口注解：`[export]` 优先于 `[main]`，`[main]` 优先于 `[test]`；
/// 三者都只提供 seed，不改变声明身份。
fn entry_point_annotation(annotations: &[ast::Attribute]) -> Option<EntryPointKind> {
    let mut entry_point = None;
    for attribute in annotations {
        match attribute.name.name.as_str() {
            "export" => return Some(EntryPointKind::Export),
            "main" => entry_point = Some(EntryPointKind::Main),
            "test" if entry_point.is_none() => entry_point = Some(EntryPointKind::Test),
            _ => {}
        }
    }
    entry_point
}

pub fn collect_micro(micro: &ast::MicroDeclaration, references: &mut References) {
    collect_generic_params(&micro.generics, references);
    for param in &micro.params {
        if let Some(ty) = &param.ty {
            collect_type_expression(ty, references);
        }
        if let Some(default) = &param.default {
            collect_term(default, references);
        }
    }
    if let Some(return_type) = &micro.return_type {
        collect_type_expression(return_type, references);
    }
    collect_where_constraints(&micro.where_constraints, references);
    collect_block(&micro.body, references);
}

pub fn collect_method(method: &ast::MethodDeclaration, references: &mut References) {
    collect_generic_params(&method.generics, references);
    for param in &method.parameters {
        if let Some(ty) = &param.ty {
            collect_type_expression(ty, references);
        }
        if let Some(default) = &param.default {
            collect_term(default, references);
        }
    }
    if let Some(return_type) = &method.return_type {
        collect_type_expression(return_type, references);
    }
    collect_where_constraints(&method.where_constraints, references);
    if let Some(body) = &method.body {
        collect_block(body, references);
    }
}

/// 收集泛型参数的约束与默认类型引用。
fn collect_generic_params(generics: &[ast::GenericParam], references: &mut References) {
    for param in generics {
        for constraint in &param.constraints {
            collect_type_expression(constraint, references);
        }
        if let Some(default) = &param.default {
            collect_type_expression(default, references);
        }
    }
}

fn collect_type_function(type_function: &ast::TypeFunction, references: &mut References) {
    collect_generic_params(&type_function.generics, references);
    for param in &type_function.params {
        if let Some(ty) = &param.ty {
            collect_type_expression(ty, references);
        }
        if let Some(default) = &param.default {
            collect_term(default, references);
        }
    }
    if let Some(return_type) = &type_function.return_type {
        collect_type_expression(return_type, references);
    }
    collect_where_constraints(&type_function.where_constraints, references);
    collect_block(&type_function.body, references);
}

/// `where` 约束的受约束类型、trait 路径、类型实参与关联等式右侧都要进入闭包：
/// 它们会被 HIR 冻结成 trait declaration identity，缺一就会出现「trait 约束未解析」。
fn collect_where_constraints(constraints: &[ast::type_nodes::WhereConstraint], references: &mut References) {
    for constraint in constraints {
        collect_type_expression(&constraint.target, references);
        for bound in &constraint.bounds {
            collect_name_path(&bound.trait_path, references);
            for argument in &bound.type_arguments {
                collect_type_expression(argument, references);
            }
            for equation in &bound.associated_types {
                collect_type_expression(&equation.ty, references);
            }
        }
    }
}

/// `std.collection::LiteralSequence` 合同两成员的选择名上界。
///
/// 与运算符合成降低成员同一机制：闭包只做上界判定，究竟是否走该合同、走哪个 impl
/// 由 HIR 构造点按 trait 声明身份与签名形状匹配决定；本层只保证 witness 体可被提升
/// 进需求闭包。std 侧成员名若漂移，提升落空会在 HIR 构造点结构化拒绝（fail-closed）。
const LITERAL_SEQUENCE_WITH_LENGTH_MEMBER: &str = "with_length";
/// 见 [`LITERAL_SEQUENCE_WITH_LENGTH_MEMBER`]。
const LITERAL_SEQUENCE_APPEND_MEMBER: &str = "append";
/// `[T]` 类型的聚合声明名：HIR 用同一个名义名匹配数组接收者（`ValkyrieType::Array` → `Array`）。
const ARRAY_AGGREGATE_NAME: &str = "Array";

fn collect_let(let_stmt: &ast::Let, references: &mut References) {
    collect_pattern(&let_stmt.pattern, references);
    if let Some(ty) = &let_stmt.ty {
        collect_type_expression(ty, references);
        // 集合字面量的合同驱动构造：`let a: ArrayList<u32> = [0, 1, 2]` 这类
        // 「名义声明 + 数组字面量初始值」由 HIR post-binding pass 降低为
        // `with_length`/`append` 合成调用，登记两成员选择名作为提升上界。
        if type_target_reference(ty).is_some() && matches!(&let_stmt.expr, Some(ast::TermExpression::ArrayLiteral { .. })) {
            references.selectors.insert(operator_members::MemberSelector::named(LITERAL_SEQUENCE_WITH_LENGTH_MEMBER));
            references.selectors.insert(operator_members::MemberSelector::named(LITERAL_SEQUENCE_APPEND_MEMBER));
        }
    }
    if let Some(expr) = &let_stmt.expr {
        collect_term(expr, references);
    }
}

fn collect_block(block: &ast::Block, references: &mut References) {
    for statement in &block.statements {
        collect_statement(statement, references);
    }
}

fn collect_statement(statement: &ast::Statement, references: &mut References) {
    match statement {
        ast::Statement::Let(let_stmt) => collect_let(let_stmt, references),
        ast::Statement::Expression(expr_stmt) => collect_term(&expr_stmt.expr, references),
        _ => {}
    }
}

fn collect_term(term: &ast::TermExpression, references: &mut References) {
    match term {
        ast::TermExpression::ArrayLiteral { items, .. } => {
            references.has_potential_array_literal = true;
            for item in items {
                collect_term(item, references);
            }
        }
        ast::TermExpression::Unary(node) => {
            // 运算符是普通成员调用：`!a` 降低为 `a.prefix !()`，`*a` 降低为 `a.deref_read()`。
            // 成员名与 HIR lowering 共用同一份映射，闭包据此把成员选择名登记进需求。
            if matches!(node.operator, ValkyrieTokenType::Star) {
                references.selectors.insert(operator_members::deref_read_selector());
            }
            else {
                // 负整数字面量在 HIR 折叠为字面量，不产生成员调用；这里仍登记该选择条件，
                // 闭包只做上界判定：究竟走哪一个由 HIR 的降低规则决定。
                if let Some(selector) = operator_members::prefix_selector(&node.operator) {
                    references.selectors.insert(selector);
                }
            }
            collect_term(&node.base, references);
        }
        ast::TermExpression::Binary(node) => {
            collect_term(&node.lhs, references);
            collect_term(&node.rhs, references);
            match node.operator {
                // 赋值不是成员调用；对下标左值赋值降低为 `suffix [ ]=` / `suffix ⁅ ⁆=`。
                ValkyrieTokenType::Eq => match &node.lhs {
                    ast::TermExpression::Index { .. } => {
                        references.selectors.insert(operator_members::subscript_assign_selector());
                    }
                    ast::TermExpression::Offset { .. } => {
                        references.selectors.insert(operator_members::cardinal_subscript_assign_selector());
                    }
                    _ => {}
                },
                // `&&` / `||` 降低为短路控制流，不产生成员调用。
                ValkyrieTokenType::AndAnd | ValkyrieTokenType::OrOr => {}
                _ => {
                    if let Some(selector) = operator_members::infix_selector(&node.operator) {
                        references.selectors.insert(selector);
                    }
                }
            }
        }
        ast::TermExpression::Cast { expr, ty, .. } => {
            collect_term(expr, references);
            collect_type_expression(ty, references);
        }
        ast::TermExpression::Turbofish { expr, arguments, .. } => {
            collect_term(expr, references);
            for argument in arguments {
                collect_type_expression(argument, references);
            }
        }
        ast::TermExpression::ApplyCall { callee, args, .. } => {
            collect_call_target(callee, references);
            for arg in args {
                collect_term(arg, references);
            }
        }
        ast::TermExpression::DotCall { receiver, field, .. } => {
            // 把完整的 qualified path 放进 paths（与 collect_call_target 同构）；
            // receiver 本身可能是 NamePath，也可能是另一个 DotCall。
            if let Some(full_path) = extract_term_path(term) {
                references.paths.insert(full_path);
            }
            collect_term(receiver, references);
            references.selectors.insert(operator_members::MemberSelector::named(field.name.clone()));
        }
        ast::TermExpression::Index { receiver, index, .. } => {
            references.selectors.insert(operator_members::subscript_selector());
            collect_term(receiver, references);
            collect_term(index, references);
        }
        ast::TermExpression::Offset { receiver, offset, .. } => {
            references.selectors.insert(operator_members::cardinal_subscript_selector());
            collect_term(receiver, references);
            collect_term(offset, references);
        }
        ast::TermExpression::Group { expr, .. } => collect_term(expr, references),
        ast::TermExpression::Block(block) => collect_block(block, references),
        ast::TermExpression::Micro(micro) => {
            // 匿名 `micro(x: Utf8Text) -> Result<…> { … }`：参数类型与返回类型同样是
            // 声明面引用，只收 body 会把这些类型声明裁掉。
            for param in &micro.params {
                if let Some(ty) = &param.ty {
                    collect_type_expression(ty, references);
                }
                if let Some(default) = &param.default {
                    collect_term(default, references);
                }
            }
            if let Some(return_type) = &micro.return_type {
                collect_type_expression(return_type, references);
            }
            collect_block(&micro.body, references);
        }
        ast::TermExpression::Object { callee, fields, .. } => {
            if let Some(callee) = callee {
                collect_term(callee, references);
            }
            for (_, value) in fields {
                if let Some(value) = value {
                    collect_term(value, references);
                }
            }
        }
        ast::TermExpression::AnonymousClass(node) => collect_anonymous_aggregate(&node.generics, &node.parents, &node.body, references),
        ast::TermExpression::AnonymousStructure(node) => collect_anonymous_aggregate(&node.generics, &node.parents, &node.body, references),
        ast::TermExpression::If { pattern, condition, then_branch, else_branch, .. } => {
            // `if let Some(x) = …` 的模式名（`Some`）是类型/类引用，漏收会让依赖组里
            // 该变体声明被裁掉，HIR 绑定期成为未知类型。
            if let Some(pattern) = pattern {
                collect_pattern(pattern, references);
            }
            collect_term(condition, references);
            collect_block(then_branch, references);
            if let Some(else_branch) = else_branch {
                collect_block(else_branch, references);
            }
        }
        ast::TermExpression::Match { scrutinee, arms, .. } => {
            collect_term(scrutinee, references);
            for arm in arms {
                collect_pattern(&arm.pattern, references);
                if let Some(guard) = &arm.guard {
                    collect_term(guard, references);
                }
                collect_term(&arm.body, references);
            }
        }
        ast::TermExpression::NamePath(path) => collect_name_path(path, references),
        ast::TermExpression::QuoteLiteral(literal) => collect_quote_literal(literal, references),
        ast::TermExpression::Return(node) => {
            if let Some(expr) = &node.base {
                collect_term(expr, references);
            }
        }
        ast::TermExpression::Break(node) => {
            if let Some(expr) = &node.base {
                collect_term(expr, references);
            }
        }
        ast::TermExpression::Continue(_) => {}
        ast::TermExpression::Raise(node) => {
            if let Some(expr) = &node.base {
                collect_term(expr, references);
            }
        }
        ast::TermExpression::Resume(node) => {
            if let Some(expr) = &node.base {
                collect_term(expr, references);
            }
        }
        ast::TermExpression::Loop { pattern, condition, body, .. } => {
            if let Some(pattern) = pattern {
                collect_pattern(pattern, references);
                // for-in 在 HIR 下降期脱糖为迭代协议成员调用（`into_iterator`/`has_next`/`next`/`unwrap`），
                // 这些成员名不出现在源码里；闭包必须按同一份协议选择名提升对应 witness，
                // 否则脱糖后的调用点没有声明可解析。
                for selector in operator_members::for_in_protocol_selectors() {
                    references.selectors.insert(selector);
                }
            }
            if let Some(condition) = condition {
                collect_term(condition, references);
            }
            collect_block(body, references);
        }
        ast::TermExpression::TryPropagate { expr, .. } => {
            collect_term(expr, references);
        }
        ast::TermExpression::TupleLiteral { items, .. } => {
            for item in items {
                collect_term(item, references);
            }
        }
        ast::TermExpression::Yield { expr, .. } => {
            if let Some(expr) = expr {
                collect_term(expr, references);
            }
        }
        ast::TermExpression::Catch { expr, arms, .. } => {
            collect_term(expr, references);
            for arm in arms {
                collect_pattern(&arm.pattern, references);
                if let Some(guard) = &arm.guard {
                    collect_term(guard, references);
                }
                collect_term(&arm.body, references);
            }
        }
        ast::TermExpression::With { base, updates, .. } => {
            collect_term(base, references);
            for (_, value) in updates {
                collect_term(value, references);
            }
        }
        ast::TermExpression::SuperCall { args, .. } => {
            for arg in args {
                collect_term(arg, references);
            }
        }
        ast::TermExpression::Deref { receiver, .. } => {
            collect_term(receiver, references);
        }
        _ => {}
    }
}

/// 匿名 `class { … }` / `structure { … }` 字面量的引用收集。
///
/// 这些是表达式而非顶层声明，没有独立声明身份，其字段（含默认值）、方法体、父类型、
/// 关联类型与泛型约束全部折进所属声明的需求闭包；否则内联方法体里的调用与字段类型
/// 会被裁掉，HIR 构造时成为未知引用。
fn collect_anonymous_aggregate(generics: &[ast::GenericParam], parents: &[ast::Parent], body: &ast::StructureBody, references: &mut References) {
    collect_generic_params(generics, references);
    collect_signature_fields(&body.fields, references);
    for associated in &body.associated_types {
        for bound in &associated.bounds {
            collect_type_expression(bound, references);
        }
        if let Some(default) = &associated.default {
            collect_type_expression(default, references);
        }
    }
    for parent in parents {
        collect_name_path(&parent.name, references);
    }
    for method in &body.methods {
        collect_method(method, references);
    }
}

/// 收集模式中的名字引用（变体构造器、类名、嵌套字段模式）。
fn collect_pattern(pattern: &ast::Pattern, references: &mut References) {
    match pattern {
        ast::Pattern::Type(t) => {
            let segments = name_path_segments(&t.name);
            if !segments.is_empty() {
                references.paths.insert(segments);
            }
        }
        ast::Pattern::Class(c) => {
            let segments = name_path_segments(&c.name);
            if !segments.is_empty() {
                references.paths.insert(segments);
            }
            for (_, sub) in &c.fields {
                if let Some(sub) = sub {
                    collect_pattern(sub, references);
                }
            }
        }
        ast::Pattern::Array(a) => {
            for sub in &a.prefix {
                collect_pattern(sub, references);
            }
            if let Some(rest) = &a.rest {
                collect_pattern(rest, references);
            }
            for sub in &a.suffix {
                collect_pattern(sub, references);
            }
        }
        ast::Pattern::Alternative(a) => {
            for sub in &a.patterns {
                collect_pattern(sub, references);
            }
        }
        _ => {}
    }
}

/// 普通引号捕获的插值需求。
///
/// 插值在 HIR 下降期脱糖为普通调用树——每个插值段是 `<expr>.display()`，非空段之间用
/// `infix ++` 左结合连接（[`crate::compiler::hir::lowering::interpolation`]）。这些选择名
/// 不出现在源码里，闭包必须按同一合同登记为需求上界，否则脱糖后的调用点在依赖组里
/// 找不到 formatter 与文本连接声明。`r` 内容不插值、`b` 是字节字面量；模板语法错误
/// 由 HIR 结构化报错，此处不重复诊断。
fn collect_quote_literal(literal: &ast::QuoteLiteral, references: &mut References) {
    // A quote can still settle to a character instead of text. The target
    // uses actual MIR demand; the declaration closure is an upper bound.
    references.has_potential_text_literal |= literal.prefix.as_ref().is_none_or(|prefix| prefix.name == "r");
    if literal.prefix.is_some() || !literal.content.contains('{') {
        return;
    }
    let Ok(segments) = crate::compiler::syntax::surface::parse_quote_template(&literal.content, literal.content_span.start)
    else {
        return;
    };
    let mut produced_segments = 0usize;
    let mut has_interpolation = false;
    for segment in &segments {
        match segment {
            ast::StringSegment::Text(text) => {
                // HIR 脱糖跳过空文本段，需求上界与产物段数保持同一口径。
                if !text.content.is_empty() {
                    produced_segments += 1;
                }
            }
            ast::StringSegment::Interpolation(interpolation) => {
                has_interpolation = true;
                produced_segments += 1;
                references.selectors.insert(operator_members::interpolation_display_selector());
                // 插值表达式本身是普通表达式：它的调用与选择名同样进入需求。
                collect_term(&interpolation.expr, references);
            }
        }
    }
    // 单段直接返回该段；只有多段才产生 `infix ++` 连接调用。
    if has_interpolation && produced_segments > 1 {
        references.selectors.insert(operator_members::interpolation_concat_selector());
    }
}

/// 从一个 term 节点里提取完整的 qualified path 段。
///
/// `a.b.c()` 这种全限定调用的 callee 是 `DotCall(DotCall(NamePath("a"), "b"), "c")`；
/// 把它拉平成 `["a", "b", "c"]` 放进 references.paths，demand 图才能沿完整路径
/// 命中目标函数声明。没有这条路径，只有 `["a","b"]`（NamePath receiver）进 paths、
/// `"c"` 进 selectors，resolve 永远命不中被限定的自由函数。
fn extract_term_path(term: &ast::TermExpression) -> Option<Vec<String>> {
    match term {
        ast::TermExpression::NamePath(path) => Some(name_path_segments(path)),
        ast::TermExpression::DotCall { receiver, field, .. } => {
            let mut prefix = extract_term_path(receiver)?;
            prefix.push(field.name.clone());
            Some(prefix)
        }
        _ => None,
    }
}

fn collect_call_target(callee: &ast::TermExpression, references: &mut References) {
    match callee {
        ast::TermExpression::NamePath(path) => {
            let segments = name_path_segments(path);
            references.calls.insert(segments.clone());
            collect_name_path(path, references);
        }
        ast::TermExpression::DotCall { receiver, field, .. } => {
            // 先把完整的 qualified path 放进 paths（demand 图沿它解析），
            // 再保留 receiver 的收集（类型引用、副作用等）和 field 的 selector。
            if let Some(full_path) = extract_term_path(callee) {
                references.calls.insert(full_path.clone());
                references.paths.insert(full_path);
            }
            collect_term(receiver, references);
            references.selectors.insert(operator_members::MemberSelector::named(field.name.clone()));
        }
        _ => collect_term(callee, references),
    }
}

fn collect_type_expression(ty: &ast::TypeExpression, references: &mut References) {
    match ty {
        ast::TypeExpression::Binary(node) => {
            collect_type_expression(&node.lhs, references);
            collect_type_expression(&node.rhs, references);
        }
        // `[T]` / `[T; n]` 是 `Array<T>` 的语言写法（`ValkyrieType::Array` / `FixedArray`）。
        // 数组类型的运算符成员（`suffix [ ]` / `suffix ⁅ ⁆` 等）由 `Array` 聚合声明，
        // 因此类型位置必须引用该聚合，否则成员提升失去拥有者，下标调用在 HIR 无法解析。
        ast::TypeExpression::Unary(node) => {
            if matches!(node.operator, ValkyrieTokenType::BracketL) {
                references.paths.insert(vec![ARRAY_AGGREGATE_NAME.to_string()]);
            }
            collect_type_expression(&node.base, references);
        }
        ast::TypeExpression::Generic(generic) => {
            references.paths.insert(vec![generic.name.name.clone()]);
        }
        ast::TypeExpression::Tuple(tuple) => {
            for element in &tuple.elements {
                collect_type_expression(&element.ty, references);
            }
        }
        ast::TypeExpression::Function(function) => {
            for param in &function.params {
                collect_type_expression(param, references);
            }
            collect_type_expression(function.return_type.as_ref(), references);
        }
        ast::TypeExpression::Optional(optional) => collect_type_expression(optional.inner.as_ref(), references),
        ast::TypeExpression::AssociatedType(associated) => {
            references.paths.insert(vec![associated.base.name.clone()]);
            references.paths.insert(vec![associated.name.name.clone()]);
        }
        ast::TypeExpression::QualifiedAssociatedType(qualified) => {
            collect_type_expression(qualified.ty.as_ref(), references);
            collect_name_path(&qualified.trait_path, references);
            references.paths.insert(vec![qualified.name.name.clone()]);
        }
        ast::TypeExpression::Namepath(path) => collect_name_path(path, references),
        ast::TypeExpression::Apply(apply) => {
            collect_type_expression(&apply.base, references);
            for argument in &apply.arguments {
                collect_type_expression(argument, references);
            }
        }
    }
}

fn collect_name_path(path: &ast::NamePath, references: &mut References) {
    let segments = name_path_segments(path);
    if segments.is_empty() {
        return;
    }
    // 源码提到的每个名字都登记为引用：名字事实只有一份，就是声明索引。
    // `usize` / `utf8` 等标量类型同样由源码声明（`structure usize` / `type utf8`），
    // 不是「无声明内建」，因此不存在按名字表跳过的分支；未命中的引用自然解析为空。
    references.paths.insert(segments);
}
