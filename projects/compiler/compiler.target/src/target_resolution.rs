//! 作者面目标请求的统一解析服务。
//!
//! 作者写的 `native` / `node` / `python` 是**占位符**，不是平台身份。本模块在建立
//! 编译计划时把它们展开为三个相互独立的事实，并在布局、ABI、LIR、链接与缓存身份
//! 冻结之前完成：
//!
//! - 原始请求（[`TargetRequest`]）；
//! - 具体机器平台身份（[`CanonicalTarget`]，arch / vendor / specification / ABI）；
//! - 产物与宿主合同（[`ArtifactContract`]）。
//!
//! 宿主导出命名策略（[`HostExportNaming`]）也是宿主合同的一部分：语言 lane 只
//! 提交源码名与注解事实，公开名投影与碰撞拒绝统一在这里完成，产物与清单共享
//! 同一份最终导出表。
//!
//! 解析只在这里发生。parser、Legion、LegendVM、emitter 与打包器都必须消费同一份
//! 冻结结果；无法识别的架构或 OS 明确失败，不得回退到「最常见的平台」。生成后的
//! 机器码不再临时决定自己采用哪种 ABI。

use std::{
    collections::BTreeMap,
    fmt::{Display, Formatter},
    process::Command,
};

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

use crate::abstractions::{CanonicalAbi, CanonicalArch, CanonicalSpecification, CanonicalTarget, CanonicalTargetParseError, CanonicalVendor};

/// 目标解析错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetResolutionError {
    message: String,
}

impl TargetResolutionError {
    /// 构造解析错误。
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }

    /// 错误文本。
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl Display for TargetResolutionError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        Display::fmt(&self.message, f)
    }
}

impl std::error::Error for TargetResolutionError {}

impl From<CanonicalTargetParseError> for TargetResolutionError {
    fn from(error: CanonicalTargetParseError) -> Self {
        Self::new(error.to_string())
    }
}

/// 作者面目标请求。
///
/// 别名是占位符，必须由 [`TargetResolver`] 展开；`Platform` 是作者直接写出的三元组
/// 或四元组，本身已经是平台身份。
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetRequest {
    /// `native`：宿主平台 + 普通原生产物（可执行文件或共享库由构建声明选择）。
    Native,
    /// `node`：宿主平台 + Node-API 扩展合同。
    Node,
    /// `python`：宿主平台 + CPython 扩展合同。
    Python,
    /// 显式平台身份（三元组 / 四元组）。
    Platform(CanonicalTarget),
}

impl TargetRequest {
    /// 解析作者面目标请求。
    ///
    /// `node` / `python` 在这里被识别为宿主合同占位符，不会再被
    /// [`CanonicalTarget::parse`] 解释成 Wasm 目标。
    pub fn parse(value: &str) -> Result<Self, TargetResolutionError> {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return Err(TargetResolutionError::new("目标请求不能为空"));
        }
        match trimmed.to_ascii_lowercase().as_str() {
            "native" => Ok(Self::Native),
            "node" => Ok(Self::Node),
            "python" => Ok(Self::Python),
            _ => CanonicalTarget::parse(trimmed).map(Self::Platform).map_err(TargetResolutionError::from),
        }
    }

    /// 是否为需要展开的占位符。
    pub fn is_placeholder(self) -> bool {
        !matches!(self, Self::Platform(_))
    }
}

impl Display for TargetRequest {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Native => f.write_str("native"),
            Self::Node => f.write_str("node"),
            Self::Python => f.write_str("python"),
            Self::Platform(target) => Display::fmt(target, f),
        }
    }
}

/// CPython 扩展的宿主配置。
///
/// 扩展后缀与导入库取决于将要装载产物的解释器，不能只凭 OS 拼出来；缺失时由需要
/// 它们的阶段明确失败，而不是猜一个默认值。
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CpythonHostConfig {
    /// 扩展模块后缀，例如 `.pyd` / `.so`。
    pub module_suffix: Option<String>,
    /// Windows 上 CPython 扩展链接的导入库名（含版本）。
    pub import_library: Option<String>,
    /// 工程名归一化后的 Python 导入模块名（例如 `leetcode_multiply_strings`）。
    ///
    /// 这是 CPython 目标计划冻结的唯一事实：构建计划在解析目标后按工程名冻结
    /// 一次（[`ResolvedTarget::freeze_cpython_module_name`]），lowering、清单
    /// 写出与宿主 `import` 共同消费，禁止任何消费端重新归一化。
    pub module_name: Option<String>,
}

