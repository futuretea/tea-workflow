use crate::commands::load_verified_state;
use crate::errors::{Result, WfError};
use crate::ir::{CompiledWorkflow, EdgeSpec, EdgeTarget, ExecutionMode, ExprIr, FanoutSpec, NodeSpec};
use crate::state::{NodeInstance, NodeStatus, RunState};
use crate::twl::ast::BinaryOp;
use crate::twl::compile_file;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphFormat {
    Mermaid,
    Dot,
}

impl GraphFormat {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "mermaid" => Ok(Self::Mermaid),
            "dot" => Ok(Self::Dot),
            other => Err(WfError::msg(format!("unsupported graph format '{other}' (expected 'mermaid' or 'dot')"))),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct GraphOptions {
    pub format: GraphFormat,
    pub all_edges: bool,
}

pub fn cmd_graph(repo_root: &Path, file: Option<&Path>, run: Option<&Path>, opts: GraphOptions) -> Result<String> {
    match (file, run) {
        (Some(twl_file), None) => Ok(render_workflow(&compile_file(repo_root, twl_file)?, None, opts)),
        (None, Some(run_file)) => {
            let state = load_verified_state(run_file)?;
            Ok(render_workflow(&state.workflow, Some(&state), opts))
        }
        (Some(_), Some(_)) => Err(WfError::msg("cannot pass both <FILE> and --run <RUN>")),
        (None, None) => Err(WfError::msg("must provide either <FILE> or --run <RUN>")),
    }
}

pub fn render_workflow(wf: &CompiledWorkflow, state: Option<&RunState>, opts: GraphOptions) -> String {
    let model = GraphBuilder::build(wf, state, opts.all_edges);
    match opts.format {
        GraphFormat::Mermaid => render_mermaid(&model, state.is_some()),
        GraphFormat::Dot => render_dot(&model, &wf.id),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VertexKind {
    Start,
    Coordinator,
    Delegated,
    Fanout,
    Finish,
    Pause,
    Block,
}

struct Vertex {
    gid: String,
    label: String,
    kind: VertexKind,
    group: Option<String>,
    status: Option<NodeStatus>,
}

struct Edge {
    from: String,
    to: String,
    label: Option<String>,
    dashed: bool,
}

struct GraphModel {
    vertices: Vec<Vertex>,
    edges: Vec<Edge>,
}

#[derive(Default)]
struct GraphBuilder {
    ids: IdRegistry,
    vertices: Vec<Vertex>,
    edges: Vec<Edge>,
    node_gids: BTreeMap<String, String>,
    fanout_gids: BTreeMap<String, String>,
    child_groups: BTreeMap<String, Vec<String>>,
    specials: SpecialTargets,
}

impl GraphBuilder {
    fn build(wf: &CompiledWorkflow, state: Option<&RunState>, all_edges: bool) -> GraphModel {
        let mut b = Self::default();
        let start_gid = b.add_start();
        b.add_workflow_vertices(wf, state);
        b.add_entry_edges(&start_gid, &wf.entry);
        for (id, spec) in &wf.nodes {
            let from = b.node_gids[id].clone();
            b.add_spec_edges(&from, &spec.edges, all_edges);
        }
        for (id, spec) in &wf.fanouts {
            b.add_fanout_edges(id, spec, all_edges);
        }
        b.specials.push_vertices(&mut b.vertices);
        GraphModel { vertices: b.vertices, edges: b.edges }
    }

    fn add_start(&mut self) -> String {
        let gid = self.ids.alloc("__start__");
        self.vertices.push(Vertex {
            gid: gid.clone(),
            label: "Start".to_string(),
            kind: VertexKind::Start,
            group: None,
            status: None,
        });
        gid
    }

    fn add_workflow_vertices(&mut self, wf: &CompiledWorkflow, state: Option<&RunState>) {
        for (id, spec) in &wf.nodes {
            let gid = self.ids.alloc(&format!("node:{id}"));
            let inst = state.and_then(|s| s.nodes.get(id));
            self.vertices.push(node_vertex(id, spec, inst, gid.clone()));
            self.node_gids.insert(id.clone(), gid);
        }
        for (id, spec) in &wf.fanouts {
            let gid = self.ids.alloc(&format!("fanout:{id}"));
            self.vertices.push(fanout_vertex(id, spec, gid.clone()));
            self.fanout_gids.insert(id.clone(), gid);
        }
        if let Some(run) = state {
            for (id, inst) in &run.nodes {
                if let Some(jg) = &inst.join_group_id {
                    let gid = self.ids.alloc(&format!("child:{id}"));
                    self.vertices.push(node_vertex(id, &inst.spec, Some(inst), gid.clone()));
                    self.child_groups.entry(jg.clone()).or_default().push(gid);
                }
            }
        }
    }

    fn add_entry_edges(&mut self, start_gid: &str, entries: &[String]) {
        for entry_id in entries {
            if let Some(to) = self.node_gids.get(entry_id).or_else(|| self.fanout_gids.get(entry_id)) {
                self.edges.push(Edge { from: start_gid.to_string(), to: to.clone(), label: None, dashed: false });
            }
        }
    }

    fn add_fanout_edges(&mut self, id: &str, spec: &FanoutSpec, all_edges: bool) {
        let from = self.fanout_gids[id].clone();
        let join_gid = self.node_gids.get(&spec.join).cloned();
        if let Some(children) = self.child_groups.get(id).cloned() {
            for child_gid in children {
                self.edges.push(Edge { from: from.clone(), to: child_gid.clone(), label: None, dashed: true });
                if let Some(jg) = &join_gid {
                    self.edges.push(Edge {
                        from: child_gid,
                        to: jg.clone(),
                        label: Some("join".to_string()),
                        dashed: true,
                    });
                }
            }
        } else if let Some(jg) = join_gid {
            self.edges.push(Edge { from: from.clone(), to: jg, label: Some("join".to_string()), dashed: true });
        }
        self.add_spec_edges(&from, &spec.edges, all_edges);
    }

    fn add_spec_edges(&mut self, from: &str, spec_edges: &[EdgeSpec], all_edges: bool) {
        for e in spec_edges {
            if !all_edges && is_boilerplate_edge(e) {
                continue;
            }
            let Some(to) = self.resolve_target(&e.target) else {
                continue;
            };
            self.edges.push(Edge { from: from.to_string(), to, label: format_edge_label(e), dashed: false });
        }
    }

    fn resolve_target(&mut self, target: &EdgeTarget) -> Option<String> {
        match target {
            EdgeTarget::Node { node_id } => self.node_gids.get(node_id).cloned(),
            EdgeTarget::Fanout { fanout_id } => self.fanout_gids.get(fanout_id).cloned(),
            EdgeTarget::Finish => Some(self.specials.finish_gid(&mut self.ids)),
            EdgeTarget::Pause => Some(self.specials.pause_gid(&mut self.ids)),
            EdgeTarget::Block { reason } => Some(self.specials.block_gid(reason, &mut self.ids)),
        }
    }
}

#[derive(Default)]
struct IdRegistry {
    used: BTreeSet<String>,
}

impl IdRegistry {
    fn alloc(&mut self, key: &str) -> String {
        let mut base = String::from("n_");
        for ch in key.chars() {
            base.push(if ch.is_ascii_alphanumeric() { ch } else { '_' });
        }
        if self.used.insert(base.clone()) {
            return base;
        }
        for idx in 2usize.. {
            let candidate = format!("{base}_{idx}");
            if self.used.insert(candidate.clone()) {
                return candidate;
            }
        }
        unreachable!()
    }
}

#[derive(Default)]
struct SpecialTargets {
    finish: Option<String>,
    pause: Option<String>,
    blocks: BTreeMap<String, String>,
}

impl SpecialTargets {
    fn finish_gid(&mut self, ids: &mut IdRegistry) -> String {
        self.finish.get_or_insert_with(|| ids.alloc("finish")).clone()
    }

    fn pause_gid(&mut self, ids: &mut IdRegistry) -> String {
        self.pause.get_or_insert_with(|| ids.alloc("pause")).clone()
    }

    fn block_gid(&mut self, reason: &str, ids: &mut IdRegistry) -> String {
        self.blocks.entry(reason.to_string()).or_insert_with(|| ids.alloc(&format!("block_{reason}"))).clone()
    }

    fn push_vertices(self, vertices: &mut Vec<Vertex>) {
        if let Some(gid) = self.finish {
            vertices.push(Vertex { gid, label: "finish".into(), kind: VertexKind::Finish, group: None, status: None });
        }
        if let Some(gid) = self.pause {
            vertices.push(Vertex { gid, label: "pause".into(), kind: VertexKind::Pause, group: None, status: None });
        }
        for (reason, gid) in self.blocks {
            vertices.push(Vertex {
                gid,
                label: format!("block: {reason}"),
                kind: VertexKind::Block,
                group: None,
                status: None,
            });
        }
    }
}

fn split_namespace(id: &str) -> (Option<String>, &str) {
    let head = id.split('[').next().unwrap_or(id);
    match head.find('.') {
        Some(dot) => (Some(id[..dot].to_string()), &id[dot + 1..]),
        None => (None, id),
    }
}

fn node_vertex(id: &str, spec: &NodeSpec, inst: Option<&NodeInstance>, gid: String) -> Vertex {
    let (mode, kind) = match spec.execution {
        ExecutionMode::Coordinator => ("coord", VertexKind::Coordinator),
        ExecutionMode::Delegated => ("delegated", VertexKind::Delegated),
    };
    let ro = if spec.readonly { " · ro" } else { "" };
    let (group, short_name) = split_namespace(id);
    let mut label = format!("{short_name}\n[{mode}{ro} · {}]", spec.skill);
    if let Some(n) = inst {
        let visits = if n.visit_count > 0 { format!(" v{}", n.visit_count) } else { String::new() };
        let _ = write!(label, "\n({}{visits})", status_tag(n.status));
    }
    Vertex { gid, label, kind, group, status: inst.map(|n| n.status) }
}

fn fanout_vertex(id: &str, spec: &FanoutSpec, gid: String) -> Vertex {
    let (group, short_name) = split_namespace(id);
    let label = format!("fanout {short_name}\n[{}]", format_expr(&spec.items));
    Vertex { gid, label, kind: VertexKind::Fanout, group, status: None }
}

fn is_boilerplate_edge(e: &EdgeSpec) -> bool {
    e.condition.is_none()
        && ((e.outcome == "needs_decision" && matches!(e.target, EdgeTarget::Pause))
            || (e.outcome == "failed" && matches!(e.target, EdgeTarget::Block { .. })))
}

fn format_edge_label(e: &EdgeSpec) -> Option<String> {
    let mut parts = Vec::new();
    if e.outcome != "ok" {
        parts.push(e.outcome.clone());
    }
    if let Some(cond) = &e.condition {
        parts.push(format_expr(cond));
    }
    if e.cost > 0 {
        parts.push(format!("cost {}", e.cost));
    }
    (!parts.is_empty()).then(|| parts.join(" | "))
}

fn format_expr(expr: &ExprIr) -> String {
    match expr {
        ExprIr::Literal { value } => format_value(value),
        ExprIr::Path { path } => path.clone(),
        ExprIr::Exists { path } => format!("exists({path})"),
        ExprIr::Not { expr } => match expr.as_ref() {
            ExprIr::Binary { .. } => format!("!({})", format_expr(expr)),
            _ => format!("!{}", format_expr(expr)),
        },
        ExprIr::Binary { op, left, right } => {
            format!("{} {} {}", format_child(left, *op), op_symbol(*op), format_child(right, *op))
        }
    }
}

fn format_child(expr: &ExprIr, parent: BinaryOp) -> String {
    match expr {
        ExprIr::Binary { op, .. } if op_prec(*op) < op_prec(parent) => format!("({})", format_expr(expr)),
        _ => format_expr(expr),
    }
}

fn op_prec(op: BinaryOp) -> u8 {
    match op {
        BinaryOp::Or => 1,
        BinaryOp::And => 2,
        _ => 3,
    }
}

fn op_symbol(op: BinaryOp) -> &'static str {
    match op {
        BinaryOp::Or => "||",
        BinaryOp::And => "&&",
        BinaryOp::Eq => "==",
        BinaryOp::Ne => "!=",
        BinaryOp::Gt => ">",
        BinaryOp::Ge => ">=",
        BinaryOp::Lt => "<",
        BinaryOp::Le => "<=",
        BinaryOp::In => "in",
    }
}

fn format_value(val: &Value) -> String {
    match val {
        Value::String(s) => format!("'{s}'"),
        Value::Array(items) => format!("[{}]", items.iter().map(format_value).collect::<Vec<_>>().join(", ")),
        other => other.to_string(),
    }
}

fn status_tag(status: NodeStatus) -> &'static str {
    match status {
        NodeStatus::Pending => "pending",
        NodeStatus::Ready => "ready",
        NodeStatus::Running => "running",
        NodeStatus::WaitingDecision => "waiting_decision",
        NodeStatus::Done => "done",
    }
}

fn render_mermaid(model: &GraphModel, has_state: bool) -> String {
    let mut out = String::from("flowchart TD\n");
    let (top, groups) = partition_by_group(&model.vertices);
    let mut group_ids = IdRegistry::default();
    for v in &top {
        let _ = writeln!(out, "  {}", mermaid_vertex(v));
    }
    for (group, members) in &groups {
        let sg = group_ids.alloc(group);
        let _ = writeln!(out, "  subgraph sg_{sg} [\"{}\"]", escape_mermaid(group));
        for v in members {
            let _ = writeln!(out, "    {}", mermaid_vertex(v));
        }
        out.push_str("  end\n");
    }
    for e in &model.edges {
        let arrow = if e.dashed { "-.->" } else { "-->" };
        match &e.label {
            Some(lbl) => {
                let _ = writeln!(out, "  {} {arrow}|\"{}\"| {}", e.from, escape_mermaid(lbl), e.to);
            }
            None => {
                let _ = writeln!(out, "  {} {arrow} {}", e.from, e.to);
            }
        }
    }
    if has_state {
        write_mermaid_status_classes(&mut out, &model.vertices);
    }
    out
}

fn mermaid_vertex(v: &Vertex) -> String {
    let lbl = escape_mermaid(&v.label);
    match v.kind {
        VertexKind::Start => format!("{}((\"{lbl}\"))", v.gid),
        VertexKind::Coordinator | VertexKind::Block => format!("{}[\"{lbl}\"]", v.gid),
        VertexKind::Delegated | VertexKind::Pause => format!("{}([\"{lbl}\"])", v.gid),
        VertexKind::Fanout => format!("{}{{{{\"{lbl}\"}}}}", v.gid),
        VertexKind::Finish => format!("{}(((\"{lbl}\")))", v.gid),
    }
}

fn write_mermaid_status_classes(out: &mut String, vertices: &[Vertex]) {
    out.push_str("  classDef st_done fill:#dcfce7,stroke:#16a34a\n");
    out.push_str("  classDef st_running fill:#dbeafe,stroke:#2563eb\n");
    out.push_str("  classDef st_ready fill:#fef9c3,stroke:#ca8a04\n");
    out.push_str("  classDef st_waiting fill:#ffedd5,stroke:#ea580c\n");
    out.push_str("  classDef st_pending fill:#f3f4f6,stroke:#9ca3af\n");
    for v in vertices {
        if let Some(st) = v.status {
            let cls = match st {
                NodeStatus::Done => "st_done",
                NodeStatus::Running => "st_running",
                NodeStatus::Ready => "st_ready",
                NodeStatus::WaitingDecision => "st_waiting",
                NodeStatus::Pending => "st_pending",
            };
            let _ = writeln!(out, "  class {} {cls}", v.gid);
        }
    }
}

fn escape_mermaid(s: &str) -> String {
    s.replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "#quot;")
        .replace('\n', "<br/>")
}

