use crate::errors::{Issue, Result, Span, WfError};
use crate::ir::{ExecutionMode, ExprIr, RequestSpec, check_safe_rel_path};
use crate::twl::ast::{BinaryOp, Expr, InputBindingDecl, RequestDecl, TemplateDecl, UseDecl, ValueExpr};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) struct LocalScope {
    pub nodes: BTreeSet<String>,
    pub fanouts: BTreeSet<String>,
    pub uses: BTreeSet<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct RawInputRef {
    pub key: String,
    pub value: ValueExpr,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub(crate) struct RawDistinctRef {
    pub values: Vec<String>,
    pub span: Span,
}

pub(crate) const MAX_SUBST_VALUE_NODES: usize = 1024;

pub(crate) fn subst_value(v: &ValueExpr, params: &BTreeMap<String, ValueExpr>) -> ValueExpr {
    match v {
        ValueExpr::Ident(id) => params.get(id).cloned().unwrap_or_else(|| v.clone()),
        ValueExpr::List(items) => ValueExpr::List(items.iter().map(|i| subst_value(i, params)).collect()),
        ValueExpr::Map(map) => {
            ValueExpr::Map(map.iter().map(|(k, val)| (k.clone(), subst_value(val, params))).collect())
        }
        _ => v.clone(),
    }
}

pub(crate) fn subst_value_checked(
    v: &ValueExpr,
    params: &BTreeMap<String, ValueExpr>,
    span: &Span,
) -> Result<ValueExpr> {
    let mut count = 0usize;
    subst_value_bounded(v, params, &mut count, span)
}

fn subst_value_bounded(
    v: &ValueExpr,
    params: &BTreeMap<String, ValueExpr>,
    count: &mut usize,
    span: &Span,
) -> Result<ValueExpr> {
    *count += 1;
    if *count > MAX_SUBST_VALUE_NODES {
        return Err(span_err(
            "value-limit-exceeded",
            "params",
            format!("expanded template parameter value exceeded hard limit {MAX_SUBST_VALUE_NODES} nodes"),
            span,
        ));
    }
    match v {
        ValueExpr::Ident(id) => {
            if let Some(bound) = params.get(id) {
                count_value_children(bound, count, span)?;
                Ok(bound.clone())
            } else {
                Ok(v.clone())
            }
        }
        ValueExpr::List(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(subst_value_bounded(item, params, count, span)?);
            }
            Ok(ValueExpr::List(out))
        }
        ValueExpr::Map(map) => {
            let mut out = BTreeMap::new();
            for (k, val) in map {
                out.insert(k.clone(), subst_value_bounded(val, params, count, span)?);
            }
            Ok(ValueExpr::Map(out))
        }
        _ => Ok(v.clone()),
    }
}

fn count_value_children(v: &ValueExpr, count: &mut usize, span: &Span) -> Result<()> {
    match v {
        ValueExpr::List(items) => {
            for item in items {
                *count += 1;
                if *count > MAX_SUBST_VALUE_NODES {
                    return Err(span_err(
                        "value-limit-exceeded",
                        "params",
                        format!("expanded template parameter value exceeded hard limit {MAX_SUBST_VALUE_NODES} nodes"),
                        span,
                    ));
                }
                count_value_children(item, count, span)?;
            }
        }
        ValueExpr::Map(map) => {
            for val in map.values() {
                *count += 1;
                if *count > MAX_SUBST_VALUE_NODES {
                    return Err(span_err(
                        "value-limit-exceeded",
                        "params",
                        format!("expanded template parameter value exceeded hard limit {MAX_SUBST_VALUE_NODES} nodes"),
                        span,
                    ));
                }
                count_value_children(val, count, span)?;
            }
        }
        _ => {}
    }
    Ok(())
}

pub(crate) fn lower_expr(
    expr: &Expr,
    prefix: &str,
    local_ids: &LocalScope,
    params: &BTreeMap<String, ValueExpr>,
) -> Result<ExprIr> {
    match expr {
        Expr::Literal(v) => Ok(ExprIr::Literal { value: value_expr_to_json(&subst_value(v, params)) }),
        Expr::Path(p) => {
            if let Some(bound) = params.get(p) {
                return Ok(ExprIr::Literal { value: value_expr_to_json(bound) });
            }
            Ok(ExprIr::Path { path: remap_expr_path(p, prefix, local_ids) })
        }
        Expr::Exists(p) => Ok(ExprIr::Exists { path: remap_expr_path(p, prefix, local_ids) }),
        Expr::Not(inner) => Ok(ExprIr::Not { expr: Box::new(lower_expr(inner, prefix, local_ids, params)?) }),
        Expr::Binary { op, left, right } => Ok(ExprIr::Binary {
            op: *op,
            left: Box::new(lower_expr(left, prefix, local_ids, params)?),
            right: Box::new(lower_expr(right, prefix, local_ids, params)?),
        }),
    }
}

fn remap_expr_path(path: &str, prefix: &str, local_ids: &LocalScope) -> String {
    if prefix.is_empty() {
        return path.to_string();
    }
    if let Some(rest) = path.strip_prefix("node.") {
        if let Some(id) = rest.strip_suffix(".visits")
            && is_local_ref(id, local_ids)
        {
            return format!("node.{prefix}.{id}.visits");
        }
        if let Some((id, tail)) = rest.rsplit_once(".facts.")
            && is_local_ref(id, local_ids)
        {
            return format!("node.{prefix}.{id}.facts.{tail}");
        }
    }
    path.to_string()
}

pub(crate) fn remap_inputs(
    inputs: &[InputBindingDecl],
    prefix: &str,
    local_ids: &LocalScope,
    params: &BTreeMap<String, ValueExpr>,
) -> Vec<RawInputRef> {
    inputs
        .iter()
        .map(|inp| {
            let sub = subst_value(&inp.value, params);
            let value = match sub {
                ValueExpr::Ident(ref path) => ValueExpr::Ident(remap_ref_expr(path, prefix, local_ids)),
                other => other,
            };
            RawInputRef { key: inp.key.clone(), value, span: inp.span.clone() }
        })
        .collect()
}

pub(crate) fn remap_distinct(
    val: Option<&ValueExpr>,
    prefix: &str,
    local_ids: &LocalScope,
    params: &BTreeMap<String, ValueExpr>,
    span: &Span,
) -> Result<Vec<String>> {
    let Some(raw) = val else {
        return Ok(Vec::new());
    };
    let ValueExpr::List(items) = subst_value(raw, params) else {
        return Err(span_err("invalid-distinct-from", "distinct_from", "distinct_from must be a list", span));
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let s = match item {
            ValueExpr::Ident(id) | ValueExpr::String(id) => id,
            _ => {
                return Err(span_err(
                    "invalid-distinct-from",
                    "distinct_from",
                    "expected identifier in distinct_from",
                    span,
                ));
            }
        };
        out.push(remap_ref_expr(&s, prefix, local_ids));
    }
    Ok(out)
}

fn remap_ref_expr(raw: &str, prefix: &str, local_ids: &LocalScope) -> String {
    if prefix.is_empty() {
        return raw.to_string();
    }
    for kind in ["node", "fanout"] {
        let head = format!("{kind}.");
        if let Some(rest) = raw.strip_prefix(&head) {
            for suffix in [".executors", ".prior_executors"] {
                if let Some(id) = rest.strip_suffix(suffix)
                    && is_local_ref(id, local_ids)
                {
                    return format!("{kind}.{prefix}.{id}{suffix}");
                }
            }
            if let Some((id, tail)) = rest.rsplit_once(".outputs.")
                && is_local_ref(id, local_ids)
            {
                return format!("{kind}.{prefix}.{id}.outputs.{tail}");
            }
        }
    }
    raw.to_string()
}

fn is_local_ref(id: &str, local_ids: &LocalScope) -> bool {
    let head = id.split('.').next().unwrap_or(id);
    local_ids.nodes.contains(head) || local_ids.fanouts.contains(head) || local_ids.uses.contains(head)
}

pub(crate) fn conjoin_conditions(a: Option<ExprIr>, b: Option<ExprIr>) -> Option<ExprIr> {
    match (a, b) {
        (None, x) | (x, None) => x,
        (Some(l), Some(r)) => Some(ExprIr::Binary { op: BinaryOp::And, left: Box::new(l), right: Box::new(r) }),
    }
}

pub(crate) fn qualify(prefix: &str, id: &str) -> String {
    if prefix.is_empty() { id.to_string() } else { format!("{prefix}.{id}") }
}

pub(crate) fn lower_request(req: Option<&RequestDecl>) -> Result<RequestSpec> {
    let Some(r) = req else {
        return Ok(RequestSpec::default());
    };
    let mut defaults = BTreeMap::new();
    for (k, v) in &r.defaults {
        defaults.insert(k.clone(), value_expr_to_json(v));
    }
    let meta = lower_meta_map(&r.meta, &BTreeMap::new())?;
    Ok(RequestSpec { required: r.required.clone(), defaults, types: r.types.clone(), meta })
}

pub(crate) fn lower_meta_map(
    map: &BTreeMap<String, ValueExpr>,
    params: &BTreeMap<String, ValueExpr>,
) -> Result<BTreeMap<String, Value>> {
    let mut out = BTreeMap::new();
    for (k, v) in map {
        out.insert(k.clone(), value_expr_to_json(&subst_value(v, params)));
    }
    Ok(out)
}

pub(crate) fn value_expr_to_json(v: &ValueExpr) -> Value {
    match v {
        ValueExpr::String(s) | ValueExpr::Ident(s) => Value::String(s.clone()),
        ValueExpr::Int(i) => Value::from(*i),
        ValueExpr::Float(f) => Value::from(*f),
        ValueExpr::Bool(b) => Value::Bool(*b),
        ValueExpr::List(items) => Value::Array(items.iter().map(value_expr_to_json).collect()),
        ValueExpr::Map(m) => {
            let mut obj = Map::new();
            for (k, val) in m {
                obj.insert(k.clone(), value_expr_to_json(val));
            }
            Value::Object(obj)
        }
    }
}

pub(crate) fn parse_exec_mode(
    v: Option<&ValueExpr>,
    params: &BTreeMap<String, ValueExpr>,
    span: &Span,
) -> Result<ExecutionMode> {
    let s = req_string(v, "execution", params, span)?;
    match s.as_str() {
        "coordinator" => Ok(ExecutionMode::Coordinator),
        "delegated" => Ok(ExecutionMode::Delegated),
        _ => Err(span_err(
            "invalid-execution",
            "execution",
            format!("expected 'coordinator' or 'delegated', got '{s}'"),
            span,
        )),
    }
}

pub(crate) fn req_string(
    v: Option<&ValueExpr>,
    field: &str,
    params: &BTreeMap<String, ValueExpr>,
    span: &Span,
) -> Result<String> {
    opt_string(v, field, params, span)?
        .ok_or_else(|| span_err("missing-field", field, format!("missing required field '{field}'"), span))
}

pub(crate) fn opt_string(
    v: Option<&ValueExpr>,
    field: &str,
    params: &BTreeMap<String, ValueExpr>,
    span: &Span,
) -> Result<Option<String>> {
    let Some(raw) = v else {
        return Ok(None);
    };
    match subst_value(raw, params) {
        ValueExpr::String(s) => Ok(Some(s)),
        _ => Err(span_err("type-mismatch", field, format!("field '{field}' must be a string"), span)),
    }
}

pub(crate) fn req_ident_or_str(
    v: Option<&ValueExpr>,
    field: &str,
    params: &BTreeMap<String, ValueExpr>,
    span: &Span,
) -> Result<String> {
    let Some(raw) = v else {
        return Err(span_err("missing-field", field, format!("missing required field '{field}'"), span));
    };
    match subst_value(raw, params) {
        ValueExpr::Ident(s) | ValueExpr::String(s) => Ok(s),
        _ => Err(span_err("type-mismatch", field, format!("field '{field}' must be an identifier"), span)),
    }
}

pub(crate) fn opt_read_scope_from(
    v: Option<&ValueExpr>,
    params: &BTreeMap<String, ValueExpr>,
    span: &Span,
) -> Result<Option<String>> {
    let Some(raw) = v else { return Ok(None) };
    if let ValueExpr::Ident(path) = subst_value(raw, params)
        && let Some(key) = path.strip_prefix("upstream.outputs.")
        && !key.is_empty()
        && !key.contains('.')
    {
        return Ok(Some(key.to_string()));
    }
    Err(span_err("invalid-read-scope-source", "read_scope_from", "expected upstream.outputs.<key>", span))
}

pub(crate) fn opt_write_scope(
    v: Option<&ValueExpr>,
    params: &BTreeMap<String, ValueExpr>,
    span: &Span,
) -> Result<(Vec<String>, bool)> {
    let Some(raw) = v else {
        return Ok((Vec::new(), false));
    };
    let sub = subst_value(raw, params);
    if matches!(&sub, ValueExpr::Ident(id) if id == "request.scope") {
        return Ok((Vec::new(), true));
    }
    Ok((opt_string_list(Some(&sub), "write_scope", params, span)?, false))
}

pub(crate) fn opt_string_list(
    v: Option<&ValueExpr>,
    field: &str,
    params: &BTreeMap<String, ValueExpr>,
    span: &Span,
) -> Result<Vec<String>> {
    let Some(raw) = v else {
        return Ok(Vec::new());
    };
    let ValueExpr::List(items) = subst_value(raw, params) else {
        return Err(span_err("type-mismatch", field, format!("field '{field}' must be a string list"), span));
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let ValueExpr::String(s) = item else {
            return Err(span_err("type-mismatch", field, format!("field '{field}' elements must be strings"), span));
        };
        if field == "read_scope" || field == "write_scope" {
            check_safe_rel_path(field, &s)?;
        }
        out.push(s);
    }
    Ok(out)
}

pub(crate) fn opt_bool(
    v: Option<&ValueExpr>,
    field: &str,
    params: &BTreeMap<String, ValueExpr>,
    span: &Span,
) -> Result<Option<bool>> {
    let Some(raw) = v else {
        return Ok(None);
    };
    match subst_value(raw, params) {
        ValueExpr::Bool(b) => Ok(Some(b)),
        _ => Err(span_err("type-mismatch", field, format!("field '{field}' must be a bool"), span)),
    }
}

pub(crate) fn opt_u64(
    v: Option<&ValueExpr>,
    field: &str,
    params: &BTreeMap<String, ValueExpr>,
    span: &Span,
) -> Result<Option<u64>> {
    let Some(raw) = v else {
        return Ok(None);
    };
    match subst_value(raw, params) {
        ValueExpr::Int(i) if i >= 0 => Ok(Some(i as u64)),
        _ => Err(span_err("type-mismatch", field, format!("field '{field}' must be a non-negative integer"), span)),
    }
}

pub(crate) fn bind_template_args(
    tmpl: &TemplateDecl,
    u: &UseDecl,
    outer_params: &BTreeMap<String, ValueExpr>,
) -> Result<BTreeMap<String, ValueExpr>> {
    let declared: BTreeSet<&str> = tmpl.params.iter().map(|p| p.name.as_str()).collect();
    for key in u.args.keys() {
        if !declared.contains(key.as_str()) {
            return Err(span_err(
                "unknown-param",
                key,
                format!("unknown parameter '{key}' for template '{}'", tmpl.name),
                &u.span,
            ));
        }
    }
    let mut bound = BTreeMap::new();
    for p in &tmpl.params {
        let val = if let Some(provided) = u.args.get(&p.name) {
            subst_value_checked(provided, outer_params, &u.span)?
        } else if let Some(def) = &p.default {
            def.clone()
        } else {
            return Err(span_err(
                "missing-param",
                &p.name,
                format!("missing required parameter '{}'", p.name),
                &u.span,
            ));
        };
        bound.insert(p.name.clone(), val);
    }
    Ok(bound)
}

pub(crate) fn span_err(code: &str, field: &str, detail: impl Into<String>, span: &Span) -> WfError {
    let d = detail.into();
    WfError::validation(
        format!("TWL compile error at {span}: {d}"),
        vec![Issue::with_span(code, field, d, span.clone())],
    )
}
