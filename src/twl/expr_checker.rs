use crate::errors::{Issue, Result, WfError};
use crate::ir::{CompiledWorkflow, EdgeTarget, ExprIr, validate_field_value};
use crate::twl::ast::{BinaryOp, FieldType};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq)]
enum ExprType {
    String,
    StringLit(String),
    Bool,
    Int,
    Float,
    Path,
    ListPath,
    List,
    ListLit(Vec<ExprType>),
    Enum(Vec<String>),
}

impl ExprType {
    fn from_field(ft: &FieldType) -> Self {
        match ft {
            FieldType::String => Self::String,
            FieldType::Bool => Self::Bool,
            FieldType::Int => Self::Int,
            FieldType::Float => Self::Float,
            FieldType::Path => Self::Path,
            FieldType::ListPath => Self::ListPath,
            FieldType::List => Self::List,
            FieldType::Enum { values } => Self::Enum(values.clone()),
        }
    }

    fn is_numeric(&self) -> bool {
        matches!(self, Self::Int | Self::Float)
    }

    fn is_string_like(&self) -> bool {
        matches!(self, Self::String | Self::StringLit(_) | Self::Path)
    }

    fn is_list_like(&self) -> bool {
        matches!(self, Self::List | Self::ListPath | Self::ListLit(_))
    }

    fn label(&self) -> String {
        match self {
            Self::String | Self::StringLit(_) => "string".into(),
            Self::Bool => "bool".into(),
            Self::Int => "int".into(),
            Self::Float => "float".into(),
            Self::Path => "path".into(),
            Self::ListPath => "list<path>".into(),
            Self::List | Self::ListLit(_) => "list".into(),
            Self::Enum(vals) => format!("enum({})", vals.join(", ")),
        }
    }
}

pub(crate) fn check_request_defaults(wf: &CompiledWorkflow) -> Result<()> {
    for (k, val) in &wf.request.defaults {
        let Some(ty) = wf.request.types.get(k) else {
            return Err(expr_err(
                "undeclared-request-default",
                &format!("request.defaults.{k}"),
                format!("request default '{k}' must be declared in request.types"),
            ));
        };
        validate_field_value(&format!("request.defaults.{k}"), ty, val, None)?;
    }
    Ok(())
}

pub(crate) fn check_condition_expr(
    wf: &CompiledWorkflow,
    owner_id: &str,
    current_facts: &BTreeMap<String, FieldType>,
    expr: &ExprIr,
) -> Result<()> {
    let ty = infer_expr(wf, owner_id, current_facts, expr)?;
    if ty != ExprType::Bool {
        return Err(expr_err(
            "expr-type-mismatch",
            owner_id,
            format!("condition on '{owner_id}' must evaluate to bool, got {}", ty.label()),
        ));
    }
    Ok(())
}

pub(crate) fn check_fanout_items_expr(wf: &CompiledWorkflow, fanout_id: &str, expr: &ExprIr) -> Result<()> {
    let activators: Vec<&crate::ir::NodeSpec> = wf
        .nodes
        .values()
        .filter(|n| n.edges.iter().any(|e| matches!(&e.target, EdgeTarget::Fanout { fanout_id: f } if f == fanout_id)))
        .collect();
    if activators.is_empty() {
        let empty = BTreeMap::new();
        let ty = infer_expr(wf, fanout_id, &empty, expr)?;
        return ensure_list_items(fanout_id, &ty);
    }
    for src in activators {
        let ty = infer_expr(wf, &src.id, &src.facts, expr)?;
        ensure_list_items(fanout_id, &ty)?;
    }
    Ok(())
}

fn ensure_list_items(fanout_id: &str, ty: &ExprType) -> Result<()> {
    if !matches!(ty, ExprType::List) {
        return Err(expr_err(
            "expr-type-mismatch",
            fanout_id,
            format!("fanout '{fanout_id}' items expression must evaluate to list, got {}", ty.label()),
        ));
    }
    Ok(())
}