fn render_dot(model: &GraphModel, wf_id: &str) -> String {
    let mut out = format!("digraph \"{}\" {{\n  rankdir=TB;\n  node [fontname=\"Helvetica\"];\n", escape_dot(wf_id));
    let (top, groups) = partition_by_group(&model.vertices);
    let mut group_ids = IdRegistry::default();
    for v in &top {
        let _ = writeln!(out, "  {};", dot_vertex(v));
    }
    for (group, members) in &groups {
        let sg = group_ids.alloc(group);
        let _ = writeln!(out, "  subgraph cluster_{sg} {{\n    label=\"{}\";", escape_dot(group));
        for v in members {
            let _ = writeln!(out, "    {};", dot_vertex(v));
        }
        out.push_str("  }\n");
    }
    for e in &model.edges {
        let mut attrs = Vec::new();
        if let Some(lbl) = &e.label {
            attrs.push(format!("label=\"{}\"", escape_dot(lbl)));
        }
        if e.dashed {
            attrs.push("style=dashed".to_string());
        }
        if attrs.is_empty() {
            let _ = writeln!(out, "  {} -> {};", e.from, e.to);
        } else {
            let _ = writeln!(out, "  {} -> {} [{}];", e.from, e.to, attrs.join(", "));
        }
    }
    out.push_str("}\n");
    out
}

