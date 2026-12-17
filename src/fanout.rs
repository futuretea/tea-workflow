use crate::errors::{Result, WfError};
use crate::evidence;
use crate::ir::{ExprContext, FanoutSpec, InputBinding, check_safe_rel_path, eval_expr};
use crate::paths::{PathOpts, canonical_ref, is_within_scope, path_segment};
use crate::state::{AttemptStatus, NodeInstance, NodeStatus, RunState, RunStatus};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const ALLOWED_ITEM_KEYS: &[&str] = &["id", "inputs", "read_scope", "write_scope", "locks", "skill", "goal", "meta"];

struct ParsedFanoutItem {
    id: String,
    inputs: BTreeMap<String, InputBinding>,
    read_scope: Vec<String>,
    write_scope: Vec<String>,
    write_scope_overridden: bool,
    locks: Vec<String>,
    skill: String,
    goal: Option<String>,
    meta: BTreeMap<String, Value>,
}

pub fn activate_fanout(
    state: &mut RunState,
    fanout_id: &str,
    cost: u64,
    ctx: &ExprContext,
    repo_root: &Path,
) -> Result<()> {
    activate_round(state, fanout_id, cost, ctx, repo_root, None)
}

pub(crate) fn activate_round(
    state: &mut RunState,
    fanout_id: &str,
    cost: u64,
    ctx: &ExprContext,
    repo_root: &Path,
    upstream: Option<&str>,
) -> Result<()> {
    let spec = state
        .workflow
        .fanouts
        .get(fanout_id)
        .cloned()
        .ok_or_else(|| WfError::msg(format!("unknown fanout '{fanout_id}'")))?;

    // Serial round isolation (I4 / I7): reject if any existing child in this join_group_id is unfinished
    for child in state.nodes.values() {
        if child.join_group_id.as_deref() == Some(fanout_id)
            && matches!(child.status, NodeStatus::Ready | NodeStatus::Running | NodeStatus::WaitingDecision)
        {
            return Err(WfError::msg(format!(
                "fanout '{fanout_id}' already has an active/unfinished child node '{}'",
                child.id
            )));
        }
    }

    let manifest = crate::read_scope::upstream_manifest(state, upstream, spec.read_scope_from.as_deref())?;
    let items = parse_fanout_items(&spec, ctx, repo_root, &state.request.scope)?;

    if let Some(limit) = state.budget.limit
        && state.budget.used.saturating_add(cost) > limit
    {
        state.status = RunStatus::Blocked;
        state.block_reason = Some("budget_exceeded".into());
        return Ok(());
    }

    for item in &items {
        let child_id = format!("{fanout_id}[{}]", item.id);
        if let Some(existing) = state.nodes.get(&child_id)
            && existing.visit_count >= spec.max_visits
        {
            state.status = RunStatus::Blocked;
            state.block_reason = Some("max_visits_exceeded".into());
            return Ok(());
        }
    }

    state.budget.used = state.budget.used.saturating_add(cost);
    let next_round = state.fanout_rounds.get(fanout_id).copied().unwrap_or(0) + 1;
    state.fanout_rounds.insert(fanout_id.to_string(), next_round);

    for item in items {
        activate_child(state, &spec, item, next_round, manifest.clone());
    }
    Ok(())
}

fn activate_child(
    state: &mut RunState,
    spec: &FanoutSpec,
    item: ParsedFanoutItem,
    next_round: u64,
    manifest: Option<evidence::ArtifactEntry>,
) {
    let fanout_id = &spec.id;
    let child_id = format!("{fanout_id}[{}]", item.id);
    let child_spec = build_child_spec(&child_id, spec, item);
    if let Some(existing) = state.nodes.get_mut(&child_id) {
        existing.spec = child_spec;
        existing.scope_manifest = manifest;
        existing.status = NodeStatus::Ready;
        existing.round = next_round;
        existing.join_group_id = Some(fanout_id.to_string());
    } else {
        state.nodes.insert(
            child_id.clone(),
            NodeInstance {
                id: child_id,
                spec: child_spec,
                scope_manifest: manifest,
                status: NodeStatus::Ready,
                visit_count: 0,
                round: next_round,
                join_group_id: Some(fanout_id.to_string()),
                executors: Vec::new(),
                prior_executors: Vec::new(),
                outputs: BTreeMap::new(),
                facts: BTreeMap::new(),
                attempts: Vec::new(),
            },
        );
    }
}

