use crate::errors::{Issue, Result, WfError};
use crate::paths::{PathOpts, resolve_ref};
use crate::twl::ast::{BinaryOp, FieldType};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub const IR_SCHEMA_VERSION: &str = "twl.ir.v1";
pub const MAX_EXPANSION_DEPTH: usize = 16;
pub const MAX_EXPANDED_NODES: usize = 256;
pub const MAX_EXPANDED_EDGES: usize = 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CompiledWorkflow {
    pub schema_version: String,
    pub id: String,
    pub runs_dir: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<u64>,
    pub entry: Vec<String>,
    pub request: RequestSpec,
    pub nodes: BTreeMap<String, NodeSpec>,
    pub fanouts: BTreeMap<String, FanoutSpec>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub meta: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct RequestSpec {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub defaults: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub types: BTreeMap<String, FieldType>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub meta: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionMode {
    Coordinator,
    Delegated,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InputBinding {
    RequestParam { param: String },
    NodeOutput { node_id: String, output_key: String },
    FanoutOutput { fanout_id: String, output_key: String },
    StaticPath { path: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DistinctFromExpr {
    RunOwner,
    NodeExecutors { node_id: String },
    NodePriorExecutors { node_id: String },
    FanoutExecutors { fanout_id: String },
    FanoutPriorExecutors { fanout_id: String },
    SelfPriorExecutors,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EdgeTarget {
    Node { node_id: String },
    Fanout { fanout_id: String },
    Pause,
    Finish,
    Block { reason: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EdgeSpec {
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<ExprIr>,
    pub target: EdgeTarget,
    #[serde(default)]
    pub cost: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ExprIr {
    Literal { value: Value },
    Path { path: String },
    Exists { path: String },
    Not { expr: Box<ExprIr> },
    Binary { op: BinaryOp, left: Box<ExprIr>, right: Box<ExprIr> },
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NodeSpec {
    pub id: String,
    pub execution: ExecutionMode,
    pub skill: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub inputs: BTreeMap<String, InputBinding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outputs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read_scope: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_scope_from: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub write_scope: Vec<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub write_scope_from_request: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub locks: Vec<String>,
    #[serde(default)]
    pub readonly: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub distinct_from: Vec<DistinctFromExpr>,
    pub max_visits: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub facts: BTreeMap<String, FieldType>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub optional_facts: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edges: Vec<EdgeSpec>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub meta: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FanoutSpec {
    pub id: String,
    pub items: ExprIr,
    pub join: String,
    pub execution: ExecutionMode,
    pub skill: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub inputs: BTreeMap<String, InputBinding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outputs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read_scope: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_scope_from: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub write_scope: Vec<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub write_scope_from_request: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub locks: Vec<String>,
    #[serde(default)]
    pub readonly: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub distinct_from: Vec<DistinctFromExpr>,
    pub max_visits: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub facts: BTreeMap<String, FieldType>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub optional_facts: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edges: Vec<EdgeSpec>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub meta: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Default)]
pub struct ExprContext {
    pub request: BTreeMap<String, Value>,
    pub facts: BTreeMap<String, Value>,
    pub node_facts: BTreeMap<String, BTreeMap<String, Value>>,
    pub node_visits: BTreeMap<String, u64>,
    pub budget_used: u64,
    pub budget_limit: Option<u64>,
}

pub fn eval_expr(expr: &ExprIr, ctx: &ExprContext) -> Value {
    match expr {
        ExprIr::Literal { value } => value.clone(),
        ExprIr::Path { path } => resolve_path(path, ctx).unwrap_or(Value::Null),
        ExprIr::Exists { path } => Value::Bool(resolve_path(path, ctx).is_some_and(|v| !v.is_null())),
        ExprIr::Not { expr } => Value::Bool(!is_truthy(&eval_expr(expr, ctx))),
        ExprIr::Binary { op, left, right } => eval_binary(*op, left, right, ctx),
    }
}

pub fn eval_bool(expr: &ExprIr, ctx: &ExprContext) -> bool {
    is_truthy(&eval_expr(expr, ctx))
}

fn eval_binary(op: BinaryOp, left: &ExprIr, right: &ExprIr, ctx: &ExprContext) -> Value {
    match op {
        BinaryOp::And => Value::Bool(eval_bool(left, ctx) && eval_bool(right, ctx)),
        BinaryOp::Or => Value::Bool(eval_bool(left, ctx) || eval_bool(right, ctx)),
        _ => {
            let lv = eval_expr(left, ctx);
            let rv = eval_expr(right, ctx);
            Value::Bool(eval_cmp(op, &lv, &rv))
        }
    }
}

fn eval_cmp(op: BinaryOp, lv: &Value, rv: &Value) -> bool {
    match op {
        BinaryOp::Eq => values_equal(lv, rv),
        BinaryOp::Ne => !values_equal(lv, rv),
        BinaryOp::Gt => compare_numbers(lv, rv).is_some_and(|o| o.is_gt()),
        BinaryOp::Ge => compare_numbers(lv, rv).is_some_and(|o| o.is_ge()),
        BinaryOp::Lt => compare_numbers(lv, rv).is_some_and(|o| o.is_lt()),
        BinaryOp::Le => compare_numbers(lv, rv).is_some_and(|o| o.is_le()),
        BinaryOp::In => rv.as_array().is_some_and(|arr| arr.iter().any(|item| values_equal(lv, item))),
        BinaryOp::And | BinaryOp::Or => false,
    }
}

fn values_equal(a: &Value, b: &Value) -> bool {
    if let Some(ord) = compare_numbers(a, b) {
        return ord.is_eq();
    }
    a == b
}

fn compare_numbers(a: &Value, b: &Value) -> Option<std::cmp::Ordering> {
    let af = a.as_f64()?;
    let bf = b.as_f64()?;
    af.partial_cmp(&bf)
}

fn is_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(m) => !m.is_empty(),
    }
}

fn resolve_path(path: &str, ctx: &ExprContext) -> Option<Value> {
    if path == "budget.used" {
        return Some(Value::from(ctx.budget_used));
    }
    if path == "budget.limit" {
        return ctx.budget_limit.map(Value::from);
    }
    if let Some(rest) = path.strip_prefix("request.") {
        return lookup_nested(&ctx.request, rest);
    }
    if let Some(rest) = path.strip_prefix("facts.") {
        return lookup_nested(&ctx.facts, rest);
    }
    if let Some(rest) = path.strip_prefix("node.") {
        return resolve_node_path(rest, ctx);
    }
    None
}

fn resolve_node_path(rest: &str, ctx: &ExprContext) -> Option<Value> {
    if let Some(node_id) = rest.strip_suffix(".visits") {
        return Some(Value::from(*ctx.node_visits.get(node_id).unwrap_or(&0)));
    }
    if let Some((node_id, fact_path)) = rest.rsplit_once(".facts.") {
        let map = ctx.node_facts.get(node_id)?;
        return lookup_nested(map, fact_path);
    }
    None
}

fn lookup_nested(map: &BTreeMap<String, Value>, path: &str) -> Option<Value> {
    let mut parts = path.split('.');
    let first = parts.next()?;
    let mut cur = map.get(first)?;
    for seg in parts {
        cur = cur.get(seg)?;
    }
    Some(cur.clone())
}

pub fn validate_field_value(key: &str, ty: &FieldType, val: &Value, repo_root: Option<&Path>) -> Result<()> {
    match ty {
        FieldType::String => expect_cond(val.is_string(), key, "expected string"),
        FieldType::Bool => expect_cond(val.is_boolean(), key, "expected bool"),
        FieldType::Int => expect_cond(val.is_i64() || val.is_u64(), key, "expected int"),
        FieldType::Float => expect_cond(val.is_number(), key, "expected float"),
        FieldType::List => expect_cond(val.is_array(), key, "expected list"),
        FieldType::Enum { values } => {
            let ok = val.as_str().is_some_and(|s| values.iter().any(|v| v == s));
            expect_cond(ok, key, &format!("expected one of {values:?}"))
        }
        FieldType::Path => validate_path_value(key, val, repo_root),
        FieldType::ListPath => validate_list_path_value(key, val, repo_root),
    }
}

fn validate_path_value(key: &str, val: &Value, repo_root: Option<&Path>) -> Result<()> {
    let Some(raw) = val.as_str() else {
        return expect_cond(false, key, "expected repository-relative path string");
    };
    check_safe_rel_path(key, raw)?;
    if let Some(root) = repo_root {
        resolve_ref(root, raw, PathOpts::resolve())?;
    }
    Ok(())
}

fn validate_list_path_value(key: &str, val: &Value, repo_root: Option<&Path>) -> Result<()> {
    let Some(arr) = val.as_array() else {
        return expect_cond(false, key, "expected list<path>");
    };
    for (idx, item) in arr.iter().enumerate() {
        validate_path_value(&format!("{key}[{idx}]"), item, repo_root)?;
    }
    Ok(())
}

pub fn check_safe_rel_path(field: &str, raw: &str) -> Result<()> {
    let stripped = crate::paths::strip_outer_wrapper(raw);
    if raw != stripped
        || stripped.is_empty()
        || stripped.starts_with('/')
        || stripped.contains('\\')
        || stripped.contains(':')
        || stripped.bytes().any(|b| b < 0x20 || b == 0x7f)
        || stripped.split('/').any(|s| s == "..")
    {
        return Err(WfError::validation(
            format!("invalid repository-relative path for {field}: {raw}"),
            vec![Issue::new("unsafe-path", field, format!("expected safe repo-relative path: {raw}"))],
        ));
    }
    Ok(())
}

fn expect_cond(ok: bool, field: &str, detail: &str) -> Result<()> {
    if ok {
        return Ok(());
    }
    Err(WfError::validation(
        format!("type validation failed for '{field}': {detail}"),
        vec![Issue::new("type-mismatch", field, detail)],
    ))
}
