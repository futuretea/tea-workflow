use crate::errors::{Result, WfError};
use crate::evidence::sha256_bytes;
use crate::ir::{DistinctFromExpr, ExprContext, InputBinding, check_safe_rel_path, validate_field_value};
use crate::paths::{PathOpts, canonical_ref, is_within_scope, resolve_ref, scopes_overlap};
use crate::state::{
    Attempt, AttemptStatus, CompletePayload, DecisionStatus, ExecutionIdentity, NodeInstance, NodeStatus, RunState,
    RunStatus, now_iso,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub(crate) fn require_active_and_rev(state: &RunState, rev: u64) -> Result<()> {
    if state.status.is_terminal() {
        return Err(WfError::with_code(format!("run is in terminal status {:?}", state.status), 3));
    }
    if state.revision != rev {
        return Err(WfError::msg(format!("revision mismatch: expected {}, got {rev}", state.revision)));
    }
    Ok(())
}

pub(crate) fn effective_write_scope<'a>(state: &'a RunState, node: &'a NodeInstance) -> &'a [String] {
    if node.spec.write_scope_from_request { &state.request.scope } else { &node.spec.write_scope }
}

fn active_scope(node: &NodeInstance) -> &[String] {
    if node.spec.read_scope_from.is_some() {
        &node.active_attempt().expect("active scope requires running node").input_snapshot.refs
    } else {
        &node.spec.read_scope
    }
}

pub(crate) fn active_canonical<'a>(node: &'a NodeInstance, root: &Path) -> Result<std::borrow::Cow<'a, [String]>> {
    if node.spec.read_scope_from.is_some() {
        Ok(std::borrow::Cow::Borrowed(active_scope(node)))
    } else {
        Ok(std::borrow::Cow::Owned(canon_scopes(root, &node.spec.read_scope)?))
    }
}

