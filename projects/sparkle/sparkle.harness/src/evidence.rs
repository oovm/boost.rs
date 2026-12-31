//! 统一正式证据 schema 与独立验证器。
//!
//! 产品测试只能生成报告，不能自行宣布通过；本模块在不信任报告内容的前提下重新解析
//! JSON、检查构建/运行/断言/快照身份与产物长度和 SHA-256，拒绝非法 JSON、空几何、
//! 旧构建产物、失败退出码、空断言和缺失/篡改产物。

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

/// 正式证据报告 schema。
pub const EVIDENCE_SCHEMA: &str = "sparkle.harness.evidence/v2";

/// 构建身份。字段含义由产品构建脚本写入，但长度与合法性由验证器独立检查。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceBuild {
    /// 产品源码提交（40 位小写十六进制）。
    pub product_commit: String,
    /// 构建时工作树是否 dirty；正式证据必须为 false。
    pub worktree_dirty: bool,
    /// 构建时实际源码树 SHA-256（64 位小写十六进制）。
    pub source_tree_sha256: String,
    /// 构建时 Cargo.lock SHA-256（64 位小写十六进制）。
    pub cargo_lock_sha256: String,
    /// 消费的 Boost 固定修订（40 位小写十六进制）。
    pub boost_rev: String,
    /// 启用特性，例如 `dx12`。
    pub features: String,
    /// 目标三元组。
    pub target: String,
    /// 构建 rustc 版本。
    pub rustc_version: String,
    /// 运行二进制 SHA-256（64 位小写十六进制）。
    pub binary_sha256: String,
}

/// 运行身份、快照身份与断言计数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceRun {
    /// 唯一运行标识（非空）。
    pub run_id: String,
    /// 实际消费的运行时身份（产品 + 引擎版本/修订）。
    pub runtime_identity: String,
    /// 会话身份（SessionDescriptor 的组合身份）。
    pub session_identity: String,
    /// 已提交逻辑步数。
    pub steps_committed: u64,
    /// 整数照明步。
    pub light_step: u64,
    /// 实际消费呈现快照的摘要。
    pub presentation_digest: String,
    /// 断言总数；必须大于 0。
    pub assertions_total: u64,
    /// 通过断言数；必须等于总数。
    pub assertions_passed: u64,
}

/// 非空几何摘要；全零表示空场景，不能作为正式证据。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EvidenceGeometry {
    /// 渲染对象数。
    pub objects: u64,
    /// 顶点数。
    pub vertices: u64,
    /// 三角形数。
    pub triangles: u64,
}

/// 单个证据产物。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceArtifact {
    /// 文件名（不含目录，拒绝绝对路径和路径穿越）。
    pub name: String,
    /// 字节长度，必须大于 0。
    pub bytes: u64,
    /// SHA-256（64 位小写十六进制）。
    pub sha256: String,
}

/// 统一正式证据报告。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceReport {
    /// 固定 schema 标识。
    pub schema: String,
    /// 产品标识。
    pub product: String,
    /// 用例标识。
    pub case: String,
    /// 运行模式。
    pub mode: String,
    /// 用例状态；正式通过必须为 `passed`。
    pub status: String,
    /// 进程退出码；正式通过必须为 0。
    pub exit_code: i32,
    /// 构建身份。
    pub build: EvidenceBuild,
    /// 运行身份。
    pub run: EvidenceRun,
    /// 几何摘要。
    pub geometry: EvidenceGeometry,
    /// 证据产物。
    pub artifacts: Vec<EvidenceArtifact>,
}

/// 独立验证要求。
#[derive(Debug, Clone, Default)]
pub struct EvidenceRequirements {
    /// 若给出，报告的产品提交必须等于该值（拒绝旧产物）。
    pub expected_product_commit: Option<String>,
    /// 若给出，报告的 Boost 修订必须等于该值。
    pub expected_boost_rev: Option<String>,
    /// 若给出，报告的二进制 SHA-256 必须等于该值。
    pub expected_binary_sha256: Option<String>,
    /// 若给出，产物文件必须存在于该目录并逐一核对长度与 SHA-256。
    pub artifact_root: Option<std::path::PathBuf>,
}

/// 验证通过后的摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceSummary {
    /// 产品标识。
    pub product: String,
    /// 用例标识。
    pub case: String,
    /// 验证的产物数量。
    pub artifacts: usize,
}

/// 证据验证失败。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceError(pub String);

impl fmt::Display for EvidenceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for EvidenceError {}

