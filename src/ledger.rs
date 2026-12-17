use crate::errors::{Result, WfError};
use crate::state::{DecisionStatus, RunState};
use crate::store::{RUN_SCHEMA_VERSION, load_json_no_symlink};
use chrono::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunLedgerEntry {
    pub workflow_id: String,
    pub run_id: String,
    pub run_ref: String,
    pub status: String,
    pub revision: u64,
    pub nodes: usize,
    pub attempts_total: usize,
    pub attempts_by_status: BTreeMap<String, usize>,
    pub pending_decisions: usize,
    pub scope_amendments: usize,
    pub budget_used: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget_limit: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub block_reason: Option<String>,
    pub elapsed_recorded_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LedgerSummary {
    pub schema_version: String,
    pub runs_root: String,
    pub runs_total: usize,
    pub runs_by_status: BTreeMap<String, usize>,
    pub attempts_total: usize,
    pub attempts_by_status: BTreeMap<String, usize>,
    pub pending_decisions: usize,
    pub scope_amendments: usize,
    pub blocked_reasons: BTreeMap<String, usize>,
    pub elapsed_recorded_ms: i64,
    pub runs: Vec<RunLedgerEntry>,
}

pub fn cmd_ledger(runs_root: &Path) -> Result<Value> {
    let mut run_files = Vec::new();
    collect_run_files(runs_root, &mut run_files)?;
    run_files.sort();

    let mut runs = Vec::new();
    let mut runs_by_status: BTreeMap<String, usize> = BTreeMap::new();
    let mut attempts_by_status: BTreeMap<String, usize> = BTreeMap::new();
    let mut blocked_reasons: BTreeMap<String, usize> = BTreeMap::new();
    let mut attempts_total = 0usize;
    let mut pending_decisions = 0usize;
    let mut scope_amendments = 0usize;
    let mut elapsed_recorded_ms = 0i64;

    for rf in run_files {
        let entry = summarize_run(&rf)?;
        *runs_by_status.entry(entry.status.clone()).or_insert(0) += 1;
        attempts_total += entry.attempts_total;
        for (k, v) in &entry.attempts_by_status {
            *attempts_by_status.entry(k.clone()).or_insert(0) += *v;
        }
        pending_decisions += entry.pending_decisions;
        scope_amendments += entry.scope_amendments;
        elapsed_recorded_ms += entry.elapsed_recorded_ms;
        if let Some(reason) = &entry.block_reason {
            *blocked_reasons.entry(reason.clone()).or_insert(0) += 1;
        }
        runs.push(entry);
    }

    let summary = LedgerSummary {
        schema_version: RUN_SCHEMA_VERSION.to_string(),
        runs_root: runs_root.to_string_lossy().to_string(),
        runs_total: runs.len(),
        runs_by_status,
        attempts_total,
        attempts_by_status,
        pending_decisions,
        scope_amendments,
        blocked_reasons,
        elapsed_recorded_ms,
        runs,
    };
    serde_json::to_value(summary).map_err(|e| WfError::msg(format!("failed to serialize ledger: {e}")))
}

fn collect_run_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    let meta = match fs::symlink_metadata(dir) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(WfError::msg(format!("cannot read runs dir {}: {e}", dir.display()))),
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Ok(());
    }
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(|e| WfError::msg(format!("cannot list {}: {e}", dir.display())))?
        .filter_map(|e| e.ok().map(|ent| ent.path()))
        .collect();
    entries.sort();
    for path in entries {
        let Ok(m) = fs::symlink_metadata(&path) else {
            continue;
        };
        if m.file_type().is_symlink() {
            continue;
        }
        if m.is_dir() {
            collect_run_files(&path, out)?;
        } else if m.is_file() && path.file_name().and_then(|n| n.to_str()) == Some("run.json") {
            out.push(path);
        }
    }
    Ok(())
}

fn summarize_run(run_file: &Path) -> Result<RunLedgerEntry> {
    let raw: Value = load_json_no_symlink(run_file, "run state")?;
    let ver = raw.get("schema_version").and_then(Value::as_str).unwrap_or("");
    if ver != RUN_SCHEMA_VERSION {
        return Err(WfError::msg(format!(
            "unsupported run state schema_version '{ver}' in {} (expected '{RUN_SCHEMA_VERSION}')",
            run_file.display()
        )));
    }
    let state: RunState = serde_json::from_value(raw)
        .map_err(|e| WfError::msg(format!("invalid run state {}: {e}", run_file.display())))?;
    let mut att_by_status: BTreeMap<String, usize> = BTreeMap::new();
    let mut att_total = 0usize;
    let mut elapsed_ms = 0i64;
    for node in state.nodes.values() {
        for att in &node.attempts {
            att_total += 1;
            let status_key = serde_json::to_value(att.status)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_else(|| "unknown".into());
            *att_by_status.entry(status_key).or_insert(0) += 1;
            if let Some(fin) = &att.finished_at {
                elapsed_ms += duration_ms(&att.started_at, fin);
            }
        }
    }
    let pending_decisions = state.decisions.values().filter(|d| d.status == DecisionStatus::Pending).count();
    let status_str = serde_json::to_value(state.status)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| "unknown".into());

    Ok(RunLedgerEntry {
        workflow_id: state.workflow_id,
        run_id: state.run_id,
        run_ref: state.run_ref,
        status: status_str,
        revision: state.revision,
        nodes: state.nodes.len(),
        attempts_total: att_total,
        attempts_by_status: att_by_status,
        pending_decisions,
        scope_amendments: state.amendments.len(),
        budget_used: state.budget.used,
        budget_limit: state.budget.limit,
        block_reason: state.block_reason,
        elapsed_recorded_ms: elapsed_ms,
    })
}

fn duration_ms(start: &str, end: &str) -> i64 {
    match (DateTime::parse_from_rfc3339(start), DateTime::parse_from_rfc3339(end)) {
        (Ok(s), Ok(e)) => (e - s).num_milliseconds().max(0),
        _ => 0,
    }
}