pub fn maybe_activate_join(state: &mut RunState, fanout_id: &str, round: u64) -> Result<()> {
    let all_done = state
        .nodes
        .values()
        .filter(|n| n.join_group_id.as_deref() == Some(fanout_id) && n.round == round)
        .all(|n| n.status == NodeStatus::Done);
    if !all_done {
        return Ok(());
    }
    let join_id = state
        .workflow
        .fanouts
        .get(fanout_id)
        .map(|f| f.join.clone())
        .ok_or_else(|| WfError::msg(format!("unknown fanout '{fanout_id}'")))?;
    let join_node =
        state.nodes.get_mut(&join_id).ok_or_else(|| WfError::msg(format!("unknown join node '{join_id}'")))?;
    match join_node.status {
        NodeStatus::Running | NodeStatus::WaitingDecision => {
            return Err(WfError::msg(format!("join node '{join_id}' is currently active/waiting_decision")));
        }
        NodeStatus::Ready => return Ok(()),
        NodeStatus::Pending | NodeStatus::Done => {}
    }
    if join_node.visit_count >= join_node.spec.max_visits {
        state.status = RunStatus::Blocked;
        state.block_reason = Some("max_visits_exceeded".into());
        return Ok(());
    }
    join_node.status = NodeStatus::Ready;
    Ok(())
}

pub fn has_sibling_input_drift(state: &RunState, node_id: &str, repo_root: &Path) -> bool {
    let Some(node) = state.nodes.get(node_id) else {
        return false;
    };
    let Some(group) = node.join_group_id.as_deref() else {
        return false;
    };
    let round = node.round;
    for sibling in state.nodes.values() {
        if sibling.id == node_id || sibling.join_group_id.as_deref() != Some(group) || sibling.round != round {
            continue;
        }
        if sibling.status == NodeStatus::Done
            && let Some(att) = sibling.attempts.iter().rev().find(|a| a.status == AttemptStatus::Succeeded)
            && !evidence::is_fresh(repo_root, &att.input_snapshot, Some(&state.runs_dir))
        {
            return true;
        }
    }
    false
}

fn parse_fanout_items(
    spec: &FanoutSpec,
    ctx: &ExprContext,
    repo_root: &Path,
    authorized_scope: &[String],
) -> Result<Vec<ParsedFanoutItem>> {
    let evaluated = eval_expr(&spec.items, ctx);
    let Some(arr) = evaluated.as_array() else {
        return Err(WfError::msg(format!("fanout '{}' items expression did not evaluate to a JSON array", spec.id)));
    };
    if arr.is_empty() {
        return Err(WfError::msg(format!("fanout '{}' items array must not be empty", spec.id)));
    }
    let mut seen_ids = BTreeSet::new();
    let mut out = Vec::with_capacity(arr.len());
    for raw in arr {
        let obj =
            raw.as_object().ok_or_else(|| WfError::msg(format!("fanout '{}' item must be a JSON object", spec.id)))?;
        out.push(parse_single_item(spec, obj, &mut seen_ids, repo_root, authorized_scope)?);
    }
    Ok(out)
}

fn parse_single_item(
    spec: &FanoutSpec,
    obj: &Map<String, Value>,
    seen_ids: &mut BTreeSet<String>,
    repo_root: &Path,
    authorized_scope: &[String],
) -> Result<ParsedFanoutItem> {
    for key in obj.keys() {
        if !ALLOWED_ITEM_KEYS.contains(&key.as_str()) {
            return Err(WfError::msg(format!("fanout '{}' item has undeclared key '{key}'", spec.id)));
        }
    }
    let id = obj
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| WfError::msg(format!("fanout '{}' item missing string 'id'", spec.id)))?;
    path_segment(id)?;
    if !seen_ids.insert(id.to_string()) {
        return Err(WfError::msg(format!("fanout '{}' duplicate item id '{id}'", spec.id)));
    }
    let inputs = merge_item_inputs(spec, obj.get("inputs"), repo_root)?;
    let scopes = parse_item_scopes_and_locks(spec, id, obj, repo_root, authorized_scope)?;
    let (skill, goal, meta) = parse_item_overrides(spec, obj)?;
    Ok(ParsedFanoutItem {
        id: id.to_string(),
        inputs,
        read_scope: scopes.read_scope,
        write_scope: scopes.write_scope,
        write_scope_overridden: scopes.write_scope_overridden,
        locks: scopes.locks,
        skill,
        goal,
        meta,
    })
}

struct ParsedScopes {
    read_scope: Vec<String>,
    write_scope: Vec<String>,
    write_scope_overridden: bool,
    locks: Vec<String>,
}

