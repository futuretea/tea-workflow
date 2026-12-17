use crate::errors::{Issue, Result, Span, WfError};
use crate::ir::{
    CompiledWorkflow, EdgeSpec, EdgeTarget, FanoutSpec, IR_SCHEMA_VERSION, MAX_EXPANDED_EDGES, MAX_EXPANDED_NODES,
    MAX_EXPANSION_DEPTH, NodeSpec,
};
use crate::paths::{DEFAULT_RUNS_DIR, path_segment, validate_runs_dir};
use crate::twl::ast::{
    ContainerBody, EdgeDecl, EdgeTargetAst, FanoutDecl, NodeDecl, TemplateDecl, UseDecl, UseExitEdge, ValueExpr,
};
use crate::twl::checker::validate_compiled_workflow;
use crate::twl::loader::{ModuleGraph, load_module_graph};
use crate::twl::lowering::{
    LocalScope, RawDistinctRef, RawInputRef, bind_template_args, conjoin_conditions, lower_expr, lower_meta_map,
    lower_request, opt_bool, opt_read_scope_from, opt_string, opt_string_list, opt_u64, opt_write_scope,
    parse_exec_mode, qualify, remap_distinct, remap_inputs, req_ident_or_str, req_string, span_err,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const RESERVED_IDS: &[&str] =
    &["entry", "exit", "outputs", "executors", "prior_executors", "facts", "visits", "pause", "finish", "block"];

pub fn compile_file(repo_root: &Path, entry_file: &Path) -> Result<CompiledWorkflow> {
    let graph = load_module_graph(repo_root, entry_file)?;
    let entry_mod = graph.modules.get(&graph.entry_rel).expect("entry loaded");
    if entry_mod.ast.workflows.len() != 1 {
        return Err(WfError::validation(
            format!("entry file {} must contain exactly one workflow declaration", graph.entry_rel),
            vec![Issue::new("invalid-workflow-count", &graph.entry_rel, "expected exactly 1 workflow block")],
        ));
    }
    let wf = &entry_mod.ast.workflows[0];
    path_segment(&wf.id)?;
    let runs_dir = match &wf.runs_dir {
        Some(raw) => validate_runs_dir(raw)?,
        None => DEFAULT_RUNS_DIR.to_string(),
    };
    let request = lower_request(wf.request.as_ref())?;
    let mut ctx = Expander {
        graph: &graph,
        nodes: BTreeMap::new(),
        fanouts: BTreeMap::new(),
        raw_inputs: BTreeMap::new(),
        raw_distinct: BTreeMap::new(),
        use_entry_map: BTreeMap::new(),
        edge_count: 0,
    };
    let expanded = ctx.expand_container(&graph.entry_rel, "", &wf.body, &BTreeMap::new(), &[], 0)?;
    let compiled = CompiledWorkflow {
        schema_version: IR_SCHEMA_VERSION.to_string(),
        id: wf.id.clone(),
        runs_dir,
        budget: wf.budget,
        entry: expanded.entry,
        request,
        nodes: ctx.nodes,
        fanouts: ctx.fanouts,
        meta: lower_meta_map(&wf.body.meta, &BTreeMap::new())?,
    };
    validate_compiled_workflow(compiled, &ctx.raw_inputs, &ctx.raw_distinct, &ctx.use_entry_map)
}

struct ExpandedContainer {
    entry: Vec<String>,
    has_exit: bool,
}

struct Expander<'a> {
    graph: &'a ModuleGraph,
    nodes: BTreeMap<String, NodeSpec>,
    fanouts: BTreeMap<String, FanoutSpec>,
    raw_inputs: BTreeMap<String, Vec<RawInputRef>>,
    raw_distinct: BTreeMap<String, RawDistinctRef>,
    use_entry_map: BTreeMap<String, Vec<String>>,
    edge_count: usize,
}

