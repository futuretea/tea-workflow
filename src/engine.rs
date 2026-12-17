use crate::engine_checks::{
    build_begin_envelope, build_expr_context, check_concurrency_exclusions, check_distinct_from,
    check_idempotent_replay, commit_drift_block, commit_own_drift, compute_result_digest, find_attempt_node,
    latest_answered_decision, push_unique, record_completed_attempt, require_active_and_rev,
    resolve_effective_execution, resolve_node_input_files, validate_complete_payload,
};
use crate::errors::{Result, WfError};
use crate::evidence::{self, sha256_file};
use crate::fanout::{activate_round, has_sibling_input_drift, maybe_activate_join};
use crate::ir::{
    CompiledWorkflow, EdgeTarget, ExecutionMode, ExprContext, check_safe_rel_path, eval_bool, validate_field_value,
};
use crate::paths::{PathOpts, canonical_ref, is_within_scope, path_segment};
use crate::read_scope;
use crate::state::{
    Attempt, AttemptStatus, BudgetState, CompletePayload, Decision, DecisionStatus, ExecutionIdentity, NodeInstance,
    NodeStatus, RunRequest, RunState, RunStatus, ScopeAmendment, now_iso,
};
use crate::store::RUN_SCHEMA_VERSION;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub fn init_run(repo_root: &Path, wf: CompiledWorkflow, run_id: &str, mut req: RunRequest) -> Result<RunState> {
    path_segment(run_id)?;
    if req.owner.trim().is_empty() {
        return Err(WfError::msg("request.owner must be a non-empty string"));
    }
    if req.scope.is_empty() {
        return Err(WfError::msg("request.scope must contain at least one repository-relative path"));
    }
    let mut clean_scope = Vec::with_capacity(req.scope.len());
    for s in &req.scope {
        check_safe_rel_path("request.scope", s)?;
        clean_scope.push(canonical_ref(repo_root, s, PathOpts::resolve())?.ref_path);
    }
    req.scope = clean_scope;

    for (k, def) in &wf.request.defaults {
        req.params.entry(k.clone()).or_insert_with(|| def.clone());
    }
    for req_key in &wf.request.required {
        if !req.params.contains_key(req_key) {
            return Err(WfError::msg(format!("missing required request param '{req_key}'")));
        }
    }
    for (k, ty) in &wf.request.types {
        if let Some(val) = req.params.get(k) {
            validate_field_value(&format!("request.params.{k}"), ty, val, Some(repo_root))?;
        }
    }

    let entry_set: BTreeSet<&str> = wf.entry.iter().map(String::as_str).collect();
    let mut nodes = BTreeMap::new();
    for (id, spec) in &wf.nodes {
        let status = if entry_set.contains(id.as_str()) { NodeStatus::Ready } else { NodeStatus::Pending };
        nodes.insert(
            id.clone(),
            NodeInstance {
                id: id.clone(),
                spec: spec.clone(),
                scope_manifest: None,
                status,
                visit_count: 0,
                round: 0,
                join_group_id: None,
                executors: Vec::new(),
                prior_executors: Vec::new(),
                outputs: BTreeMap::new(),
                facts: BTreeMap::new(),
                attempts: Vec::new(),
            },
        );
    }

    let now = now_iso();
    let run_ref = format!("{}/{}/{}/run.json", wf.runs_dir, wf.id, run_id);
    Ok(RunState {
        schema_version: RUN_SCHEMA_VERSION.to_string(),
        workflow_id: wf.id.clone(),
        run_id: run_id.to_string(),
        run_ref,
        repo_root: repo_root.to_string_lossy().to_string(),
        runs_dir: wf.runs_dir.clone(),
        status: RunStatus::Active,
        revision: 1,
        finish_reached: false,
        block_reason: None,
        stop_reason_ref: None,
        stop_reason_sha256: None,
        budget: BudgetState { used: 0, limit: wf.budget },
        request: req,
        workflow: wf,
        nodes,
        decisions: BTreeMap::new(),
        amendments: Vec::new(),
        fanout_rounds: BTreeMap::new(),
        created_at: now.clone(),
        updated_at: now,
    })
}