fn err(message: impl Into<String>) -> EvidenceError {
    EvidenceError(message.into())
}

fn escape(value: &str) -> String {
    crate::json::escape(value)
}

impl EvidenceReport {
    /// 输出机器可读的单行 JSON。
    pub fn to_json(&self) -> String {
        let artifacts = self
            .artifacts
            .iter()
            .map(|artifact| {
                format!(
                    "{{\"name\":{},\"bytes\":{},\"sha256\":{}}}",
                    escape(&artifact.name),
                    artifact.bytes,
                    escape(&artifact.sha256)
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        format!(
            "{{\"schema\":{},\"product\":{},\"case\":{},\"mode\":{},\"status\":{},\"exit_code\":{},\"build\":{{\"product_commit\":{},\"worktree_dirty\":{},\"source_tree_sha256\":{},\"cargo_lock_sha256\":{},\"boost_rev\":{},\"features\":{},\"target\":{},\"rustc_version\":{},\"binary_sha256\":{}}},\"run\":{{\"run_id\":{},\"runtime_identity\":{},\"session_identity\":{},\"steps_committed\":{},\"light_step\":{},\"presentation_digest\":{},\"assertions_total\":{},\"assertions_passed\":{}}},\"geometry\":{{\"objects\":{},\"vertices\":{},\"triangles\":{}}},\"artifacts\":[{}]}}",
            escape(&self.schema),
            escape(&self.product),
            escape(&self.case),
            escape(&self.mode),
            escape(&self.status),
            self.exit_code,
            escape(&self.build.product_commit),
            crate::json::bool_str(self.build.worktree_dirty),
            escape(&self.build.source_tree_sha256),
            escape(&self.build.cargo_lock_sha256),
            escape(&self.build.boost_rev),
            escape(&self.build.features),
            escape(&self.build.target),
            escape(&self.build.rustc_version),
            escape(&self.build.binary_sha256),
            escape(&self.run.run_id),
            escape(&self.run.runtime_identity),
            escape(&self.run.session_identity),
            self.run.steps_committed,
            self.run.light_step,
            escape(&self.run.presentation_digest),
            self.run.assertions_total,
            self.run.assertions_passed,
            self.geometry.objects,
            self.geometry.vertices,
            self.geometry.triangles,
            artifacts
        )
    }
}

/// 独立验证 JSON 报告文本。可选 `root` 用于核对磁盘产物；`requirements` 用于拒绝旧产物。
pub fn verify_evidence_json(
    text: &str,
    requirements: &EvidenceRequirements,
) -> Result<EvidenceSummary, EvidenceError> {
    let value = parse_json(text).map_err(|message| err(format!("invalid evidence JSON: {message}")))?;
    let root = obj(&value, "report")?;
    if string(root, "schema")? != EVIDENCE_SCHEMA {
        return Err(err(format!(
            "unsupported evidence schema: expected {EVIDENCE_SCHEMA}, got {}",
            string(root, "schema")?
        )));
    }
    let product = non_empty(root, "product")?;
    let case = non_empty(root, "case")?;
    let _mode = non_empty(root, "mode")?;
    let status = string(root, "status")?;
    if status != "passed" {
        return Err(err(format!("case status is `{status}`, not `passed`")));
    }
    let exit_code = integer(root, "exit_code")?;
    if exit_code != 0 {
        return Err(err(format!("process exit_code is {exit_code}, expected 0")));
    }
    let build = obj(field(root, "build")?, "build")?;
    let product_commit = string(build, "product_commit")?;
    require_hex(&product_commit, 40, "build.product_commit")?;
    if boolean(build, "worktree_dirty")? {
        return Err(err("build.worktree_dirty is true; formal evidence requires clean build"));
    }
    let source_tree_sha256 = string(build, "source_tree_sha256")?;
    let cargo_lock_sha256 = string(build, "cargo_lock_sha256")?;
    let binary_sha256 = string(build, "binary_sha256")?;
    require_hex(&source_tree_sha256, 64, "build.source_tree_sha256")?;
    require_hex(&cargo_lock_sha256, 64, "build.cargo_lock_sha256")?;
    let boost_rev = string(build, "boost_rev")?;
    require_hex(&boost_rev, 40, "build.boost_rev")?;
    require_hex(&binary_sha256, 64, "build.binary_sha256")?;
    for key in ["features", "target", "rustc_version"] {
        let value = non_empty(build, key)?;
        if value == "unknown" {
            return Err(err(format!("build.{key} is unknown")));
        }
    }
    if let Some(expected) = &requirements.expected_product_commit {
        if product_commit != *expected {
            return Err(err(format!(
                "stale product build: report {product_commit} != expected {expected}"
            )));
        }
    }
    if let Some(expected) = &requirements.expected_boost_rev {
        if boost_rev != *expected {
            return Err(err(format!(
                "stale Boost revision: report {boost_rev} != expected {expected}"
            )));
        }
    }
    if let Some(expected) = &requirements.expected_binary_sha256 {
        if binary_sha256 != *expected {
            return Err(err(format!(
                "stale binary: report {binary_sha256} != expected {expected}"
            )));
        }
    }
    let run = obj(field(root, "run")?, "run")?;
    let _run_id = non_empty(run, "run_id")?;
    let _runtime_identity = non_empty(run, "runtime_identity")?;
    let _session_identity = non_empty(run, "session_identity")?;
    let steps_committed = non_negative(run, "steps_committed")?;
    let _light_step = non_negative(run, "light_step")?;
    if steps_committed == 0 {
        return Err(err("run.steps_committed is 0; formal evidence requires a committed session"));
    }
    let presentation_digest = non_empty(run, "presentation_digest")?;
    if presentation_digest == "unknown" {
        return Err(err("run.presentation_digest is unknown"));
    }
    if !presentation_digest.bytes().all(|b| b.is_ascii_hexdigit()) || presentation_digest.len() < 16 {
        return Err(err("run.presentation_digest is not a hex digest"));
    }
    let assertions_total = non_negative(run, "assertions_total")?;
    let assertions_passed = non_negative(run, "assertions_passed")?;
    if assertions_total == 0 {
        return Err(err("run.assertions_total is 0; a case without assertions cannot pass"));
    }
    if assertions_passed != assertions_total {
        return Err(err(format!(
            "assertions passed {assertions_passed} != total {assertions_total}"
        )));
    }
    let geometry = obj(field(root, "geometry")?, "geometry")?;
    let objects = non_negative(geometry, "objects")?;
    let vertices = non_negative(geometry, "vertices")?;
    let triangles = non_negative(geometry, "triangles")?;
    if objects == 0 || vertices == 0 || triangles == 0 {
        return Err(err(format!(
            "empty geometry: objects={objects} vertices={vertices} triangles={triangles}"
        )));
    }
    let artifacts = array(field(root, "artifacts")?, "artifacts")?;
    if artifacts.is_empty() {
        return Err(err("artifacts is empty; formal evidence must bind at least one artifact"));
    }
    let mut names = std::collections::BTreeSet::new();
    for (index, artifact) in artifacts.iter().enumerate() {
        let item = obj(artifact, &format!("artifacts[{index}]"))?;
        let name = non_empty(item, "name")?;
        if Path::new(&name).components().count() != 1
            || Path::new(&name).is_absolute()
            || name == "."
            || name == ".."
            || name.contains('/')
            || name.contains('\\')
        {
            return Err(err(format!("artifact name `{name}` must be a plain file name")));
        }
        if !names.insert(name.clone()) {
            return Err(err(format!("duplicate artifact name `{name}`")));
        }
        let bytes = non_negative(item, "bytes")?;
        if bytes == 0 {
            return Err(err(format!("artifact `{name}` is empty")));
        }
        let sha256 = string(item, "sha256")?;
        require_hex(&sha256, 64, &format!("artifact `{name}` sha256"))?;
        if let Some(root_dir) = &requirements.artifact_root {
            let path = root_dir.join(&name);
            let data = std::fs::read(&path)
                .map_err(|e| err(format!("artifact `{name}` missing at {}: {e}", path.display())))?;
            if data.len() as u64 != bytes {
                return Err(err(format!(
                    "artifact `{name}` length mismatch: report {bytes}, disk {}",
                    data.len()
                )));
            }
            let actual = sha256_hex(&data);
            if actual != sha256 {
                return Err(err(format!(
                    "artifact `{name}` sha256 mismatch: report {sha256}, disk {actual}"
                )));
            }
        }
    }
    Ok(EvidenceSummary {
        product,
        case,
        artifacts: artifacts.len(),
    })
}

/// 从磁盘读取并独立验证报告文件。
pub fn verify_evidence_file(
    path: &Path,
    requirements: &EvidenceRequirements,
) -> Result<EvidenceSummary, EvidenceError> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| err(format!("failed to read evidence {}: {e}", path.display())))?;
    verify_evidence_json(&text, requirements)
}

fn field<'a>(map: &'a BTreeMap<String, JsonValue>, key: &str) -> Result<&'a JsonValue, EvidenceError> {
    map.get(key)
        .ok_or_else(|| err(format!("missing required field `{key}`")))
}