impl<'a> Expander<'a> {
    fn expand_container(
        &mut self,
        mod_rel: &'a str,
        prefix: &str,
        body: &ContainerBody,
        params: &BTreeMap<String, ValueExpr>,
        outer_exits: &[EdgeSpec],
        depth: usize,
    ) -> Result<ExpandedContainer> {
        if depth > MAX_EXPANSION_DEPTH {
            return Err(WfError::validation(
                format!("template expansion depth exceeded limit {MAX_EXPANSION_DEPTH}"),
                vec![Issue::new("depth-limit-exceeded", prefix, format!("depth > {MAX_EXPANSION_DEPTH}"))],
            ));
        }
        let local_ids = collect_local_ids(body)?;
        validate_use_exit_edges(&body.exit_edges, &local_ids, depth)?;
        let mut use_entries: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut child_has_exit = false;
        let mut pending_uses: Vec<(&UseDecl, String, Vec<EdgeSpec>, bool)> = Vec::new();
        for u in &body.uses {
            let child_prefix = qualify(prefix, &u.alias);
            let (outer_for_use, forwards_to_exit) =
                collect_exit_rules_for_use(&u.alias, &body.exit_edges, prefix, &local_ids, params, outer_exits, depth)?;
            pending_uses.push((u, child_prefix, outer_for_use, forwards_to_exit));
        }
        for (u, child_prefix, outer_for_use, forwards_to_exit) in &pending_uses {
            let (target_mod, tmpl) = self.lookup_template(mod_rel, u)?;
            let bound = bind_template_args(tmpl, u, params)?;
            let res = self.expand_container(target_mod, child_prefix, &tmpl.body, &bound, outer_for_use, depth + 1)?;
            if res.has_exit {
                let has_explicit_rule = body.exit_edges.iter().any(|e| e.use_alias == u.alias);
                if !has_explicit_rule {
                    return Err(span_err(
                        "unwired-template-exit",
                        &u.alias,
                        format!("template instance '{}' has '-> exit' but no 'on {}.exit' rule", u.alias, u.alias),
                        &u.span,
                    ));
                }
                if *forwards_to_exit {
                    child_has_exit = true;
                }
            }
            use_entries.insert(u.alias.clone(), res.entry.clone());
            self.use_entry_map.insert(child_prefix.clone(), res.entry);
        }
        for n in &body.nodes {
            let has_exit = self.lower_node(prefix, n, &local_ids, &use_entries, params, outer_exits, depth)?;
            child_has_exit |= has_exit;
        }
        for f in &body.fanouts {
            self.lower_fanout(prefix, f, &local_ids, &use_entries, params)?;
        }
        let entry = resolve_container_entry(prefix, body, &local_ids, &use_entries)?;
        Ok(ExpandedContainer { entry, has_exit: child_has_exit })
    }

    fn lookup_template(&self, mod_rel: &'a str, u: &UseDecl) -> Result<(&'a str, &'a TemplateDecl)> {
        let cur = self.graph.modules.get(mod_rel).expect("module loaded");
        let target_rel =
            match &u.module_alias {
                Some(alias) => cur.import_targets.get(alias).map(String::as_str).ok_or_else(|| {
                    span_err("unknown-import", alias, format!("unknown import alias '{alias}'"), &u.span)
                })?,
                None => mod_rel,
            };
        let target_mod = self.graph.modules.get(target_rel).expect("imported module loaded");
        let tmpl = target_mod.ast.templates.iter().find(|t| t.name == u.template_name).ok_or_else(|| {
            span_err(
                "unknown-template",
                &u.template_name,
                format!("template '{}' not found in {target_rel}", u.template_name),
                &u.span,
            )
        })?;
        Ok((target_rel, tmpl))
    }