fn dot_vertex(v: &Vertex) -> String {
    let mut attrs = vec![format!("label=\"{}\"", escape_dot(&v.label))];
    let (shape, extra_style) = match v.kind {
        VertexKind::Start => ("circle", None),
        VertexKind::Coordinator => ("box", None),
        VertexKind::Delegated => ("box", Some("rounded")),
        VertexKind::Fanout => ("hexagon", None),
        VertexKind::Finish => ("doublecircle", None),
        VertexKind::Pause => ("oval", Some("dashed")),
        VertexKind::Block => ("octagon", None),
    };
    attrs.push(format!("shape={shape}"));
    let mut styles: Vec<&str> = extra_style.into_iter().collect();
    if let Some(st) = v.status {
        styles.push("filled");
        attrs.push(format!("fillcolor=\"{}\"", dot_status_color(st)));
    }
    if !styles.is_empty() {
        attrs.push(format!("style=\"{}\"", styles.join(",")));
    }
    format!("{} [{}]", v.gid, attrs.join(", "))
}

fn dot_status_color(status: NodeStatus) -> &'static str {
    match status {
        NodeStatus::Done => "#dcfce7",
        NodeStatus::Running => "#dbeafe",
        NodeStatus::Ready => "#fef9c3",
        NodeStatus::WaitingDecision => "#ffedd5",
        NodeStatus::Pending => "#f3f4f6",
    }
}

fn escape_dot(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n").replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n")
}

fn partition_by_group(vertices: &[Vertex]) -> (Vec<&Vertex>, BTreeMap<String, Vec<&Vertex>>) {
    let mut top = Vec::new();
    let mut groups: BTreeMap<String, Vec<&Vertex>> = BTreeMap::new();
    for v in vertices {
        match &v.group {
            Some(g) => groups.entry(g.clone()).or_default().push(v),
            None => top.push(v),
        }
    }
    (top, groups)
}
