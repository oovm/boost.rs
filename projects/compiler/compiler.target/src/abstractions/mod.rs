#![doc = include_str!("readme.md")]

use std::{
    fmt::{Display, Formatter},
    str::FromStr,
};

#[cfg(feature = "serde")]
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as DeError};

/// 目标家族。
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetFamily {
    /// `CLR` / `ECMA-335`
    Clr,
    /// `JVM` / `ClassFile`
    Jvm,
    /// `WASM`
    Wasm,
    /// 机器码产物家族：编码由真实架构与 ABI 决定，容器由 OS 与产物合同决定；
    /// 它不是平台身份（`native` / `node` / `python` 只是作者面占位符）。
    MachineCode,
    /// `CPU/VM`
    Ovm,
    /// `GPU / Shader`
    Gpu,
}

/// 二进制架构。
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryArch {
    /// 与具体机器无关。
    Any,
    /// `x86`
    X86,
    /// `x64`
    X64,
    /// `arm64`
    Arm64,
}

/// 字节序。
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ByteOrder {
    /// 小端。
    LittleEndian,
    /// 大端。
    BigEndian,
}

/// 产物文件格式。
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactFormat {
    /// `PE/COFF`
    Pe,
    /// `COFF object`
    Coff,
    /// `ELF` 可执行或目标文件
    Elf,
    /// `MSIL` 文本
    MsilText,
    /// 原始字节流
    RawBinary,
    /// SPIR-V 着色器模块
    SpirvModule,
    /// DXIL 容器
    DxilContainer,
}

/// 产物种类。
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactKind {
    /// 可执行文件。
    Executable,
    /// 可被宿主按导出名调用的库产物（`artifact: library`）。
    Library,
    /// 动态库。
    DynamicLibrary,
    /// 静态目标文件。
    Object,
    /// 文本汇编或调试输出。
    AssemblyListing,
}

/// 产物用途：由语言侧显式声明的交付事实，逐 lane 消费。
///
/// 用途、程序入口、公开导出面与装载方式是四个独立事实；lane 不得由“有函数、
/// 有导出、有 ABI”等局部信息反推用途，也不得用改标产物种类替代容器决策。
/// 未实现的用途组合必须在写出前拒绝。
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactPurpose {
    /// 进程可执行应用：携带冻结的程序入口。
    Application,
    /// 库：携带公开导出面，由宿主装载；不是可直接启动的程序。
    Library,
    /// 测试包：每个 `[test]` 入口一条独立运行合同，不属于库导出面。
    TestBundle,
    /// 宿主扩展：经 Node-API / CPython ABI 装载的宿主模块。
    HostExtension,
}

/// 容器对象种类。
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectKind {
    /// 单个 object file。
    ObjectFile,
    /// 可执行镜像。
    ExecutableImage,
    /// 动态库镜像。
    SharedImage,
}

/// 二进制口味。
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryFlavor {
    /// 纯托管 `CLR` 镜像。
    ManagedClr,
    /// 非托管机器码镜像（`PE` / `ELF`）。
    MachineCode,
    /// 混合模式。
    Mixed,
}

/// 编译后端真正消费的输入种类。
///
/// 它是路线声明，不是统一 `IR`。
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendInputKind {
    /// `CLR` lane 低层输入。
    ClrImage,
    /// `JVM` lane 低层输入。
    JvmClassFile,
    /// `WASM` lane 低层输入。
    WasmModule,
    /// `COFF` 目标文件输入。
    CoffObject,
    /// 已链接的机器镜像输入（`PE` / `ELF`）。
    ///
    /// 这是跨容器族的机器码 lane 输入，不按某一容器命名；具体容器由目标四元组
    /// 与镜像事实决定。
    MachineImage,
    /// `PE` 镜像输入（特指 `PE` 容器的解析/检查场景）。
    PeImage,
    /// `MSIL` 文本输入。
    MsilText,
    /// SPIR-V 模块输入。
    SpirvModule,
    /// DXIL 容器输入。
    DxilContainer,
    /// OVM 字节码模块输入。
    Ovm,
}