fn obj<'a>(value: &'a JsonValue, what: &str) -> Result<&'a BTreeMap<String, JsonValue>, EvidenceError> {
    match value {
        JsonValue::Object(map) => Ok(map),
        _ => Err(err(format!("{what} must be a JSON object"))),
    }
}

fn array<'a>(value: &'a JsonValue, what: &str) -> Result<&'a Vec<JsonValue>, EvidenceError> {
    match value {
        JsonValue::Array(items) => Ok(items),
        _ => Err(err(format!("{what} must be a JSON array"))),
    }
}

fn string(map: &BTreeMap<String, JsonValue>, key: &str) -> Result<String, EvidenceError> {
    match field(map, key)? {
        JsonValue::String(value) => Ok(value.clone()),
        _ => Err(err(format!("field `{key}` must be a string"))),
    }
}

fn non_empty(map: &BTreeMap<String, JsonValue>, key: &str) -> Result<String, EvidenceError> {
    let value = string(map, key)?;
    if value.trim().is_empty() {
        return Err(err(format!("field `{key}` must not be empty")));
    }
    Ok(value)
}

fn boolean(map: &BTreeMap<String, JsonValue>, key: &str) -> Result<bool, EvidenceError> {
    match field(map, key)? {
        JsonValue::Bool(value) => Ok(*value),
        _ => Err(err(format!("field `{key}` must be a boolean"))),
    }
}

