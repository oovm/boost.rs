//! 产品清单发现、任务展开与按清单启动 worker。
//!
//! 协调器只读取清单，不导入任何产品动态库；每个产品登记构建身份、协议版本、测试包入口、
//! 能力模式与用例。清单解析失败、空套件、重复身份与未计划依赖都必须显式报错，不能静默忽略。

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    process::Command,
};

use crate::{
    json,
    protocol::PROTOCOL_VERSION,
    scenario::{HarnessError, TestMode},
    schedule::{TaskSpec, WorkerLauncher},
};

/// 清单 schema 标识。
pub const CATALOG_SCHEMA: &str = "sparkle.harness.catalog/v1";

/// 单个用例清单项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaseManifest {
    /// 用例标识（产品内唯一）。
    pub case: String,
    /// 该用例提供的模式；为空时继承产品模式。
    pub modes: Vec<TestMode>,
    /// 默认随机种子。
    pub seed: u64,
    /// 覆盖产品的超时毫秒。
    pub timeout_ms: Option<u64>,
    /// 用例前置输入要求（如环境变量、安装目录）；交给 worker 判定是否 `blocked`。
    pub requires: Vec<String>,
    /// 依赖的用例；可写 `case`（同一模式）或 `case@mode`（指定模式）。
    pub depends_on: Vec<String>,
}

/// 单个产品清单项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProductManifest {
    /// 产品标识。
    pub product: String,
    /// 构建身份（修订、归档指纹等），随协议请求传给 worker。
    pub build: String,
    /// 产品测试包实现的协议版本；与当前版本不一致时任务在启动前被拒绝为 `unsupported`。
    pub protocol_version: u32,
    /// 测试包 worker 入口程序（路径或 PATH 中的名称）。
    pub entry: String,
    /// 入口程序固定前缀参数。
    pub args: Vec<String>,
    /// 产品支持的默认模式集合。
    pub modes: Vec<TestMode>,
    /// 产品默认超时毫秒。
    pub timeout_ms: u64,
    /// 已登记用例；不能为空。
    pub cases: Vec<CaseManifest>,
    /// 资源预算：同一产品允许的最大并发任务数；`None` 表示只受调度器全局槽位限制。
    pub max_parallel: Option<u32>,
}

/// 产品清单。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Catalog {
    /// schema 标识。
    pub schema: String,
    /// 已登记产品。
    pub products: Vec<ProductManifest>,
}

/// 任务规划请求。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlanRequest {
    /// 只规划该产品；`None` 表示全部产品。
    pub product: Option<String>,
    /// 只规划该用例；`None` 表示所选产品的全部用例。
    pub case: Option<String>,
    /// 只规划该模式；显式指定时可包含离屏、桌面、设备与安装等专项模式。
    pub mode: Option<TestMode>,
    /// 覆盖清单里的默认种子。
    pub seed: Option<u64>,
    /// 未显式指定模式时，是否把非默认批处理模式也纳入。
    pub include_special_modes: bool,
}

impl PlanRequest {
    /// 规划清单中全部产品的默认无设备套件。
    pub fn all() -> Self {
        Self::default()
    }
}

impl Catalog {
    /// 从 JSON 文本解析并校验清单。
    pub fn from_json(input: &str) -> Result<Self, HarnessError> {
        let value = json::parse(input).map_err(|err| HarnessError::InvalidSpec(format!("invalid catalog JSON: {err}")))?;
        let object = value.as_object().ok_or_else(|| HarnessError::InvalidSpec("catalog must be a JSON object".to_string()))?;
        let schema = object
            .get("schema")
            .and_then(json::Value::as_str)
            .ok_or_else(|| HarnessError::InvalidSpec("catalog `schema` must be a string".to_string()))?
            .to_string();
        if schema != CATALOG_SCHEMA {
            return Err(HarnessError::InvalidSpec(format!("catalog schema `{schema}` is not `{CATALOG_SCHEMA}`")));
        }
        let products_value = object
            .get("products")
            .and_then(json::Value::as_array)
            .ok_or_else(|| HarnessError::InvalidSpec("catalog `products` must be an array".to_string()))?;
        let mut products = Vec::with_capacity(products_value.len());
        for item in products_value {
            products.push(parse_product(item)?);
        }
        let catalog = Self { schema, products };
        catalog.validate()?;
        Ok(catalog)
    }

    /// 从文件读取清单。
    pub fn load(path: &Path) -> Result<Self, HarnessError> {
        let text =
            fs::read_to_string(path).map_err(|err| HarnessError::InvalidSpec(format!("cannot read catalog {}: {err}", path.display())))?;
        Self::from_json(&text)
    }

