use crate::evidence::EvidenceSnapshot;
use crate::ir::{CompiledWorkflow, ExecutionMode, NodeSpec};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Active,
    Completed,
    Blocked,
    Stopped,
}

impl RunStatus {
    pub fn is_terminal(self) -> bool {
        !matches!(self, Self::Active)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NodeStatus {
    Pending,
    Ready,
    Running,
    WaitingDecision,
    Done,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AttemptStatus {
    Prepared,
    Bound,
    Succeeded,
    Invalidated,
    Interrupted,
    NotDispatched,
    Failed,
}

impl AttemptStatus {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Prepared | Self::Bound)
    }

    pub fn is_completed_replayable(self) -> bool {
        matches!(self, Self::Succeeded | Self::Invalidated | Self::Failed)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DecisionStatus {
    Pending,
    Answered,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BudgetState {
    pub used: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExecutionIdentity {
    pub body: String,
    pub mode: ExecutionMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invocation_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RunRequest {
    pub owner: String,
    pub scope: Vec<String>,
    #[serde(default)]
    pub params: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScopeAmendment {
    pub id: String,
    pub added_scope: Vec<String>,
    pub source_ref: String,
    pub source_sha256: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Decision {
    pub id: String,
    pub node_id: String,
    pub attempt_id: String,
    pub status: DecisionStatus,
    pub prompt: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<Value>,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Attempt {
    pub id: String,
    pub node_id: String,
    pub status: AttemptStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution: Option<ExecutionIdentity>,
    pub input_snapshot: EvidenceSnapshot,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_snapshot: Option<EvidenceSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invalidation_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub outputs: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub facts: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_answer: Option<Value>,
    pub started_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NodeInstance {
    pub id: String,
    pub spec: NodeSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_manifest: Option<crate::evidence::ArtifactEntry>,
    pub status: NodeStatus,
    pub visit_count: u64,
    pub round: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub join_group_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub executors: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prior_executors: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub outputs: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub facts: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attempts: Vec<Attempt>,
}

impl NodeInstance {
    pub fn active_attempt(&self) -> Option<&Attempt> {
        self.attempts.iter().rev().find(|a| a.status.is_active())
    }

    pub fn active_attempt_mut(&mut self) -> Option<&mut Attempt> {
        self.attempts.iter_mut().rev().find(|a| a.status.is_active())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RunState {
    pub schema_version: String,
    pub workflow_id: String,
    pub run_id: String,
    pub run_ref: String,
    pub repo_root: String,
    pub runs_dir: String,
    pub status: RunStatus,
    pub revision: u64,
    pub finish_reached: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason_sha256: Option<String>,
    pub budget: BudgetState,
    pub request: RunRequest,
    pub workflow: CompiledWorkflow,
    pub nodes: BTreeMap<String, NodeInstance>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub decisions: BTreeMap<String, Decision>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub amendments: Vec<ScopeAmendment>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fanout_rounds: BTreeMap<String, u64>,
    pub created_at: String,
    pub updated_at: String,
}

impl RunState {
    pub fn run_dir_rel(&self) -> String {
        format!("{}/{}/{}", self.runs_dir, self.workflow_id, self.run_id)
    }

    pub fn has_active_attempt(&self) -> bool {
        self.nodes.values().any(|n| n.active_attempt().is_some())
    }

    pub fn has_ready_node(&self) -> bool {
        self.nodes.values().any(|n| n.status == NodeStatus::Ready)
    }

    pub fn has_pending_decision(&self) -> bool {
        self.decisions.values().any(|d| d.status == DecisionStatus::Pending)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CompletePayload {
    pub outcome: String,
    #[serde(default)]
    pub outputs: BTreeMap<String, String>,
    #[serde(default)]
    pub facts: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_prompt: Option<Value>,
}

pub fn now_iso() -> String {
    Utc::now().to_rfc3339()
}
