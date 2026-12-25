//! A0 architecture boundary lint for `media.voxel` (54 · A0).
//!
//! The neutral semantics live in `media-semantics`; the voxel domain crate must
//! not grow a second revision / history / snapshot / patch / ticket family.
//! Existing items are frozen in `54A-A0架构账本与边界冻结.md` §5.

use std::fs;
use std::path::Path;

/// Frozen domain payload/container names (see 54A §5): they adapt neutral
/// contributions but are not a second neutral family.
const FROZEN_ALLOW: &[&str] = &["VoxelPatch", "VoxelPatches"];

const FORBIDDEN_TYPE_WORDS: &[&str] = &[
    "Revision",
    "History",
    "Snapshot",
    "Patch",
    "PatchContribution",
    "ChangeSet",
    "ImpactSet",
    "ObservationTicket",
    "RunState",
    "Evolution",
];

fn collect_rs(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_rs(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

fn type_name(line: &str) -> Option<String> {
    let trimmed = line.trim_start();
    let rest = trimmed
        .strip_prefix("pub(crate) ")
        .or_else(|| trimmed.strip_prefix("pub "))
        .unwrap_or(trimmed);
    let rest = rest.strip_prefix("struct ").or_else(|| rest.strip_prefix("enum "))?;
    let name: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    if name.is_empty() { None } else { Some(name) }
}

#[test]
fn voxel_domain_has_no_second_semantics_family() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_rs(&src, &mut files);
    assert!(!files.is_empty(), "media.voxel src not found at {}", src.display());

    let mut violations = Vec::new();
    for file in &files {
        let text = fs::read_to_string(file).expect("read crate source");
        for (index, line) in text.lines().enumerate() {
            if let Some(name) = type_name(line) {
                if FORBIDDEN_TYPE_WORDS.iter().any(|word| name.contains(word)) && !FROZEN_ALLOW.contains(&name.as_str()) {
                    violations.push(format!("{}:{}: type {name}", file.display(), index + 1));
                }
            }
            let code = line.split("//").next().unwrap_or("");
            let ident_hits = ["history", "revision_log", "change_set", "observation_ticket"]
                .iter()
                .any(|word| code.split(|c: char| !c.is_ascii_alphanumeric() && c != '_').any(|part| part == *word));
            if ident_hits {
                violations.push(format!("{}:{}: {}", file.display(), index + 1, line.trim()));
            }
        }
    }
    assert!(
        violations.is_empty(),
        "media.voxel 出现第二套修订/历史/快照/Patch/票据语义（应归 media.semantics）:\n{}",
        violations.join("\n")
    );
}