/// 把工程名归一化为合法的 CPython 模块名（唯一命名规则实现）。
///
/// 工程名保留仓库/题库身份（例如 `leetcode-multiply-strings`），模块名必须是
/// 合法 Python/C 标识符（例如 `leetcode_multiply_strings`）。归一化确定性：
/// 非 `[A-Za-z0-9_]` 字符替换为 `_`，首字符为数字时前置 `_`，结果为空则拒绝。
/// 规则只在这里定义；冻结发生在构建计划，消费发生在 lowering / 清单 / 宿主 import。
pub fn cpython_module_name(project_name: &str) -> Result<String, TargetResolutionError> {
    let mut name: String = project_name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' }).collect();
    if name.is_empty() {
        return Err(TargetResolutionError::new(format!("CPython 扩展模块名不能为空（工程名 `{project_name}` 归一化后为空）")));
    }
    if name.as_bytes()[0].is_ascii_digit() {
        name.insert(0, '_');
    }
    Ok(name)
}

/// 产物与宿主合同。
///
/// 它只描述产物形态与宿主边界，不重复平台身份；二者必须同时保留。
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtifactContract {
    /// 平台 lane 自身产物（Wasm / CLR / JVM / OVM），没有原生宿主包装。
    Platform,
    /// 普通原生产物：可执行文件或共享库，由构建声明选择。
    Native,
    /// Node-API 扩展（`.node`）。
    NodeApi,
    /// CPython 扩展（`.pyd` / `.so`）。
    Cpython(CpythonHostConfig),
}

impl ArtifactContract {
    /// 合同标签，用于缓存与产物目录身份。
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Platform => "platform",
            Self::Native => "native",
            Self::NodeApi => "node-api",
            Self::Cpython(_) => "cpython",
        }
    }

    /// 宿主导出命名策略：命名合同是宿主合同的一部分，语言 lane 只提交
    /// 源码名与注解事实，不再各自实现投影。普通原生与平台 lane 没有
    /// 宿主导出命名面，返回 `None`。
    pub fn export_naming(&self) -> Option<HostExportNaming> {
        match self {
            Self::NodeApi => Some(HostExportNaming::NodeAnnotationFirst),
            Self::Cpython(_) => Some(HostExportNaming::CpythonSnakeCase),
            Self::Platform | Self::Native => None,
        }
    }
}

/// 一条宿主导出命名事实：调用方身份 + 冻结源码名 + 可选注解名。
///
/// 语言侧只提交这些事实；注解是否生效由 [`HostExportNaming`] 决定。
/// `identity` 对合同不透明，只用于碰撞诊断回传与消费侧对齐。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostExportNameFact<I> {
    /// 调用方身份（如可调用实例），合同不解释其语义。
    pub identity: I,
    /// 冻结源码声明名。
    pub source_name: String,
    /// `[export(name=...)]` 注解名事实。
    pub annotation: Option<String>,
}

/// 宿主合同投影后的最终导出名：产物镜像符号与执行清单共享同一份导出表。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostExportName<I> {
    /// 与输入事实同一调用方身份。
    pub identity: I,
    /// 冻结源码声明名。
    pub source_name: String,
    /// 命名策略投影后的宿主公开名。
    pub public_name: String,
}

/// 宿主导出公开名碰撞：两条不同导出事实投影为同一公开名。
///
/// 发射前结构化报错，诊断同时列出两处源码名、身份与碰撞的公开名。
#[derive(Clone, PartialEq, Eq)]
pub struct HostExportNameCollision<I> {
    /// 碰撞的宿主公开名。
    pub public_name: String,
    /// 先登记的导出事实投影结果。
    pub first: HostExportName<I>,
    /// 与之碰撞的导出事实投影结果。
    pub second: HostExportName<I>,
}

impl<I: Display> Display for HostExportNameCollision<I> {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "宿主导出命名碰撞：源码名 `{}`（`{}`）与 `{}`（`{}`）投影为同一公开名 `{}`",
            self.first.source_name, self.first.identity, self.second.source_name, self.second.identity, self.public_name
        )
    }
}

impl<I: Display> std::fmt::Debug for HostExportNameCollision<I> {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        Display::fmt(self, f)
    }
}

