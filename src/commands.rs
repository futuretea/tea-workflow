use crate::engine::{
    amend_scope, answer_decision, begin_node, bind_attempt, complete_attempt, finish_run, init_run, recover_attempt,
    stop_run,
};
use crate::errors::{Result, WfError};
use crate::ir::CompiledWorkflow;
use crate::paths::{PathOpts, canonicalize_path, path_segment, resolve_ref};
use crate::state::{CompletePayload, DecisionStatus, ExecutionIdentity, NodeStatus, RunRequest, RunState, RunStatus};
use crate::store::{RUN_SCHEMA_VERSION, atomic_write_json, load_json_no_symlink, verify_run_path, with_run_lock};
use crate::twl::compile_file;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

pub fn cmd_validate_def(repo_root: &Path, twl_file: &Path) -> Result<Value> {
    let wf = compile_file(repo_root, twl_file)?;
    Ok(json!({
        "ok": true,
        "id": wf.id,
        "schema_version": wf.schema_version,
        "nodes": wf.nodes.len(),
        "fanouts": wf.fanouts.len(),
    }))
}

pub fn cmd_compile_def(repo_root: &Path, twl_file: &Path) -> Result<CompiledWorkflow> {
    compile_file(repo_root, twl_file)
}

pub fn cmd_init(repo_root: &Path, twl_file: &Path, run_id: &str, req_raw: &str, begin_next: bool) -> Result<Value> {
    let real_root = canonicalize_path(repo_root)
        .map_err(|e| WfError::msg(format!("invalid repo root {}: {e}", repo_root.display())))?;
    let wf = compile_file(&real_root, twl_file)?;
    path_segment(run_id)?;
    let req: RunRequest = parse_json_or_file(req_raw, "request")?;
    let rel_run_ref = format!("{}/{}/{}/run.json", wf.runs_dir, wf.id, run_id);
    let run_file = resolve_ref(&real_root, &rel_run_ref, PathOpts::resolve())?;
    with_run_lock(&run_file, true, || {
        if fs::symlink_metadata(&run_file).is_ok() {
            return Err(WfError::msg(format!("run already exists: {}", run_file.display())));
        }
        let mut state = init_run(&real_root, wf, run_id, req)?;
        let next_begun = if begin_next { maybe_begin_first_ready(&mut state, &real_root)? } else { None };
        atomic_write_json(&run_file, &state)?;
        Ok(json!({
            "run_ref": state.run_ref,
            "run_id": state.run_id,
            "workflow_id": state.workflow_id,
            "status": state.status,
            "revision": state.revision,
            "ready": ready_node_ids(&state),
            "next_begun": next_begun,
        }))
    })
}

pub fn cmd_status(run_file: &Path) -> Result<Value> {
    let state = load_verified_state(run_file)?;
    let running: Vec<Value> = state
        .nodes
        .values()
        .filter_map(|n| n.active_attempt().map(|a| json!({ "node_id": n.id, "attempt_id": a.id, "status": a.status })))
        .collect();
    let pending_decisions: Vec<Value> = state
        .decisions
        .values()
        .filter(|d| d.status == DecisionStatus::Pending)
        .map(|d| json!({ "id": d.id, "node_id": d.node_id, "prompt": d.prompt }))
        .collect();
    Ok(json!({
        "run_ref": state.run_ref,
        "workflow_id": state.workflow_id,
        "run_id": state.run_id,
        "schema_version": state.schema_version,
        "status": state.status,
        "revision": state.revision,
        "finish_reached": state.finish_reached,
        "block_reason": state.block_reason,
        "budget": state.budget,
        "ready": ready_node_ids(&state),
        "running": running,
        "pending_decisions": pending_decisions,
    }))
}

pub fn cmd_next(run_file: &Path) -> Result<Value> {
    let state = load_verified_state(run_file)?;
    let ready: Vec<Value> = state
        .nodes
        .values()
        .filter(|n| n.status == NodeStatus::Ready)
        .map(|n| {
            json!({
                "node_id": n.id,
                "execution": n.spec.execution,
                "skill": n.spec.skill,
                "goal": n.spec.goal,
                "visit_count": n.visit_count,
                "max_visits": n.spec.max_visits,
            })
        })
        .collect();
    Ok(json!({
        "run_ref": state.run_ref,
        "status": state.status,
        "revision": state.revision,
        "finish_reached": state.finish_reached,
        "ready": ready,
    }))
}

pub fn cmd_begin(run_file: &Path, node_id: &str, revision: u64) -> Result<Value> {
    with_verified_run_lock(run_file, |mut state| {
        let root = PathBuf::from(&state.repo_root);
        let resp = begin_node(&mut state, node_id, revision, &root)?;
        atomic_write_json(run_file, &state)?;
        Ok(resp)
    })
}

pub fn cmd_bind(run_file: &Path, attempt_id: &str, execution_raw: &str, revision: u64) -> Result<Value> {
    let exec: ExecutionIdentity = parse_json_or_file(execution_raw, "execution")?;
    with_verified_run_lock(run_file, |mut state| {
        let resp = bind_attempt(&mut state, attempt_id, exec, revision)?;
        if !resp.get("unchanged").and_then(Value::as_bool).unwrap_or(false) {
            atomic_write_json(run_file, &state)?;
        }
        Ok(resp)
    })
}

