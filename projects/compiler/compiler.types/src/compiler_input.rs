//! Compiler 输入与声明索引的中立数据结构。
//!
//! 本模块承载装配层与编译阶段之间的**数据传输合同**：
//! 只拥有结构体形状与纯函数辅助方法，不拥有验证或语义选择逻辑。
//!
//! **生产权声明**：
//! - `CompilerSourceGroup` 的分配（dependency_key）、依赖拓扑排序、入口组身份由装配层生产；
//! - `DeclarationKey` / `DeclarationKind` / `DeclarationIndexEntry` 由提供声明清单的 crate 在其 inventory 索引阶段生产；
//! - 结构化验证与错误返回（例如依赖拓扑校验、入口组存在校验、generated 组 producer 非空校验）由注入这些输入的
//!   装配层负责，本模块不返回任何语言特化错误类型。

use std::collections::BTreeSet;

// ---------------------------------------------------------------------------
// Compiler 输入结构
// ---------------------------------------------------------------------------

/// 一个具有独立 source span 边界的源文件。
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CompilerSourceFile {
    /// 仓相对或逻辑文件身份，仅用于诊断与证据。
    pub path: String,
    /// 文件原文。
    pub source: String,
}

/// 装配层交给 Compiler 的有序源码语义组。
///
/// 入口身份是显式事实，不由依赖顺序或「最后一组」推断：只有 `is_entry` 组
/// 能让其 `[export]` / `[main]` / `[test]` 声明成为闭包 seed。依赖组即使位于末尾也
/// 不产生入口，缺少入口声明的入口组必须由 frontend 结构化失败。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CompilerSourceGroup {
    /// 装配层分配的稳定依赖身份。
    pub dependency_key: String,
    /// 诊断和模块身份使用的名称。
    pub name: String,
    /// 生产源码闭包中的独立文件；每个文件必须单独经过 parser。
    pub sources: Vec<CompilerSourceFile>,
    /// 静态链接交付源（`.s`/`.S`）；由平台归档与目标装配消费，不属于 parser 输入。
    #[cfg_attr(feature = "serde", serde(default))]
    pub link_sources: Vec<CompilerSourceFile>,
    /// 只允许引用已完成链接的直接依赖身份。
    pub direct_dependencies: Vec<String>,
    /// 是否为显式入口组；入口组的闭包 seed 只来自组内 `[export]` / `[main]` / `[test]`。
    pub is_entry: bool,
}

impl CompilerSourceGroup {
    /// 测试与单文件夹具用的最小源码组；默认不是入口组。
    pub fn single_source(dependency_key: &str, name: &str, source: &str) -> Self {
        Self::from_source_files(dependency_key, name, vec![CompilerSourceFile { path: format!("{name}.v"), source: source.into() }], Vec::new())
    }

    /// 多文件输入组；语义选择由 Compiler 生产，调用方不得注入裁剪或摘要。
    pub fn from_source_files(dependency_key: &str, name: &str, sources: Vec<CompilerSourceFile>, direct_dependencies: Vec<String>) -> Self {
        Self { dependency_key: dependency_key.into(), name: name.into(), sources, link_sources: Vec::new(), direct_dependencies, is_entry: false }
    }

    /// 覆盖直接依赖身份集合：仅供依赖顺序已固定的源码组夹具使用。
    #[doc(hidden)]
    pub fn with_direct_dependencies(mut self, direct_dependencies: Vec<String>) -> Self {
        self.direct_dependencies = direct_dependencies;
        self
    }

    /// 显式标记本组为入口组；只有入口组的 `[export]` / `[main]` / `[test]` 能产生闭包 seed。
    pub fn as_entry(mut self) -> Self {
        self.is_entry = true;
        self
    }
}

/// 由独立生产者生成、并作为正式 Compiler 输入的源码组。
///
/// 生成源码不是应用源码组的一部分：它拥有独立 producer 身份、源码身份与摘要，
/// 必须显式标记入口，并且只能追加在应用组之后。装配层不得把生成文本拼进应用组。
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct GeneratedSourceGroup {
    /// 生成器稳定身份（例：`example-generator.wasm`）；空身份表示来源不可证明。
    pub producer: String,
    /// 生成源码组；必须显式标记入口。
    pub group: CompilerSourceGroup,
}

