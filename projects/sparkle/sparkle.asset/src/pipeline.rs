//! 资产导入、校验、审阅与发布的稳定契约。

use std::{collections::BTreeMap, path::Path};

/// 资产源描述；只允许可移植的相对路径，不把本机绝对路径带入制品。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetSource {
    /// 稳定逻辑身份。
    pub logical_id: String,
    /// 相对项目根的源路径。
    pub path: String,
    /// 源内容的稳定哈希。
    pub content_hash: u64,
}

impl AssetSource {
    /// 创建源描述并计算稳定内容哈希。
    pub fn new(logical_id: impl Into<String>, path: impl Into<String>, bytes: &[u8]) -> Result<Self, AssetPipelineError> {
        let path = path.into();
        if Path::new(&path).is_absolute() || path.starts_with("\\") || path.as_bytes().get(1) == Some(&b':') {
            return Err(AssetPipelineError::AbsoluteSourcePath { path });
        }
        Ok(Self { logical_id: logical_id.into(), path, content_hash: stable_hash(bytes) })
    }
}

/// 导入器和导入设置；设置顺序不影响配方哈希。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportRecipe {
    /// 导入器标识。
    pub importer: String,
    /// 导入器逻辑版本。
    pub version: u32,
    /// 规范化导入设置。
    pub settings: BTreeMap<String, String>,
}

impl ImportRecipe {
    /// 创建空设置的导入配方。
    pub fn new(importer: impl Into<String>, version: u32) -> Self {
        Self { importer: importer.into(), version, settings: BTreeMap::new() }
    }

    /// 插入或覆盖一个导入设置。
    pub fn set(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.settings.insert(key.into(), value.into());
        self
    }

    /// 计算不受设置插入顺序影响的配方哈希。
    pub fn content_hash(&self) -> u64 {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(self.importer.as_bytes());
        bytes.extend_from_slice(&self.version.to_le_bytes());
        for (key, value) in &self.settings {
            bytes.extend_from_slice(key.as_bytes());
            bytes.push(0);
            bytes.extend_from_slice(value.as_bytes());
            bytes.push(0);
        }
        stable_hash(&bytes)
    }
}

/// 资产预算。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AssetBudget {
    /// 最大三角形数。
    pub max_triangles: u32,
    /// 最大顶点数。
    pub max_vertices: u32,
    /// 最大材质槽数量。
    pub max_material_slots: u16,
    /// 最大纹理边长。
    pub max_texture_dimension: u32,
    /// 最大骨骼数。
    pub max_joints: u16,
    /// 单顶点最大骨骼影响数。
    pub max_influences: u8,
    /// 最大动画时长，单位为秒。
    pub max_animation_seconds: f32,
    /// 最大运行时内存，单位为字节。
    pub max_runtime_bytes: u64,
}

/// 规范化资产的可测量摘要。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AssetMetrics {
    /// 三角形数。
    pub triangles: u32,
    /// 顶点数。
    pub vertices: u32,
    /// 材质槽数量。
    pub material_slots: u16,
    /// 最大纹理边长。
    pub texture_dimension: u32,
    /// 骨骼数。
    pub joints: u16,
    /// 最大单顶点骨骼影响数。
    pub max_influences: u8,
    /// 动画时长，单位为秒。
    pub animation_seconds: f32,
    /// 运行时内存，单位为字节。
    pub runtime_bytes: u64,
}

/// 不可变资产修订。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetRevision {
    /// 内容寻址修订哈希。
    pub content_hash: u64,
    /// 父修订哈希。
    pub parent: Option<u64>,
    /// 修订来源。
    pub author: RevisionAuthor,
}

impl AssetRevision {
    /// 根据源内容、导入配方和父修订生成可重复的内容寻址修订。
    pub fn from_inputs(source: &AssetSource, recipe: &ImportRecipe, parent: Option<u64>, author: RevisionAuthor) -> Self {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&source.content_hash.to_le_bytes());
        bytes.extend_from_slice(&recipe.content_hash().to_le_bytes());
        bytes.extend_from_slice(&parent.unwrap_or_default().to_le_bytes());
        bytes.push(author as u8);
        Self { content_hash: stable_hash(&bytes), parent, author }
    }
}

/// 修订来源类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevisionAuthor {
    /// 人工编辑。
    Human,
    /// 受控代理操作。
    Agent,
    /// 导入器或规范化器。
    Importer,
}

