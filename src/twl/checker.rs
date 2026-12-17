use crate::errors::{Issue, Result, WfError};
use crate::ir::{
    CompiledWorkflow, DistinctFromExpr, EdgeSpec, EdgeTarget, ExecutionMode, InputBinding, check_safe_rel_path,
};
use crate::twl::ast::{FieldType, ValueExpr};
use crate::twl::expr_checker::{check_condition_expr, check_fanout_items_expr, check_request_defaults};
use crate::twl::lowering::{RawDistinctRef, RawInputRef, span_err};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

pub(crate) fn validate_compiled_workflow(
    mut wf: CompiledWorkflow,
    raw_inputs: &BTreeMap<String, Vec<RawInputRef>>,
    raw_distinct: &BTreeMap<String, RawDistinctRef>,
    use_entry_map: &BTreeMap<String, Vec<String>>,
) -> Result<CompiledWorkflow> {
    resolve_deferred_use_entries(&mut wf, use_entry_map)?;
    let node_outputs: BTreeMap<String, Vec<String>> =
        wf.nodes.iter().map(|(k, v)| (k.clone(), v.outputs.clone())).collect();
    let fanout_outputs: BTreeMap<String, Vec<String>> =
        wf.fanouts.iter().map(|(k, v)| (k.clone(), v.outputs.clone())).collect();
    let req_types = wf.request.types.clone();

    for entry_id in &wf.entry {
        if !wf.nodes.contains_key(entry_id) {
            return Err(issue_err("unknown-entry", entry_id, format!("entry node '{entry_id}' does not exist")));
        }
    }

    let node_ids: Vec<String> = wf.nodes.keys().cloned().collect();
    for id in node_ids {
        let inputs = resolve_inputs(raw_inputs.get(&id), &req_types, &node_outputs, &fanout_outputs)?;
        let distinct = resolve_distinct(raw_distinct.get(&id), &wf.nodes, &wf.fanouts)?;
        let node = wf.nodes.get_mut(&id).expect("node present");
        node.inputs = inputs;
        node.distinct_from = distinct;
        validate_common_constraints(
            &node.id,
            node.execution,
            node.readonly,
            !node.read_scope.is_empty() || node.read_scope_from.is_some(),
            !node.write_scope.is_empty() || node.write_scope_from_request,
            node.max_visits,
            &node.distinct_from,
        )?;
    }

    let fanout_ids: Vec<String> = wf.fanouts.keys().cloned().collect();
    for id in fanout_ids {
        let inputs = resolve_inputs(raw_inputs.get(&id), &req_types, &node_outputs, &fanout_outputs)?;
        let distinct = resolve_distinct(raw_distinct.get(&id), &wf.nodes, &wf.fanouts)?;
        let fanout = wf.fanouts.get_mut(&id).expect("fanout present");
        fanout.inputs = inputs;
        fanout.distinct_from = distinct;
        validate_common_constraints(
            &fanout.id,
            fanout.execution,
            fanout.readonly,
            !fanout.read_scope.is_empty() || fanout.read_scope_from.is_some(),
            !fanout.write_scope.is_empty() || fanout.write_scope_from_request,
            fanout.max_visits,
            &fanout.distinct_from,
        )?;
    }

    validate_graph_refs(&wf)?;
    Ok(wf)
}

fn resolve_deferred_use_entries(
    wf: &mut CompiledWorkflow,
    use_entry_map: &BTreeMap<String, Vec<String>>,
) -> Result<()> {
    for node in wf.nodes.values_mut() {
        for edge in &mut node.edges {
            if let EdgeTarget::Node { node_id } = &mut edge.target
                && let Some(use_prefix) = node_id.strip_suffix(".entry")
            {
                let entries = use_entry_map.get(use_prefix).ok_or_else(|| {
                    issue_err("unknown-target", node_id, format!("unknown template instance '{use_prefix}'"))
                })?;
                if entries.len() != 1 {
                    return Err(issue_err(
                        "ambiguous-target",
                        node_id,
                        format!("'{node_id}' expands to multiple entries"),
                    ));
                }
                *node_id = entries[0].clone();
            }
        }
    }
    Ok(())
}

fn validate_common_constraints(
    id: &str,
    execution: ExecutionMode,
    readonly: bool,
    has_read_scope: bool,
    has_write_scope: bool,
    max_visits: u64,
    distinct_from: &[DistinctFromExpr],
) -> Result<()> {
    if max_visits < 1 {
        return Err(issue_err("invalid-max-visits", id, format!("'{id}' max_visits must be >= 1")));
    }
    if readonly && (has_write_scope || !has_read_scope) {
        return Err(issue_err(
            "invalid-readonly-scope",
            id,
            format!(
                "readonly node/fanout '{id}' requires empty write_scope and non-empty read_scope or read_scope_from"
            ),
        ));
    }
    if execution == ExecutionMode::Coordinator && distinct_from.contains(&DistinctFromExpr::RunOwner) {
        return Err(issue_err(
            "invalid-distinct-from",
            id,
            format!("coordinator node/fanout '{id}' cannot include run.owner in distinct_from"),
        ));
    }
    Ok(())
}

