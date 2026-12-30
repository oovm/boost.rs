//! 派生制品的可移植文件存储。

use std::{
    fmt, fs, io,
    path::{Path, PathBuf},
};

use crate::{DerivedArtifactKind, PublishedAsset};

/// 已写入磁盘的制品记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredArtifact {
    /// 制品类型。
    pub kind: DerivedArtifactKind,
    /// 相对存储根的文件路径。
    pub relative_path: String,
    /// 制品内容哈希。
    pub content_hash: u64,
}

/// 制品存储错误。
#[derive(Debug)]
pub enum ArtifactStoreError {
    /// 逻辑身份无法转换为安全路径片段。
    InvalidIdentity,
    /// 创建目录、写入或替换文件失败。
    Io {
        /// 发生错误的路径。
        path: PathBuf,
        /// 底层输入输出错误。
        cause: io::Error,
    },
}

impl ArtifactStoreError {
    /// 稳定错误码。
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidIdentity => "spark.asset.artifact_invalid_identity",
            Self::Io { .. } => "spark.asset.artifact_io",
        }
    }
}

impl fmt::Display for ArtifactStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

impl std::error::Error for ArtifactStoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { cause, .. } => Some(cause),
            Self::InvalidIdentity => None,
        }
    }
}

/// 受控派生制品文件存储。
#[derive(Debug, Clone)]
pub struct DerivedArtifactStore {
    root: PathBuf,
}

impl DerivedArtifactStore {
    /// 以存储根目录创建文件存储，不会立即写盘。
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// 存储根目录。
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 发布一个已通过校验和审阅的资产的所有制品。
    ///
    /// 文件采用临时文件写入后替换，重复发布同一修订得到相同相对路径。
    pub fn publish(&self, asset: &PublishedAsset) -> Result<Vec<StoredArtifact>, ArtifactStoreError> {
        let identity = safe_segment(&asset.logical_id).ok_or(ArtifactStoreError::InvalidIdentity)?;
        let revision = format!("{:016x}", asset.revision.content_hash);
        let directory = self.root.join(identity).join(revision);
        fs::create_dir_all(&directory).map_err(|cause| ArtifactStoreError::Io { path: directory.clone(), cause })?;
        let mut stored = Vec::with_capacity(asset.artifacts.len());
        for artifact in &asset.artifacts {
            let name = format!("{:016x}-{}.bin", artifact.content_hash, artifact.kind.as_str());
            let destination = directory.join(&name);
            let temporary = directory.join(format!(".{name}.{}.tmp", std::process::id()));
            fs::write(&temporary, &artifact.bytes).map_err(|cause| ArtifactStoreError::Io { path: temporary.clone(), cause })?;
            fs::rename(&temporary, &destination).map_err(|cause| ArtifactStoreError::Io { path: destination.clone(), cause })?;
            let relative_path = destination.strip_prefix(&self.root).unwrap_or(&destination).to_string_lossy().replace('\\', "/");
            stored.push(StoredArtifact { kind: artifact.kind, relative_path, content_hash: artifact.content_hash });
        }
        stored.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
        Ok(stored)
    }

    /// 读取已存储的制品字节。
    pub fn read(&self, relative_path: impl AsRef<Path>) -> Result<Vec<u8>, ArtifactStoreError> {
        let relative_path = relative_path.as_ref();
        if relative_path.is_absolute() || relative_path.components().any(|component| matches!(component, std::path::Component::ParentDir)) {
            return Err(ArtifactStoreError::InvalidIdentity);
        }
        let path = self.root.join(relative_path);
        fs::read(&path).map_err(|cause| ArtifactStoreError::Io { path, cause })
    }
}

fn safe_segment(value: &str) -> Option<String> {
    if value.is_empty() {
        return None;
    }
    let segment = value
        .chars()
        .map(|character| if character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.') { character } else { '_' })
        .collect::<String>();
    if segment == "." || segment == ".." || segment.is_empty() { None } else { Some(segment) }
}