pub fn begin_node(state: &mut RunState, node_id: &str, rev: u64, repo_root: &Path) -> Result<Value> {
    require_active_and_rev(state, rev)?;
    let node = state.nodes.get(node_id).ok_or_else(|| WfError::msg(format!("unknown node '{node_id}'")))?;
    if node.status != NodeStatus::Ready || node.active_attempt().is_some() {
        return Err(WfError::msg(format!("node '{node_id}' is not ready to begin (status: {:?})", node.status)));
    }
    if node.visit_count >= node.spec.max_visits {
        return Err(WfError::msg(format!("node '{node_id}' reached max_visits {}", node.spec.max_visits)));
    }
    for ws in &node.spec.write_scope {
        let canon = canonical_ref(repo_root, ws, PathOpts::resolve())?.ref_path;
        if !state.request.scope.iter().any(|auth| is_within_scope(&canon, auth)) {
            return Err(WfError::msg(format!(
                "node '{node_id}' write_scope '{ws}' is outside authorized Run.request.scope"
            )));
        }
    }
    if node.spec.execution == ExecutionMode::Coordinator {
        check_distinct_from(state, node, &state.request.owner, None)?;
    }
    let resolved_inputs = resolve_node_input_files(state, node, repo_root)?;
    let input_snapshot = read_scope::freeze(state, node, &resolved_inputs, repo_root)?;
    let decision_answer = latest_answered_decision(state, node_id);

    let is_coord = node.spec.execution == ExecutionMode::Coordinator;
    let owner = state.request.owner.clone();
    let seq = node.attempts.len() + 1;
    let attempt_id = format!("{node_id}#{seq}");
    let execution = is_coord.then(|| ExecutionIdentity {
        body: owner.clone(),
        mode: ExecutionMode::Coordinator,
        provider: None,
        model: None,
        invocation_ref: None,
        source: None,
    });
    let attempt = Attempt {
        id: attempt_id.clone(),
        node_id: node_id.to_string(),
        status: if is_coord { AttemptStatus::Bound } else { AttemptStatus::Prepared },
        execution,
        input_snapshot,
        output_snapshot: None,
        base_revision: None,
        result_digest: None,
        invalidation_reason: None,
        outcome: None,
        outputs: BTreeMap::new(),
        facts: BTreeMap::new(),
        decision_answer: decision_answer.clone(),
        started_at: now_iso(),
        finished_at: None,
    };

    let node_mut = state.nodes.get_mut(node_id).expect("verified");
    if is_coord {
        push_unique(&mut node_mut.executors, &owner);
    }
    node_mut.status = NodeStatus::Running;
    node_mut.attempts.push(attempt.clone());
    let envelope =
        build_begin_envelope(node_mut, &state.request.scope, &attempt_id, &resolved_inputs, &decision_answer);
    state.revision += 1;
    state.updated_at = now_iso();
    Ok(json!({
        "run_ref": state.run_ref,
        "status": state.status,
        "revision": state.revision,
        "attempt": attempt,
        "envelope": envelope,
    }))
}

pub fn bind_attempt(state: &mut RunState, attempt_id: &str, exec: ExecutionIdentity, rev: u64) -> Result<Value> {
    require_active_and_rev(state, rev)?;
    if exec.body.trim().is_empty() {
        return Err(WfError::msg("execution.body must be non-empty"));
    }
    let node_id = find_attempt_node(state, attempt_id)?;
    let node = state.nodes.get(&node_id).expect("found");
    let att = node.attempts.iter().find(|a| a.id == attempt_id).expect("found");
    if att.status == AttemptStatus::Bound {
        if att.execution.as_ref() == Some(&exec) {
            return Ok(json!({
                "run_ref": state.run_ref,
                "status": state.status,
                "revision": state.revision,
                "attempt": att,
                "unchanged": true,
            }));
        }
        return Err(WfError::msg("attempt already bound to a different execution identity"));
    }
    if att.status != AttemptStatus::Prepared {
        return Err(WfError::msg(format!("cannot bind attempt in status {:?}", att.status)));
    }
    check_distinct_from(state, node, &exec.body, Some(attempt_id))?;

    let node_mut = state.nodes.get_mut(&node_id).expect("found");
    push_unique(&mut node_mut.executors, &exec.body);
    let att_mut = node_mut.attempts.iter_mut().find(|a| a.id == attempt_id).expect("found");
    att_mut.status = AttemptStatus::Bound;
    att_mut.execution = Some(exec);
    let cloned_att = att_mut.clone();
    state.revision += 1;
    state.updated_at = now_iso();
    Ok(json!({
        "run_ref": state.run_ref,
        "status": state.status,
        "revision": state.revision,
        "attempt": cloned_att,
        "unchanged": false,
    }))
}