fn resolve_inputs(
    raw: Option<&Vec<RawInputRef>>,
    req_types: &BTreeMap<String, FieldType>,
    node_outputs: &BTreeMap<String, Vec<String>>,
    fanout_outputs: &BTreeMap<String, Vec<String>>,
) -> Result<BTreeMap<String, InputBinding>> {
    let mut out = BTreeMap::new();
    let Some(list) = raw else {
        return Ok(out);
    };
    for item in list {
        let binding = match &item.value {
            ValueExpr::String(path) => {
                check_safe_rel_path(&item.key, path)
                    .map_err(|e| span_err("invalid-input-binding", &item.key, e.message, &item.span))?;
                InputBinding::StaticPath { path: path.clone() }
            }
            ValueExpr::Ident(expr) => {
                resolve_input_ident(expr, &item.key, &item.span, req_types, node_outputs, fanout_outputs)?
            }
            _ => {
                return Err(span_err(
                    "invalid-input-binding",
                    &item.key,
                    "inputs binding must be a path literal or request/node/fanout path reference",
                    &item.span,
                ));
            }
        };
        out.insert(item.key.clone(), binding);
    }
    Ok(out)
}

fn resolve_input_ident(
    expr: &str,
    key: &str,
    span: &crate::errors::Span,
    req_types: &BTreeMap<String, FieldType>,
    node_outputs: &BTreeMap<String, Vec<String>>,
    fanout_outputs: &BTreeMap<String, Vec<String>>,
) -> Result<InputBinding> {
    if let Some(param) = expr.strip_prefix("request.") {
        let valid = matches!(req_types.get(param), Some(FieldType::Path | FieldType::ListPath));
        if !valid {
            return Err(span_err(
                "invalid-input-binding",
                key,
                format!("inputs binding '{expr}' requires request.types.{param} to be 'path' or 'list<path>'"),
                span,
            ));
        }
        return Ok(InputBinding::RequestParam { param: param.to_string() });
    }
    if let Some(rest) = expr.strip_prefix("node.")
        && let Some((node_id, output_key)) = rest.rsplit_once(".outputs.")
    {
        let ok = node_outputs.get(node_id).is_some_and(|outs| outs.iter().any(|o| o == output_key));
        if !ok {
            return Err(span_err(
                "invalid-input-binding",
                key,
                format!("unknown node output reference '{expr}'"),
                span,
            ));
        }
        return Ok(InputBinding::NodeOutput { node_id: node_id.to_string(), output_key: output_key.to_string() });
    }
    if let Some(rest) = expr.strip_prefix("fanout.")
        && let Some((fanout_id, output_key)) = rest.rsplit_once(".outputs.")
    {
        let ok = fanout_outputs.get(fanout_id).is_some_and(|outs| outs.iter().any(|o| o == output_key));
        if !ok {
            return Err(span_err(
                "invalid-input-binding",
                key,
                format!("unknown fanout output reference '{expr}'"),
                span,
            ));
        }
        return Ok(InputBinding::FanoutOutput { fanout_id: fanout_id.to_string(), output_key: output_key.to_string() });
    }
    Err(span_err("invalid-input-binding", key, format!("unsupported inputs binding '{expr}'"), span))
}

fn resolve_distinct(
    raw: Option<&RawDistinctRef>,
    nodes: &BTreeMap<String, crate::ir::NodeSpec>,
    fanouts: &BTreeMap<String, crate::ir::FanoutSpec>,
) -> Result<Vec<DistinctFromExpr>> {
    let Some(r) = raw else {
        return Ok(Vec::new());
    };
    let mut out = Vec::with_capacity(r.values.len());
    for expr in &r.values {
        out.push(parse_distinct_expr(expr, &r.span, nodes, fanouts)?);
    }
    Ok(out)
}