impl<I: Display> std::error::Error for HostExportNameCollision<I> {}

/// 宿主导出命名策略：宿主合同的显式命名面，集中于此、不在语言 lane 复制。
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostExportNaming {
    /// Node-API：显式注解名优先；无注解时源码名自动 camelCase 投影。
    NodeAnnotationFirst,
    /// CPython：源码名自动 snake_case 投影，忽略注解改名。
    CpythonSnakeCase,
}

impl HostExportNaming {
    /// 单条导出事实 → 宿主公开名（纯投影，可独立测试）。
    pub fn public_name(self, source_name: &str, annotation: Option<&str>) -> String {
        match self {
            Self::NodeAnnotationFirst => {
                annotation.map(str::to_string).unwrap_or_else(|| compiler_types::naming::snake_case_to_camel_case(source_name))
            }
            Self::CpythonSnakeCase => compiler_types::naming::camel_case_to_snake_case(source_name),
        }
    }

    /// 冻结导出面 → 最终公开名表（按公开名稳定排序）。
    ///
    /// 这是产物与清单共享的单一导出表：投影碰撞在这里、即发射前结构化报错，
    /// 不允许静默覆盖导出面。
    pub fn project<I: Clone + Display>(self, facts: &[HostExportNameFact<I>]) -> Result<Vec<HostExportName<I>>, HostExportNameCollision<I>> {
        let mut projected: BTreeMap<String, HostExportName<I>> = BTreeMap::new();
        for fact in facts {
            let public_name = self.public_name(&fact.source_name, fact.annotation.as_deref());
            let entry = HostExportName { identity: fact.identity.clone(), source_name: fact.source_name.clone(), public_name: public_name.clone() };
            if let Some(first) = projected.insert(public_name.clone(), entry.clone()) {
                return Err(HostExportNameCollision { public_name, first, second: entry });
            }
        }
        Ok(projected.into_values().collect())
    }
}

/// 解析后冻结的目标：请求、平台身份与宿主合同同时保留。
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTarget {
    /// 作者面原始请求。
    pub request: TargetRequest,
    /// 具体机器平台身份；ABI 已经冻结，不再由后续阶段临时推导。
    pub platform: CanonicalTarget,
    /// 产物与宿主合同。
    pub contract: ArtifactContract,
}

impl ResolvedTarget {
    /// 显式平台身份、无宿主合同：产物形态（可执行/共享库）由构建声明决定。
    ///
    /// 这只适用于作者直接写出三元组/四元组的路径；`native` / `node` / `python`
    /// 占位符必须经 [`TargetResolver`] 展开，不能走本构造绕过合同解析。
    pub fn platform_only(target: CanonicalTarget) -> Self {
        Self { request: TargetRequest::Platform(target), platform: target, contract: ArtifactContract::Platform }
    }

    /// 按工程名冻结 CPython 模块名（构建计划在解析目标后调用一次）。
    ///
    /// 非 CPython 合同为空操作；CPython 合同重复冻结会覆盖旧值，调用方应只在
    /// 计划装配点调用一次。归一化失败（非法标识符）在该阶段直接报错，
    /// 下游消费端只读不推导。
    pub fn freeze_cpython_module_name(&mut self, project_name: &str) -> Result<(), TargetResolutionError> {
        if let ArtifactContract::Cpython(config) = &mut self.contract {
            config.module_name = Some(cpython_module_name(project_name)?);
        }
        Ok(())
    }

