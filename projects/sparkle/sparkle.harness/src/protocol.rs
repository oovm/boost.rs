//! 调度器与产品测试 worker 之间的版本化进程协议。
//!
//! 调度器为每个任务写入独立请求文件并以 `--request <path>` 交给 worker；worker 在构造任何会话前
//! 必须校验协议版本。产品测试包只需读取请求、按 `case` 构造自身场景并写报告，不依赖 harness 内部类型。

use crate::{
    json,
    scenario::{HarnessError, TestMode},
};

/// 协议 schema 标识。
pub const PROTOCOL_SCHEMA: &str = "sparkle.harness.protocol/v1";

/// 当前协议版本；不兼容版本在建会话前拒绝。
pub const PROTOCOL_VERSION: u32 = 1;

/// 调度器写给 worker 的版本化请求。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerRequest {
    /// 协议 schema。
    pub schema: String,
    /// 协议版本。
    pub protocol_version: u32,
    /// 调度任务 ID。
    pub task_id: String,
    /// 产品标识。
    pub product: String,
    /// 产品构建身份。
    pub build: String,
    /// 用例标识（worker 据此选择场景）。
    pub case: String,
    /// 测试模式。
    pub mode: TestMode,
    /// 随机种子。
    pub seed: u64,
    /// 墙钟预算（毫秒）。
    pub timeout_ms: u64,
    /// 用例前置输入要求；缺失时 worker 必须报告 `blocked`。
    pub requires: Vec<String>,
    /// worker 报告写入路径。
    pub report_path: String,
}

impl WorkerRequest {
    /// 序列化为紧凑 JSON。
    pub fn to_json(&self) -> String {
        format!(
            "{{\"schema\":{},\"protocol_version\":{},\"task_id\":{},\"product\":{},\"build\":{},\"case\":{},\"mode\":{},\"seed\":{},\"timeout_ms\":{},\"requires\":{},\"report_path\":{}}}",
            json::escape(&self.schema),
            self.protocol_version,
            json::escape(&self.task_id),
            json::escape(&self.product),
            json::escape(&self.build),
            json::escape(&self.case),
            json::escape(self.mode.as_str()),
            self.seed,
            self.timeout_ms,
            json::string_array(&self.requires),
            json::escape(&self.report_path)
        )
    }

    /// 解析并校验 schema 与版本；不兼容版本返回 [`HarnessError::Unsupported`]。
    pub fn from_json(input: &str) -> Result<Self, HarnessError> {
        let value = json::parse(input).map_err(|err| HarnessError::InvalidSpec(format!("invalid worker request JSON: {err}")))?;
        let object = value.as_object().ok_or_else(|| HarnessError::InvalidSpec("worker request must be an object".to_string()))?;
        let schema = object
            .get("schema")
            .and_then(json::Value::as_str)
            .ok_or_else(|| HarnessError::InvalidSpec("worker request `schema` must be a string".to_string()))?;
        if schema != PROTOCOL_SCHEMA {
            return Err(HarnessError::Unsupported(format!("worker protocol schema `{schema}` is not `{PROTOCOL_SCHEMA}`")));
        }
        let protocol_version = object
            .get("protocol_version")
            .and_then(json::Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(|| HarnessError::InvalidSpec("worker request `protocol_version` must be a u32".to_string()))?;
        if protocol_version != PROTOCOL_VERSION {
            return Err(HarnessError::Unsupported(format!(
                "worker protocol version {protocol_version} is incompatible with supported version {PROTOCOL_VERSION}"
            )));
        }
        let string = |key: &str| -> Result<String, HarnessError> {
            object
                .get(key)
                .and_then(json::Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| HarnessError::InvalidSpec(format!("worker request `{key}` must be a string")))
        };
        let mode_name = string("mode")?;
        let mode = TestMode::parse_name(&mode_name)
            .ok_or_else(|| HarnessError::InvalidSpec(format!("unknown test mode `{mode_name}` in worker request")))?;
        let seed = object
            .get("seed")
            .and_then(json::Value::as_u64)
            .ok_or_else(|| HarnessError::InvalidSpec("worker request `seed` must be an unsigned integer".to_string()))?;
        let timeout_ms = object
            .get("timeout_ms")
            .and_then(json::Value::as_u64)
            .ok_or_else(|| HarnessError::InvalidSpec("worker request `timeout_ms` must be an unsigned integer".to_string()))?;
        let requires = object
            .get("requires")
            .and_then(json::Value::as_array)
            .ok_or_else(|| HarnessError::InvalidSpec("worker request `requires` must be an array".to_string()))?
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| HarnessError::InvalidSpec("worker request `requires` entries must be strings".to_string()))
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            schema: PROTOCOL_SCHEMA.to_string(),
            protocol_version,
            task_id: string("task_id")?,
            product: string("product")?,
            build: string("build")?,
            case: string("case")?,
            mode,
            seed,
            timeout_ms,
            requires,
            report_path: string("report_path")?,
        })
    }
}
