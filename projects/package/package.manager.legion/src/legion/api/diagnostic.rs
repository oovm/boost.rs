//! 结构化诊断（API / N-API / CLI 渲染共用）。


/// 源码中的一段区间（API 层合同，不依赖 compiler 内部类型）。
#[derive(Debug, Clone, PartialEq, Eq, data_model::ToData)]
pub struct LegionSpan {
    /// 起始字节偏移（0-based，包含）。
    pub start: usize,
    /// 结束字节偏移（0-based，不包含）。
    pub end: usize,
    /// 起始行号（1-based，可选；无文件上下文时为空）。
    pub line: Option<u32>,
    /// 起始列号（1-based，可选）。
    pub column: Option<u32>,
}

impl LegionSpan {
    /// 仅字节偏移的 span（行列号由调用方在能拿到源码时再填）。
    pub fn byte_range(start: usize, end: usize) -> Self {
        Self { start, end, line: None, column: None }
    }
}

/// 编译或规划阶段标识。
#[derive(Debug, Clone, Copy, PartialEq, Eq, data_model::ToData)]
pub enum LegionStage {
    /// Workspace 解析与 build plan。
    Plan,
    /// 源码快照与语义闭包输入。
    SourceSnapshot,
    /// Valkyrie → HIR 解析。
    Parse,
    /// HIR lowering / closure 检查。
    Hir,
    /// HIR → MIR 降低。
    Mir,
    /// Canonical IR 生成与验证。
    Canonical,
    /// 目标后端 emit。
    Emit,
    /// 聚合兜底：尚未细分到上述子阶段的编译期诊断仍归这里。
    Compile,
    /// 产物缓存读写。
    Cache,
    /// 产物落盘与 manifest。
    Artifact,
}

/// 严重级别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, data_model::ToData)]
pub enum LegionSeverity {
    /// 错误。
    Error,
    /// 警告。
    Warning,
    /// 附注。
    Note,
}

/// Legion 自身的稳定诊断种类。
///
/// 变体决定 `code`、`stage`、`severity` 与 `owner`；业务代码只提供该变体需要的
/// 业务数据与展示说明，不能自行选择机器码或改写严重级别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegionDiagnosticKind {
    /// 构建计划下没有任何源码文件。
    PlanNoSourceFiles,
    /// 编译流程失败；根因由消息与调用方备注承载。
    CompileFailed,
}

impl LegionDiagnosticKind {
    /// 本变体固定的稳定机器码。
    pub fn code(self) -> &'static str {
        match self {
            Self::PlanNoSourceFiles => "legion.plan.no_source_files",
            Self::CompileFailed => "legion.compile.failed",
        }
    }

    /// 本变体所属阶段。
    pub fn stage(self) -> LegionStage {
        match self {
            Self::PlanNoSourceFiles => LegionStage::Plan,
            Self::CompileFailed => LegionStage::Compile,
        }
    }

    /// 本变体的严重级别。
    pub fn severity(self) -> LegionSeverity {
        LegionSeverity::Error
    }

    /// 本变体的事实所有者。
    pub fn owner(self) -> &'static str {
        match self {
            Self::PlanNoSourceFiles => "legion::workspace::planner",
            Self::CompileFailed => "legion::compile",
        }
    }
}

/// 单条结构化诊断；只能经 [`LegionDiagnostic::new`] 从种类投影。
#[derive(Debug, Clone, data_model::ToData)]
pub struct LegionDiagnostic {
    /// 发生阶段。
    stage: LegionStage,
    /// 稳定错误码（机器可读），由种类决定。
    code: String,
    /// 严重级别，由种类决定。
    severity: LegionSeverity,
    /// 用户可见说明（纯展示文本）。
    message: String,
    /// 相关源文件（若有）。
    source: Option<String>,
    /// 源码中的区间（若有）。
    span: Option<LegionSpan>,
    /// 事实所有者，由种类决定。
    owner: String,
}

impl LegionDiagnostic {
    /// 从种类与业务数据投影诊断；调用方不能独立指定 code、severity 或 owner。
    pub fn new(
        kind: LegionDiagnosticKind,
        message: impl Into<String>,
        source: Option<String>,
        span: Option<LegionSpan>,
    ) -> Self {
        Self {
            stage: kind.stage(),
            code: kind.code().to_owned(),
            severity: kind.severity(),
            message: message.into(),
            source,
            span,
            owner: kind.owner().to_owned(),
        }
    }

    /// 计划阶段没有任何源码文件。
    pub fn no_source_files(manifest: impl Into<String>) -> Self {
        Self::new(
            LegionDiagnosticKind::PlanNoSourceFiles,
            "构建计划下没有任何源码文件",
            Some(manifest.into()),
            None,
        )
    }

    /// 编译流程失败。
    pub fn compile_failed(message: impl Into<String>) -> Self {
        Self::new(LegionDiagnosticKind::CompileFailed, message, None, None)
    }

    /// 稳定机器码（只读）。
    pub fn code(&self) -> &str {
        &self.code
    }

    /// 所属阶段（只读）。
    pub fn stage(&self) -> LegionStage {
        self.stage
    }

    /// 严重级别（只读）。
    pub fn severity(&self) -> LegionSeverity {
        self.severity
    }

    /// 事实所有者（只读）。
    pub fn owner(&self) -> &str {
        &self.owner
    }

    /// 用户可见说明（只读）。
    pub fn message(&self) -> &str {
        &self.message
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 已对外的机器码是独立期望值：变体重命名或内部实现调整都不得改动它们。
    #[test]
    fn diagnostic_kinds_pin_their_published_codes() {
        assert_eq!(LegionDiagnosticKind::PlanNoSourceFiles.code(), "legion.plan.no_source_files");
        assert_eq!(LegionDiagnosticKind::CompileFailed.code(), "legion.compile.failed");
    }

    #[test]
    fn diagnostics_derive_stage_severity_and_owner_from_the_kind() {
        let plan = LegionDiagnostic::no_source_files("legion.von");
        assert_eq!(plan.code(), "legion.plan.no_source_files");
        assert_eq!(plan.stage(), LegionStage::Plan);
        assert_eq!(plan.severity(), LegionSeverity::Error);
        assert_eq!(plan.owner(), "legion::workspace::planner");
        assert_eq!(plan.message(), "构建计划下没有任何源码文件");

        let compile = LegionDiagnostic::compile_failed("boom");
        assert_eq!(compile.code(), "legion.compile.failed");
        assert_eq!(compile.stage(), LegionStage::Compile);
        assert_eq!(compile.severity(), LegionSeverity::Error);
        assert_eq!(compile.owner(), "legion::compile");
    }
}
