use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Span {
    pub file: String,
    pub line: usize,
    pub col: usize,
}

impl Span {
    pub fn new(file: impl Into<String>, line: usize, col: usize) -> Self {
        Self { file: file.into(), line, col }
    }
}

impl std::fmt::Display for Span {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}:{}", self.file, self.line, self.col)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Issue {
    pub code: String,
    pub field: String,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<Span>,
}

impl Issue {
    pub fn new(code: impl Into<String>, field: impl Into<String>, detail: impl Into<String>) -> Self {
        Self { code: code.into(), field: field.into(), detail: detail.into(), span: None }
    }

    pub fn with_span(code: impl Into<String>, field: impl Into<String>, detail: impl Into<String>, span: Span) -> Self {
        Self { code: code.into(), field: field.into(), detail: detail.into(), span: Some(span) }
    }
}

#[derive(Debug, Error)]
#[error("{message}")]
pub struct WfError {
    pub message: String,
    pub exit_code: i32,
    pub issues: Vec<Issue>,
    pub extra_payload: Option<Box<Value>>,
}

impl WfError {
    pub fn msg(message: impl Into<String>) -> Self {
        Self { message: message.into(), exit_code: 1, issues: Vec::new(), extra_payload: None }
    }

    pub fn with_code(message: impl Into<String>, exit_code: i32) -> Self {
        Self { message: message.into(), exit_code, issues: Vec::new(), extra_payload: None }
    }

    pub fn validation(message: impl Into<String>, issues: Vec<Issue>) -> Self {
        Self { message: message.into(), exit_code: 1, issues, extra_payload: None }
    }

    pub fn with_payload(mut self, payload: Value) -> Self {
        self.extra_payload = Some(Box::new(payload));
        self
    }

    pub fn format(&self, as_json: bool) -> String {
        if let Some(payload) = &self.extra_payload
            && as_json
        {
            return format!("{}\n", serde_json::to_string(payload.as_ref()).unwrap_or_default());
        }
        if as_json {
            let mut obj = serde_json::Map::new();
            obj.insert("error".into(), json!(self.message));
            if !self.issues.is_empty() {
                obj.insert("issues".into(), json!(self.issues));
            }
            return format!("{}\n", serde_json::to_string(&Value::Object(obj)).unwrap_or_default());
        }
        if self.issues.is_empty() {
            return format!("{}\n", self.message);
        }
        let mut out = format!("{}\n", self.message);
        for i in &self.issues {
            if let Some(span) = &i.span {
                out.push_str(&format!("  - [{}] {} ({span}): {}\n", i.code, i.field, i.detail));
            } else {
                out.push_str(&format!("  - [{}] {}: {}\n", i.code, i.field, i.detail));
            }
        }
        out
    }
}

pub type Result<T> = std::result::Result<T, WfError>;
