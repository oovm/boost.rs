//! 不依赖具体格式导入器的只读项目资源发现服务。

use std::{collections::BTreeMap, fs, path::Path};

use crate::{AssetMeta, AssetMetaStore, AssetSource};

/// 已绑定持久化旁车身份的源资源。
#[derive(Debug, Clone, PartialEq)]
pub struct AssetScanEntry {
    /// 相对扫描根的可移植源描述。
    pub source: AssetSource,
    /// 已有旁车信息，扫描器不会创建或改变身份。
    pub meta: AssetMeta,
}

/// 不包含本机绝对路径的非致命扫描问题。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetScanDiagnostic {
    /// 稳定诊断码。
    pub code: String,
    /// 相对扫描根的路径，根目录为 `.`。
    pub path: String,
}

/// 确定性扫描结果。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AssetScanReport {
    /// 按可移植相对路径排序的资源。
    pub entries: Vec<AssetScanEntry>,
    /// 按路径和诊断码排序的问题。
    pub diagnostics: Vec<AssetScanDiagnostic>,
}

/// 无窗口只读扫描器，具体格式导入由上层调用。
pub struct AssetDirectoryScanner;

impl AssetDirectoryScanner {
    /// 递归扫描，不跟随符号链接，也不创建缺失的 `.meta` 文件。
    pub fn scan(root: impl AsRef<Path>) -> AssetScanReport {
        let root = root.as_ref();
        let mut report = AssetScanReport::default();
        let mut pending = vec![root.to_path_buf()];
        let mut files = Vec::new();
        while let Some(directory) = pending.pop() {
            let relative = relative_path(root, &directory);
            let Ok(metadata) = fs::symlink_metadata(&directory)
            else {
                diagnose(&mut report, "spark.asset.scan_walk", relative);
                continue;
            };
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                diagnose(&mut report, "spark.asset.scan_directory", relative);
                continue;
            }
            let Ok(children) = fs::read_dir(&directory)
            else {
                diagnose(&mut report, "spark.asset.scan_walk", relative);
                continue;
            };
            for child in children {
                let Ok(child) = child
                else {
                    diagnose(&mut report, "spark.asset.scan_walk", relative_path(root, &directory));
                    continue;
                };
                let path = child.path();
                match child.file_type() {
                    Ok(kind) if kind.is_dir() => pending.push(path),
                    Ok(kind) if kind.is_file() => files.push(path),
                    Ok(_) => diagnose(&mut report, "spark.asset.scan_unsupported_file", relative_path(root, &path)),
                    Err(_) => diagnose(&mut report, "spark.asset.scan_walk", relative_path(root, &path)),
                }
            }
        }
        files.sort();
        let mut identities = BTreeMap::new();
        for path in &files {
            let relative = relative_path(root, path);
            let Some(name) = path.file_name().and_then(|name| name.to_str())
            else {
                diagnose(&mut report, "spark.asset.scan_path_encoding", relative);
                continue;
            };
            if let Some(source_name) = name.strip_suffix(".meta") {
                if files.binary_search(&path.with_file_name(source_name)).is_err() {
                    diagnose(&mut report, "spark.asset.scan_orphan_meta", relative);
                }
                continue;
            }
            if files.binary_search(&AssetMetaStore::path(path)).is_err() {
                diagnose(&mut report, "spark.asset.scan_missing_meta", relative);
                continue;
            }
            let meta = match AssetMetaStore::load(path) {
                Ok(meta) => meta,
                Err(error) => {
                    diagnose(&mut report, error.code(), relative);
                    continue;
                }
            };
            if meta.format != crate::ASSET_META_FORMAT || meta.guid.is_nil() {
                diagnose(&mut report, "spark.asset.scan_invalid_meta", relative);
                continue;
            }
            if let Some(first) = identities.insert(meta.guid, relative.clone()) {
                diagnose(&mut report, "spark.asset.index_duplicate_guid", first);
                diagnose(&mut report, "spark.asset.index_duplicate_guid", relative);
                continue;
            }
            let Ok(bytes) = fs::read(path)
            else {
                diagnose(&mut report, "spark.asset.scan_read", relative);
                continue;
            };
            match AssetSource::new(meta.guid.to_string(), relative.clone(), &bytes) {
                Ok(source) => report.entries.push(AssetScanEntry { source, meta }),
                Err(_) => diagnose(&mut report, "spark.asset.scan_source_path", relative),
            }
        }
        report.entries.sort_by(|left, right| left.source.path.cmp(&right.source.path));
        report.diagnostics.sort_by(|left, right| left.path.cmp(&right.path).then(left.code.cmp(&right.code)));
        report.diagnostics.dedup();
        report.entries.retain(|entry| !report.diagnostics.iter().any(|problem| problem.path == entry.source.path));
        report
    }
}

fn relative_path(root: &Path, path: &Path) -> String {
    let relative = path.strip_prefix(root).unwrap_or(Path::new("."));
    if relative.as_os_str().is_empty() { ".".into() } else { relative.to_string_lossy().replace('\\', "/") }
}

fn diagnose(report: &mut AssetScanReport, code: &str, path: String) {
    report.diagnostics.push(AssetScanDiagnostic { code: code.into(), path });
}