    /// Node-API 扩展的平台标签，例如 `win32-x64-msvc`、`linux-x64-gnu`、`darwin-arm64`。
    ///
    /// 标签只由冻结后的目标平台事实产生，交叉构建不得读取构建机平台；
    /// 与产品基名、`.node` 扩展名分别取值，共同组成最终制品名。
    pub fn node_api_platform_tag(&self) -> Result<String, TargetResolutionError> {
        if self.contract != ArtifactContract::NodeApi {
            return Err(TargetResolutionError::new(format!(
                "目标合同 `{}` 不是 Node-API 扩展，不能生成 Node-API 平台标签",
                self.contract.as_str()
            )));
        }
        let os = match self.platform.specification {
            CanonicalSpecification::Windows => "win32",
            CanonicalSpecification::Linux => "linux",
            CanonicalSpecification::MacOs => "darwin",
            other => {
                return Err(TargetResolutionError::new(format!(
                    "Node-API 扩展不支持目标系统 `{}`，无法生成平台标签",
                    other.as_str()
                )));
            }
        };
        let arch = match self.platform.arch {
            CanonicalArch::X86_64 => "x64",
            CanonicalArch::AArch64 => "arm64",
            other => {
                return Err(TargetResolutionError::new(format!(
                    "Node-API 扩展不支持目标架构 `{}`，无法生成平台标签",
                    other.as_str()
                )));
            }
        };
        let environment = match (self.platform.specification, self.platform.abi) {
            (CanonicalSpecification::Windows, Some(CanonicalAbi::Msvc)) => Some("msvc"),
            (CanonicalSpecification::Linux, Some(CanonicalAbi::Gnu)) => Some("gnu"),
            (CanonicalSpecification::MacOs, _) => None,
            (_, abi) => {
                return Err(TargetResolutionError::new(format!(
                    "Node-API 扩展不支持目标 ABI `{}`，无法生成平台标签",
                    abi.map(CanonicalAbi::as_str).unwrap_or("unknown")
                )));
            }
        };
        Ok(match environment {
            Some(environment) => format!("{os}-{arch}-{environment}"),
            None => format!("{os}-{arch}"),
        })
    }

    /// Node-API 扩展的完整后缀：`.<platform>.node`。
    pub fn node_api_extension_suffix(&self) -> Result<String, TargetResolutionError> {
        Ok(format!(".{}.node", self.node_api_platform_tag()?))
    }

    /// 缓存与产物目录使用的完整身份。
    ///
    /// 同一平台上的普通原生产物与 Node-API / CPython 扩展必须可以区分；
    /// CPython 的宿主 ABI 配置（扩展后缀、导入库）也是身份的一部分——
    /// 不同解释器版本产生的 `.pyd` / `.so` 不是同一份交付。
    pub fn identity(&self) -> String {
        match &self.contract {
            ArtifactContract::Platform | ArtifactContract::Native => self.platform.to_string(),
            ArtifactContract::NodeApi => format!("{}-node-api", self.platform),
            ArtifactContract::Cpython(config) => {
                let mut identity = format!("{}-cpython", self.platform);
                if let Some(suffix) = &config.module_suffix {
                    identity.push_str(&format!("-{suffix}"));
                }
                if let Some(library) = &config.import_library {
                    identity.push_str(&format!("-{library}"));
                }
                identity
            }
        }
    }
}

/// 目标解析器：持有宿主平台，把作者面请求展开为冻结目标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TargetResolver {
    host: CanonicalTarget,
}

impl TargetResolver {
    /// 以本机环境为宿主创建解析器。
    ///
    /// 未知架构或 OS 明确失败，不做平台猜测。
    pub fn for_build_host() -> Result<Self, TargetResolutionError> {
        Ok(Self { host: probe_build_host()? })
    }

    /// 用显式宿主平台创建解析器（交叉编译时覆盖本机探测）。
    pub fn with_host(host: CanonicalTarget) -> Self {
        Self { host: freeze(host) }
    }

    /// 当前宿主平台。
    pub fn host(&self) -> CanonicalTarget {
        self.host
    }

    /// 解析目标请求；占位符使用当前宿主平台展开。
    ///
    /// `node` / `python` 依赖真实宿主进程的平台、扩展后缀与导入库，**不能**用编译
    /// 宿主平台与默认 CPython 配置冒充；这两者必须走 [`Self::resolve_probed`]。
    pub fn resolve(&self, request: TargetRequest) -> Result<ResolvedTarget, TargetResolutionError> {
        match request {
            TargetRequest::Platform(platform) => self.resolve_explicit(request, platform),
            probed_only @ (TargetRequest::Node | TargetRequest::Python) => Err(TargetResolutionError::new(format!(
                "`{probed_only}` 目标必须经宿主探测解析（`resolve_probed` / `resolve_label_probed`）：\
                 禁止用编译宿主平台与默认 CPython 配置构造结果"
            ))),
            placeholder => self.resolve_placeholder(placeholder, self.host),
        }
    }

    /// 用显式平台覆盖宿主展开占位符（跨平台构建）。
    pub fn resolve_with_platform(&self, request: TargetRequest, platform: CanonicalTarget) -> Result<ResolvedTarget, TargetResolutionError> {
        match request {
            TargetRequest::Platform(_) => self.resolve_explicit(request, platform),
            placeholder => self.resolve_placeholder(placeholder, platform),
        }
    }