/// 规范化资产及其生成所依据的输入。
#[derive(Debug, Clone, PartialEq)]
pub struct CanonicalAsset {
    /// 源描述。
    pub source: AssetSource,
    /// 导入配方。
    pub recipe: ImportRecipe,
    /// 当前不可变修订。
    pub revision: AssetRevision,
    /// 规范化资产指标。
    pub metrics: AssetMetrics,
}

/// 校验诊断严重级别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValidationSeverity {
    /// 信息性诊断。
    Info,
    /// 阻止发布的错误。
    Error,
}

/// 校验诊断。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationDiagnostic {
    /// 稳定诊断码。
    pub code: String,
    /// 诊断严重级别。
    pub severity: ValidationSeverity,
}

/// 资产校验报告。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationReport {
    /// 稳定诊断列表。
    pub diagnostics: Vec<ValidationDiagnostic>,
    /// 参与本次校验的预算摘要。
    pub budget: AssetBudgetKey,
}

/// 可序列化预算摘要，避免浮点预算进入诊断身份。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AssetBudgetKey {
    /// 最大三角形数。
    pub max_triangles: u32,
    /// 最大顶点数。
    pub max_vertices: u32,
    /// 最大材质槽数量。
    pub max_material_slots: u16,
    /// 最大纹理边长。
    pub max_texture_dimension: u32,
    /// 最大骨骼数。
    pub max_joints: u16,
    /// 单顶点最大骨骼影响数。
    pub max_influences: u8,
    /// 最大动画时长的毫秒值。
    pub max_animation_millis: u64,
    /// 最大运行时内存，单位为字节。
    pub max_runtime_bytes: u64,
}

impl From<AssetBudget> for AssetBudgetKey {
    fn from(value: AssetBudget) -> Self {
        Self {
            max_triangles: value.max_triangles,
            max_vertices: value.max_vertices,
            max_material_slots: value.max_material_slots,
            max_texture_dimension: value.max_texture_dimension,
            max_joints: value.max_joints,
            max_influences: value.max_influences,
            max_animation_millis: (value.max_animation_seconds.max(0.0) * 1000.0).round() as u64,
            max_runtime_bytes: value.max_runtime_bytes,
        }
    }
}

impl ValidationReport {
    /// 报告是否允许进入审阅和发布阶段。
    pub fn is_publishable(&self) -> bool {
        !self.diagnostics.iter().any(|diagnostic| diagnostic.severity == ValidationSeverity::Error)
    }
}

/// 派生制品类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DerivedArtifactKind {
    /// 规范化网格。
    CanonicalMesh,
    /// 低细节等级网格。
    Lod,
    /// 碰撞代理。
    Collision,
    /// 缩略图。
    Thumbnail,
    /// 运行时资源包。
    RuntimePackage,
}

impl DerivedArtifactKind {
    /// 用于文件名和诊断的稳定类型名。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CanonicalMesh => "canonical-mesh",
            Self::Lod => "lod",
            Self::Collision => "collision",
            Self::Thumbnail => "thumbnail",
            Self::RuntimePackage => "runtime-package",
        }
    }
}

/// 可由源修订和配方重建的派生制品。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DerivedArtifact {
    /// 制品类型。
    pub kind: DerivedArtifactKind,
    /// 制品内容哈希。
    pub content_hash: u64,
    /// 制品对应的源修订。
    pub source_revision: u64,
    /// 可交给缓存或发布层的不可变制品字节。
    pub bytes: Vec<u8>,
}

/// 审阅决策。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewDecision {
    /// 尚未审阅。
    Pending,
    /// 审阅通过。
    Approved,
    /// 审阅拒绝。
    Rejected,
}

/// 已批准并发布的资产。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishedAsset {
    /// 逻辑资产身份。
    pub logical_id: String,
    /// 发布修订。
    pub revision: AssetRevision,
    /// 已发布派生制品。
    pub artifacts: Vec<DerivedArtifact>,
}

/// 只读运行时资源句柄。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeHandle {
    /// 逻辑资产身份。
    pub logical_id: String,
    /// 绑定的发布修订。
    pub revision: u64,
}

/// 资产流水线错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssetPipelineError {
    /// 源路径是绝对路径，不能进入可移植制品。
    AbsoluteSourcePath {
        /// 被拒绝的源路径。
        path: String,
    },
    /// 校验报告包含阻止发布的错误。
    ValidationFailed,
    /// 未获得批准决策。
    ReviewNotApproved,
    /// 派生制品来自另一修订。
    ArtifactRevisionMismatch,
    /// 派生制品字节与声明的内容哈希不一致。
    ArtifactContentMismatch,
}

/// 对规范化资产执行预算校验并创建发布制品。
pub struct AssetPipeline;

