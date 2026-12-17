use crate::errors::{Result, WfError};
use crate::paths::{PathOpts, is_within_scope, resolve_ref};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

const IGNORED_DIRS: &[&str] = &[
    ".git",
    ".tea-workflow",
    ".project",
    "node_modules",
    ".pytest_cache",
    "__pycache__",
    ".mypy_cache",
    ".ruff_cache",
    "coverage",
    "target",
    "dist",
    ".next",
    ".turbo",
    ".cache",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArtifactEntry {
    pub r#ref: String,
    pub kind: String,
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct EvidenceSnapshot {
    pub refs: Vec<String>,
    pub artifacts: Vec<ArtifactEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_scope_manifest: Option<String>,
}

pub fn sha256_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

pub fn sha256_file(path: &Path) -> Result<String> {
    let bytes = fs::read(path).map_err(|e| WfError::msg(format!("cannot read file {}: {e}", path.display())))?;
    Ok(sha256_bytes(&bytes))
}

pub fn snapshot(
    repo_root: &Path,
    refs: &[String],
    allow_missing: bool,
    runs_dir: Option<&str>,
) -> Result<EvidenceSnapshot> {
    snapshot_scope(repo_root, refs, allow_missing, runs_dir, None)
}

pub(crate) fn snapshot_scope(
    repo_root: &Path,
    refs: &[String],
    allow_missing: bool,
    runs_dir: Option<&str>,
    manifest: Option<&str>,
) -> Result<EvidenceSnapshot> {
    let unique: Vec<String> = refs.iter().cloned().collect::<BTreeSet<_>>().into_iter().collect();
    let mut walk = SnapshotWalk { repo_root, allow_missing, runs_dir, seen: BTreeSet::new(), artifacts: Vec::new() };
    for r in &unique {
        walk.runs_dir = runs_dir.filter(|dir| manifest.is_none() || !is_within_scope(r, dir));
        walk.visit_ref(r, true)?;
    }
    Ok(EvidenceSnapshot { refs: unique, artifacts: walk.artifacts, read_scope_manifest: manifest.map(str::to_owned) })
}

struct SnapshotWalk<'a> {
    repo_root: &'a Path,
    allow_missing: bool,
    runs_dir: Option<&'a str>,
    seen: BTreeSet<String>,
    artifacts: Vec<ArtifactEntry>,
}

impl SnapshotWalk<'_> {
    fn visit_dir_entries(&mut self, ref_path: &str, abs: &Path) -> Result<()> {
        let read_error = |e| WfError::msg(format!("cannot read dir {ref_path}: {e}"));
        let mut children = Vec::new();
        for entry in fs::read_dir(abs).map_err(read_error)? {
            let entry = entry.map_err(read_error)?;
            let name =
                entry.file_name().into_string().map_err(|_| WfError::msg(format!("non-UTF-8 entry in {ref_path}")))?;
            let child = if ref_path == "." { name.clone() } else { format!("{ref_path}/{name}") };
            if self.runs_dir.is_some_and(|dir| is_within_scope(&child, dir))
                || (IGNORED_DIRS.contains(&name.as_str()) && entry.file_type().map_err(read_error)?.is_dir())
            {
                continue;
            }
            children.push(child);
        }
        children.sort();
        for child in children {
            self.visit_ref(&child, false)?;
        }
        Ok(())
    }

    fn visit_ref(&mut self, ref_path: &str, direct: bool) -> Result<()> {
        if !self.seen.insert(ref_path.to_string()) {
            return Ok(());
        }
        let abs = match resolve_ref(self.repo_root, ref_path, PathOpts::resolve().exists_any()) {
            Ok(p) => p,
            Err(err) => {
                if direct && self.allow_missing && err.message.contains("path not accessible") {
                    self.artifacts.push(ArtifactEntry {
                        r#ref: ref_path.to_string(),
                        kind: "missing".into(),
                        sha256: None,
                    });
                    return Ok(());
                }
                return Err(err);
            }
        };
        let meta = fs::symlink_metadata(&abs).map_err(|e| WfError::msg(format!("cannot stat {ref_path}: {e}")))?;
        if meta.file_type().is_symlink() {
            return Err(WfError::msg(format!("symlinked evidence path: {ref_path}")));
        }
        if meta.is_file() {
            self.artifacts.push(ArtifactEntry {
                r#ref: ref_path.to_string(),
                kind: "file".into(),
                sha256: Some(sha256_file(&abs)?),
            });
            return Ok(());
        }
        if !meta.is_dir() {
            return Err(WfError::msg(format!("unsupported evidence file: {ref_path}")));
        }
        self.artifacts.push(ArtifactEntry { r#ref: ref_path.to_string(), kind: "directory".into(), sha256: None });
        self.visit_dir_entries(ref_path, &abs)
    }
}

pub fn is_fresh(repo_root: &Path, frozen: &EvidenceSnapshot, runs_dir: Option<&str>) -> bool {
    let allow_missing = frozen.artifacts.iter().any(|a| a.kind == "missing");
    match snapshot_scope(repo_root, &frozen.refs, allow_missing, runs_dir, frozen.read_scope_manifest.as_deref()) {
        Ok(current) => current.artifacts == frozen.artifacts,
        Err(_) => false,
    }
}

pub fn changed(repo_root: &Path, frozen: &EvidenceSnapshot, files_only: bool, runs_dir: Option<&str>) -> Vec<String> {
    let allow_missing = frozen.artifacts.iter().any(|a| a.kind == "missing");
    let left: BTreeMap<&str, String> = frozen
        .artifacts
        .iter()
        .filter(|a| !files_only || a.kind == "file")
        .map(|a| (a.r#ref.as_str(), format!("{}:{}", a.kind, a.sha256.as_deref().unwrap_or(""))))
        .collect();

    let mut actual = Vec::new();
    for r in &frozen.refs {
        if let Ok(snap) = snapshot_scope(
            repo_root,
            std::slice::from_ref(r),
            allow_missing,
            runs_dir,
            frozen.read_scope_manifest.as_deref(),
        ) {
            actual.extend(snap.artifacts);
        }
    }
    let right: BTreeMap<String, String> = actual
        .into_iter()
        .filter(|a| !files_only || a.kind == "file")
        .map(|a| (a.r#ref, format!("{}:{}", a.kind, a.sha256.unwrap_or_default())))
        .collect();

    let mut keys: BTreeSet<String> = left.keys().map(|k| (*k).to_string()).collect();
    keys.extend(right.keys().cloned());
    keys.into_iter().filter(|k| left.get(k.as_str()) != right.get(k)).collect()
}
