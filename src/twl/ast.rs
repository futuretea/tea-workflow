use crate::errors::Span;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq)]
pub struct FileAst {
    pub imports: Vec<ImportDecl>,
    pub templates: Vec<TemplateDecl>,
    pub workflows: Vec<WorkflowDecl>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ImportDecl {
    pub path: String,
    pub alias: String,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TemplateParam {
    pub name: String,
    pub default: Option<ValueExpr>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TemplateDecl {
    pub name: String,
    pub params: Vec<TemplateParam>,
    pub body: ContainerBody,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WorkflowDecl {
    pub id: String,
    pub runs_dir: Option<String>,
    pub budget: Option<u64>,
    pub request: Option<RequestDecl>,
    pub body: ContainerBody,
    pub span: Span,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ContainerBody {
    pub entry: Option<EntryExpr>,
    pub nodes: Vec<NodeDecl>,
    pub fanouts: Vec<FanoutDecl>,
    pub uses: Vec<UseDecl>,
    pub exit_edges: Vec<UseExitEdge>,
    pub meta: BTreeMap<String, ValueExpr>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EntryExpr {
    pub targets: Vec<String>,
    pub span: Span,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RequestDecl {
    pub required: Vec<String>,
    pub defaults: BTreeMap<String, ValueExpr>,
    pub types: BTreeMap<String, FieldType>,
    pub meta: BTreeMap<String, ValueExpr>,
    pub span: Option<Span>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FieldType {
    String,
    Bool,
    Int,
    Float,
    Path,
    ListPath,
    List,
    Enum { values: Vec<String> },
}

#[derive(Debug, Clone, PartialEq)]
pub struct InputBindingDecl {
    pub key: String,
    pub value: ValueExpr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NodeDecl {
    pub id: String,
    pub execution: Option<ValueExpr>,
    pub skill: Option<ValueExpr>,
    pub goal: Option<ValueExpr>,
    pub inputs: Vec<InputBindingDecl>,
    pub outputs: Option<ValueExpr>,
    pub read_scope: Option<ValueExpr>,
    pub read_scope_from: Option<ValueExpr>,
    pub write_scope: Option<ValueExpr>,
    pub locks: Option<ValueExpr>,
    pub readonly: Option<ValueExpr>,
    pub distinct_from: Option<ValueExpr>,
    pub max_visits: Option<ValueExpr>,
    pub facts: BTreeMap<String, FieldType>,
    pub optional_facts: BTreeSet<String>,
    pub edges: Vec<EdgeDecl>,
    pub meta: BTreeMap<String, ValueExpr>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FanoutDecl {
    pub id: String,
    pub items: Option<Expr>,
    pub join: Option<ValueExpr>,
    pub execution: Option<ValueExpr>,
    pub skill: Option<ValueExpr>,
    pub goal: Option<ValueExpr>,
    pub inputs: Vec<InputBindingDecl>,
    pub outputs: Option<ValueExpr>,
    pub read_scope: Option<ValueExpr>,
    pub read_scope_from: Option<ValueExpr>,
    pub write_scope: Option<ValueExpr>,
    pub locks: Option<ValueExpr>,
    pub readonly: Option<ValueExpr>,
    pub distinct_from: Option<ValueExpr>,
    pub max_visits: Option<ValueExpr>,
    pub facts: BTreeMap<String, FieldType>,
    pub optional_facts: BTreeSet<String>,
    pub edges: Vec<EdgeDecl>,
    pub meta: BTreeMap<String, ValueExpr>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UseDecl {
    pub module_alias: Option<String>,
    pub template_name: String,
    pub alias: String,
    pub args: BTreeMap<String, ValueExpr>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UseExitEdge {
    pub use_alias: String,
    pub condition: Option<Expr>,
    pub target: EdgeTargetAst,
    pub cost: u64,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EdgeDecl {
    pub outcome: String,
    pub condition: Option<Expr>,
    pub target: EdgeTargetAst,
    pub cost: u64,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EdgeTargetAst {
    Ref(String),
    Exit,
    Pause,
    Finish,
    Block(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum ValueExpr {
    String(String),
    Int(i64),
    Float(f64),
    Bool(bool),
    Ident(String),
    List(Vec<ValueExpr>),
    Map(BTreeMap<String, ValueExpr>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Literal(ValueExpr),
    Path(String),
    Exists(String),
    Not(Box<Expr>),
    Binary { op: BinaryOp, left: Box<Expr>, right: Box<Expr> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BinaryOp {
    Or,
    And,
    Eq,
    Ne,
    Gt,
    Ge,
    Lt,
    Le,
    In,
}