impl AssetPipeline {
    /// 按预算生成稳定错误诊断，不修改源资产。
    pub fn validate(asset: &CanonicalAsset, budget: AssetBudget) -> ValidationReport {
        let mut diagnostics = Vec::new();
        let check = |diagnostics: &mut Vec<ValidationDiagnostic>, failed: bool, code: &str| {
            if failed {
                diagnostics.push(ValidationDiagnostic { code: code.to_string(), severity: ValidationSeverity::Error });
            }
        };
        check(
            &mut diagnostics,
            !budget.max_animation_seconds.is_finite() || budget.max_animation_seconds < 0.0,
            "asset.invalid_budget_animation_seconds",
        );
        check(
            &mut diagnostics,
            !asset.metrics.animation_seconds.is_finite() || asset.metrics.animation_seconds < 0.0,
            "asset.invalid_animation_seconds",
        );
        check(&mut diagnostics, asset.metrics.triangles > budget.max_triangles, "asset.budget_triangles");
        check(&mut diagnostics, asset.metrics.vertices > budget.max_vertices, "asset.budget_vertices");
        check(&mut diagnostics, asset.metrics.material_slots > budget.max_material_slots, "asset.budget_material_slots");
        check(&mut diagnostics, asset.metrics.texture_dimension > budget.max_texture_dimension, "asset.budget_texture_dimension");
        check(&mut diagnostics, asset.metrics.joints > budget.max_joints, "asset.budget_joints");
        check(&mut diagnostics, asset.metrics.max_influences > budget.max_influences, "asset.budget_influences");
        check(&mut diagnostics, asset.metrics.animation_seconds > budget.max_animation_seconds, "asset.budget_animation_seconds");
        check(&mut diagnostics, asset.metrics.runtime_bytes > budget.max_runtime_bytes, "asset.budget_runtime_bytes");
        ValidationReport { diagnostics, budget: budget.into() }
    }

    /// 从规范化资产和派生字节构造稳定制品。
    ///
    /// 哈希同时绑定制品类型、当前修订和制品内容，避免不同类型制品或旧修订
    /// 恰好拥有相同字节时发生缓存碰撞。
    pub fn derive_artifact(asset: &CanonicalAsset, kind: DerivedArtifactKind, bytes: &[u8]) -> DerivedArtifact {
        let content_hash = artifact_hash(asset.revision.content_hash, kind, bytes);
        DerivedArtifact { kind, content_hash, source_revision: asset.revision.content_hash, bytes: bytes.to_vec() }
    }

    /// 只有校验通过、审阅批准且制品均来自当前修订时才允许发布。
    pub fn publish(
        asset: &CanonicalAsset,
        report: &ValidationReport,
        decision: ReviewDecision,
        artifacts: Vec<DerivedArtifact>,
    ) -> Result<PublishedAsset, AssetPipelineError> {
        if !report.is_publishable() {
            return Err(AssetPipelineError::ValidationFailed);
        }
        if decision != ReviewDecision::Approved {
            return Err(AssetPipelineError::ReviewNotApproved);
        }
        for artifact in &artifacts {
            if artifact.source_revision != asset.revision.content_hash {
                return Err(AssetPipelineError::ArtifactRevisionMismatch);
            }
            if artifact.content_hash != artifact_hash(artifact.source_revision, artifact.kind, &artifact.bytes) {
                return Err(AssetPipelineError::ArtifactContentMismatch);
            }
        }
        Ok(PublishedAsset { logical_id: asset.source.logical_id.clone(), revision: asset.revision.clone(), artifacts })
    }

    /// 将发布资产转换为运行时只读句柄。
    pub fn runtime_handle(asset: &PublishedAsset) -> RuntimeHandle {
        RuntimeHandle { logical_id: asset.logical_id.clone(), revision: asset.revision.content_hash }
    }
}

fn artifact_hash(source_revision: u64, kind: DerivedArtifactKind, bytes: &[u8]) -> u64 {
    let mut input = Vec::with_capacity(bytes.len() + 16);
    input.extend_from_slice(&source_revision.to_le_bytes());
    input.push(kind_tag(kind));
    input.extend_from_slice(bytes);
    stable_hash(&input)
}

fn kind_tag(kind: DerivedArtifactKind) -> u8 {
    match kind {
        DerivedArtifactKind::CanonicalMesh => 1,
        DerivedArtifactKind::Lod => 2,
        DerivedArtifactKind::Collision => 4,
        DerivedArtifactKind::Thumbnail => 5,
        DerivedArtifactKind::RuntimePackage => 6,
    }
}

fn stable_hash(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325_u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}