pub fn complete_attempt(
    state: &mut RunState,
    attempt_id: &str,
    payload: CompletePayload,
    exec_opt: Option<ExecutionIdentity>,
    rev: u64,
    repo_root: &Path,
) -> Result<Value> {
    let digest = compute_result_digest(&payload);
    // Step 1: Exact idempotent replay check BEFORE terminal/revision rejection (I2/I3)
    if let Some(replay_resp) = check_idempotent_replay(state, attempt_id, &digest, exec_opt.as_ref(), rev)? {
        return Ok(replay_resp);
    }
    // Step 2: Active run and revision check
    require_active_and_rev(state, rev)?;

    // Work on a clone so ANY validation/edge/target error guarantees zero mutation (I1)
    let mut next = state.clone();
    let resp = complete_attempt_inner(&mut next, attempt_id, payload, exec_opt, rev, digest, repo_root)?;
    *state = next;
    Ok(resp)
}

fn complete_attempt_inner(
    state: &mut RunState,
    attempt_id: &str,
    payload: CompletePayload,
    exec_opt: Option<ExecutionIdentity>,
    rev: u64,
    digest: String,
    repo_root: &Path,
) -> Result<Value> {
    let node_id = find_attempt_node(state, attempt_id)?;
    let node_snap = state.nodes.get(&node_id).expect("found").clone();
    let att_snap = node_snap.attempts.iter().find(|a| a.id == attempt_id).expect("found").clone();
    if !att_snap.status.is_active() || node_snap.status != NodeStatus::Running {
        return Err(WfError::msg(format!("attempt '{attempt_id}' is not active")));
    }

    let eff_exec = resolve_effective_execution(&att_snap, exec_opt)?;
    check_distinct_from(state, &node_snap, &eff_exec.body, Some(attempt_id))?;
    let canonical_outputs = validate_complete_payload(state, &node_snap, &payload, repo_root)?;
    let out_refs: Vec<String> = canonical_outputs.values().cloned().collect();
    let output_snapshot = if out_refs.is_empty() {
        None
    } else {
        Some(evidence::snapshot(repo_root, &out_refs, false, Some(&state.runs_dir))?)
    };

    // Step 4: Same-(join_group_id, round) sibling drift check (I7)
    if has_sibling_input_drift(state, &node_id, repo_root) {
        return commit_drift_block(state, &node_id, attempt_id, eff_exec, rev, digest);
    }
    // Step 5: Own input_snapshot drift check
    if !evidence::is_fresh(repo_root, &att_snap.input_snapshot, Some(&state.runs_dir)) {
        return commit_own_drift(state, &node_id, attempt_id, eff_exec, rev, digest);
    }
    // Step 6: Edge match, target precondition, fanout/join/budget/max_visits
    apply_complete_transition(
        state,
        &node_id,
        attempt_id,
        payload,
        eff_exec,
        canonical_outputs,
        output_snapshot,
        rev,
        digest,
        repo_root,
    )
}

#[allow(clippy::too_many_arguments)]
fn apply_complete_transition(
    state: &mut RunState,
    node_id: &str,
    attempt_id: &str,
    payload: CompletePayload,
    eff_exec: ExecutionIdentity,
    canonical_outputs: BTreeMap<String, String>,
    output_snapshot: Option<evidence::EvidenceSnapshot>,
    rev: u64,
    digest: String,
    repo_root: &Path,
) -> Result<Value> {
    let ctx = build_expr_context(state, node_id, &payload.facts);
    let node_snap = state.nodes.get(node_id).expect("found").clone();
    let is_fanout_ok = node_snap.join_group_id.is_some() && payload.outcome == "ok";
    let matched_edge = if is_fanout_ok {
        None
    } else {
        let edge = node_snap
            .spec
            .edges
            .iter()
            .find(|e| e.outcome == payload.outcome && e.condition.as_ref().is_none_or(|c| eval_bool(c, &ctx)))
            .cloned()
            .ok_or_else(|| {
                WfError::msg(format!("no matching edge for node '{node_id}' outcome '{}'", payload.outcome))
            })?;
        Some(edge)
    };

    let is_pause = matches!(matched_edge.as_ref().map(|e| &e.target), Some(EdgeTarget::Pause));
    let mut created_decision: Option<Decision> = None;

    let now = now_iso();
    record_completed_attempt(
        state,
        node_id,
        attempt_id,
        &payload.outcome,
        eff_exec,
        canonical_outputs,
        payload.facts,
        output_snapshot,
        rev,
        digest,
        is_pause,
        &now,
    );

    if is_fanout_ok {
        let group = node_snap.join_group_id.as_deref().expect("fanout child");
        maybe_activate_join(state, group, node_snap.round)?;
    } else if let Some(edge) = matched_edge {
        created_decision = apply_edge_target(
            state,
            node_id,
            attempt_id,
            &edge.target,
            edge.cost,
            payload.decision_prompt,
            &ctx,
            repo_root,
        )?;
    }

    state.revision += 1;
    state.updated_at = now;
    let att_out = state.nodes.get(node_id).unwrap().attempts.iter().find(|a| a.id == attempt_id).unwrap().clone();
    Ok(json!({
        "run_ref": state.run_ref,
        "status": state.status,
        "revision": state.revision,
        "finish_reached": state.finish_reached,
        "block_reason": state.block_reason,
        "attempt": att_out,
        "decision": created_decision,
        "idempotent_replay": false,
    }))
}