    /// 校验身份、协议字段、用例集合与依赖引用。
    pub fn validate(&self) -> Result<(), HarnessError> {
        if self.schema != CATALOG_SCHEMA {
            return Err(HarnessError::InvalidSpec(format!("catalog schema `{}` is not `{CATALOG_SCHEMA}`", self.schema)));
        }
        if self.products.is_empty() {
            return Err(HarnessError::InvalidSpec("catalog has no registered products".to_string()));
        }
        let mut seen_products = BTreeSet::new();
        for product in &self.products {
            if product.product.trim().is_empty() {
                return Err(HarnessError::InvalidSpec("product id must not be empty".to_string()));
            }
            if !seen_products.insert(product.product.clone()) {
                return Err(HarnessError::InvalidSpec(format!("duplicate product id `{}`", product.product)));
            }
            if product.build.trim().is_empty() {
                return Err(HarnessError::InvalidSpec(format!("product `{}` has empty build identity", product.product)));
            }
            if product.entry.trim().is_empty() {
                return Err(HarnessError::InvalidSpec(format!("product `{}` has empty test entry", product.product)));
            }
            if product.protocol_version == 0 {
                return Err(HarnessError::InvalidSpec(format!("product `{}` has invalid protocol version 0", product.product)));
            }
            if product.timeout_ms == 0 {
                return Err(HarnessError::InvalidSpec(format!("product `{}` timeout must be greater than zero", product.product)));
            }
            if product.modes.is_empty() {
                return Err(HarnessError::InvalidSpec(format!("product `{}` declares no modes", product.product)));
            }
            if product.cases.is_empty() {
                return Err(HarnessError::InvalidSpec(format!("product `{}` has an empty test suite", product.product)));
            }
            let mut case_names = BTreeSet::new();
            for case in &product.cases {
                if case.case.trim().is_empty() {
                    return Err(HarnessError::InvalidSpec(format!("product `{}` has a case with empty id", product.product)));
                }
                if !case_names.insert(case.case.clone()) {
                    return Err(HarnessError::InvalidSpec(format!("product `{}` has duplicate case `{}`", product.product, case.case)));
                }
                if case.timeout_ms == Some(0) {
                    return Err(HarnessError::InvalidSpec(format!(
                        "product `{}` case `{}` timeout must be greater than zero",
                        product.product, case.case
                    )));
                }
                for mode in &case.modes {
                    if !product.modes.contains(mode) {
                        return Err(HarnessError::InvalidSpec(format!(
                            "product `{}` case `{}` offers mode `{}` that the product does not declare",
                            product.product,
                            case.case,
                            mode.as_str()
                        )));
                    }
                }
            }
            for case in &product.cases {
                for dep in &case.depends_on {
                    let dep_case = dep.split('@').next().unwrap_or("");
                    if dep_case == case.case && !dep.contains('@') {
                        return Err(HarnessError::InvalidSpec(format!("product `{}` case `{}` depends on itself", product.product, case.case)));
                    }
                    if !case_names.contains(dep_case) {
                        return Err(HarnessError::InvalidSpec(format!(
                            "product `{}` case `{}` depends on unknown case `{dep}`",
                            product.product, case.case
                        )));
                    }
                }
            }
        }
        Ok(())
    }