/// 目标描述。
///
/// 这是产物层消费的粗粒度目标投影；规范四元组的 OS 规格与 ABI 必须保留在
/// [`Self::specification`] / [`Self::abi`]，产物层不得再从 `arch` 反推它们。
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinaryTarget {
    /// 目标家族。
    pub family: TargetFamily,
    /// 架构。
    pub arch: BinaryArch,
    /// 字节序。
    pub byte_order: ByteOrder,
    /// 容器口味。
    pub flavor: BinaryFlavor,
    /// 规范化目标规格（OS / 宿主）；`None` 表示该后端声明未细化规格。
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
    pub specification: Option<CanonicalSpecification>,
    /// 规范化目标 ABI；`None` 表示该后端声明未细化 ABI。
    #[cfg_attr(feature = "serde", serde(default, skip_serializing_if = "Option::is_none"))]
    pub abi: Option<CanonicalAbi>,
}

impl BinaryTarget {
    /// 创建一个新的目标描述。
    pub fn new(family: TargetFamily, arch: BinaryArch, flavor: BinaryFlavor) -> Self {
        Self { family, arch, byte_order: ByteOrder::LittleEndian, flavor, specification: None, abi: None }
    }

    /// 该后端声明是否覆盖请求目标。
    ///
    /// 家族 / 架构 / 字节序 / 口味必须一致；规格与 ABI 只有在后端显式声明时才
    /// 参与约束，避免未细化声明的后端被请求目标的规范化字段误判为不匹配。
    pub fn matches(&self, requested: &Self) -> bool {
        self.family == requested.family
            && self.arch == requested.arch
            && self.byte_order == requested.byte_order
            && self.flavor == requested.flavor
            && self.specification.is_none_or(|specification| Some(specification) == requested.specification)
            && self.abi.is_none_or(|abi| Some(abi) == requested.abi)
    }

    /// 创建一个通用 `CLR` 目标。
    pub fn clr() -> Self {
        Self::new(TargetFamily::Clr, BinaryArch::Any, BinaryFlavor::ManagedClr)
    }
}

/// 规范化目标架构。
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CanonicalArch {
    /// `x86`
    X86,
    /// `x86_64`
    X86_64,
    /// `aarch64`
    AArch64,
    /// `arm`
    Arm,
    /// `riscv32`
    RiscV32,
    /// `riscv64`
    RiscV64,
    /// `wasm32`
    Wasm32,
    /// `wasm64`
    Wasm64,
    /// `CLR`
    Clr,
    /// `JVM`
    Jvm,
    /// `OVM`
    Ovm,
}

impl CanonicalArch {
    /// 按目标串的架构段解析字段身份（公开入口：`usize`/`isize` 宽度等事实的取数点）。
    pub fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "x86" | "i686" => Some(Self::X86),
            "x86_64" | "x64" | "amd64" => Some(Self::X86_64),
            "aarch64" | "arm64" => Some(Self::AArch64),
            "arm" => Some(Self::Arm),
            "riscv32" => Some(Self::RiscV32),
            "riscv64" => Some(Self::RiscV64),
            "wasm32" => Some(Self::Wasm32),
            "wasm64" => Some(Self::Wasm64),
            "clr" => Some(Self::Clr),
            "jvm" => Some(Self::Jvm),
            "ovm" | "odin-vm" => Some(Self::Ovm),
            _ => None,
        }
    }

    /// 目标指针宽度（位）：`usize`/`isize` 定型的唯一事实来源。
    ///
    /// 32 位机器架构与 wasm32 为 32 位指针；其余（含托管运行时 lane，按 64 位
    /// 中性载体处理，缺宿主事实时不猜 32）为 64 位。
    pub const fn pointer_width_bits(self) -> u8 {
        match self {
            Self::X86 | Self::Arm | Self::RiscV32 | Self::Wasm32 => 32,
            Self::X86_64 | Self::AArch64 | Self::RiscV64 | Self::Wasm64 | Self::Clr | Self::Jvm | Self::Ovm => 64,
        }
    }

    /// 返回架构的字符串表示，用于模板预处理等场景。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::X86 => "x86",
            Self::X86_64 => "x86_64",
            Self::AArch64 => "aarch64",
            Self::Arm => "arm",
            Self::RiscV32 => "riscv32",
            Self::RiscV64 => "riscv64",
            Self::Wasm32 => "wasm32",
            Self::Wasm64 => "wasm64",
            Self::Clr => "clr",
            Self::Jvm => "jvm",
            Self::Ovm => "ovm",
        }
    }
}