fn parse_distinct_expr(
    expr: &str,
    span: &crate::errors::Span,
    nodes: &BTreeMap<String, crate::ir::NodeSpec>,
    fanouts: &BTreeMap<String, crate::ir::FanoutSpec>,
) -> Result<DistinctFromExpr> {
    if expr == "run.owner" {
        return Ok(DistinctFromExpr::RunOwner);
    }
    if expr == "self.prior_executors" {
        return Ok(DistinctFromExpr::SelfPriorExecutors);
    }
    if let Some(rest) = expr.strip_prefix("node.") {
        if let Some(id) = rest.strip_suffix(".executors")
            && nodes.contains_key(id)
        {
            return Ok(DistinctFromExpr::NodeExecutors { node_id: id.to_string() });
        }
        if let Some(id) = rest.strip_suffix(".prior_executors")
            && nodes.contains_key(id)
        {
            return Ok(DistinctFromExpr::NodePriorExecutors { node_id: id.to_string() });
        }
    }
    if let Some(rest) = expr.strip_prefix("fanout.") {
        if let Some(id) = rest.strip_suffix(".executors")
            && fanouts.contains_key(id)
        {
            return Ok(DistinctFromExpr::FanoutExecutors { fanout_id: id.to_string() });
        }
        if let Some(id) = rest.strip_suffix(".prior_executors")
            && fanouts.contains_key(id)
        {
            return Ok(DistinctFromExpr::FanoutPriorExecutors { fanout_id: id.to_string() });
        }
    }
    Err(span_err(
        "invalid-distinct-from",
        expr,
        format!("invalid or unresolved distinct_from expression '{expr}'"),
        span,
    ))
}

fn validate_graph_refs(wf: &CompiledWorkflow) -> Result<()> {
    check_request_defaults(wf)?;
    for node in wf.nodes.values() {
        for edge in &node.edges {
            validate_edge_target(&node.id, edge, wf)?;
        }
    }
    for fanout in wf.fanouts.values() {
        if !wf.nodes.contains_key(&fanout.join) {
            return Err(issue_err(
                "unknown-target",
                &fanout.id,
                format!("fanout '{}' join '{}' not found", fanout.id, fanout.join),
            ));
        }
        for edge in &fanout.edges {
            validate_fanout_edge(&fanout.id, edge)?;
        }
    }
    validate_scope_sources(wf)?;
    validate_graph_topology(wf)?;
    validate_graph_exprs(wf)
}

fn validate_scope_sources(wf: &CompiledWorkflow) -> Result<()> {
    for id in wf.entry.iter().chain(wf.fanouts.values().map(|f| &f.join)) {
        if wf.nodes[id].read_scope_from.is_some() {
            return Err(issue_err("invalid-read-scope-source", id, format!("'{id}' requires a direct upstream node")));
        }
    }
    for source in wf.nodes.values() {
        for edge in &source.edges {
            let key = match &edge.target {
                EdgeTarget::Node { node_id } => &wf.nodes[node_id].read_scope_from,
                EdgeTarget::Fanout { fanout_id } => &wf.fanouts[fanout_id].read_scope_from,
                _ => continue,
            };
            if let Some(key) = key
                && !source.outputs.contains(key)
            {
                return Err(issue_err(
                    "invalid-read-scope-source",
                    &source.id,
                    format!("upstream node '{}' must declare output '{key}' for read_scope_from", source.id),
                ));
            }
        }
    }
    Ok(())
}

fn validate_graph_exprs(wf: &CompiledWorkflow) -> Result<()> {
    for node in wf.nodes.values() {
        for edge in &node.edges {
            if let Some(cond) = &edge.condition {
                check_condition_expr(wf, &node.id, &node.facts, cond)?;
            }
        }
    }
    for fanout in wf.fanouts.values() {
        check_fanout_items_expr(wf, &fanout.id, &fanout.items)?;
        for edge in &fanout.edges {
            if let Some(cond) = &edge.condition {
                check_condition_expr(wf, &fanout.id, &fanout.facts, cond)?;
            }
        }
    }
    Ok(())
}

fn validate_graph_topology(wf: &CompiledWorkflow) -> Result<()> {
    validate_reachability(wf)?;
    for node in wf.nodes.values() {
        if !node.edges.iter().any(|e| e.outcome == "ok") {
            return Err(issue_err(
                "missing-ok-edge",
                &node.id,
                format!("node '{}' must declare at least one 'on \"ok\"' edge", node.id),
            ));
        }
    }
    validate_termination(wf)
}