    /// 解析目标标签（别名、三元组或四元组）。
    pub fn resolve_label(&self, value: &str) -> Result<ResolvedTarget, TargetResolutionError> {
        self.resolve(TargetRequest::parse(value)?)
    }

    /// 展开占位符前先探测真实宿主进程。
    ///
    /// `node` 用 Node 进程的 `process.platform` / `process.arch`，`python` 用解释器的
    /// 平台、扩展后缀与导入库；探测失败即结构化失败，不回落到编译进程的平台。
    /// `native` 与显式平台沿用 [`Self::resolve`]（本机探测或显式覆盖）。
    pub fn resolve_probed(&self, request: TargetRequest) -> Result<ResolvedTarget, TargetResolutionError> {
        match request {
            TargetRequest::Node => {
                let probe = NodeHostProbe::probe()?;
                self.resolve_contract(request, probe.platform, ArtifactContract::NodeApi)
            }
            TargetRequest::Python => {
                let probe = PythonHostProbe::probe()?;
                self.resolve_contract(request, probe.platform, ArtifactContract::Cpython(probe.config))
            }
            other => self.resolve(other),
        }
    }

    /// 解析目标标签并在展开 `node` / `python` 时探测真实宿主进程。
    pub fn resolve_label_probed(&self, value: &str) -> Result<ResolvedTarget, TargetResolutionError> {
        self.resolve_probed(TargetRequest::parse(value)?)
    }

    fn resolve_explicit(&self, request: TargetRequest, platform: CanonicalTarget) -> Result<ResolvedTarget, TargetResolutionError> {
        let platform = freeze(platform);
        let contract = match platform.arch {
            CanonicalArch::Clr | CanonicalArch::Jvm | CanonicalArch::Wasm32 | CanonicalArch::Wasm64 | CanonicalArch::Ovm => {
                ArtifactContract::Platform
            }
            _ => ArtifactContract::Native,
        };
        Ok(ResolvedTarget { request, platform, contract })
    }

    fn resolve_placeholder(&self, request: TargetRequest, platform: CanonicalTarget) -> Result<ResolvedTarget, TargetResolutionError> {
        let contract = match request {
            TargetRequest::Native => ArtifactContract::Native,
            TargetRequest::Node => ArtifactContract::NodeApi,
            TargetRequest::Python => ArtifactContract::Cpython(CpythonHostConfig::default()),
            TargetRequest::Platform(_) => unreachable!("显式平台不走占位符展开"),
        };
        self.resolve_contract(request, platform, contract)
    }

    fn resolve_contract(
        &self,
        request: TargetRequest,
        platform: CanonicalTarget,
        contract: ArtifactContract,
    ) -> Result<ResolvedTarget, TargetResolutionError> {
        let platform = require_machine_platform(request, platform)?;
        Ok(ResolvedTarget { request, platform, contract })
    }
}

/// 探测构建宿主的机器平台。
///
/// 只接受可以确切识别的架构与 OS；未知值直接失败。ABI 由平台身份本身给出，
/// 不是「Windows 就叫 MSVC、其余都叫 GNU」式猜测。
pub fn probe_build_host() -> Result<CanonicalTarget, TargetResolutionError> {
    let arch = match std::env::consts::ARCH {
        "x86_64" => CanonicalArch::X86_64,
        "aarch64" => CanonicalArch::AArch64,
        "x86" => CanonicalArch::X86,
        "arm" => CanonicalArch::Arm,
        "riscv64" => CanonicalArch::RiscV64,
        "riscv32" => CanonicalArch::RiscV32,
        other => {
            return Err(TargetResolutionError::new(format!("无法识别构建宿主的 CPU 架构 `{other}`；请显式指定目标三元组或四元组")));
        }
    };
    let (vendor, specification, abi) = match std::env::consts::OS {
        "windows" => (CanonicalVendor::Pc, CanonicalSpecification::Windows, CanonicalAbi::Msvc),
        "macos" => (
            CanonicalVendor::Apple,
            CanonicalSpecification::MacOs,
            if arch == CanonicalArch::AArch64 { CanonicalAbi::Aapcs64 } else { CanonicalAbi::SystemV },
        ),
        "linux" => (CanonicalVendor::Unknown, CanonicalSpecification::Linux, CanonicalAbi::Gnu),
        other => {
            return Err(TargetResolutionError::new(format!("无法识别构建宿主的操作系统 `{other}`；请显式指定目标三元组或四元组")));
        }
    };
    Ok(CanonicalTarget::new(arch, vendor, specification, Some(abi)))
}