/// 规范化目标提供方。
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CanonicalVendor {
    /// 未指定。
    Unknown,
    /// `microsoft`
    Microsoft,
    /// `openjdk`
    OpenJdk,
    /// `pc`
    Pc,
    /// `apple`
    Apple,
    /// `android`
    Android,
    /// `node`
    Node,
    /// `deno`
    Deno,
    /// `bun`
    Bun,
    /// 微信运行时（小程序 / 小游戏的 WASM 宿主）。
    Wechat,
}

impl CanonicalVendor {
    fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "unknown" => Some(Self::Unknown),
            "microsoft" => Some(Self::Microsoft),
            "openjdk" | "open-jdk" => Some(Self::OpenJdk),
            "pc" => Some(Self::Pc),
            "apple" => Some(Self::Apple),
            "android" => Some(Self::Android),
            "node" => Some(Self::Node),
            "deno" => Some(Self::Deno),
            "bun" => Some(Self::Bun),
            "wechat" => Some(Self::Wechat),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Microsoft => "microsoft",
            Self::OpenJdk => "openjdk",
            Self::Pc => "pc",
            Self::Apple => "apple",
            Self::Android => "android",
            Self::Node => "node",
            Self::Deno => "deno",
            Self::Bun => "bun",
            Self::Wechat => "wechat",
        }
    }
}

/// 规范化目标规格。
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CanonicalSpecification {
    /// 未指定。
    Unknown,
    /// 浏览器宿主。
    Browser,
    /// `WASI`
    Wasi,
    /// `Windows`
    Windows,
    /// `Linux`
    Linux,
    /// `macOS`
    MacOs,
    /// `Android`
    Android,
    /// `iOS`
    Ios,
}

impl CanonicalSpecification {
    fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "unknown" => Some(Self::Unknown),
            "browser" | "web" => Some(Self::Browser),
            "wasi" => Some(Self::Wasi),
            "windows" | "win32" => Some(Self::Windows),
            "linux" => Some(Self::Linux),
            "macos" | "mac-os" | "darwin" => Some(Self::MacOs),
            "android" => Some(Self::Android),
            "ios" => Some(Self::Ios),
            _ => None,
        }
    }

    /// 返回规格的字符串表示。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Browser => "browser",
            Self::Wasi => "wasi",
            Self::Windows => "windows",
            Self::Linux => "linux",
            Self::MacOs => "macos",
            Self::Android => "android",
            Self::Ios => "ios",
        }
    }
}

/// 规范化目标 ABI。
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CanonicalAbi {
    /// 托管运行时。
    Managed,
    /// `CLR`
    Clr,
    /// `JVM`
    Jvm,
    /// `WASM`
    WebAssembly,
    /// `WASI` Preview 3（0.3）component model：`wasi` 简写的唯一默认（01 §2.4，
    /// 单个 `.wasi` 组件交付、无 JS 胶水；Preview 1/2 一律拒绝，不降级）。
    WasiP3,
    /// `MSVC`
    Msvc,
    /// `GNU`
    Gnu,
    /// `System V`
    SystemV,
    /// `AAPCS64`
    Aapcs64,
}

impl CanonicalAbi {
    fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "managed" => Some(Self::Managed),
            "clr" => Some(Self::Clr),
            "jvm" => Some(Self::Jvm),
            "wasm" | "webassembly" | "web-assembly" => Some(Self::WebAssembly),
            // `wasi` 简写按 01 §2.4 展开为 Preview 3 组件；旧预览代别名不在此解析，
            // 由 `reject_legacy_wasi_preview` 显式拒绝。
            "wasi" | "wasip3" | "wasi-p3" => Some(Self::WasiP3),
            "msvc" | "microsoft-x64" => Some(Self::Msvc),
            "gnu" => Some(Self::Gnu),
            "systemv" | "system-v" => Some(Self::SystemV),
            "aapcs64" => Some(Self::Aapcs64),
            _ => None,
        }
    }

    /// 返回 ABI 的字符串表示。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Managed => "managed",
            Self::Clr => "clr",
            Self::Jvm => "jvm",
            Self::WebAssembly => "wasm",
            Self::WasiP3 => "wasip3",
            Self::Msvc => "msvc",
            Self::Gnu => "gnu",
            Self::SystemV => "systemv",
            Self::Aapcs64 => "aapcs64",
        }
    }

    /// 是否为 WASI component-model ABI。合同只接受 Preview 3（01 §2.4）。
    pub fn is_wasi_component(self) -> bool {
        matches!(self, Self::WasiP3)
    }

    /// 旧 WASI 预览代别名（Preview 1 / Preview 2）：合同要求拒绝且不降级，
    /// 命中时给出指名错误，未命中返回 `None` 继续常规解析。
    fn reject_legacy_wasi_preview(value: &str) -> Option<CanonicalTargetParseError> {
        match value.to_ascii_lowercase().as_str() {
            "wasip1" | "wasi-p1" | "preview1" => Some(CanonicalTargetParseError::new(
                "WASI Preview 1 is not a supported delivery; `wasi` resolves to the Preview 3 component (01 §2.4), no downgrade",
            )),
            "wasip2" | "wasi-p2" | "preview2" => Some(CanonicalTargetParseError::new(
                "WASI Preview 2 is not a supported delivery; `wasi` resolves to the Preview 3 component (01 §2.4), no downgrade",
            )),
            _ => None,
        }
    }
}