/// Compiler 的完整有序输入：应用源码组与独立生成源码组。
///
/// 生成组由 [`CompilerSourceInput::compose_groups`] 合成到唯一源码闭包，禁止调用方
/// 只提交应用组而静默丢弃生成源码；没有生成输入的调用方必须显式使用 [`Self::application`]。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CompilerSourceInput {
    /// 按依赖顺序排列的应用源码组。
    pub groups: Vec<CompilerSourceGroup>,
    /// 独立生产者生成、追加在应用组之后的入口源码组。
    pub generated: Vec<GeneratedSourceGroup>,
}

impl CompilerSourceInput {
    /// 只含应用源码的输入（无生成源码）。
    pub fn application(groups: Vec<CompilerSourceGroup>) -> Self {
        Self { groups, generated: Vec::new() }
    }

    /// 把生成组追加到应用组之后，返回唯一有序源码闭包。
    ///
    /// 本方法是纯组合逻辑，不返回语言特化错误类型。调用方应在
    /// 进入 Compiler 之前完成 producer 非空、入口身份、依赖拓扑等验证。
    pub fn compose_groups(&self) -> Vec<CompilerSourceGroup> {
        let mut composed = self.groups.clone();
        for generated in &self.generated {
            composed.push(generated.group.clone());
        }
        composed
    }
}

// ---------------------------------------------------------------------------
// Declaration 索引结构（装配层与声明清单提供方之间的中立数据传输合同）
// ---------------------------------------------------------------------------

/// 预 HIR 声明种类；与后续 `ItemId` 分配一一对应，不依赖短名认亲。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum DeclarationKind {
    /// 函数（`micro`）声明。
    Micro,
    /// 结构体声明。
    Structure,
    /// 类声明。
    Class,
    /// trait 声明。
    Trait,
    /// enum 声明。
    Enum,
    /// unite 声明。
    Union,
    /// flags 声明。
    Flags,
    /// 类型别名声明。
    TypeAlias,
    /// 类型函数声明。
    TypeFunction,
    /// 成员方法声明。
    Method,
    /// trait 实现方法声明。
    ImplyMethod,
    /// trait 实现外壳：承载「目标聚合实施该 trait」的 evidence 身份，无方法体的空 impl 也有此身份。
    Imply,
}

impl DeclarationKind {
    /// 返回声明种类的稳定标识字符串。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Micro => "micro",
            Self::Structure => "structure",
            Self::Class => "class",
            Self::Trait => "trait",
            Self::Enum => "enum",
            Self::Union => "union",
            Self::Flags => "flags",
            Self::TypeAlias => "type_alias",
            Self::TypeFunction => "type_function",
            Self::Method => "method",
            Self::ImplyMethod => "imply_method",
            Self::Imply => "imply",
        }
    }

    /// 是否携带需要 lowering 的函数体。
    pub fn is_body_bearing(self) -> bool {
        matches!(self, Self::Micro | Self::TypeFunction | Self::Method | Self::ImplyMethod)
    }

    /// 是否为成员声明：成员身份只能由「拥有者聚合身份 + 选择名」产生，不进入短名索引。
    pub fn is_member(self) -> bool {
        matches!(self, Self::Method | Self::ImplyMethod | Self::Imply)
    }
}

/// 显式入口注解身份：入口组 seed 的唯一事实来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum EntryPointKind {
    /// `[export]`：产物导出入口。
    Export,
    /// `[main]`：程序入口。
    Main,
    /// `[test]`：测试入口；测试语义组内每个测试声明都是独立 run contract 的身份来源。
    Test,
}

/// 名字引用路径（`std::collection::hash_utf8` → `["std","collection","hash_utf8"]`）。
pub type ReferencePath = Vec<String>;