    #[allow(clippy::too_many_arguments)]
    fn lower_node(
        &mut self,
        prefix: &str,
        n: &NodeDecl,
        local_ids: &LocalScope,
        use_entries: &BTreeMap<String, Vec<String>>,
        params: &BTreeMap<String, ValueExpr>,
        outer_exits: &[EdgeSpec],
        depth: usize,
    ) -> Result<bool> {
        let full_id = qualify(prefix, &n.id);
        self.ensure_node_capacity(&full_id, &n.span)?;
        let execution = parse_exec_mode(n.execution.as_ref(), params, &n.span)?;
        let skill = req_string(n.skill.as_ref(), "skill", params, &n.span)?;
        let goal = opt_string(n.goal.as_ref(), "goal", params, &n.span)?;
        let outputs = opt_string_list(n.outputs.as_ref(), "outputs", params, &n.span)?;
        let read_scope = opt_string_list(n.read_scope.as_ref(), "read_scope", params, &n.span)?;
        let (write_scope, write_scope_from_request) = opt_write_scope(n.write_scope.as_ref(), params, &n.span)?;
        let locks = opt_string_list(n.locks.as_ref(), "locks", params, &n.span)?;
        let readonly = opt_bool(n.readonly.as_ref(), "readonly", params, &n.span)?.unwrap_or(false);
        let max_visits = opt_u64(n.max_visits.as_ref(), "max_visits", params, &n.span)?.unwrap_or(1);
        let (edges, has_exit) =
            self.lower_edges(&n.edges, prefix, local_ids, use_entries, params, outer_exits, depth, &n.span)?;
        let remapped_inputs = remap_inputs(&n.inputs, prefix, local_ids, params);
        let remapped_distinct = remap_distinct(n.distinct_from.as_ref(), prefix, local_ids, params, &n.span)?;
        self.raw_inputs.insert(full_id.clone(), remapped_inputs);
        self.raw_distinct.insert(full_id.clone(), RawDistinctRef { values: remapped_distinct, span: n.span.clone() });
        let spec = NodeSpec {
            id: full_id.clone(),
            execution,
            skill,
            goal,
            inputs: BTreeMap::new(),
            outputs,
            read_scope,
            read_scope_from: opt_read_scope_from(n.read_scope_from.as_ref(), params, &n.span)?,
            write_scope,
            write_scope_from_request,
            locks,
            readonly,
            distinct_from: Vec::new(),
            max_visits,
            facts: n.facts.clone(),
            optional_facts: n.optional_facts.clone(),
            edges,
            meta: lower_meta_map(&n.meta, params)?,
        };
        if self.nodes.insert(full_id.clone(), spec).is_some() {
            return Err(span_err("duplicate-id", &full_id, format!("duplicate node id '{full_id}'"), &n.span));
        }
        Ok(has_exit)
    }