fn infer_expr(
    wf: &CompiledWorkflow,
    owner_id: &str,
    current_facts: &BTreeMap<String, FieldType>,
    expr: &ExprIr,
) -> Result<ExprType> {
    match expr {
        ExprIr::Literal { value } => infer_literal(owner_id, value),
        ExprIr::Path { path } => resolve_path_type(wf, owner_id, current_facts, path),
        ExprIr::Exists { path } => {
            resolve_path_type(wf, owner_id, current_facts, path)?;
            Ok(ExprType::Bool)
        }
        ExprIr::Not { expr } => {
            let inner = infer_expr(wf, owner_id, current_facts, expr)?;
            if inner != ExprType::Bool {
                return Err(expr_err(
                    "expr-type-mismatch",
                    owner_id,
                    format!("operator '!' requires bool operand, got {}", inner.label()),
                ));
            }
            Ok(ExprType::Bool)
        }
        ExprIr::Binary { op, left, right } => {
            let lt = infer_expr(wf, owner_id, current_facts, left)?;
            let rt = infer_expr(wf, owner_id, current_facts, right)?;
            check_binary(owner_id, *op, &lt, &rt)?;
            Ok(ExprType::Bool)
        }
    }
}

fn infer_literal(owner_id: &str, value: &Value) -> Result<ExprType> {
    match value {
        Value::Bool(_) => Ok(ExprType::Bool),
        Value::String(s) => Ok(ExprType::StringLit(s.clone())),
        Value::Number(n) => {
            if n.is_i64() || n.is_u64() {
                Ok(ExprType::Int)
            } else {
                Ok(ExprType::Float)
            }
        }
        Value::Array(items) => {
            let mut types = Vec::with_capacity(items.len());
            for item in items {
                types.push(infer_literal(owner_id, item)?);
            }
            Ok(ExprType::ListLit(types))
        }
        Value::Null | Value::Object(_) => Err(expr_err(
            "expr-type-mismatch",
            owner_id,
            "unsupported null or object literal in expression".to_string(),
        )),
    }
}

fn resolve_path_type(
    wf: &CompiledWorkflow,
    owner_id: &str,
    current_facts: &BTreeMap<String, FieldType>,
    path: &str,
) -> Result<ExprType> {
    if path == "budget.used" || path == "budget.limit" {
        return Ok(ExprType::Int);
    }
    if let Some(key) = path.strip_prefix("request.") {
        return lookup_declared_field(path, key, &wf.request.types, "request.types");
    }
    if let Some(key) = path.strip_prefix("facts.") {
        return lookup_declared_field(path, key, current_facts, &format!("node '{owner_id}' facts"));
    }
    if let Some(rest) = path.strip_prefix("node.") {
        if let Some(id) = rest.strip_suffix(".visits")
            && wf.nodes.contains_key(id)
        {
            return Ok(ExprType::Int);
        }
        if let Some((id, key)) = rest.rsplit_once(".facts.")
            && let Some(target) = wf.nodes.get(id)
        {
            return lookup_declared_field(path, key, &target.facts, &format!("node '{id}' facts"));
        }
    }
    Err(expr_err("invalid-expr-path", path, format!("invalid or unresolved expression path '{path}'")))
}

fn lookup_declared_field(
    full_path: &str,
    key: &str,
    schema: &BTreeMap<String, FieldType>,
    scope_label: &str,
) -> Result<ExprType> {
    if key.is_empty() || key.contains('.') {
        return Err(expr_err(
            "invalid-expr-path",
            full_path,
            format!("invalid nested or empty field path '{full_path}'"),
        ));
    }
    schema.get(key).map(ExprType::from_field).ok_or_else(|| {
        expr_err(
            "undeclared-expr-path",
            full_path,
            format!("undeclared field '{key}' in {scope_label} ('{full_path}')"),
        )
    })
}