#[allow(clippy::too_many_arguments)]
fn apply_edge_target(
    state: &mut RunState,
    node_id: &str,
    attempt_id: &str,
    target: &EdgeTarget,
    cost: u64,
    decision_prompt: Option<Value>,
    ctx: &ExprContext,
    repo_root: &Path,
) -> Result<Option<Decision>> {
    match target {
        EdgeTarget::Pause => {
            let prompt =
                decision_prompt.ok_or_else(|| WfError::msg("needs_decision requires non-empty decision_prompt"))?;
            let id = format!("dec-{}", state.decisions.len() + 1);
            let dec = Decision {
                id: id.clone(),
                node_id: node_id.to_string(),
                attempt_id: attempt_id.to_string(),
                status: DecisionStatus::Pending,
                prompt,
                answer: None,
                created_at: now_iso(),
                answered_at: None,
            };
            state.decisions.insert(id, dec.clone());
            Ok(Some(dec))
        }
        EdgeTarget::Finish => {
            state.finish_reached = true;
            Ok(None)
        }
        EdgeTarget::Block { reason } => {
            state.status = RunStatus::Blocked;
            state.block_reason = Some(reason.clone());
            Ok(None)
        }
        EdgeTarget::Node { node_id: target_id } => activate_node(state, node_id, target_id, cost),
        EdgeTarget::Fanout { fanout_id } => {
            activate_round(state, fanout_id, cost, ctx, repo_root, Some(node_id))?;
            Ok(None)
        }
    }
}

fn activate_node(state: &mut RunState, node_id: &str, target_id: &str, cost: u64) -> Result<Option<Decision>> {
    let target_node =
        state.nodes.get(target_id).ok_or_else(|| WfError::msg(format!("unknown edge target node '{target_id}'")))?;
    match target_node.status {
        NodeStatus::Running | NodeStatus::WaitingDecision => {
            return Err(WfError::msg(format!(
                "cannot activate target node '{target_id}' while in status {:?}",
                target_node.status
            )));
        }
        NodeStatus::Ready if target_node.spec.read_scope_from.is_some() => {
            return Err(WfError::msg(format!("node '{target_id}' already has a pending scope manifest")));
        }
        NodeStatus::Ready => return Ok(None),
        NodeStatus::Pending | NodeStatus::Done => {}
    }
    if let Some(limit) = state.budget.limit
        && state.budget.used.saturating_add(cost) > limit
    {
        state.status = RunStatus::Blocked;
        state.block_reason = Some("budget_exceeded".into());
        return Ok(None);
    }
    if target_node.visit_count >= target_node.spec.max_visits {
        state.status = RunStatus::Blocked;
        state.block_reason = Some("max_visits_exceeded".into());
        return Ok(None);
    }
    let manifest = read_scope::upstream_manifest(state, Some(node_id), target_node.spec.read_scope_from.as_deref())?;
    state.budget.used = state.budget.used.saturating_add(cost);
    let target = state.nodes.get_mut(target_id).expect("verified");
    target.scope_manifest = manifest;
    target.status = NodeStatus::Ready;
    Ok(None)
}

pub fn recover_attempt(state: &mut RunState, attempt_id: &str, reason: &str, rev: u64) -> Result<Value> {
    require_active_and_rev(state, rev)?;
    let node_id = find_attempt_node(state, attempt_id)?;
    let node = state.nodes.get_mut(&node_id).expect("found");
    let att = node.attempts.iter_mut().find(|a| a.id == attempt_id).expect("found");
    if !att.status.is_active() {
        return Err(WfError::msg(format!("attempt '{attempt_id}' is not active")));
    }
    match reason {
        "not_dispatched" => {
            if att.status != AttemptStatus::Prepared {
                return Err(WfError::msg("not_dispatched recovery is only allowed for prepared attempts"));
            }
            att.status = AttemptStatus::NotDispatched;
        }
        "interrupted" => {
            att.status = AttemptStatus::Interrupted;
        }
        _ => {
            return Err(WfError::msg(format!(
                "invalid recover reason '{reason}' (expected not_dispatched or interrupted)"
            )));
        }
    }
    att.finished_at = Some(now_iso());
    let cloned = att.clone();
    node.status = NodeStatus::Ready;
    state.revision += 1;
    state.updated_at = now_iso();
    Ok(json!({ "run_ref": state.run_ref, "status": state.status, "revision": state.revision, "attempt": cloned }))
}