/// 规范化目标解析错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanonicalTargetParseError {
    message: String,
}

impl CanonicalTargetParseError {
    fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }
}

impl Display for CanonicalTargetParseError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        Display::fmt(&self.message, f)
    }
}

impl std::error::Error for CanonicalTargetParseError {}

/// 规范化目标四元组。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CanonicalTarget {
    /// 目标架构。
    pub arch: CanonicalArch,
    /// 目标提供方。
    pub vendor: CanonicalVendor,
    /// 目标规格。
    pub specification: CanonicalSpecification,
    /// 目标 ABI。
    pub abi: Option<CanonicalAbi>,
}

impl CanonicalTarget {
    /// 创建新的规范化目标。
    pub const fn new(arch: CanonicalArch, vendor: CanonicalVendor, specification: CanonicalSpecification, abi: Option<CanonicalAbi>) -> Self {
        Self { arch, vendor, specification, abi }
    }

    /// 创建通用 `CLR` 目标。
    pub const fn clr() -> Self {
        Self::new(CanonicalArch::Clr, CanonicalVendor::Microsoft, CanonicalSpecification::Unknown, Some(CanonicalAbi::Clr))
    }

    /// 创建通用 `JVM` 目标。
    pub const fn jvm() -> Self {
        Self::new(CanonicalArch::Jvm, CanonicalVendor::OpenJdk, CanonicalSpecification::Unknown, Some(CanonicalAbi::Jvm))
    }

    /// 创建**中性** `WASM` 目标（不声明任何 JS / Node / WASI 宿主）。
    ///
    /// 这是默认 WASM 目标。宿主配置必须显式使用 [`Self::browser`]、[`Self::node`]、[`Self::wasi`] 等。
    pub const fn wasm() -> Self {
        Self::neutral_wasm()
    }

    /// 创建中性 `WASM` 目标（与 [`Self::wasm`] 等价，语义更明确）。
    pub const fn neutral_wasm() -> Self {
        Self::new(CanonicalArch::Wasm32, CanonicalVendor::Unknown, CanonicalSpecification::Unknown, Some(CanonicalAbi::WebAssembly))
    }

    /// 创建浏览器宿主 WASM 目标（显式声明 JS / DOM host）。
    pub const fn browser() -> Self {
        Self::new(CanonicalArch::Wasm32, CanonicalVendor::Unknown, CanonicalSpecification::Browser, Some(CanonicalAbi::WebAssembly))
    }

    /// 创建 **Node 承载的 core Wasm** 宿主目标。
    ///
    /// 这是 `Wasm32 + Node vendor + WebAssembly ABI`，与作者面的 `node` 占位符
    /// （宿主平台 + Node-API 扩展）不是同一个执行体系。`node` 占位符必须经
    /// [`crate::target_resolution::TargetResolver`] 展开；本目标用
    /// `wasm-node` 别名或 [`crate::target_resolution::TargetRequest::Platform`] 表达。
    pub const fn node_wasm() -> Self {
        Self::new(CanonicalArch::Wasm32, CanonicalVendor::Node, CanonicalSpecification::Unknown, Some(CanonicalAbi::WebAssembly))
    }

    /// 创建微信 WASM 宿主目标（小程序 / 小游戏等 WeChat runtime；`vendor=Wechat`，`specification=Unknown`）。
    pub const fn wechat() -> Self {
        Self::new(CanonicalArch::Wasm32, CanonicalVendor::Wechat, CanonicalSpecification::Unknown, Some(CanonicalAbi::WebAssembly))
    }

    /// 创建 `WASI` 目标：合同交付为单个 Preview 3 组件（01 §2.4），无 JS 胶水。
    pub const fn wasi() -> Self {
        Self::wasip3()
    }