fn validate_reachability(wf: &CompiledWorkflow) -> Result<()> {
    let mut visited_nodes: BTreeSet<&str> = BTreeSet::new();
    let mut visited_fanouts: BTreeSet<&str> = BTreeSet::new();
    let mut queue: VecDeque<(bool, &str)> = VecDeque::new();
    for entry_id in &wf.entry {
        if visited_nodes.insert(entry_id.as_str()) {
            queue.push_back((false, entry_id.as_str()));
        }
    }
    while let Some((is_fanout, id)) = queue.pop_front() {
        if is_fanout {
            let join = wf.fanouts[id].join.as_str();
            if visited_nodes.insert(join) {
                queue.push_back((false, join));
            }
            continue;
        }
        for edge in &wf.nodes[id].edges {
            match &edge.target {
                EdgeTarget::Node { node_id } if visited_nodes.insert(node_id.as_str()) => {
                    queue.push_back((false, node_id.as_str()));
                }
                EdgeTarget::Fanout { fanout_id } if visited_fanouts.insert(fanout_id.as_str()) => {
                    queue.push_back((true, fanout_id.as_str()));
                }
                _ => {}
            }
        }
    }
    for node_id in wf.nodes.keys() {
        if !visited_nodes.contains(node_id.as_str()) {
            return Err(issue_err(
                "unreachable-node",
                node_id,
                format!("node '{node_id}' is unreachable from workflow entry"),
            ));
        }
    }
    for fanout_id in wf.fanouts.keys() {
        if !visited_fanouts.contains(fanout_id.as_str()) {
            return Err(issue_err(
                "unreachable-fanout",
                fanout_id,
                format!("fanout '{fanout_id}' is unreachable from workflow entry"),
            ));
        }
    }
    Ok(())
}

fn validate_termination(wf: &CompiledWorkflow) -> Result<()> {
    let (mut term_nodes, mut term_fanouts) = seed_terminal_sets(wf);
    while propagate_terminal_step(wf, &mut term_nodes, &mut term_fanouts) {}
    for node_id in wf.nodes.keys() {
        if !term_nodes.contains(node_id.as_str()) {
            return Err(issue_err(
                "dead-end-node",
                node_id,
                format!("node '{node_id}' has no path to finish or block(...)"),
            ));
        }
    }
    Ok(())
}

fn seed_terminal_sets(wf: &CompiledWorkflow) -> (BTreeSet<&str>, BTreeSet<&str>) {
    let term_nodes = wf
        .nodes
        .values()
        .filter(|n| n.edges.iter().any(|e| matches!(e.target, EdgeTarget::Finish | EdgeTarget::Block { .. })))
        .map(|n| n.id.as_str())
        .collect();
    let term_fanouts = wf
        .fanouts
        .values()
        .filter(|f| f.edges.iter().any(|e| matches!(e.target, EdgeTarget::Block { .. })))
        .map(|f| f.id.as_str())
        .collect();
    (term_nodes, term_fanouts)
}

fn propagate_terminal_step<'a>(
    wf: &'a CompiledWorkflow,
    term_nodes: &mut BTreeSet<&'a str>,
    term_fanouts: &mut BTreeSet<&'a str>,
) -> bool {
    let mut changed = false;
    for fanout in wf.fanouts.values() {
        if term_nodes.contains(fanout.join.as_str()) && term_fanouts.insert(fanout.id.as_str()) {
            changed = true;
        }
    }
    for node in wf.nodes.values() {
        let reaches = node.edges.iter().any(|e| edge_reaches_terminal(&e.target, term_nodes, term_fanouts));
        if reaches && term_nodes.insert(node.id.as_str()) {
            changed = true;
        }
    }
    changed
}

fn edge_reaches_terminal(target: &EdgeTarget, term_nodes: &BTreeSet<&str>, term_fanouts: &BTreeSet<&str>) -> bool {
    match target {
        EdgeTarget::Node { node_id } => term_nodes.contains(node_id.as_str()),
        EdgeTarget::Fanout { fanout_id } => term_fanouts.contains(fanout_id.as_str()),
        _ => false,
    }
}

fn validate_edge_target(node_id: &str, edge: &EdgeSpec, wf: &CompiledWorkflow) -> Result<()> {
    match &edge.target {
        EdgeTarget::Node { node_id: target } if !wf.nodes.contains_key(target) => {
            Err(issue_err("unknown-target", node_id, format!("edge target node '{target}' does not exist")))
        }
        EdgeTarget::Fanout { fanout_id: target } if !wf.fanouts.contains_key(target) => {
            Err(issue_err("unknown-target", node_id, format!("edge target fanout '{target}' does not exist")))
        }
        _ => Ok(()),
    }
}

fn validate_fanout_edge(fanout_id: &str, edge: &EdgeSpec) -> Result<()> {
    let ok = matches!(
        (edge.outcome.as_str(), &edge.target),
        ("needs_decision", EdgeTarget::Pause) | ("failed", EdgeTarget::Block { .. })
    );
    if !ok {
        return Err(issue_err(
            "invalid-fanout-edge",
            fanout_id,
            format!(
                "fanout '{fanout_id}' only supports 'on \"needs_decision\" -> pause' and 'on \"failed\" -> block(...)'"
            ),
        ));
    }
    Ok(())
}

fn issue_err(code: &str, field: &str, detail: String) -> WfError {
    WfError::validation(format!("TWL compile error: {detail}"), vec![Issue::new(code, field, detail)])
}