    /// 按请求展开为可调度任务；未匹配任何任务或依赖未被规划时返回错误。
    pub fn plan(&self, request: &PlanRequest) -> Result<Vec<TaskSpec>, HarnessError> {
        if let Some(product_id) = &request.product
            && !self.products.iter().any(|product| &product.product == product_id)
        {
            return Err(HarnessError::InvalidSpec(format!("unknown product `{product_id}`")));
        }
        let mut selected: Vec<(&ProductManifest, &CaseManifest, TestMode)> = Vec::new();
        for product in &self.products {
            if request.product.as_ref().is_some_and(|id| id != &product.product) {
                continue;
            }
            let mut product_matched_case = false;
            for case in &product.cases {
                if request.case.as_ref().is_some_and(|id| id != &case.case) {
                    continue;
                }
                product_matched_case = true;
                let offered = if case.modes.is_empty() { &product.modes } else { &case.modes };
                if let Some(mode) = request.mode {
                    if !offered.contains(&mode) {
                        continue;
                    }
                    selected.push((product, case, mode));
                }
                else {
                    for &mode in offered {
                        if mode.default_batch() || request.include_special_modes {
                            selected.push((product, case, mode));
                        }
                    }
                }
            }
            if request.case.is_some() && !product_matched_case {
                return Err(HarnessError::InvalidSpec(format!(
                    "product `{}` has no case `{}`",
                    product.product,
                    request.case.as_deref().unwrap_or_default()
                )));
            }
        }
        if selected.is_empty() {
            let detail = match (&request.product, &request.case, request.mode) {
                (product, case, Some(mode)) => format!(
                    "no tasks matched product={} case={} mode={}",
                    product.as_deref().unwrap_or("*"),
                    case.as_deref().unwrap_or("*"),
                    mode.as_str()
                ),
                (product, case, None) => {
                    format!("no tasks matched product={} case={}", product.as_deref().unwrap_or("*"), case.as_deref().unwrap_or("*"))
                }
            };
            return Err(HarnessError::InvalidSpec(detail));
        }
        let mut ids = BTreeSet::new();
        let mut tasks = Vec::with_capacity(selected.len());
        for (product, case, mode) in &selected {
            let id = task_id(&product.product, &case.case, *mode);
            if !ids.insert(id.clone()) {
                return Err(HarnessError::InvalidSpec(format!("duplicate task id `{id}` in catalog plan")));
            }
            let mut task = TaskSpec::new(id, product.product.clone(), case.case.clone(), *mode);
            task.seed = request.seed.unwrap_or(case.seed);
            task.timeout_ms = case.timeout_ms.unwrap_or(product.timeout_ms);
            task.build = product.build.clone();
            task.protocol_version = product.protocol_version;
            task.requires = case.requires.clone();
            tasks.push(task);
        }
        let id_set: BTreeSet<String> = tasks.iter().map(|task| task.id.clone()).collect();
        for (index, (product, case, mode)) in selected.iter().enumerate() {
            let mut depends_on = Vec::new();
            for dep in &case.depends_on {
                let (dep_case, dep_mode) = match dep.split_once('@') {
                    Some((case_id, mode_name)) => {
                        let parsed = TestMode::parse_name(mode_name)
                            .ok_or_else(|| HarnessError::InvalidSpec(format!("case `{}` dependency `{dep}` has unknown mode", case.case)))?;
                        (case_id, parsed)
                    }
                    None => (dep.as_str(), *mode),
                };
                let dep_id = task_id(&product.product, dep_case, dep_mode);
                if dep_id == tasks[index].id {
                    return Err(HarnessError::InvalidSpec(format!("task `{}` depends on itself", tasks[index].id)));
                }
                if !id_set.contains(&dep_id) {
                    return Err(HarnessError::InvalidSpec(format!("task `{}` depends on unplanned task `{dep_id}`", tasks[index].id)));
                }
                depends_on.push(dep_id);
            }
            tasks[index].depends_on = depends_on;
        }
        Ok(tasks)
    }

    /// 按产品 ID 查找清单项。
    pub fn product(&self, product_id: &str) -> Option<&ProductManifest> {
        self.products.iter().find(|product| product.product == product_id)
    }
}

/// 清单任务 ID：`product::case::mode`。
pub fn task_id(product: &str, case: &str, mode: TestMode) -> String {
    format!("{product}::{case}::{}", mode.as_str())
}

/// 按清单构造 worker 启动器；当前协议版本与任务不一致的任务由调度器在建会话前拒绝。
///
/// 入口命令固定附加 `--request <request_path>`；固定前缀参数来自清单 `args`。
#[derive(Debug, Clone, Copy)]
pub struct CatalogLauncher<'a> {
    catalog: &'a Catalog,
}

impl<'a> CatalogLauncher<'a> {
    /// 绑定一份已校验清单。
    pub fn new(catalog: &'a Catalog) -> Self {
        Self { catalog }
    }

    /// 清单引用。
    pub fn catalog(&self) -> &'a Catalog {
        self.catalog
    }
}

impl WorkerLauncher for CatalogLauncher<'_> {
    fn command(&self, task: &TaskSpec, request_path: &Path, _report_path: &Path) -> Command {
        match self.catalog.product(&task.product) {
            Some(product) => {
                let mut command = Command::new(&product.entry);
                command.args(&product.args);
                command.arg("--request").arg(request_path);
                command
            }
            None => Command::new("<missing-catalog-product>"),
        }
    }
}