    /// 创建 `WASI` 0.3（wasip3）目标。
    pub const fn wasip3() -> Self {
        Self::new(CanonicalArch::Wasm32, CanonicalVendor::Unknown, CanonicalSpecification::Wasi, Some(CanonicalAbi::WasiP3))
    }

    /// 解析目标别名或四元组。
    pub fn parse(value: &str) -> Result<Self, CanonicalTargetParseError> {
        value.parse()
    }

    /// 将规范化目标投影为较粗粒度的后端目标。
    pub fn to_binary_target(self) -> BinaryTarget {
        let family = match self.arch {
            CanonicalArch::Clr => TargetFamily::Clr,
            CanonicalArch::Jvm => TargetFamily::Jvm,
            CanonicalArch::Wasm32 | CanonicalArch::Wasm64 => TargetFamily::Wasm,
            CanonicalArch::Ovm => TargetFamily::Ovm,
            _ => TargetFamily::MachineCode,
        };
        let arch = match self.arch {
            CanonicalArch::X86 => BinaryArch::X86,
            CanonicalArch::X86_64 => BinaryArch::X64,
            CanonicalArch::AArch64 => BinaryArch::Arm64,
            _ => BinaryArch::Any,
        };
        let flavor = match family {
            TargetFamily::Clr | TargetFamily::Jvm | TargetFamily::Ovm => BinaryFlavor::ManagedClr,
            _ => BinaryFlavor::MachineCode,
        };
        BinaryTarget {
            family,
            arch,
            byte_order: ByteOrder::LittleEndian,
            flavor,
            // 规范四元组的 OS / ABI 必须贯穿到产物层，不能只留 arch。
            specification: Some(self.specification),
            abi: self.abi,
        }
    }

    /// 返回标准化字符串。
    pub fn as_canonical_str(self) -> String {
        self.to_string()
    }

    fn parse_alias(value: &str) -> Result<Option<Self>, CanonicalTargetParseError> {
        // 旧预览代别名（wasip1/wasip2 等）在展开任何字段前先指名拒绝，不降级、不映射。
        if let Some(error) = CanonicalAbi::reject_legacy_wasi_preview(value) {
            return Err(error);
        }
        let alias = match value.to_ascii_lowercase().as_str() {
            "clr" => Self::clr(),
            "jvm" => Self::jvm(),
            // 中性 WASM：不声明任何 JS/Node/WASI 宿主
            "wasm" | "unknown" => Self::neutral_wasm(),
            // 显式浏览器宿主 alias
            "browser" | "browser-wasm" | "web-wasm" => Self::browser(),
            "wasi" | "wasip3" => {
                Self::new(CanonicalArch::Wasm32, CanonicalVendor::Unknown, CanonicalSpecification::Wasi, Some(CanonicalAbi::WasiP3))
            }
            // Node 承载的 core Wasm：必须显式带上 `wasm`，不能与 `node` 原生扩展占位符混用。
            "wasm-node" | "node-wasm" => Self::node_wasm(),
            "deno" => Self::new(CanonicalArch::Wasm32, CanonicalVendor::Deno, CanonicalSpecification::Unknown, Some(CanonicalAbi::WebAssembly)),
            "bun" => Self::new(CanonicalArch::Wasm32, CanonicalVendor::Bun, CanonicalSpecification::Unknown, Some(CanonicalAbi::WebAssembly)),
            "wechat" => Self::wechat(),
            "ovm" | "odin-vm" => {
                Self::new(CanonicalArch::Ovm, CanonicalVendor::Unknown, CanonicalSpecification::Unknown, Some(CanonicalAbi::Managed))
            }
            // `native` / `node` / `python` 是作者面请求占位符，不是平台身份：
            // 宿主探测集中在 `crate::target_resolution::TargetResolver`，
            // `CanonicalTarget::parse` 不再直接探测本机。
            "native" | "node" | "python" => {
                return Err(CanonicalTargetParseError::new(format!(
                    "`{value}` 是作者面请求占位符，不是平台身份；请用 `TargetRequest` / `TargetResolver` 解析，Node 承载的 Wasm 请写 `wasm-node`"
                )));
            }
            _ => return Ok(None),
        };
        Ok(Some(alias))
    }
}

