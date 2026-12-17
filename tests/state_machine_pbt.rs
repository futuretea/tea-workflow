use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use tea_workflow::engine::{
    amend_scope, answer_decision, begin_node, bind_attempt, complete_attempt, finish_run, init_run, recover_attempt,
    stop_run,
};
use tea_workflow::ir::{DistinctFromExpr, ExecutionMode};
use tea_workflow::paths::scopes_overlap;
use tea_workflow::state::{
    AttemptStatus, CompletePayload, DecisionStatus, ExecutionIdentity, NodeStatus, RunRequest, RunState, RunStatus,
};
use tea_workflow::twl::compile_file;
use tempfile::TempDir;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0
    }
    fn usize(&mut self, bound: usize) -> usize {
        (self.next() as usize) % bound
    }
}

fn check_all_invariants(prev: &RunState, curr: &RunState, succeeded: bool, was_replay: bool) {
    // I1: failed operations produce zero state mutation
    if !succeeded {
        assert_eq!(prev, curr, "I1 violated: rejected transition mutated RunState");
        return;
    }
    // I2: revision monotonicity vs idempotent replay
    if was_replay {
        assert_eq!(prev.revision, curr.revision, "I2 violated: replay changed revision");
    } else {
        assert!(curr.revision == prev.revision || curr.revision == prev.revision + 1, "I2 violated");
    }
    // I3: terminal immutability
    if prev.status.is_terminal() {
        assert_eq!(prev.status, curr.status, "I3 violated: terminal run status changed");
        assert_eq!(prev.revision, curr.revision, "I3 violated: terminal run revision changed");
    }
    // I4: at most 1 active attempt per node, no write/write or write/read or lock overlap across active attempts
    let mut active_nodes = Vec::new();
    for node in curr.nodes.values() {
        let active_count = node.attempts.iter().filter(|a| a.status.is_active()).count();
        assert!(active_count <= 1, "I4 violated: >1 active attempt on {}", node.id);
        if active_count == 1 {
            assert_eq!(node.status, NodeStatus::Running, "I4 violated: active attempt but node not Running");
            active_nodes.push(node);
        }
        // I6: bounded visits
        assert!(node.visit_count <= node.spec.max_visits, "I6 violated on {}", node.id);
    }
    for i in 0..active_nodes.len() {
        for j in (i + 1)..active_nodes.len() {
            let a = active_nodes[i];
            let b = active_nodes[j];
            let conflict =
                a.spec.write_scope.iter().any(|aw| {
                    b.spec.write_scope.iter().any(|bw| scopes_overlap(aw, bw))
                        || b.spec.read_scope.iter().any(|br| scopes_overlap(aw, br))
                }) || a.spec.read_scope.iter().any(|ar| b.spec.write_scope.iter().any(|bw| scopes_overlap(ar, bw)));
            assert!(!conflict, "I4 violated: overlapping active scopes {} vs {}", a.id, b.id);
            let a_locks: BTreeSet<&str> = a.spec.locks.iter().map(String::as_str).collect();
            assert!(!b.spec.locks.iter().any(|l| a_locks.contains(l.as_str())), "I4 violated: shared active lock");
        }
    }
    // I5: distinct_from identity isolation holds for every non-NotDispatched attempt
    for node in curr.nodes.values() {
        for att in &node.attempts {
            if att.status == AttemptStatus::NotDispatched {
                continue;
            }
            let Some(exec) = &att.execution else {
                continue;
            };
            for expr in &node.spec.distinct_from {
                match expr {
                    DistinctFromExpr::RunOwner => {
                        assert_ne!(exec.body, curr.request.owner, "I5 violated: run.owner reused on {}", node.id);
                    }
                    DistinctFromExpr::NodeExecutors { node_id } => {
                        if let Some(other) = curr.nodes.get(node_id) {
                            for oa in &other.attempts {
                                if oa.status != AttemptStatus::NotDispatched && oa.id != att.id {
                                    assert_ne!(
                                        oa.execution.as_ref().map(|e| e.body.as_str()),
                                        Some(exec.body.as_str()),
                                        "I5 violated: node.{node_id}.executors reused on {}",
                                        node.id
                                    );
                                }
                            }
                        }
                    }
                    DistinctFromExpr::FanoutExecutors { fanout_id } => {
                        for other in
                            curr.nodes.values().filter(|n| n.join_group_id.as_deref() == Some(fanout_id.as_str()))
                        {
                            for oa in &other.attempts {
                                if oa.status != AttemptStatus::NotDispatched && oa.id != att.id {
                                    assert_ne!(
                                        oa.execution.as_ref().map(|e| e.body.as_str()),
                                        Some(exec.body.as_str()),
                                        "I5 violated: fanout.{fanout_id}.executors reused on {}",
                                        node.id
                                    );
                                }
                            }
                        }
                    }
                    DistinctFromExpr::SelfPriorExecutors => {
                        for prior in node.attempts.iter().take_while(|a| a.id != att.id) {
                            if prior.status == AttemptStatus::Succeeded && prior.outcome.as_deref() == Some("ok") {
                                assert_ne!(
                                    prior.execution.as_ref().map(|e| e.body.as_str()),
                                    Some(exec.body.as_str()),
                                    "I5 violated: self.prior_executors reused on {}",
                                    node.id
                                );
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    // I7: fanout serial round monotonicity & isolation (no unfinished child from an earlier round)
    for (fid, &prev_round) in &prev.fanout_rounds {
        let curr_round = curr.fanout_rounds.get(fid).copied().unwrap_or(0);
        assert!(curr_round >= prev_round, "I7 violated: fanout '{fid}' round decreased");
    }
    for (fid, &curr_round) in &curr.fanout_rounds {
        for child in curr.nodes.values().filter(|n| n.join_group_id.as_deref() == Some(fid.as_str())) {
            if child.round < curr_round {
                assert!(
                    !matches!(child.status, NodeStatus::Ready | NodeStatus::Running | NodeStatus::WaitingDecision),
                    "I7 violated: prior round child '{}' still unfinished in round {}",
                    child.id,
                    curr_round
                );
            }
        }
    }
    // I6: budget bound
    if let Some(limit) = curr.budget.limit {
        assert!(curr.budget.used <= limit, "I6 violated: budget {} > {}", curr.budget.used, limit);
    }
    // I8: waiting_decision <-> pending Decision 1:1 & completed guard
    let waiting_nodes: BTreeSet<&str> =
        curr.nodes.values().filter(|n| n.status == NodeStatus::WaitingDecision).map(|n| n.id.as_str()).collect();
    let pending_dec_nodes: BTreeSet<&str> =
        curr.decisions.values().filter(|d| d.status == DecisionStatus::Pending).map(|d| d.node_id.as_str()).collect();
    assert_eq!(waiting_nodes, pending_dec_nodes, "I8 violated: waiting_decision != pending decisions");
    if curr.status == RunStatus::Completed {
        assert!(
            curr.finish_reached && !curr.has_active_attempt() && !curr.has_ready_node() && !curr.has_pending_decision(),
            "I8 violated on completed"
        );
    }
}

#[test]
fn deterministic_seed_exploration_verifies_i1_through_i8_on_real_engine() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("docs")).unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("docs/a.md"), "v1").unwrap();
    fs::write(root.join("stop.md"), "stop").unwrap();
    fs::write(root.join("amend.md"), "amend").unwrap();
    fs::write(
        root.join("pbt.twl"),
        r#"
workflow "pbt" {
  budget = 4
  entry  = [a, b]
  node a {
    execution   = "coordinator"
    skill       = "sa"
    write_scope = ["docs"]
    max_visits  = 2
    facts { items: list }
    on "ok"             -> workers
    on "needs_decision" -> pause
    on "failed"         -> block("a_failed")
  }
  fanout workers {
    items         = facts.items
    join          = rev
    execution     = "delegated"
    skill         = "sw"
    read_scope    = ["docs"]
    readonly      = true
    distinct_from = [run.owner, node.a.executors, fanout.workers.executors]
    max_visits    = 2
  }
  node rev {
    execution     = "delegated"
    skill         = "sr"
    read_scope    = ["docs"]
    readonly      = true
    distinct_from = [run.owner, node.a.executors, self.prior_executors]
    max_visits    = 2
    facts { verdict: enum("pass", "fail") }
    on "ok" when facts.verdict == "pass" -> finish
    on "ok" -> a cost 1
  }
  node b {
    execution   = "delegated"
    skill       = "sb"
    write_scope = ["src"]
    locks       = ["l1"]
    max_visits  = 2
    on "ok" -> finish
    on "failed" -> block("b_failed")
  }
}
"#,
    )
    .unwrap();

    let wf = compile_file(root, &root.join("pbt.twl")).unwrap();
    let agents = ["coord", "agent-1", "agent-2", "agent-3", "agent-4", "agent-5"];
    let mut total_transitions = 0usize;
    let mut completed_runs = 0usize;
    let mut blocked_runs = 0usize;
    let mut fanout_reentered_runs = 0usize;
    let mut batch_drift_blocks = 0usize;

    for seed in 1u64..=300 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        fs::write(root.join("docs/a.md"), format!("v-{seed}")).unwrap();
        let req =
            RunRequest { owner: "coord".into(), scope: vec!["docs".into(), "src".into()], params: BTreeMap::new() };
        let mut state = init_run(root, wf.clone(), &format!("s{seed}"), req).unwrap();
        let mut last_complete: Option<(String, CompletePayload, Option<ExecutionIdentity>, u64)> = None;

        for _step in 0..60 {
            let prev = state.clone();
            let rev = if rng.usize(12) == 0 { state.revision.saturating_sub(1) } else { state.revision };
            let action = rng.usize(10);
            let mut was_replay = false;
            let res = match action {
                0 | 1 => {
                    let ready: Vec<String> =
                        state.nodes.values().filter(|n| n.status == NodeStatus::Ready).map(|n| n.id.clone()).collect();
                    let ids: Vec<String> = if !ready.is_empty() && rng.usize(4) != 0 {
                        ready
                    } else {
                        state.nodes.keys().cloned().collect()
                    };
                    let nid = &ids[rng.usize(ids.len())];
                    begin_node(&mut state, nid, rev, root)
                }
                2 => {
                    let active: Vec<String> = state
                        .nodes
                        .values()
                        .flat_map(|n| n.attempts.iter().filter(|a| a.status.is_active()).map(|a| a.id.clone()))
                        .collect();
                    let atts: Vec<String> = if !active.is_empty() && rng.usize(4) != 0 {
                        active
                    } else {
                        state.nodes.values().flat_map(|n| n.attempts.iter().map(|a| a.id.clone())).collect()
                    };
                    if atts.is_empty() {
                        continue;
                    }
                    let aid = &atts[rng.usize(atts.len())];
                    let body = agents[rng.usize(agents.len())];
                    bind_attempt(
                        &mut state,
                        aid,
                        ExecutionIdentity {
                            body: body.into(),
                            mode: ExecutionMode::Delegated,
                            provider: None,
                            model: None,
                            invocation_ref: None,
                            source: None,
                        },
                        rev,
                    )
                }
                3..=5 => {
                    let active: Vec<String> = state
                        .nodes
                        .values()
                        .flat_map(|n| n.attempts.iter().filter(|a| a.status.is_active()).map(|a| a.id.clone()))
                        .collect();
                    let atts: Vec<String> = if !active.is_empty() && rng.usize(4) != 0 {
                        active
                    } else {
                        state.nodes.values().flat_map(|n| n.attempts.iter().map(|a| a.id.clone())).collect()
                    };
                    if atts.is_empty() {
                        continue;
                    }
                    let aid = atts[rng.usize(atts.len())].clone();
                    let out_kind = rng.usize(8);
                    let default_items = json!([{"id":"x"},{"id":"y"}]);
                    let (outcome, facts, prompt) = match out_kind {
                        0..=3 => (
                            "ok",
                            BTreeMap::from([("verdict".into(), json!("pass")), ("items".into(), default_items)]),
                            None,
                        ),
                        4 | 5 => (
                            "ok",
                            BTreeMap::from([("verdict".into(), json!("fail")), ("items".into(), default_items)]),
                            None,
                        ),
                        6 => ("needs_decision", BTreeMap::new(), Some(json!({"q":"ok?"}))),
                        _ => ("failed", BTreeMap::new(), None),
                    };
                    if rng.usize(16) == 0 {
                        fs::write(root.join("docs/a.md"), format!("drift-{seed}-{total_transitions}")).unwrap();
                    }
                    let payload = CompletePayload {
                        outcome: outcome.into(),
                        outputs: BTreeMap::new(),
                        facts,
                        decision_prompt: prompt,
                    };
                    let exec_opt = if rng.usize(2) == 0 {
                        Some(ExecutionIdentity {
                            body: agents[rng.usize(agents.len())].into(),
                            mode: ExecutionMode::Delegated,
                            provider: None,
                            model: None,
                            invocation_ref: None,
                            source: None,
                        })
                    } else {
                        None
                    };
                    let r = complete_attempt(&mut state, &aid, payload.clone(), exec_opt.clone(), rev, root);
                    if let Ok(ref v) = r {
                        was_replay = v["idempotent_replay"].as_bool().unwrap_or(false);
                        if !was_replay {
                            last_complete = Some((aid, payload, exec_opt, rev));
                        }
                    }
                    r
                }
                6 => {
                    let Some((aid, payload, exec_opt, base_rev)) = last_complete.clone() else {
                        continue;
                    };
                    let r = complete_attempt(&mut state, &aid, payload, exec_opt, base_rev, root);
                    if let Ok(ref v) = r {
                        was_replay = v["idempotent_replay"].as_bool().unwrap_or(false);
                    }
                    r
                }
                7 => {
                    let atts: Vec<String> = state
                        .nodes
                        .values()
                        .flat_map(|n| n.attempts.iter().filter(|a| a.status.is_active()).map(|a| a.id.clone()))
                        .collect();
                    if atts.is_empty() {
                        continue;
                    }
                    let aid = &atts[rng.usize(atts.len())];
                    let reason = if rng.usize(2) == 0 { "not_dispatched" } else { "interrupted" };
                    recover_attempt(&mut state, aid, reason, rev)
                }
                8 => {
                    let decs: Vec<String> = state.decisions.keys().cloned().collect();
                    if !decs.is_empty() {
                        let did = &decs[rng.usize(decs.len())];
                        answer_decision(&mut state, did, json!({"ok":true}), rev)
                    } else {
                        amend_scope(&mut state, &["docs".into()], "amend.md", rev, root)
                    }
                }
                _ => {
                    if rng.usize(10) == 0 {
                        stop_run(&mut state, "stop.md", rev, root)
                    } else {
                        finish_run(&mut state, rev)
                    }
                }
            };
            total_transitions += 1;
            check_all_invariants(&prev, &state, res.is_ok(), was_replay);
        }
        if state.fanout_rounds.get("workers").copied().unwrap_or(0) >= 2 {
            fanout_reentered_runs += 1;
        }
        if state.block_reason.as_deref() == Some("batch_input_drift") {
            batch_drift_blocks += 1;
        }
        match state.status {
            RunStatus::Completed => completed_runs += 1,
            RunStatus::Blocked => blocked_runs += 1,
            _ => {}
        }
    }
    assert!(total_transitions >= 4000, "expected >= 4000 transitions, got {total_transitions}");
    assert!(
        completed_runs > 0 && blocked_runs > 0 && fanout_reentered_runs > 0 && batch_drift_blocks > 0,
        "expected completed ({completed_runs}), blocked ({blocked_runs}), fanout_reentered ({fanout_reentered_runs}), and batch_drift ({batch_drift_blocks}) > 0"
    );
    let _ = Path::new(".");
    let _ = AttemptStatus::Invalidated;
}