/// 冻结平台身份的 ABI：缺失 ABI 的三元组按平台身份派生一次，之后不再重算。
fn freeze(target: CanonicalTarget) -> CanonicalTarget {
    CanonicalTarget { abi: Some(target.abi.unwrap_or_else(|| target.resolved_abi())), ..target }
}

/// 占位符只能展开到真实的机器平台。
fn require_machine_platform(request: TargetRequest, platform: CanonicalTarget) -> Result<CanonicalTarget, TargetResolutionError> {
    let platform = freeze(platform);
    match platform.arch {
        CanonicalArch::X86
        | CanonicalArch::X86_64
        | CanonicalArch::AArch64
        | CanonicalArch::Arm
        | CanonicalArch::RiscV32
        | CanonicalArch::RiscV64 => {}
        other => {
            return Err(TargetResolutionError::new(format!(
                "`{request}` 是原生宿主占位符，但平台 `{platform}` 的架构是 `{}`，不是机器架构",
                other.as_str()
            )));
        }
    }
    match platform.specification {
        CanonicalSpecification::Windows
        | CanonicalSpecification::Linux
        | CanonicalSpecification::MacOs
        | CanonicalSpecification::Android
        | CanonicalSpecification::Ios => {}
        other => {
            return Err(TargetResolutionError::new(format!(
                "`{request}` 需要已冻结的操作系统平台，而 `{platform}` 的规格是 `{}`",
                other.as_str()
            )));
        }
    }
    Ok(platform)
}

/// Node 宿主进程探测结果。
///
/// 用于展开 `node` 占位符：Node 进程的架构可能与编译进程或操作系统默认架构不同，
/// 不能直接用编译进程的 `std::env::consts`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NodeHostProbe {
    /// Node 进程所在的机器平台。
    pub platform: CanonicalTarget,
}

impl NodeHostProbe {
    /// 从 Node 的 `process.platform` / `process.arch` 文本构造平台身份。
    pub fn from_process_tokens(platform: &str, arch: &str) -> Result<Self, TargetResolutionError> {
        Ok(Self { platform: host_platform_from_tokens(platform, arch, "Node")? })
    }

    /// 运行 PATH 上的 `node` 探测将要装载产物的宿主进程。
    ///
    /// 探测失败（未安装、异常退出或平台无法识别）明确报错，不回落到构建宿主。
    pub fn probe() -> Result<Self, TargetResolutionError> {
        let output = run_probe("node", &["-p", r#"process.platform + "\n" + process.arch"#], "Node")?;
        let mut lines = output.lines();
        let platform = lines.next().unwrap_or_default().trim();
        let arch = lines.next().unwrap_or_default().trim();
        Self::from_process_tokens(platform, arch)
    }
}

/// Python 宿主进程探测结果。
///
/// 扩展后缀与 Windows 导入库都来自解释器本身；缺失时由需要它们的阶段失败，
/// 不按 OS 猜一个默认后缀。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PythonHostProbe {
    /// 宿主解释器所在的机器平台。
    pub platform: CanonicalTarget,
    /// 扩展后缀与导入库配置。
    pub config: CpythonHostConfig,
}

impl PythonHostProbe {
    /// 从 `sys.platform`、`platform.machine()`、`EXT_SUFFIX` 与导入库名构造。
    pub fn from_tokens(
        platform: &str,
        machine: &str,
        module_suffix: &str,
        import_library: Option<&str>,
    ) -> Result<Self, TargetResolutionError> {
        let platform = host_platform_from_tokens(platform, machine, "Python")?;
        if module_suffix.trim().is_empty() {
            return Err(TargetResolutionError::new("Python 宿主没有提供扩展后缀（`EXT_SUFFIX`）；扩展产物名不能只凭 OS 推导"));
        }
        if platform.specification == CanonicalSpecification::Windows && import_library.is_none_or(|value| value.trim().is_empty()) {
            return Err(TargetResolutionError::new(
                "Windows Python 宿主没有提供扩展导入库名（例如 `python312.dll`）；版本相关的名字不能由编译器猜",
            ));
        }
        Ok(Self {
            platform,
            config: CpythonHostConfig {
                module_suffix: Some(module_suffix.trim().to_string()),
                import_library: import_library.map(|value| value.trim().to_string()).filter(|value| !value.is_empty()),
                // 模块名是工程级事实，由构建计划在装配时经
                // `freeze_cpython_module_name` 冻结，解析服务只探测宿主不填。
                module_name: None,
            },
        })
    }