/// 运算符成员的语法形式。
///
/// `Prefix` / `Infix` / `Suffix` 区分同一词素的不同声明（`prefix \`-\`` 与 `infix \`-\``）；
/// `DerefRead` 是解引用读取糖（`*receiver`）的选择条件，与固定前后缀一样只是成员选择事实，
/// 不是独立语义类别，也不产生贯穿 HIR/MIR/LIR 的运算符身份。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum OperatorFixity {
    Prefix,
    Infix,
    Suffix,
    DerefRead,
}

/// 源码反引号标识符（`` `-` ``）与裸词素（`-`）在成员匹配上等价：反引号只是词素转义形状，
/// 不是名字的一部分。空反引号保持原样（不会命中任何声明）。
fn unquote_lexeme(name: &str) -> &str {
    name.strip_prefix('`').and_then(|rest| rest.strip_suffix('`')).filter(|inner| !inner.is_empty()).unwrap_or(name)
}

impl OperatorFixity {
    /// 拼接成员名所用的固定关键字；只服务文本物化边界与诊断显示。
    pub fn keyword(self) -> &'static str {
        match self {
            Self::Prefix => "prefix",
            Self::Infix => "infix",
            Self::Suffix => "suffix",
            Self::DerefRead => "deref_read",
        }
    }
}

/// 成员选择条件：声明侧与调用侧共用的结构化事实。
///
/// - `Named`：普通成员名（`push`、`display` 等）。
/// - `Operator`：运算符成员（fixity + 原始词素），如 `infix` + `-`、`suffix` + `[ ]`。
///
/// 语义比较、闭包提升与绑定只走结构字段或 [`Self::selects`]；拼接文本只在
/// [`Self::canonical_member_name`] 这一处物化，供 HIR 成员名、发射期绑定与诊断显示使用。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum MemberSelector {
    Named(String),
    Operator { fixity: OperatorFixity, lexeme: String },
}

impl Default for MemberSelector {
    fn default() -> Self {
        Self::Named(String::new())
    }
}

impl MemberSelector {
    pub fn named(name: impl Into<String>) -> Self {
        Self::Named(name.into())
    }

    pub fn operator(fixity: OperatorFixity, lexeme: impl Into<String>) -> Self {
        Self::Operator { fixity, lexeme: lexeme.into() }
    }

    pub fn is_operator(&self) -> bool {
        matches!(self, Self::Operator { .. })
    }

    pub fn fixity(&self) -> Option<OperatorFixity> {
        match self {
            Self::Operator { fixity, .. } => Some(*fixity),
            Self::Named(_) => None,
        }
    }

    /// 用户实际写出的词素：普通名或运算符词素（`-`、`[ ]`、`++` 等）。
    pub fn lexeme(&self) -> &str {
        match self {
            Self::Named(name) | Self::Operator { lexeme: name, .. } => name,
        }
    }

    /// 唯一文本物化点：`{fixity} {lexeme}` 成员名（`deref_read` 不带后缀）。
    pub fn canonical_member_name(&self) -> String {
        match self {
            Self::Named(name) => name.clone(),
            Self::Operator { fixity: OperatorFixity::DerefRead, .. } => "deref_read".to_string(),
            Self::Operator { fixity, lexeme } => format!("{} {}", fixity.keyword(), lexeme),
        }
    }

    /// Key used when a named call selects a declaration, including raw spelling normalization.
    pub fn named_selection_key(&self) -> &str {
        match self {
            Self::Named(name) => unquote_lexeme(name),
            Self::Operator { fixity: OperatorFixity::DerefRead, .. } => "deref_read",
            Self::Operator { lexeme, .. } => lexeme,
        }
    }

    /// 调用点请求（`self`）是否选中该声明选择条件（`declaration`）。
    ///
    /// - 普通名请求只命中同名普通成员，或词素相同的运算符成员（显式 ``a.`-(…)`` 调用按词素
    ///   指向运算符声明，再由重载决议按实参形状区分前后缀）。
    /// - 运算符请求只命中同 fixity 同词素的运算符成员，不回落到普通成员。
    pub fn selects(&self, declaration: &Self) -> bool {
        match (self, declaration) {
            (Self::Named(_), declaration) => self.named_selection_key() == declaration.named_selection_key(),
            (Self::Operator { fixity: left, lexeme: left_lexeme }, Self::Operator { fixity: right, lexeme: right_lexeme }) => {
                left == right && left_lexeme == right_lexeme
            }
            (Self::Operator { .. }, Self::Named(_)) => false,
        }
    }
}