pub(crate) fn build_begin_envelope(
    node: &NodeInstance,
    req_scope: &[String],
    attempt_id: &str,
    resolved_inputs: &BTreeMap<String, Vec<String>>,
    decision_answer: &Option<Value>,
) -> Value {
    let write_scope = if node.spec.write_scope_from_request { req_scope } else { &node.spec.write_scope };
    let mut envelope = json!({
        "node_id": node.id,
        "attempt_id": attempt_id,
        "execution": node.spec.execution,
        "skill": node.spec.skill,
        "goal": node.spec.goal,
        "inputs": resolved_inputs,
        "outputs": node.spec.outputs,
        "read_scope": active_scope(node),
        "write_scope": write_scope,
        "locks": node.spec.locks,
        "readonly": node.spec.readonly,
        "decision_answer": decision_answer,
        "meta": node.spec.meta,
    });
    if let Some(manifest) = &node.scope_manifest {
        envelope["read_scope_manifest"] = json!(&manifest.r#ref);
    }
    envelope
}

pub(crate) fn check_concurrency_exclusions(
    state: &RunState,
    candidate: &NodeInstance,
    cand_r: &[String],
    repo_root: &Path,
) -> Result<()> {
    let cand_w = canon_scopes(repo_root, effective_write_scope(state, candidate))?;
    let cand_locks: BTreeSet<&str> = candidate.spec.locks.iter().map(String::as_str).collect();
    for other in state.nodes.values() {
        if other.id == candidate.id || other.active_attempt().is_none() {
            continue;
        }
        let oth_w = canon_scopes(repo_root, effective_write_scope(state, other))?;
        let oth_r = active_canonical(other, repo_root)?;
        let scope_conflict =
            any_overlap(&cand_w, &oth_w) || any_overlap(&cand_w, &oth_r) || any_overlap(cand_r, &oth_w);
        if scope_conflict {
            return Err(WfError::msg(format!(
                "scope conflict between node '{}' and active node '{}'",
                candidate.id, other.id
            )));
        }
        if other.spec.locks.iter().any(|l| cand_locks.contains(l.as_str())) {
            return Err(WfError::msg(format!(
                "lock conflict between node '{}' and active node '{}'",
                candidate.id, other.id
            )));
        }
    }
    Ok(())
}

pub(crate) fn canon_scopes(repo_root: &Path, scopes: &[String]) -> Result<Vec<String>> {
    scopes.iter().map(|s| Ok(canonical_ref(repo_root, s, PathOpts::resolve())?.ref_path)).collect()
}

fn any_overlap(a: &[String], b: &[String]) -> bool {
    a.iter().any(|x| b.iter().any(|y| scopes_overlap(x, y)))
}

pub(crate) fn check_distinct_from(
    state: &RunState,
    node: &NodeInstance,
    body: &str,
    exclude_attempt_id: Option<&str>,
) -> Result<()> {
    let mut forbidden = BTreeSet::new();
    for expr in &node.spec.distinct_from {
        match expr {
            DistinctFromExpr::RunOwner => {
                forbidden.insert(state.request.owner.clone());
            }
            DistinctFromExpr::SelfPriorExecutors => {
                forbidden.extend(node.prior_executors.iter().cloned());
            }
            DistinctFromExpr::NodeExecutors { node_id } => {
                if let Some(n) = state.nodes.get(node_id) {
                    collect_node_executors(n, exclude_attempt_id, &mut forbidden);
                }
            }
            DistinctFromExpr::NodePriorExecutors { node_id } => {
                if let Some(n) = state.nodes.get(node_id) {
                    forbidden.extend(n.prior_executors.iter().cloned());
                }
            }
            DistinctFromExpr::FanoutExecutors { fanout_id } => {
                for n in state.nodes.values().filter(|n| n.join_group_id.as_deref() == Some(fanout_id.as_str())) {
                    collect_node_executors(n, exclude_attempt_id, &mut forbidden);
                }
            }
            DistinctFromExpr::FanoutPriorExecutors { fanout_id } => {
                for n in state.nodes.values().filter(|n| n.join_group_id.as_deref() == Some(fanout_id.as_str())) {
                    forbidden.extend(n.prior_executors.iter().cloned());
                }
            }
        }
    }
    if forbidden.contains(body) {
        return Err(WfError::msg(format!("execution identity '{body}' violates distinct_from on node '{}'", node.id)));
    }
    Ok(())
}

fn collect_node_executors(node: &NodeInstance, exclude_attempt_id: Option<&str>, out: &mut BTreeSet<String>) {
    for att in &node.attempts {
        if att.status == AttemptStatus::NotDispatched || Some(att.id.as_str()) == exclude_attempt_id {
            continue;
        }
        if let Some(exec) = &att.execution {
            out.insert(exec.body.clone());
        }
    }
}

pub(crate) fn resolve_node_input_files(
    state: &RunState,
    node: &NodeInstance,
    repo_root: &Path,
) -> Result<BTreeMap<String, Vec<String>>> {
    let mut out = BTreeMap::new();
    for (k, binding) in &node.spec.inputs {
        let raw_paths = resolve_input_binding_paths(state, binding)?;
        let mut verified = Vec::with_capacity(raw_paths.len());
        for rp in raw_paths {
            check_safe_rel_path(k, &rp)?;
            let resolved = canonical_ref(repo_root, &rp, PathOpts::resolve().exists_file())?;
            verified.push(resolved.ref_path);
        }
        out.insert(k.clone(), verified);
    }
    Ok(out)
}

fn resolve_input_binding_paths(state: &RunState, binding: &InputBinding) -> Result<Vec<String>> {
    match binding {
        InputBinding::StaticPath { path } => Ok(vec![path.clone()]),
        InputBinding::RequestParam { param } => extract_request_paths(state, param),
        InputBinding::NodeOutput { node_id, output_key } => {
            let target = state.nodes.get(node_id).ok_or_else(|| WfError::msg(format!("missing node '{node_id}'")))?;
            let p = target
                .outputs
                .get(output_key)
                .ok_or_else(|| WfError::msg(format!("missing output '{output_key}' on node '{node_id}'")))?;
            Ok(vec![p.clone()])
        }
        InputBinding::FanoutOutput { fanout_id, output_key } => {
            let round = state.fanout_rounds.get(fanout_id).copied().unwrap_or(0);
            let mut paths = Vec::new();
            for child in state
                .nodes
                .values()
                .filter(|n| n.join_group_id.as_deref() == Some(fanout_id.as_str()) && n.round == round)
            {
                let p = child.outputs.get(output_key).ok_or_else(|| {
                    WfError::msg(format!("missing output '{output_key}' on fanout child '{}'", child.id))
                })?;
                paths.push(p.clone());
            }
            if paths.is_empty() {
                return Err(WfError::msg(format!("fanout '{fanout_id}' has no outputs for '{output_key}'")));
            }
            Ok(paths)
        }
    }
}

fn extract_request_paths(state: &RunState, param: &str) -> Result<Vec<String>> {
    let val = state
        .request
        .params
        .get(param)
        .ok_or_else(|| WfError::msg(format!("missing request param '{param}' for inputs binding")))?;
    if let Some(s) = val.as_str() {
        return Ok(vec![s.to_string()]);
    }
    if let Some(arr) = val.as_array() {
        let mut out = Vec::with_capacity(arr.len());
        for v in arr {
            out.push(
                v.as_str()
                    .ok_or_else(|| WfError::msg(format!("request.{param} must contain path strings")))?
                    .to_string(),
            );
        }
        return Ok(out);
    }
    Err(WfError::msg(format!("request.{param} is not a path or list<path>")))
}

pub(crate) fn resolve_effective_execution(
    att: &Attempt,
    exec_opt: Option<ExecutionIdentity>,
) -> Result<ExecutionIdentity> {
    match (&att.status, &att.execution, exec_opt) {
        (AttemptStatus::Prepared, _, Some(exec)) => {
            if exec.body.trim().is_empty() {
                return Err(WfError::msg("execution.body must be non-empty"));
            }
            Ok(exec)
        }
        (AttemptStatus::Prepared, _, None) => Err(WfError::msg("completing a prepared attempt requires --execution")),
        (AttemptStatus::Bound, Some(bound), Some(provided)) => {
            if &provided != bound {
                return Err(WfError::msg("conflicting --execution for already bound attempt"));
            }
            Ok(bound.clone())
        }
        (AttemptStatus::Bound, Some(bound), None) => Ok(bound.clone()),
        _ => Err(WfError::msg("invalid attempt execution state")),
    }
}

pub(crate) fn validate_complete_payload(
    state: &RunState,
    node: &NodeInstance,
    payload: &CompletePayload,
    repo_root: &Path,
) -> Result<BTreeMap<String, String>> {
    validate_outcome_requirements(node, payload)?;
    for (k, val) in &payload.facts {
        if let Some(ty) = node.spec.facts.get(k) {
            validate_field_value(&format!("facts.{k}"), ty, val, Some(repo_root))?;
        }
    }
    validate_submitted_outputs(state, node, &payload.outputs, repo_root)
}

fn validate_outcome_requirements(node: &NodeInstance, payload: &CompletePayload) -> Result<()> {
    if payload.outcome == "ok" {
        for req_out in &node.spec.outputs {
            if !payload.outputs.contains_key(req_out) {
                return Err(WfError::msg(format!("missing required output '{req_out}' on node '{}'", node.id)));
            }
        }
        for req_fact in node.spec.facts.keys() {
            if !node.spec.optional_facts.contains(req_fact) && !payload.facts.contains_key(req_fact) {
                return Err(WfError::msg(format!("missing required fact '{req_fact}' on node '{}'", node.id)));
            }
        }
    } else if payload.outcome == "needs_decision" {
        let valid_prompt = match &payload.decision_prompt {
            Some(Value::String(s)) => !s.trim().is_empty(),
            Some(Value::Object(m)) => !m.is_empty(),
            Some(Value::Array(a)) => !a.is_empty(),
            _ => false,
        };
        if !valid_prompt {
            return Err(WfError::msg("outcome 'needs_decision' requires non-empty decision_prompt"));
        }
    }
    Ok(())
}

fn validate_submitted_outputs(
    state: &RunState,
    node: &NodeInstance,
    outputs: &BTreeMap<String, String>,
    repo_root: &Path,
) -> Result<BTreeMap<String, String>> {
    let run_dir = state.run_dir_rel();
    let canon_write = canon_scopes(repo_root, effective_write_scope(state, node))?;
    let canon_read = active_canonical(node, repo_root)?;
    let resolved_input_set: BTreeSet<String> =
        resolve_node_input_files(state, node, repo_root).unwrap_or_default().into_values().flatten().collect();

    let mut canonical_outputs = BTreeMap::new();
    for (k, raw_path) in outputs {
        check_safe_rel_path(k, raw_path)?;
        let resolved = canonical_ref(repo_root, raw_path, PathOpts::resolve().exists_file())?;
        let p = &resolved.ref_path;
        let in_allowed = is_within_scope(p, &run_dir) || canon_write.iter().any(|ws| is_within_scope(p, ws));
        if !in_allowed {
            return Err(WfError::msg(format!(
                "output '{k}' path '{p}' is outside node.write_scope and run directory '{run_dir}'"
            )));
        }
        if node.spec.readonly {
            check_readonly_output_boundary(node, p, &state.runs_dir, &resolved_input_set, &canon_read)?;
        }
        let _ = resolve_ref(repo_root, p, PathOpts::resolve().exists_file())?;
        canonical_outputs.insert(k.clone(), resolved.ref_path);
    }
    Ok(canonical_outputs)
}

fn check_readonly_output_boundary(
    node: &NodeInstance,
    path: &str,
    runs_dir: &str,
    input_set: &BTreeSet<String>,
    canon_read: &[String],
) -> Result<()> {
    if input_set.contains(path) {
        return Err(WfError::msg(format!("readonly node '{}' output '{path}' cannot overwrite node.inputs", node.id)));
    }
    let in_runs_dir_read =
        canon_read.iter().filter(|rs| is_within_scope(rs, runs_dir)).any(|rs| is_within_scope(path, rs));
    if in_runs_dir_read {
        return Err(WfError::msg(format!(
            "readonly node '{}' output '{path}' falls inside a runs_dir-interior read_scope entry",
            node.id
        )));
    }
    Ok(())
}

pub(crate) fn check_idempotent_replay(
    state: &RunState,
    attempt_id: &str,
    digest: &str,
    exec_opt: Option<&ExecutionIdentity>,
    rev: u64,
) -> Result<Option<Value>> {
    for node in state.nodes.values() {
        if let Some(att) = node.attempts.iter().find(|a| a.id == attempt_id)
            && att.status.is_completed_replayable()
            && att.base_revision == Some(rev)
        {
            let exec_matches = exec_opt.is_none_or(|e| att.execution.as_ref() == Some(e));
            if att.result_digest.as_deref() == Some(digest) && exec_matches {
                return Ok(Some(json!({
                    "run_ref": state.run_ref,
                    "status": state.status,
                    "revision": state.revision,
                    "finish_reached": state.finish_reached,
                    "block_reason": state.block_reason,
                    "attempt": att,
                    "idempotent_replay": true,
                })));
            }
            return Err(WfError::msg(format!(
                "conflicting idempotent replay for attempt '{attempt_id}' at base_revision {rev}"
            )));
        }
    }
    Ok(None)
}

pub(crate) fn commit_drift_block(
    state: &mut RunState,
    node_id: &str,
    attempt_id: &str,
    eff_exec: ExecutionIdentity,
    rev: u64,
    digest: String,
) -> Result<Value> {
    let now = now_iso();
    let node = state.nodes.get_mut(node_id).expect("found");
    push_unique(&mut node.executors, &eff_exec.body);
    let att = node.attempts.iter_mut().find(|a| a.id == attempt_id).expect("found");
    att.execution = Some(eff_exec);
    att.status = AttemptStatus::Invalidated;
    att.invalidation_reason = Some("batch_input_drift".into());
    att.base_revision = Some(rev);
    att.result_digest = Some(digest);
    att.finished_at = Some(now.clone());
    let att_out = att.clone();
    state.status = RunStatus::Blocked;
    state.block_reason = Some("batch_input_drift".into());
    state.revision += 1;
    state.updated_at = now;
    Ok(json!({
        "run_ref": state.run_ref,
        "status": state.status,
        "revision": state.revision,
        "block_reason": state.block_reason,
        "attempt": att_out,
        "idempotent_replay": false,
    }))
}

pub(crate) fn commit_own_drift(
    state: &mut RunState,
    node_id: &str,
    attempt_id: &str,
    eff_exec: ExecutionIdentity,
    rev: u64,
    digest: String,
) -> Result<Value> {
    let now = now_iso();
    let node = state.nodes.get_mut(node_id).expect("found");
    push_unique(&mut node.executors, &eff_exec.body);
    let att = node.attempts.iter_mut().find(|a| a.id == attempt_id).expect("found");
    att.execution = Some(eff_exec);
    att.status = AttemptStatus::Invalidated;
    att.invalidation_reason = Some("input_drift".into());
    att.base_revision = Some(rev);
    att.result_digest = Some(digest);
    att.finished_at = Some(now.clone());
    let att_out = att.clone();
    node.status = NodeStatus::Ready;
    state.revision += 1;
    state.updated_at = now;
    Ok(json!({
        "run_ref": state.run_ref,
        "status": state.status,
        "revision": state.revision,
        "attempt": att_out,
        "idempotent_replay": false,
    }))
}

pub(crate) fn build_expr_context(
    state: &RunState,
    current_node_id: &str,
    current_facts: &BTreeMap<String, Value>,
) -> ExprContext {
    let mut node_facts = BTreeMap::new();
    let mut node_visits = BTreeMap::new();
    for (id, n) in &state.nodes {
        let facts = if id == current_node_id { current_facts.clone() } else { n.facts.clone() };
        node_facts.insert(id.clone(), facts);
        node_visits.insert(id.clone(), n.visit_count);
    }
    ExprContext {
        request: state.request.params.clone(),
        facts: current_facts.clone(),
        node_facts,
        node_visits,
        budget_used: state.budget.used,
        budget_limit: state.budget.limit,
    }
}

pub(crate) fn latest_answered_decision(state: &RunState, node_id: &str) -> Option<Value> {
    state
        .decisions
        .values()
        .filter(|d| d.node_id == node_id && d.status == DecisionStatus::Answered)
        .max_by_key(|d| d.id.strip_prefix("dec-").and_then(|n| n.parse::<u64>().ok()).unwrap_or(0))
        .and_then(|d| d.answer.clone())
}

pub(crate) fn find_attempt_node(state: &RunState, attempt_id: &str) -> Result<String> {
    state
        .nodes
        .values()
        .find(|n| n.attempts.iter().any(|a| a.id == attempt_id))
        .map(|n| n.id.clone())
        .ok_or_else(|| WfError::msg(format!("unknown attempt '{attempt_id}'")))
}

pub(crate) fn compute_result_digest(payload: &CompletePayload) -> String {
    let bytes = serde_json::to_vec(payload).unwrap_or_default();
    sha256_bytes(&bytes)
}

pub(crate) fn push_unique(list: &mut Vec<String>, item: &str) {
    if !list.iter().any(|x| x == item) {
        list.push(item.to_string());
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn record_completed_attempt(
    state: &mut RunState,
    node_id: &str,
    attempt_id: &str,
    outcome: &str,
    eff_exec: ExecutionIdentity,
    canonical_outputs: BTreeMap<String, String>,
    facts: BTreeMap<String, Value>,
    output_snapshot: Option<crate::evidence::EvidenceSnapshot>,
    rev: u64,
    digest: String,
    is_pause: bool,
    now: &str,
) {
    let node = state.nodes.get_mut(node_id).expect("found");
    push_unique(&mut node.executors, &eff_exec.body);
    if outcome == "ok" {
        push_unique(&mut node.prior_executors, &eff_exec.body);
        node.outputs.extend(canonical_outputs.clone());
        node.facts = facts.clone();
    }
    if is_pause {
        node.status = NodeStatus::WaitingDecision;
    } else {
        node.status = NodeStatus::Done;
        node.visit_count += 1;
    }
    let att = node.attempts.iter_mut().find(|a| a.id == attempt_id).expect("found");
    att.execution = Some(eff_exec);
    att.status = if outcome == "failed" { AttemptStatus::Failed } else { AttemptStatus::Succeeded };
    att.base_revision = Some(rev);
    att.result_digest = Some(digest);
    att.outcome = Some(outcome.to_string());
    att.outputs = canonical_outputs;
    att.facts = facts;
    att.output_snapshot = output_snapshot;
    att.finished_at = Some(now.to_string());
}