impl Display for CanonicalTarget {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}-{}-{}", self.arch.as_str(), self.vendor.as_str(), self.specification.as_str())?;
        if let Some(abi) = self.abi {
            let abi_text = match (self.arch, abi) {
                (CanonicalArch::Clr, CanonicalAbi::Clr)
                | (CanonicalArch::Jvm, CanonicalAbi::Jvm)
                | (CanonicalArch::Ovm, CanonicalAbi::Managed) => "managed",
                _ => abi.as_str(),
            };
            write!(f, "-{}", abi_text)?;
        }
        Ok(())
    }
}

impl FromStr for CanonicalTarget {
    type Err = CanonicalTargetParseError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return Err(CanonicalTargetParseError::new("target cannot be empty"));
        }
        if let Some(alias) = Self::parse_alias(trimmed)? {
            return Ok(alias);
        }

        let segments: Vec<_> = trimmed.split('-').collect();
        if !(3..=4).contains(&segments.len()) {
            return Err(CanonicalTargetParseError::new(format!("invalid target '{}': expected arch-vendor-spec[-abi]", trimmed)));
        }

        let arch = CanonicalArch::parse(segments[0])
            .ok_or_else(|| CanonicalTargetParseError::new(format!("unsupported target arch '{}'", segments[0])))?;
        let vendor = CanonicalVendor::parse(segments[1])
            .ok_or_else(|| CanonicalTargetParseError::new(format!("unsupported target vendor '{}'", segments[1])))?;
        let specification = CanonicalSpecification::parse(segments[2])
            .ok_or_else(|| CanonicalTargetParseError::new(format!("unsupported target specification '{}'", segments[2])))?;
        let abi = if segments.len() == 4 {
            match segments[3].to_ascii_lowercase().as_str() {
                "managed" => Some(match arch {
                    CanonicalArch::Clr => CanonicalAbi::Clr,
                    CanonicalArch::Jvm => CanonicalAbi::Jvm,
                    CanonicalArch::Ovm => CanonicalAbi::Managed,
                    _ => {
                        return Err(CanonicalTargetParseError::new(format!("target '{}' cannot use managed abi", trimmed)));
                    }
                }),
                value => {
                    if let Some(error) = CanonicalAbi::reject_legacy_wasi_preview(value) {
                        return Err(error);
                    }
                    Some(
                        CanonicalAbi::parse(value)
                            .ok_or_else(|| CanonicalTargetParseError::new(format!("unsupported target abi '{}'", segments[3])))?,
                    )
                }
            }
        }
        else {
            None
        };

        // WASI 目标族规则（01 §2.4）：组件交付只落在 wasm 执行模型上；ABI 可省略，
        // 省略时由族规则给出唯一默认 Preview 3，显式给出时不得与本族冲突。
        if specification == CanonicalSpecification::Wasi {
            if !matches!(arch, CanonicalArch::Wasm32 | CanonicalArch::Wasm64) {
                return Err(CanonicalTargetParseError::new(format!(
                    "target '{trimmed}': `wasi` specification requires a wasm arch, got `{}`",
                    arch.as_str()
                )));
            }
            if let Some(abi) = abi
                && !abi.is_wasi_component()
            {
                return Err(CanonicalTargetParseError::new(format!(
                    "target '{trimmed}': `wasi` specification conflicts with abi `{}`; the WASI family only delivers the Preview 3 component",
                    abi.as_str()
                )));
            }
        }

        Ok(Self::new(arch, vendor, specification, abi))
    }
}

#[cfg(feature = "serde")]
impl Serialize for CanonicalTarget {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.to_string())
    }
}

#[cfg(feature = "serde")]
impl<'de> Deserialize<'de> for CanonicalTarget {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        value.parse().map_err(D::Error::custom)
    }
}

/// 单个分区已经收口好的后端需求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionBackendRequirement {
    /// 选中的后端名。
    pub backend_name: String,
    /// 选中的解释器名。
    pub interpreter: compiler_types::Identifier,
    /// 当前分区对应的语义片段。
    pub fragment: compiler_types::Identifier,
    /// 当前分区所属路线。
    pub lane: crate::packaging::TargetLane,
    /// 当前分区产出的 backend 输入种类。
    pub input_kind: BackendInputKind,
    /// 当前分区面向的目标。
    pub target: BinaryTarget,
    /// 当前分区绑定的宿主边界。
    pub host_boundary: compiler_types::HostProjectionBoundary,
    /// 当前分区采用的引用对象管理策略。
    pub reference_management: compiler_types::ReferenceManagement,
}