/// 预 HIR 声明身份：依赖组 + 源文件 + namespace + 种类 + 拥有者；成员声明另带结构化选择条件。
///
/// 身份比较、哈希与排序由 [`Self::identity_view`] 决定：成员声明（`member_selector` 为
/// `Some`）以 `member_selector` 结构字段区分，`name` 不参与；自由声明（`member_selector`
/// 为 `None`）以声明的 `name` 区分。这样规范成员名串不再承担成员身份的相等判断，物化后的
/// 显示名变化不会改变成员集合、保留判定或缓存命中。`name` 始终保留，仅作普通名字查找与诊断显示。
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DeclarationKey {
    /// 装配层分配的依赖组身份。
    pub dependency_key: String,
    /// 仓相对源码路径。
    pub source_path: String,
    /// 声明所在 namespace 段；`namespace a::b;` → `["a","b"]`，无 namespace → 空。
    pub namespace: Vec<String>,
    /// 顶层声明种类。
    pub kind: DeclarationKind,
    /// 成员方法所属的结构/类/trait 名；自由声明为 `None`。
    pub owner: Option<String>,
    /// 声明短名（仅用于普通名字查找与诊断显示，成员声明不参与身份比较）。
    pub name: String,
    /// 成员声明的结构化选择条件；普通名字声明为 `None`。
    /// 成员身份匹配、需求裁剪与索引必须比较该字段，不得比较物化后的 `name` 文本。
    pub member_selector: Option<MemberSelector>,
}

impl DeclarationKey {
    /// 身份视图：成员声明忽略 `name`、以选择条件区分；自由声明以 `name` 区分。
    fn identity_view(
        &self,
    ) -> (&str, &str, &[String], &DeclarationKind, Option<&str>, &str, Option<&MemberSelector>) {
        let name_key = if self.member_selector.is_some() { "" } else { self.name.as_str() };
        (
            self.dependency_key.as_str(),
            self.source_path.as_str(),
            self.namespace.as_slice(),
            &self.kind,
            self.owner.as_deref(),
            name_key,
            self.member_selector.as_ref(),
        )
    }

    /// 稳定编码身份；只用于审核与诊断，身份匹配必须使用结构字段。
    pub fn encoded(&self) -> String {
        format!(
            "{}::{}::{}::{}::{}::{}",
            self.dependency_key,
            self.source_path,
            self.kind.as_str(),
            self.namespace.join("::"),
            self.owner.as_deref().unwrap_or(""),
            self.name
        )
    }
}

impl PartialEq for DeclarationKey {
    fn eq(&self, other: &Self) -> bool {
        self.identity_view() == other.identity_view()
    }
}

impl Eq for DeclarationKey {}

impl PartialOrd for DeclarationKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for DeclarationKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.identity_view().cmp(&other.identity_view())
    }
}

impl std::hash::Hash for DeclarationKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.identity_view().hash(state);
    }
}

#[cfg(test)]
mod declaration_key_identity_tests {
    use super::*;

    fn base(kind: DeclarationKind, name: &str, member_selector: Option<MemberSelector>) -> DeclarationKey {
        DeclarationKey {
            dependency_key: "dep".to_string(),
            source_path: "a.v".to_string(),
            namespace: vec!["n".to_string()],
            kind,
            owner: Some("Box".to_string()),
            name: name.to_string(),
            member_selector,
        }
    }