fn integer(map: &BTreeMap<String, JsonValue>, key: &str) -> Result<i64, EvidenceError> {
    match field(map, key)? {
        JsonValue::Number(value) => Ok(*value),
        _ => Err(err(format!("field `{key}` must be an integer"))),
    }
}

fn non_negative(map: &BTreeMap<String, JsonValue>, key: &str) -> Result<u64, EvidenceError> {
    let value = integer(map, key)?;
    u64::try_from(value).map_err(|_| err(format!("field `{key}` must be non-negative")))
}

fn require_hex(value: &str, length: usize, what: &str) -> Result<(), EvidenceError> {
    if value.len() != length
        || !value.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        || value.bytes().all(|b| b == b'0')
    {
        return Err(err(format!(
            "{what} must be {length} lowercase hex characters and not an all-zero placeholder"
        )));
    }
    Ok(())
}

fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in w.iter_mut().take(16).enumerate() {
            let j = i * 4;
            *word = u32::from_be_bytes([chunk[j], chunk[j + 1], chunk[j + 2], chunk[j + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut out = String::with_capacity(64);
    for word in h {
        out.push_str(&format!("{word:08x}"));
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum JsonValue {
    Null,
    Bool(bool),
    Number(i64),
    String(String),
    Array(Vec<JsonValue>),
    Object(BTreeMap<String, JsonValue>),
}

/// 严格 JSON 解析器：拒绝尾逗号、未转义控制字符、重复键、尾随输入和非整数数字。
fn parse_json(text: &str) -> Result<JsonValue, String> {
    let mut parser = JsonParser {
        bytes: text.as_bytes(),
        pos: 0,
    };
    parser.skip_ws();
    let value = parser.value()?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err(format!("trailing input at byte {}", parser.pos));
    }
    Ok(value)
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl JsonParser<'_> {
    fn skip_ws(&mut self) {
        while matches!(self.bytes.get(self.pos), Some(b' ' | b'\n' | b'\r' | b'\t')) {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn expect(&mut self, byte: u8) -> Result<(), String> {
        if self.peek() == Some(byte) {
            self.pos += 1;
            Ok(())
        } else {
            Err(format!("expected `{}` at byte {}", byte as char, self.pos))
        }
    }

    fn value(&mut self) -> Result<JsonValue, String> {
        self.skip_ws();
        match self.peek() {
            Some(b'{') => self.object(),
            Some(b'[') => self.array(),
            Some(b'"') => Ok(JsonValue::String(self.string()?)),
            Some(b't') => self.literal("true", JsonValue::Bool(true)),
            Some(b'f') => self.literal("false", JsonValue::Bool(false)),
            Some(b'n') => self.literal("null", JsonValue::Null),
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(other) => Err(format!("unexpected byte 0x{other:02x} at byte {}", self.pos)),
            None => Err("unexpected end of input".to_string()),
        }
    }

    fn literal(&mut self, word: &str, value: JsonValue) -> Result<JsonValue, String> {
        if self.bytes[self.pos..].starts_with(word.as_bytes()) {
            self.pos += word.len();
            Ok(value)
        } else {
            Err(format!("invalid literal at byte {}", self.pos))
        }
    }

    fn object(&mut self) -> Result<JsonValue, String> {
        self.expect(b'{')?;
        let mut map = BTreeMap::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(map));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err(format!("object key must be a string at byte {}", self.pos));
            }
            let key = self.string()?;
            self.skip_ws();
            self.expect(b':')?;
            let value = self.value()?;
            if map.insert(key.clone(), value).is_some() {
                return Err(format!("duplicate object key `{key}`"));
            }
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                    self.skip_ws();
                    if self.peek() == Some(b'}') {
                        return Err(format!("trailing comma at byte {}", self.pos));
                    }
                }
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Object(map));
                }
                _ => return Err(format!("expected `,` or `}}` at byte {}", self.pos)),
            }
        }
    }

    fn array(&mut self) -> Result<JsonValue, String> {
        self.expect(b'[')?;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            items.push(self.value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                    self.skip_ws();
                    if self.peek() == Some(b']') {
                        return Err(format!("trailing comma at byte {}", self.pos));
                    }
                }
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Array(items));
                }
                _ => return Err(format!("expected `,` or `]` at byte {}", self.pos)),
            }
        }
    }

    fn string(&mut self) -> Result<String, String> {
        self.expect(b'"')?;
        let mut out = String::new();
        loop {
            let Some(byte) = self.peek() else {
                return Err("unterminated string".to_string());
            };
            self.pos += 1;
            match byte {
                b'"' => return Ok(out),
                b'\\' => {
                    let Some(escape) = self.peek() else {
                        return Err("unterminated escape".to_string());
                    };
                    self.pos += 1;
                    match escape {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let first = self.hex4()?;
                            let code = if (0xD800..=0xDBFF).contains(&first) {
                                if self.peek() != Some(b'\\') {
                                    return Err("missing low surrogate".to_string());
                                }
                                self.pos += 1;
                                if self.peek() != Some(b'u') {
                                    return Err("missing low surrogate escape".to_string());
                                }
                                self.pos += 1;
                                let second = self.hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&second) {
                                    return Err("invalid low surrogate".to_string());
                                }
                                0x10000 + ((first - 0xD800) << 10) + (second - 0xDC00)
                            } else if (0xDC00..=0xDFFF).contains(&first) {
                                return Err("unexpected low surrogate".to_string());
                            } else {
                                first
                            };
                            out.push(char::from_u32(code).ok_or_else(|| "invalid unicode escape".to_string())?);
                        }
                        other => return Err(format!("invalid escape `\\{}`", other as char)),
                    }
                }
                0x00..=0x1F => return Err(format!("unescaped control character at byte {}", self.pos)),
                byte if byte < 0x80 => out.push(byte as char),
                _ => {
                    // UTF-8 多字节：回退到字符边界，按严格 UTF-8 解码。
                    let start = self.pos - 1;
                    let ch = std::str::from_utf8(&self.bytes[start..])
                        .map_err(|_| "invalid UTF-8".to_string())?
                        .chars()
                        .next()
                        .ok_or_else(|| "invalid UTF-8".to_string())?;
                    self.pos = start + ch.len_utf8();
                    out.push(ch);
                }
            }
        }
    }

    fn hex4(&mut self) -> Result<u32, String> {
        if self.pos + 4 > self.bytes.len() {
            return Err("short unicode escape".to_string());
        }
        let text = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4]).map_err(|_| "bad unicode escape")?;
        let value = u32::from_str_radix(text, 16).map_err(|_| "bad unicode escape")?;
        self.pos += 4;
        Ok(value)
    }

    fn number(&mut self) -> Result<JsonValue, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let digits_start = self.pos;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        if self.pos == digits_start {
            return Err(format!("invalid number at byte {start}"));
        }
        if self.pos - digits_start > 1 && self.bytes[digits_start] == b'0' {
            return Err(format!("leading zero in number at byte {start}"));
        }
        if matches!(self.peek(), Some(b'.' | b'e' | b'E')) {
            return Err(format!("evidence numbers must be integers at byte {start}"));
        }
        let text = std::str::from_utf8(&self.bytes[start..self.pos]).unwrap_or_default();
        let value = text
            .parse::<i64>()
            .map_err(|_| format!("integer out of range at byte {start}"))?;
        Ok(JsonValue::Number(value))
    }
}