fn parse_item_scopes_and_locks(
    spec: &FanoutSpec,
    id: &str,
    obj: &Map<String, Value>,
    repo_root: &Path,
    authorized_scope: &[String],
) -> Result<ParsedScopes> {
    let mut read_scope = spec.read_scope.clone();
    if let Some(extra) = parse_scope_list(obj.get("read_scope"), "read_scope", repo_root)? {
        read_scope.extend(extra);
    }
    let (write_scope, write_scope_overridden) =
        match parse_scope_list(obj.get("write_scope"), "write_scope", repo_root)? {
            Some(over) => (over, true),
            None => (spec.write_scope.clone(), false),
        };
    if spec.readonly && !write_scope.is_empty() {
        return Err(WfError::msg(format!("readonly fanout '{}' item '{id}' cannot declare write_scope", spec.id)));
    }
    for ws in &write_scope {
        if !authorized_scope.iter().any(|auth| is_within_scope(ws, auth)) {
            return Err(WfError::msg(format!(
                "fanout '{}' item '{id}' write_scope '{ws}' exceeds authorized Run.request.scope",
                spec.id
            )));
        }
    }
    let mut locks = spec.locks.clone();
    if let Some(val) = obj.get("locks") {
        let arr = val.as_array().ok_or_else(|| WfError::msg("fanout item 'locks' must be a string list"))?;
        for l in arr {
            locks.push(l.as_str().ok_or_else(|| WfError::msg("fanout item 'locks' must contain strings"))?.to_string());
        }
    }
    Ok(ParsedScopes { read_scope, write_scope, write_scope_overridden, locks })
}

fn parse_item_overrides(
    spec: &FanoutSpec,
    obj: &Map<String, Value>,
) -> Result<(String, Option<String>, BTreeMap<String, Value>)> {
    let skill = match obj.get("skill") {
        Some(v) => v.as_str().ok_or_else(|| WfError::msg("fanout item 'skill' must be a string"))?.to_string(),
        None => spec.skill.clone(),
    };
    let goal = match obj.get("goal") {
        Some(v) => Some(v.as_str().ok_or_else(|| WfError::msg("fanout item 'goal' must be a string"))?.to_string()),
        None => spec.goal.clone(),
    };
    let mut meta = spec.meta.clone();
    if let Some(val) = obj.get("meta") {
        let m = val.as_object().ok_or_else(|| WfError::msg("fanout item 'meta' must be an object"))?;
        for (k, v) in m {
            meta.insert(k.clone(), v.clone());
        }
    }
    Ok((skill, goal, meta))
}

fn merge_item_inputs(
    spec: &FanoutSpec,
    raw: Option<&Value>,
    repo_root: &Path,
) -> Result<BTreeMap<String, InputBinding>> {
    let mut merged = spec.inputs.clone();
    let Some(val) = raw else {
        return Ok(merged);
    };
    let obj = val.as_object().ok_or_else(|| WfError::msg("fanout item 'inputs' must be an object"))?;
    let mut add = |key: String, path: &str| -> Result<()> {
        if spec.read_scope_from.is_some() && merged.contains_key(&key) {
            return Err(WfError::msg(format!("duplicate fanout input '{key}' in manifest-based scope")));
        }
        check_safe_rel_path(&key, path)?;
        let path = canonical_ref(repo_root, path, PathOpts::resolve())?.ref_path;
        merged.insert(key, InputBinding::StaticPath { path });
        Ok(())
    };
    for (k, v) in obj {
        if let Some(p) = v.as_str() {
            add(k.clone(), p)?;
        } else if let Some(arr) = v.as_array() {
            for (idx, elem) in arr.iter().enumerate() {
                let p = elem
                    .as_str()
                    .ok_or_else(|| WfError::msg(format!("fanout item inputs.{k}[{idx}] must be path string")))?;
                add(format!("{k}[{idx}]"), p)?;
            }
        } else {
            return Err(WfError::msg(format!(
                "fanout item inputs.{k} must be a repo-relative path string or list of path strings (put scalars in meta)"
            )));
        }
    }
    Ok(merged)
}

fn parse_scope_list(raw: Option<&Value>, field: &str, repo_root: &Path) -> Result<Option<Vec<String>>> {
    let Some(val) = raw else {
        return Ok(None);
    };
    let arr = val.as_array().ok_or_else(|| WfError::msg(format!("fanout item '{field}' must be a list")))?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item.as_str().ok_or_else(|| WfError::msg(format!("fanout item '{field}' must contain strings")))?;
        check_safe_rel_path(field, s)?;
        out.push(canonical_ref(repo_root, s, PathOpts::resolve())?.ref_path);
    }
    Ok(Some(out))
}

fn build_child_spec(child_id: &str, spec: &FanoutSpec, item: ParsedFanoutItem) -> crate::ir::NodeSpec {
    crate::ir::NodeSpec {
        id: child_id.to_string(),
        execution: spec.execution,
        skill: item.skill,
        goal: item.goal,
        inputs: item.inputs,
        outputs: spec.outputs.clone(),
        read_scope: item.read_scope,
        read_scope_from: spec.read_scope_from.clone(),
        write_scope: item.write_scope,
        write_scope_from_request: spec.write_scope_from_request && !item.write_scope_overridden,
        locks: item.locks,
        readonly: spec.readonly,
        distinct_from: spec.distinct_from.clone(),
        max_visits: spec.max_visits,
        facts: spec.facts.clone(),
        optional_facts: spec.optional_facts.clone(),
        edges: spec.edges.clone(),
        meta: item.meta,
    }
}