    /// 探测将要装载扩展的 Python 解释器。
    ///
    /// 依次尝试 `COMPILER_PYTHON`、`python3`、`python`；全部失败时把每次尝试的失败原因
    /// 汇总成结构化错误。
    pub fn probe() -> Result<Self, TargetResolutionError> {
        const SCRIPT: &str = concat!(
            "import platform, sys, sysconfig\n",
            "print(sys.platform)\n",
            "print(platform.machine())\n",
            "print(sysconfig.get_config_var('EXT_SUFFIX') or '')\n",
            "print(('python%d%d.dll' % sys.version_info[:2]) if sys.platform == 'win32' else '')\n",
        );
        let mut candidates = Vec::new();
        if let Ok(program) = std::env::var("COMPILER_PYTHON")
            && !program.trim().is_empty()
        {
            candidates.push(program);
        }
        candidates.extend(["python3".to_string(), "python".to_string()]);

        let mut attempts = Vec::new();
        for program in candidates {
            match Command::new(&program).args(["-c", SCRIPT]).output() {
                Ok(output) if output.status.success() => {
                    let stdout = String::from_utf8_lossy(&output.stdout);
                    let mut lines = stdout.lines();
                    let platform = lines.next().unwrap_or_default().trim();
                    let machine = lines.next().unwrap_or_default().trim();
                    let module_suffix = lines.next().unwrap_or_default().trim();
                    let import_library = lines.next().unwrap_or_default().trim();
                    return Self::from_tokens(platform, machine, module_suffix, Some(import_library));
                }
                Ok(output) => attempts.push(format!("{program}: {}", String::from_utf8_lossy(&output.stderr).trim())),
                Err(error) => attempts.push(format!("{program}: {error}")),
            }
        }
        Err(TargetResolutionError::new(format!("无法探测 Python 宿主进程：{}", attempts.join("; "))))
    }
}

/// 从宿主的平台与架构文本构造机器平台身份。
fn host_platform_from_tokens(platform: &str, arch: &str, host: &str) -> Result<CanonicalTarget, TargetResolutionError> {
    let arch = match arch.to_ascii_lowercase().as_str() {
        "x64" | "x86_64" | "amd64" => CanonicalArch::X86_64,
        "arm64" | "aarch64" => CanonicalArch::AArch64,
        "ia32" | "x86" | "i386" => CanonicalArch::X86,
        "arm" | "armv7l" => CanonicalArch::Arm,
        other => {
            return Err(TargetResolutionError::new(format!("无法识别 {host} 宿主进程的架构 `{other}`")));
        }
    };
    let (vendor, specification, abi) = match platform.to_ascii_lowercase().as_str() {
        "win32" | "windows" => (CanonicalVendor::Pc, CanonicalSpecification::Windows, CanonicalAbi::Msvc),
        "darwin" | "macos" => (
            CanonicalVendor::Apple,
            CanonicalSpecification::MacOs,
            if arch == CanonicalArch::AArch64 { CanonicalAbi::Aapcs64 } else { CanonicalAbi::SystemV },
        ),
        "linux" => (CanonicalVendor::Unknown, CanonicalSpecification::Linux, CanonicalAbi::Gnu),
        other => {
            return Err(TargetResolutionError::new(format!("无法识别 {host} 宿主进程的操作系统 `{other}`")));
        }
    };
    Ok(CanonicalTarget::new(arch, vendor, specification, Some(abi)))
}

/// 运行一个宿主探测命令，失败时带程序名与 stderr。
fn run_probe(program: &str, args: &[&str], host: &str) -> Result<String, TargetResolutionError> {
    let output = Command::new(program).args(args).output().map_err(|error| {
        TargetResolutionError::new(format!("无法启动 `{program}` 探测 {host} 宿主进程：{error}；可显式指定目标平台跳过探测"))
    })?;
    if !output.status.success() {
        return Err(TargetResolutionError::new(format!(
            "`{program}` 探测 {host} 宿主进程失败（{}）：{}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}
