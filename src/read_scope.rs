use crate::engine_checks::{canon_scopes, check_concurrency_exclusions};
use crate::errors::{Result, WfError};
use crate::evidence::{self, ArtifactEntry, EvidenceSnapshot};
use crate::ir::check_safe_rel_path;
use crate::paths::{PathOpts, canonical_ref, is_within_scope, resolve_ref};
use crate::state::{NodeInstance, RunState};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;

pub(crate) fn upstream_manifest(
    state: &RunState,
    upstream: Option<&str>,
    key: Option<&str>,
) -> Result<Option<ArtifactEntry>> {
    let Some(key) = key else { return Ok(None) };
    let attempt = upstream
        .and_then(|id| state.nodes.get(id))
        .and_then(|node| node.attempts.last())
        .ok_or_else(|| WfError::msg("read_scope_from requires a direct upstream attempt"))?;
    let path = attempt.outputs.get(key).ok_or_else(|| WfError::msg(format!("missing upstream output '{key}'")))?;
    let artifact = attempt
        .output_snapshot
        .as_ref()
        .and_then(|snapshot| snapshot.artifacts.iter().find(|a| &a.r#ref == path))
        .ok_or_else(|| WfError::msg(format!("missing upstream snapshot for '{key}'")))?;
    Ok(Some(artifact.clone()))
}

pub(crate) fn freeze(
    state: &RunState,
    node: &NodeInstance,
    inputs: &BTreeMap<String, Vec<String>>,
    root: &Path,
) -> Result<EvidenceSnapshot> {
    let mut refs = canon_scopes(root, &node.spec.read_scope)?;
    let explicit = inputs.values().flatten().cloned();
    if node.spec.read_scope_from.is_none() {
        check_concurrency_exclusions(state, node, &refs, root)?;
        refs.extend(explicit);
        return evidence::snapshot(root, &refs, false, Some(&state.runs_dir));
    }
    let manifest = node.scope_manifest.as_ref().ok_or_else(|| WfError::msg("missing scope manifest"))?;
    refs.extend(explicit);
    refs.push(manifest.r#ref.clone());
    check_safe_rel_path("scope manifest", &manifest.r#ref)?;
    let path = resolve_ref(root, &manifest.r#ref, PathOpts::resolve().exists_file())?;
    let text = std::fs::read_to_string(path).map_err(|e| WfError::msg(format!("cannot read scope manifest: {e}")))?;
    if Some(evidence::sha256_bytes(text.as_bytes())) != manifest.sha256 {
        return Err(WfError::msg("scope manifest changed since upstream completion"));
    }
    for member in parse_manifest(&text)? {
        check_safe_rel_path("scope manifest member", &member)?;
        refs.push(canonical_ref(root, &member, PathOpts::resolve().exists_any())?.ref_path);
    }
    if refs.iter().any(|r| is_within_scope(r, &state.runs_dir) && is_within_scope(&state.run_ref, r)) {
        return Err(WfError::msg("read scope contains current run state; select evidence files or subdirectories"));
    }
    check_concurrency_exclusions(state, node, &refs, root)?;
    let snapshot = evidence::snapshot_scope(root, &refs, false, Some(&state.runs_dir), Some(&manifest.r#ref))?;
    if !snapshot.artifacts.contains(manifest) {
        return Err(WfError::msg("scope manifest changed during begin"));
    }
    Ok(snapshot)
}

#[derive(Deserialize)]
struct Manifest {
    files: Vec<String>,
}

fn parse_manifest(text: &str) -> Result<Vec<String>> {
    let start = text.trim_start();
    let invalid_json = |e| WfError::msg(format!("invalid JSON scope manifest: {e}"));
    let paths = if start.starts_with('[') {
        serde_json::from_str::<Vec<String>>(text).map_err(invalid_json)?
    } else if start.starts_with('{') {
        serde_json::from_str::<Manifest>(text).map_err(invalid_json)?.files
    } else {
        text.lines()
            .map(|line| line.trim_matches(' '))
            .filter(|s| !s.is_empty())
            .map(|line| {
                let path =
                    line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")).unwrap_or(line).trim_start_matches(' ');
                path.strip_prefix('`').and_then(|s| s.strip_suffix('`')).unwrap_or(path).to_owned()
            })
            .collect()
    };
    if paths.is_empty() {
        return Err(WfError::msg("scope manifest must contain at least one path"));
    }
    Ok(paths)
}