pub fn cmd_complete(
    run_file: &Path,
    attempt_id: &str,
    result_raw: &str,
    execution_raw: Option<&str>,
    revision: u64,
    begin_next: bool,
) -> Result<Value> {
    let payload: CompletePayload = parse_json_or_file(result_raw, "result")?;
    let exec_opt: Option<ExecutionIdentity> = match execution_raw {
        Some(raw) => Some(parse_json_or_file(raw, "execution")?),
        None => None,
    };
    with_verified_run_lock(run_file, |mut state| {
        let root = PathBuf::from(&state.repo_root);
        let mut resp = complete_attempt(&mut state, attempt_id, payload, exec_opt, revision, &root)?;
        let is_replay = resp.get("idempotent_replay").and_then(Value::as_bool).unwrap_or(false);
        if !is_replay {
            if begin_next && state.status == RunStatus::Active {
                let next_begun = maybe_begin_first_ready(&mut state, &root)?;
                if let Some(obj) = resp.as_object_mut() {
                    obj.insert("revision".into(), json!(state.revision));
                    obj.insert("next_begun".into(), json!(next_begun));
                }
            }
            atomic_write_json(run_file, &state)?;
        }
        Ok(resp)
    })
}

pub fn cmd_recover(run_file: &Path, attempt_id: &str, reason: &str, revision: u64) -> Result<Value> {
    with_verified_run_lock(run_file, |mut state| {
        let resp = recover_attempt(&mut state, attempt_id, reason, revision)?;
        atomic_write_json(run_file, &state)?;
        Ok(resp)
    })
}

pub fn cmd_answer(run_file: &Path, decision_id: &str, payload_raw: &str, revision: u64) -> Result<Value> {
    let payload: Value = parse_json_or_file(payload_raw, "answer")?;
    with_verified_run_lock(run_file, |mut state| {
        let resp = answer_decision(&mut state, decision_id, payload, revision)?;
        atomic_write_json(run_file, &state)?;
        Ok(resp)
    })
}

pub fn cmd_amend(run_file: &Path, add_scope: &[String], source_ref: &str, revision: u64) -> Result<Value> {
    with_verified_run_lock(run_file, |mut state| {
        let root = PathBuf::from(&state.repo_root);
        let resp = amend_scope(&mut state, add_scope, source_ref, revision, &root)?;
        atomic_write_json(run_file, &state)?;
        Ok(resp)
    })
}

pub fn cmd_stop(run_file: &Path, reason_ref: &str, revision: u64) -> Result<Value> {
    with_verified_run_lock(run_file, |mut state| {
        let root = PathBuf::from(&state.repo_root);
        let resp = stop_run(&mut state, reason_ref, revision, &root)?;
        atomic_write_json(run_file, &state)?;
        Ok(resp)
    })
}

pub fn cmd_finish(run_file: &Path, revision: u64) -> Result<Value> {
    with_verified_run_lock(run_file, |mut state| {
        let resp = finish_run(&mut state, revision)?;
        atomic_write_json(run_file, &state)?;
        Ok(resp)
    })
}

fn with_verified_run_lock<T, F>(run_file: &Path, f: F) -> Result<T>
where
    F: FnOnce(RunState) -> Result<T>,
{
    let _ = load_verified_state(run_file)?;
    with_run_lock(run_file, false, || {
        let state = load_verified_state(run_file)?;
        f(state)
    })
}

pub fn load_verified_state(run_file: &Path) -> Result<RunState> {
    let raw: Value = load_json_no_symlink(run_file, "run state")?;
    let ver = raw.get("schema_version").and_then(Value::as_str).unwrap_or("");
    if ver != RUN_SCHEMA_VERSION {
        return Err(WfError::msg(format!(
            "unsupported run state schema_version '{ver}' (expected '{RUN_SCHEMA_VERSION}')"
        )));
    }
    let state: RunState =
        serde_json::from_value(raw).map_err(|e| WfError::msg(format!("invalid run state schema: {e}")))?;
    verify_run_path(run_file, &state.repo_root, &state.runs_dir, &state.workflow_id, &state.run_id, &state.run_ref)?;
    Ok(state)
}

fn maybe_begin_first_ready(state: &mut RunState, repo_root: &Path) -> Result<Option<Value>> {
    let candidates = ready_node_ids(state);
    for id in candidates {
        let rev = state.revision;
        let mut trial = state.clone();
        if let Ok(resp) = begin_node(&mut trial, &id, rev, repo_root) {
            *state = trial;
            return Ok(Some(resp));
        }
    }
    Ok(None)
}

fn ready_node_ids(state: &RunState) -> Vec<String> {
    state.nodes.values().filter(|n| n.status == NodeStatus::Ready).map(|n| n.id.clone()).collect()
}

pub fn parse_json_or_file<T: DeserializeOwned>(raw: &str, label: &str) -> Result<T> {
    let trimmed = raw.trim();
    if trimmed.starts_with('{') || trimmed.starts_with('[') || trimmed.starts_with('"') {
        return serde_json::from_str(trimmed).map_err(|e| WfError::msg(format!("invalid {label} JSON: {e}")));
    }
    let p = Path::new(trimmed);
    if p.is_file() {
        let content =
            fs::read_to_string(p).map_err(|e| WfError::msg(format!("cannot read {label} file {trimmed}: {e}")))?;
        return serde_json::from_str(&content)
            .map_err(|e| WfError::msg(format!("invalid {label} JSON in {trimmed}: {e}")));
    }
    serde_json::from_str(trimmed)
        .map_err(|e| WfError::msg(format!("invalid {label} JSON or missing file '{trimmed}': {e}")))
}