fn check_binary(owner_id: &str, op: BinaryOp, lt: &ExprType, rt: &ExprType) -> Result<()> {
    match op {
        BinaryOp::And | BinaryOp::Or => {
            if *lt != ExprType::Bool || *rt != ExprType::Bool {
                return Err(expr_err(
                    "expr-type-mismatch",
                    owner_id,
                    format!("logical operator requires bool operands, got {} and {}", lt.label(), rt.label()),
                ));
            }
            Ok(())
        }
        BinaryOp::Gt | BinaryOp::Ge | BinaryOp::Lt | BinaryOp::Le => {
            if !lt.is_numeric() || !rt.is_numeric() {
                return Err(expr_err(
                    "expr-type-mismatch",
                    owner_id,
                    format!("ordering comparison requires numeric operands, got {} and {}", lt.label(), rt.label()),
                ));
            }
            Ok(())
        }
        BinaryOp::Eq | BinaryOp::Ne => check_eq_compatible(owner_id, lt, rt),
        BinaryOp::In => check_in_compatible(owner_id, lt, rt),
    }
}

fn check_eq_compatible(owner_id: &str, lt: &ExprType, rt: &ExprType) -> Result<()> {
    match (lt, rt) {
        (ExprType::Bool, ExprType::Bool) => Ok(()),
        (l, r) if l.is_numeric() && r.is_numeric() => Ok(()),
        (l, r) if l.is_string_like() && r.is_string_like() => Ok(()),
        (ExprType::ListPath, ExprType::ListLit(elems)) | (ExprType::ListLit(elems), ExprType::ListPath) => {
            check_list_elems_compatible(owner_id, &ExprType::Path, elems)
        }
        (l, r) if l.is_list_like() && r.is_list_like() => Ok(()),
        (ExprType::Enum(vals), other) | (other, ExprType::Enum(vals)) => check_enum_eq(owner_id, vals, other),
        _ => Err(expr_err(
            "expr-type-mismatch",
            owner_id,
            format!("incompatible types in equality comparison: {} vs {}", lt.label(), rt.label()),
        )),
    }
}

fn check_list_elems_compatible(owner_id: &str, expected: &ExprType, elems: &[ExprType]) -> Result<()> {
    for elem in elems {
        check_eq_compatible(owner_id, expected, elem)?;
    }
    Ok(())
}

fn check_enum_eq(owner_id: &str, allowed: &[String], other: &ExprType) -> Result<()> {
    match other {
        ExprType::StringLit(lit) if allowed.iter().any(|v| v == lit) => Ok(()),
        ExprType::StringLit(lit) => Err(expr_err(
            "invalid-enum-value",
            owner_id,
            format!("literal '{lit}' is not in declared enum({allowed:?})"),
        )),
        ExprType::Enum(b) if allowed.iter().any(|v| b.contains(v)) => Ok(()),
        ExprType::Enum(b) => {
            Err(expr_err("invalid-enum-value", owner_id, format!("disjoint enums in comparison: {allowed:?} vs {b:?}")))
        }
        t if t.is_string_like() => Ok(()),
        t => Err(expr_err(
            "expr-type-mismatch",
            owner_id,
            format!("incompatible types in equality comparison: enum({}) vs {}", allowed.join(", "), t.label()),
        )),
    }
}

fn check_in_compatible(owner_id: &str, lt: &ExprType, rt: &ExprType) -> Result<()> {
    match rt {
        ExprType::ListLit(elems) => check_list_elems_compatible(owner_id, lt, elems),
        ExprType::ListPath => check_eq_compatible(owner_id, lt, &ExprType::Path),
        ExprType::List => Ok(()),
        _ => Err(expr_err(
            "expr-type-mismatch",
            owner_id,
            format!("right-hand side of 'in' must be a list, got {}", rt.label()),
        )),
    }
}

fn expr_err(code: &str, field: &str, detail: String) -> WfError {
    WfError::validation(format!("TWL compile error: {detail}"), vec![Issue::new(code, field, detail)])
}
