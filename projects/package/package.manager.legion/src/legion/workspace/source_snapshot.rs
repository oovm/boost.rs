//! 将 Resolver 的源码组交给 Compiler；依赖身份不因组数或缓存状态改变。
use crate::legion::error::{LegionError, LegionResult};
use compiler_types::compiler_input::{CompilerSourceFile, CompilerSourceGroup};
use std::fs;

use crate::legion::workspace::planner::PlannedSemanticSourceGroup;

/// 单个语义源码组允许纳入的最大字节数。
const MAX_GROUP_SOURCE_BYTES: usize = 16 * 1024 * 1024;
/// 全部语义组拼接后的总字节数上限。
const MAX_TOTAL_SOURCE_BYTES: usize = 64 * 1024 * 1024;

fn collect_link_source_paths(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) -> LegionResult<()> {
    let entries = fs::read_dir(dir).map_err(|e| LegionError::msg(format!("读取源码组目录失败 {}: {e}", dir.display())))?;
    for entry in entries {
        let entry = entry.map_err(|e| LegionError::msg(format!("读取源码组目录项失败 {}: {e}", dir.display())))?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(|e| LegionError::msg(format!("读取源码组目录项类型失败 {}: {e}", path.display())))?;
        if file_type.is_dir() {
            collect_link_source_paths(&path, out)?;
        }
        else if file_type.is_file() {
            let name = path.file_name().and_then(|name| name.to_str()).unwrap_or("");
            if name.ends_with(".s") || name.ends_with(".S") {
                out.push(path);
            }
        }
    }
    Ok(())
}

/// 读取并校验 `groups` 中的源码文件，组装为 Compiler 可消费的源码组快照。
pub fn compile_source_snapshot(groups: &[PlannedSemanticSourceGroup]) -> LegionResult<Vec<CompilerSourceGroup>> {
    if groups.is_empty() {
        return Err(LegionError::msg(report!("semantic source group plan is empty")));
    }

    let mut staged_sources = Vec::with_capacity(groups.len());
    let mut total_bytes = 0usize;
    for group in groups {
        let manifest_dir = fs::canonicalize(&group.manifest_dir)?;
        let mut sources = Vec::with_capacity(group.source_files.len());
        let mut group_bytes = 0usize;
        let mut link_sources = Vec::new();
        let mut link_paths = Vec::new();
        collect_link_source_paths(&manifest_dir, &mut link_paths)?;
        link_paths.sort();
        for path in &group.source_files {
            let resolved_path =
                fs::canonicalize(path).map_err(|e| LegionError::msg(format!("读取源码失败：源码组 `{}`: {e}", group.dependency_key)))?;
            let logical_path = resolved_path
                .strip_prefix(&manifest_dir)
                .map_err(|_| report!("源码文件不属于源码组 `{}` 的 manifest 目录", group.dependency_key))?
                .to_string_lossy()
                .replace('\\', "/");
            let content = fs::read_to_string(path)
                .map_err(|e| LegionError::msg(format!("读取源码失败 {}::{logical_path}: {e}", group.dependency_key)))?;
            let normalized = content.strip_prefix('\u{FEFF}').unwrap_or(&content);
            group_bytes += normalized.len();
            if group_bytes > MAX_GROUP_SOURCE_BYTES {
                return Err(LegionError::msg(report!(
                    "semantic source group `{}` exceeds {} byte limit (would be {} bytes)",
                    group.dependency_key,
                    MAX_GROUP_SOURCE_BYTES,
                    group_bytes
                )));
            }
            total_bytes += normalized.len();
            if total_bytes > MAX_TOTAL_SOURCE_BYTES {
                return Err(LegionError::msg(report!("semantic source snapshot exceeds {} byte total limit", MAX_TOTAL_SOURCE_BYTES)));
            }
            sources.push(CompilerSourceFile { path: logical_path, source: normalized.to_owned() });
        }
        for path in link_paths {
            let resolved_path = fs::canonicalize(&path)
                .map_err(|e| LegionError::msg(format!("读取静态交付源失败：源码组 `{}`: {e}", group.dependency_key)))?;
            let logical_path = resolved_path
                .strip_prefix(&manifest_dir)
                .map_err(|_| report!("静态交付源不属于源码组 `{}` 的 manifest 目录", group.dependency_key))?
                .to_string_lossy()
                .replace('\\', "/");
            let content = fs::read_to_string(&path)
                .map_err(|e| LegionError::msg(format!("读取静态交付源失败 {}::{logical_path}: {e}", group.dependency_key)))?;
            let normalized = content.strip_prefix('\u{FEFF}').unwrap_or(&content);
            group_bytes += normalized.len();
            if group_bytes > MAX_GROUP_SOURCE_BYTES {
                return Err(LegionError::msg(report!(
                    "semantic source group `{}` exceeds {} byte limit (would be {} bytes)",
                    group.dependency_key,
                    MAX_GROUP_SOURCE_BYTES,
                    group_bytes
                )));
            }
            total_bytes += normalized.len();
            if total_bytes > MAX_TOTAL_SOURCE_BYTES {
                return Err(LegionError::msg(report!("semantic source snapshot exceeds {} byte total limit", MAX_TOTAL_SOURCE_BYTES)));
            }
            link_sources.push(CompilerSourceFile { path: logical_path, source: normalized.to_owned() });
        }
        staged_sources.push((group, sources, link_sources));
    }

    // 装配层只验证存在显式入口组并读取文件；入口数量、依赖拓扑与语义索引属于 Compiler。
    // 独立生成源码组会在 Asgard 装配层作为显式入口追加，不能被这里限制成「唯一入口且位于最后」。
    if !groups.iter().any(|group| group.is_entry) {
        return Err(LegionError::msg(report!("源码快照缺少显式入口组")));
    }

    let mut compiler_groups = Vec::with_capacity(groups.len());
    for (group, sources, link_sources) in staged_sources {
        compiler_groups.push(CompilerSourceGroup {
            dependency_key: group.dependency_key.clone(),
            name: group.name.clone(),
            sources,
            link_sources,
            direct_dependencies: group.direct_dependencies.clone(),
            is_entry: group.is_entry,
        });
    }
    language_valkyrie::compiler::foundation::mount_foundation(&mut compiler_groups)
        .map_err(|error| LegionError::msg(error.to_string()))?;
    Ok(compiler_groups)
}