    fn lower_fanout(
        &mut self,
        prefix: &str,
        f: &FanoutDecl,
        local_ids: &LocalScope,
        use_entries: &BTreeMap<String, Vec<String>>,
        params: &BTreeMap<String, ValueExpr>,
    ) -> Result<()> {
        let full_id = qualify(prefix, &f.id);
        self.ensure_node_capacity(&full_id, &f.span)?;
        let items_ast =
            f.items.as_ref().ok_or_else(|| span_err("missing-field", "items", "fanout requires 'items'", &f.span))?;
        let join_raw = req_ident_or_str(f.join.as_ref(), "join", params, &f.span)?;
        let join = remap_target_id(&join_raw, prefix, local_ids, use_entries, &f.span)?;
        let execution = parse_exec_mode(f.execution.as_ref(), params, &f.span)?;
        let skill = req_string(f.skill.as_ref(), "skill", params, &f.span)?;
        let goal = opt_string(f.goal.as_ref(), "goal", params, &f.span)?;
        let outputs = opt_string_list(f.outputs.as_ref(), "outputs", params, &f.span)?;
        let read_scope = opt_string_list(f.read_scope.as_ref(), "read_scope", params, &f.span)?;
        let (write_scope, write_scope_from_request) = opt_write_scope(f.write_scope.as_ref(), params, &f.span)?;
        let locks = opt_string_list(f.locks.as_ref(), "locks", params, &f.span)?;
        let readonly = opt_bool(f.readonly.as_ref(), "readonly", params, &f.span)?.unwrap_or(false);
        let max_visits = opt_u64(f.max_visits.as_ref(), "max_visits", params, &f.span)?.unwrap_or(1);
        let (edges, _) = self.lower_edges(&f.edges, prefix, local_ids, use_entries, params, &[], 0, &f.span)?;
        self.raw_inputs.insert(full_id.clone(), remap_inputs(&f.inputs, prefix, local_ids, params));
        let remapped_distinct = remap_distinct(f.distinct_from.as_ref(), prefix, local_ids, params, &f.span)?;
        self.raw_distinct.insert(full_id.clone(), RawDistinctRef { values: remapped_distinct, span: f.span.clone() });
        let spec = FanoutSpec {
            id: full_id.clone(),
            items: lower_expr(items_ast, prefix, local_ids, params)?,
            join,
            execution,
            skill,
            goal,
            inputs: BTreeMap::new(),
            outputs,
            read_scope,
            read_scope_from: opt_read_scope_from(f.read_scope_from.as_ref(), params, &f.span)?,
            write_scope,
            write_scope_from_request,
            locks,
            readonly,
            distinct_from: Vec::new(),
            max_visits,
            facts: f.facts.clone(),
            optional_facts: f.optional_facts.clone(),
            edges,
            meta: lower_meta_map(&f.meta, params)?,
        };
        if self.fanouts.insert(full_id.clone(), spec).is_some() {
            return Err(span_err("duplicate-id", &full_id, format!("duplicate fanout id '{full_id}'"), &f.span));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn lower_edges(
        &mut self,
        decls: &[EdgeDecl],
        prefix: &str,
        local_ids: &LocalScope,
        use_entries: &BTreeMap<String, Vec<String>>,
        params: &BTreeMap<String, ValueExpr>,
        outer_exits: &[EdgeSpec],
        depth: usize,
        span: &Span,
    ) -> Result<(Vec<EdgeSpec>, bool)> {
        let mut out = Vec::new();
        let mut has_exit = false;
        for d in decls {
            let cond = d.condition.as_ref().map(|c| lower_expr(c, prefix, local_ids, params)).transpose()?;
            if matches!(d.target, EdgeTargetAst::Exit) {
                if depth == 0 {
                    return Err(span_err(
                        "invalid-target",
                        "exit",
                        "'-> exit' is only valid inside a template",
                        &d.span,
                    ));
                }
                has_exit = true;
                for ext in outer_exits {
                    self.record_edge(span)?;
                    out.push(EdgeSpec {
                        outcome: d.outcome.clone(),
                        condition: conjoin_conditions(cond.clone(), ext.condition.clone()),
                        target: ext.target.clone(),
                        cost: d.cost.saturating_add(ext.cost),
                    });
                }
            } else {
                self.record_edge(span)?;
                out.push(EdgeSpec {
                    outcome: d.outcome.clone(),
                    condition: cond,
                    target: lower_target(&d.target, prefix, local_ids, use_entries, &d.span)?,
                    cost: d.cost,
                });
            }
        }
        Ok((out, has_exit))
    }

    fn ensure_node_capacity(&self, id: &str, span: &Span) -> Result<()> {
        if self.nodes.len() + self.fanouts.len() >= MAX_EXPANDED_NODES {
            return Err(span_err(
                "node-limit-exceeded",
                id,
                format!("expanded nodes/fanouts exceeded limit {MAX_EXPANDED_NODES}"),
                span,
            ));
        }
        Ok(())
    }

    fn record_edge(&mut self, span: &Span) -> Result<()> {
        self.edge_count += 1;
        if self.edge_count > MAX_EXPANDED_EDGES {
            return Err(span_err(
                "edge-limit-exceeded",
                "edges",
                format!("expanded edges exceeded hard limit {MAX_EXPANDED_EDGES}"),
                span,
            ));
        }
        Ok(())
    }
}

fn collect_local_ids(body: &ContainerBody) -> Result<LocalScope> {
    let mut all = BTreeSet::new();
    let mut nodes = BTreeSet::new();
    let mut fanouts = BTreeSet::new();
    let mut uses = BTreeSet::new();
    for n in &body.nodes {
        validate_local_id(&n.id, &n.span)?;
        ensure_unique(&mut all, &n.id, &n.span)?;
        nodes.insert(n.id.clone());
    }
    for f in &body.fanouts {
        validate_local_id(&f.id, &f.span)?;
        ensure_unique(&mut all, &f.id, &f.span)?;
        fanouts.insert(f.id.clone());
    }
    for u in &body.uses {
        validate_local_id(&u.alias, &u.span)?;
        ensure_unique(&mut all, &u.alias, &u.span)?;
        uses.insert(u.alias.clone());
    }
    Ok(LocalScope { nodes, fanouts, uses })
}

fn validate_local_id(id: &str, span: &Span) -> Result<()> {
    if id.contains('.') || RESERVED_IDS.contains(&id) {
        return Err(span_err(
            "invalid-id",
            id,
            format!("local identifier '{id}' cannot contain '.' or be reserved"),
            span,
        ));
    }
    Ok(())
}

fn ensure_unique(set: &mut BTreeSet<String>, id: &str, span: &Span) -> Result<()> {
    if !set.insert(id.to_string()) {
        return Err(span_err("duplicate-id", id, format!("duplicate identifier '{id}' in same scope"), span));
    }
    Ok(())
}

fn validate_use_exit_edges(exit_edges: &[UseExitEdge], local_ids: &LocalScope, depth: usize) -> Result<()> {
    for edge in exit_edges {
        if !local_ids.uses.contains(&edge.use_alias) {
            return Err(span_err(
                "unknown-use",
                &edge.use_alias,
                format!("unknown template instance '{}' in 'on {}.exit'", edge.use_alias, edge.use_alias),
                &edge.span,
            ));
        }
        if depth == 0 && matches!(edge.target, EdgeTargetAst::Exit) {
            return Err(span_err("invalid-target", "exit", "'-> exit' is only valid inside a template", &edge.span));
        }
    }
    Ok(())
}

fn collect_exit_rules_for_use(
    alias: &str,
    exit_edges: &[UseExitEdge],
    prefix: &str,
    local_ids: &LocalScope,
    params: &BTreeMap<String, ValueExpr>,
    outer_exits: &[EdgeSpec],
    depth: usize,
) -> Result<(Vec<EdgeSpec>, bool)> {
    let mut out = Vec::new();
    let mut forwards_to_exit = false;
    for edge in exit_edges.iter().filter(|e| e.use_alias == alias) {
        let cond = edge.condition.as_ref().map(|c| lower_expr(c, prefix, local_ids, params)).transpose()?;
        if matches!(edge.target, EdgeTargetAst::Exit) {
            if depth == 0 {
                return Err(span_err(
                    "invalid-target",
                    "exit",
                    "'-> exit' is only valid inside a template",
                    &edge.span,
                ));
            }
            forwards_to_exit = true;
            for ext in outer_exits {
                if out.len() >= MAX_EXPANDED_EDGES {
                    return Err(span_err(
                        "edge-limit-exceeded",
                        "edges",
                        format!("expanded exit edges exceeded hard limit {MAX_EXPANDED_EDGES}"),
                        &edge.span,
                    ));
                }
                out.push(EdgeSpec {
                    outcome: "ok".into(),
                    condition: conjoin_conditions(cond.clone(), ext.condition.clone()),
                    target: ext.target.clone(),
                    cost: edge.cost.saturating_add(ext.cost),
                });
            }
        } else {
            if out.len() >= MAX_EXPANDED_EDGES {
                return Err(span_err(
                    "edge-limit-exceeded",
                    "edges",
                    format!("expanded exit edges exceeded hard limit {MAX_EXPANDED_EDGES}"),
                    &edge.span,
                ));
            }
            let target = lower_target_prelim(&edge.target, prefix, local_ids, &edge.span)?;
            out.push(EdgeSpec { outcome: "ok".into(), condition: cond, target, cost: edge.cost });
        }
    }
    Ok((out, forwards_to_exit))
}

fn resolve_container_entry(
    prefix: &str,
    body: &ContainerBody,
    local_ids: &LocalScope,
    use_entries: &BTreeMap<String, Vec<String>>,
) -> Result<Vec<String>> {
    let entry = body.entry.as_ref().ok_or_else(|| {
        WfError::validation(
            "container missing required 'entry' declaration",
            vec![Issue::new("missing-entry", prefix, "missing entry")],
        )
    })?;
    let mut resolved = Vec::new();
    for t in &entry.targets {
        if let Some(use_alias) = t.strip_suffix(".entry") {
            let entries = use_entries.get(use_alias).ok_or_else(|| {
                span_err("unknown-entry", t, format!("unknown template alias '{use_alias}' in entry"), &entry.span)
            })?;
            resolved.extend(entries.iter().cloned());
        } else if local_ids.nodes.contains(t) {
            resolved.push(qualify(prefix, t));
        } else {
            return Err(span_err(
                "unknown-entry",
                t,
                format!("entry target '{t}' is not a local node or <use>.entry"),
                &entry.span,
            ));
        }
    }
    if resolved.is_empty() {
        return Err(span_err("missing-entry", "entry", "entry must resolve to at least one node", &entry.span));
    }
    Ok(resolved)
}

fn lower_target(
    target: &EdgeTargetAst,
    prefix: &str,
    local_ids: &LocalScope,
    use_entries: &BTreeMap<String, Vec<String>>,
    span: &Span,
) -> Result<EdgeTarget> {
    match target {
        EdgeTargetAst::Pause => Ok(EdgeTarget::Pause),
        EdgeTargetAst::Finish => Ok(EdgeTarget::Finish),
        EdgeTargetAst::Block(r) => Ok(EdgeTarget::Block { reason: r.clone() }),
        EdgeTargetAst::Exit => {
            Err(span_err("invalid-target", "exit", "'-> exit' is only valid inside a template", span))
        }
        EdgeTargetAst::Ref(raw) => {
            if let Some(use_alias) = raw.strip_suffix(".entry") {
                let entries = use_entries.get(use_alias).ok_or_else(|| {
                    span_err("unknown-target", raw, format!("unknown template instance '{use_alias}'"), span)
                })?;
                if entries.len() != 1 {
                    return Err(span_err(
                        "ambiguous-target",
                        raw,
                        format!("'{raw}' expands to multiple entries"),
                        span,
                    ));
                }
                return Ok(EdgeTarget::Node { node_id: entries[0].clone() });
            }
            if local_ids.fanouts.contains(raw) {
                return Ok(EdgeTarget::Fanout { fanout_id: qualify(prefix, raw) });
            }
            if local_ids.nodes.contains(raw) {
                return Ok(EdgeTarget::Node { node_id: qualify(prefix, raw) });
            }
            Ok(EdgeTarget::Node { node_id: qualify(prefix, raw) })
        }
    }
}

fn lower_target_prelim(
    target: &EdgeTargetAst,
    prefix: &str,
    local_ids: &LocalScope,
    span: &Span,
) -> Result<EdgeTarget> {
    match target {
        EdgeTargetAst::Pause => Ok(EdgeTarget::Pause),
        EdgeTargetAst::Finish => Ok(EdgeTarget::Finish),
        EdgeTargetAst::Block(r) => Ok(EdgeTarget::Block { reason: r.clone() }),
        EdgeTargetAst::Exit => Err(span_err("invalid-target", "exit", "unexpected exit", span)),
        EdgeTargetAst::Ref(raw) => {
            if local_ids.fanouts.contains(raw) {
                return Ok(EdgeTarget::Fanout { fanout_id: qualify(prefix, raw) });
            }
            Ok(EdgeTarget::Node { node_id: qualify(prefix, raw) })
        }
    }
}

fn remap_target_id(
    raw: &str,
    prefix: &str,
    local_ids: &LocalScope,
    use_entries: &BTreeMap<String, Vec<String>>,
    span: &Span,
) -> Result<String> {
    if let Some(alias) = raw.strip_suffix(".entry")
        && let Some(entries) = use_entries.get(alias)
        && entries.len() == 1
    {
        return Ok(entries[0].clone());
    }
    if local_ids.nodes.contains(raw) {
        return Ok(qualify(prefix, raw));
    }
    Err(span_err("unknown-target", raw, format!("unknown join node '{raw}'"), span))
}