fn parse_modes(value: &json::Value, context: &str) -> Result<Vec<TestMode>, HarnessError> {
    let array = value.as_array().ok_or_else(|| HarnessError::InvalidSpec(format!("{context} `modes` must be an array")))?;
    let mut modes = Vec::with_capacity(array.len());
    for item in array {
        let name = item.as_str().ok_or_else(|| HarnessError::InvalidSpec(format!("{context} mode entries must be strings")))?;
        let mode = TestMode::parse_name(name).ok_or_else(|| HarnessError::InvalidSpec(format!("{context} has unknown mode `{name}`")))?;
        if modes.contains(&mode) {
            return Err(HarnessError::InvalidSpec(format!("{context} has duplicate mode `{name}`")));
        }
        modes.push(mode);
    }
    Ok(modes)
}

fn parse_string_array(object: &BTreeMap<String, json::Value>, key: &str, context: &str) -> Result<Vec<String>, HarnessError> {
    match object.get(key) {
        None => Ok(Vec::new()),
        Some(value) => value
            .as_array()
            .ok_or_else(|| HarnessError::InvalidSpec(format!("{context} `{key}` must be an array")))?
            .iter()
            .map(|item| {
                item.as_str().map(str::to_string).ok_or_else(|| HarnessError::InvalidSpec(format!("{context} `{key}` entries must be strings")))
            })
            .collect(),
    }
}

fn parse_product(value: &json::Value) -> Result<ProductManifest, HarnessError> {
    let object = value.as_object().ok_or_else(|| HarnessError::InvalidSpec("catalog product entry must be an object".to_string()))?;
    let string = |key: &str| -> Result<String, HarnessError> {
        object
            .get(key)
            .and_then(json::Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| HarnessError::InvalidSpec(format!("catalog product field `{key}` must be a string")))
    };
    let product = string("product")?;
    let context = format!("product `{product}`");
    let build = string("build")?;
    let protocol_version = object
        .get("protocol_version")
        .and_then(json::Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| HarnessError::InvalidSpec(format!("{context} `protocol_version` must be a u32")))?;
    let entry = string("entry")?;
    let args = parse_string_array(object, "args", &context)?;
    let modes = match object.get("modes") {
        Some(value) => parse_modes(value, &context)?,
        None => Vec::new(),
    };
    let timeout_ms = match object.get("timeout_ms") {
        Some(value) => {
            value.as_u64().ok_or_else(|| HarnessError::InvalidSpec(format!("{context} `timeout_ms` must be an unsigned integer")))?
        }
        None => 30_000,
    };
    let max_parallel = match object.get("max_parallel") {
        Some(value) => Some(
            value
                .as_u64()
                .and_then(|v| u32::try_from(v).ok())
                .filter(|v| *v > 0)
                .ok_or_else(|| HarnessError::InvalidSpec(format!("{context} `max_parallel` must be a positive u32")))?,
        ),
        None => None,
    };
    let cases_value = object
        .get("cases")
        .and_then(json::Value::as_array)
        .ok_or_else(|| HarnessError::InvalidSpec(format!("{context} `cases` must be an array")))?;
    let mut cases = Vec::with_capacity(cases_value.len());
    for item in cases_value {
        cases.push(parse_case(item, &context)?);
    }
    Ok(ProductManifest { product, build, protocol_version, entry, args, modes, timeout_ms, cases, max_parallel })
}

fn parse_case(value: &json::Value, product_context: &str) -> Result<CaseManifest, HarnessError> {
    let object = value.as_object().ok_or_else(|| HarnessError::InvalidSpec(format!("{product_context} case entry must be an object")))?;
    let case = object
        .get("case")
        .and_then(json::Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| HarnessError::InvalidSpec(format!("{product_context} case field `case` must be a string")))?;
    let context = format!("{product_context} case `{case}`");
    let modes = match object.get("modes") {
        Some(value) => parse_modes(value, &context)?,
        None => Vec::new(),
    };
    let seed = match object.get("seed") {
        Some(value) => value.as_u64().ok_or_else(|| HarnessError::InvalidSpec(format!("{context} `seed` must be an unsigned integer")))?,
        None => 0,
    };
    let timeout_ms = match object.get("timeout_ms") {
        Some(value) => {
            Some(value.as_u64().ok_or_else(|| HarnessError::InvalidSpec(format!("{context} `timeout_ms` must be an unsigned integer")))?)
        }
        None => None,
    };
    let requires = parse_string_array(object, "requires", &context)?;
    let depends_on = parse_string_array(object, "depends_on", &context)?;
    Ok(CaseManifest { case, modes, seed, timeout_ms, requires, depends_on })
}

/// 当前调度器协议版本，供调用方校验清单时参考。
pub const CURRENT_PROTOCOL_VERSION: u32 = PROTOCOL_VERSION;
