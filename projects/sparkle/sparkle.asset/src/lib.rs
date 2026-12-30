//! Spark **资源框架**（无游戏资产格式）。
//!
//! 提供 [`AssetId`]、内存缓存、[`AssetLoader`]、热重载事件、[`HotReloadWatch`] 轮询，
//! 默认启用 `metadata`，提供 VON 旁车持久化身份、路径引用与目录扫描。
//! 关闭默认特性可仅使用缓存和资产管线，不引入旁车解析与身份生成依赖。
//! 具体纹理/音频解码由其它 crate / 游戏仓实现加载器。

#![forbid(missing_docs)]
mod artifact_store;
mod cache;
mod handle;
mod hot_reload;
#[cfg(feature = "metadata")]
mod index;
mod loader;
#[cfg(feature = "metadata")]
mod meta;
mod pipeline;
#[cfg(feature = "metadata")]
mod reference;
#[cfg(feature = "metadata")]
mod scan;
mod value;

pub use artifact_store::{ArtifactStoreError, DerivedArtifactStore, StoredArtifact};
pub use cache::AssetCache;
pub use handle::{AssetId, AssetKey};
pub use hot_reload::HotReloadWatch;
#[cfg(feature = "metadata")]
pub use index::{AssetIndex, AssetIndexError};
pub use loader::{AssetLoader, BytesLoader, LoadError, ReloadEvent};
#[cfg(feature = "metadata")]
pub use meta::{ASSET_META_FORMAT, AssetMeta, AssetMetaError, AssetMetaStore};
pub use pipeline::{
    AssetBudget, AssetBudgetKey, AssetMetrics, AssetPipeline, AssetPipelineError, AssetRevision, AssetSource, CanonicalAsset, DerivedArtifact,
    DerivedArtifactKind, ImportRecipe, PublishedAsset, ReviewDecision, RevisionAuthor, RuntimeHandle, ValidationDiagnostic, ValidationReport,
    ValidationSeverity,
};
#[cfg(feature = "metadata")]
pub use reference::AssetRef;
#[cfg(feature = "metadata")]
pub use scan::{AssetDirectoryScanner, AssetScanDiagnostic, AssetScanEntry, AssetScanReport};
pub use value::MetaValue;

use spark_types::{ErrorArgs, SparkError};

/// 资源层统一错误。自然语言不在此生成；`Display` 委派到内层稳定码。
#[derive(Debug)]
pub enum AssetError {
    /// 下层 `spark-types` 错误。
    Spark(SparkError),
    /// 字节/路径加载失败。
    Load(LoadError),
    /// 旁车 `.meta` 读写或身份校验失败。
    #[cfg(feature = "metadata")]
    Meta(AssetMetaError),
    /// 项目级 GUID ↔ 路径索引失败。
    #[cfg(feature = "metadata")]
    Index(AssetIndexError),
}

impl AssetError {
    /// 稳定错误码字符串（供本地化与诊断管道）。
    pub fn code(&self) -> String {
        match self {
            Self::Spark(e) => e.code.to_string(),
            Self::Load(e) => e.code().to_string(),
            #[cfg(feature = "metadata")]
            Self::Meta(e) => e.code().to_string(),
            #[cfg(feature = "metadata")]
            Self::Index(e) => e.code().to_string(),
        }
    }

    /// 类型化参数（路径、GUID、键等事实），不含面向用户文案。
    pub fn args(&self) -> ErrorArgs {
        match self {
            Self::Spark(e) => e.args.clone(),
            Self::Load(e) => e.args(),
            #[cfg(feature = "metadata")]
            Self::Meta(e) => e.args(),
            #[cfg(feature = "metadata")]
            Self::Index(e) => e.args(),
        }
    }
}

impl std::fmt::Display for AssetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Spark(e) => e.fmt(f),
            Self::Load(e) => e.fmt(f),
            #[cfg(feature = "metadata")]
            Self::Meta(e) => e.fmt(f),
            #[cfg(feature = "metadata")]
            Self::Index(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for AssetError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Spark(e) => Some(e),
            Self::Load(e) => Some(e),
            #[cfg(feature = "metadata")]
            Self::Meta(e) => Some(e),
            #[cfg(feature = "metadata")]
            Self::Index(e) => Some(e),
        }
    }
}

impl From<SparkError> for AssetError {
    fn from(value: SparkError) -> Self {
        Self::Spark(value)
    }
}

impl From<LoadError> for AssetError {
    fn from(value: LoadError) -> Self {
        Self::Load(value)
    }
}

#[cfg(feature = "metadata")]
impl From<AssetMetaError> for AssetError {
    fn from(value: AssetMetaError) -> Self {
        Self::Meta(value)
    }
}

#[cfg(feature = "metadata")]
impl From<AssetIndexError> for AssetError {
    fn from(value: AssetIndexError) -> Self {
        Self::Index(value)
    }
}