pub fn answer_decision(state: &mut RunState, decision_id: &str, payload: Value, rev: u64) -> Result<Value> {
    require_active_and_rev(state, rev)?;
    let dec = state
        .decisions
        .get_mut(decision_id)
        .ok_or_else(|| WfError::msg(format!("unknown decision '{decision_id}'")))?;
    if dec.status != DecisionStatus::Pending {
        return Err(WfError::msg(format!("decision '{decision_id}' is already answered")));
    }
    let node_id = dec.node_id.clone();
    dec.status = DecisionStatus::Answered;
    dec.answer = Some(payload);
    dec.answered_at = Some(now_iso());
    let dec_out = dec.clone();
    let node = state.nodes.get_mut(&node_id).ok_or_else(|| WfError::msg(format!("unknown node '{node_id}'")))?;
    if node.status != NodeStatus::WaitingDecision {
        return Err(WfError::msg(format!("node '{node_id}' is not in waiting_decision status")));
    }
    node.status = NodeStatus::Ready;
    state.revision += 1;
    state.updated_at = now_iso();
    Ok(json!({ "run_ref": state.run_ref, "status": state.status, "revision": state.revision, "decision": dec_out }))
}

pub fn amend_scope(
    state: &mut RunState,
    add_scope: &[String],
    source_ref: &str,
    rev: u64,
    repo_root: &Path,
) -> Result<Value> {
    require_active_and_rev(state, rev)?;
    if add_scope.is_empty() {
        return Err(WfError::msg("amend requires at least one --add-scope path"));
    }
    check_safe_rel_path("source_ref", source_ref)?;
    let src_resolved = canonical_ref(repo_root, source_ref, PathOpts::resolve().exists_file())?;
    let sha = sha256_file(&src_resolved.abs)?;
    let mut added = Vec::with_capacity(add_scope.len());
    for s in add_scope {
        check_safe_rel_path("add_scope", s)?;
        added.push(canonical_ref(repo_root, s, PathOpts::resolve())?.ref_path);
    }
    let mut trial = state.clone();
    for s in &added {
        push_unique(&mut trial.request.scope, s);
    }
    for node in trial.nodes.values() {
        if node.active_attempt().is_some() && node.spec.write_scope_from_request {
            let reads = crate::engine_checks::active_canonical(node, repo_root)?;
            check_concurrency_exclusions(&trial, node, &reads, repo_root)?;
        }
    }
    state.request.scope = trial.request.scope;
    let amendment = ScopeAmendment {
        id: format!("amend-{}", state.amendments.len() + 1),
        added_scope: added,
        source_ref: src_resolved.ref_path,
        source_sha256: sha,
        created_at: now_iso(),
    };
    state.amendments.push(amendment.clone());
    state.revision += 1;
    state.updated_at = now_iso();
    Ok(
        json!({ "run_ref": state.run_ref, "status": state.status, "revision": state.revision, "amendment": amendment, "scope": state.request.scope }),
    )
}

pub fn stop_run(state: &mut RunState, reason_ref: &str, rev: u64, repo_root: &Path) -> Result<Value> {
    require_active_and_rev(state, rev)?;
    check_safe_rel_path("reason_ref", reason_ref)?;
    let resolved = canonical_ref(repo_root, reason_ref, PathOpts::resolve().exists_file())?;
    let sha = sha256_file(&resolved.abs)?;
    state.status = RunStatus::Stopped;
    state.stop_reason_ref = Some(resolved.ref_path);
    state.stop_reason_sha256 = Some(sha);
    state.revision += 1;
    state.updated_at = now_iso();
    Ok(json!({ "run_ref": state.run_ref, "status": state.status, "revision": state.revision }))
}

pub fn finish_run(state: &mut RunState, rev: u64) -> Result<Value> {
    require_active_and_rev(state, rev)?;
    if !state.finish_reached || state.has_active_attempt() || state.has_ready_node() || state.has_pending_decision() {
        return Err(WfError::with_code(
            format!(
                "cannot finish run: finish_reached={}, active_attempt={}, ready_node={}, pending_decision={}",
                state.finish_reached,
                state.has_active_attempt(),
                state.has_ready_node(),
                state.has_pending_decision()
            ),
            2,
        ));
    }
    state.status = RunStatus::Completed;
    state.revision += 1;
    state.updated_at = now_iso();
    Ok(json!({ "run_ref": state.run_ref, "status": state.status, "revision": state.revision }))
}