    #[test]
    fn member_identity_ignores_canonical_name_text() {
        // 成员声明以结构化选择条件区分，物化的规范成员名串不参与身份。
        let selector = MemberSelector::operator(OperatorFixity::Infix, "+");
        let mut a = base(DeclarationKind::Method, "binary +", Some(selector.clone()));
        let b = base(DeclarationKind::Method, "SPOOFED-name", Some(selector.clone()));
        assert_eq!(a, b, "同一选择条件应视为同一成员身份");

        // 若集合以名字区分，这里插入后改名将丢失；结构身份下改回名仍命中。
        let mut set: std::collections::BTreeSet<DeclarationKey> = Default::default();
        set.insert(b.clone());
        a.name = "anything-else".to_string();
        assert!(set.contains(&a), "保留集合判定不得依赖规范成员名串");

        let mut map: std::collections::HashMap<DeclarationKey, u8> = Default::default();
        map.insert(b.clone(), 7);
        assert_eq!(map.get(&a), Some(&7), "哈希同样不得依赖成员名文本");
    }

    #[test]
    fn distinct_member_selectors_remain_distinct() {
        let add = base(DeclarationKind::Method, "infix +", Some(MemberSelector::operator(OperatorFixity::Infix, "+")));
        let sub = base(DeclarationKind::Method, "infix -", Some(MemberSelector::operator(OperatorFixity::Infix, "-")));
        assert_ne!(add, sub);
    }

    #[test]
    fn free_declaration_identity_still_uses_name() {
        let mut foo = base(DeclarationKind::Micro, "foo", None);
        foo.owner = None;
        let mut bar = base(DeclarationKind::Micro, "bar", None);
        bar.owner = None;
        assert_ne!(foo, bar, "自由声明仍以名字区分");
        let mut bar2 = bar.clone();
        bar2.name = "bar-renamed".to_string();
        assert_ne!(bar, bar2, "自由声明改名视为不同身份");
    }
}

/// 声明的结构关联：一个声明在解析后还应指向哪个**声明身份**。
///
/// 成员身份只能由「拥有者聚合身份 + 选择名」产生，类型别名不是独立名义聚合，
/// 因此二者都必须先解析出被指向的声明身份，而不是按名字直接连接。
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum DeclarationLink {
    /// 成员声明指向其拥有者聚合的引用路径（`imply i64: Hash` → `["i64"]`）。
    MemberOwner(ReferencePath),
    /// 类型别名指向其目标聚合的引用路径（`type utf8 = Utf8Text` → `["Utf8Text"]`）。
    AliasTarget(ReferencePath),
}

/// 单条声明索引：不降低函数体，只记录该声明签名与函数体引用的名字路径。
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DeclarationIndexEntry {
    /// 稳定声明身份。
    pub key: DeclarationKey,
    /// 结构关联引用：成员声明指向其拥有者聚合，类型别名指向其目标聚合；自由声明为 `None`。
    ///
    /// 关联必须在整个 inventory 索引完成后按**声明身份**解析，不能按「拥有者短名 + namespace」
    /// 直接连接：成员与其拥有者可以在不同依赖组（`imply i64: Hash` 在 std，`structure i64` 在 core）。
    pub link: Option<DeclarationLink>,
    /// 显式入口身份（`[export]` / `[main]`）；只有它能让入口组产生 seed。
    pub entry_point: Option<EntryPointKind>,
    /// 该声明签名与函数体内出现的名字路径（未解析）。
    pub references: BTreeSet<ReferencePath>,
    /// 该声明签名与函数体内出现的**成员选择条件**（`x.get(…)`、`a + b`、`a[i]`）。
    ///
    /// 选择条件不是自由名引用：它只能与拥有聚合的声明身份结合参与成员提升，
    /// 不进入声明解析，否则同名自由函数会被误拉进闭包。
    pub selectors: BTreeSet<MemberSelector>,
    /// 成员声明自身的选择条件；自由声明为 `None`。
    ///
    /// 运算符声明由源码注解与词素结构化产生（不是从 `key.name` 反解析），
    /// 闭包提升按「调用点请求 `selects` 声明条件」判定，不比较拼接文本。
    #[cfg_attr(feature = "serde", serde(default))]
    pub member_selector: Option<MemberSelector>,
    /// 文件级 `using` 路径；当前解析器不消费 import，这里只保留为诊断与后续绑定输入。
    pub import_paths: BTreeSet<String>,
}
