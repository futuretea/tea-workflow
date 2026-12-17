use serde_json::json;
use std::fs;
use std::path::Path;
use tea_workflow::commands::{
    cmd_amend, cmd_answer, cmd_begin, cmd_bind, cmd_complete, cmd_finish, cmd_init, cmd_recover, cmd_status, cmd_stop,
};
use tempfile::TempDir;

fn write(root: &Path, rel: &str, content: &str) {
    let p = root.join(rel);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(p, content).unwrap();
}

#[test]
fn test_i1_error_atomicity_and_pre_commit_crash() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    write(
        root,
        "wf.twl",
        r#"
workflow "i1" {
  entry = a
  node a {
    execution = "coordinator"
    skill     = "s"
    outputs   = ["out"]
    on "ok" -> finish
  }
}
"#,
    );
    let req = json!({"owner":"coord","scope":["docs"],"params":{}}).to_string();
    let init = cmd_init(root, &root.join("wf.twl"), "r1", &req, false).expect("init");
    let run_file = root.join(init["run_ref"].as_str().unwrap());
    let b = cmd_begin(&run_file, "a", 1).expect("begin");
    let att = b["attempt"]["id"].as_str().unwrap().to_string();

    // Simulate stale .tmp leftover before a rejected command
    let tmp_leftover = run_file.with_file_name("run.json.crash.tmp");
    fs::write(&tmp_leftover, b"partial-crash").unwrap();
    let before = fs::read_to_string(&run_file).unwrap();

    // Missing required output -> must fail with zero mutation
    let err =
        cmd_complete(&run_file, &att, &json!({"outcome":"ok","outputs":{},"facts":{}}).to_string(), None, 2, false)
            .expect_err("missing output must fail");
    assert_eq!(err.exit_code, 1);
    assert_eq!(fs::read_to_string(&run_file).unwrap(), before);
}

#[test]
fn test_i2_revision_monotonicity_and_idempotent_replay() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    write(
        root,
        "wf.twl",
        r#"
workflow "i2" {
  entry = a
  node a {
    execution = "coordinator"
    skill     = "s"
    on "ok" -> block("halted")
  }
}
"#,
    );
    let req = json!({"owner":"coord","scope":["docs"],"params":{}}).to_string();
    let init = cmd_init(root, &root.join("wf.twl"), "r1", &req, false).expect("init");
    let run_file = root.join(init["run_ref"].as_str().unwrap());
    let b = cmd_begin(&run_file, "a", 1).expect("begin");
    let att = b["attempt"]["id"].as_str().unwrap().to_string();

    // Stale revision rejected
    let payload = json!({"outcome":"ok","outputs":{},"facts":{}}).to_string();
    assert!(cmd_complete(&run_file, &att, &payload, None, 1, false).is_err());

    // Valid complete moves Run to terminal blocked (rev = 3)
    let c1 = cmd_complete(&run_file, &att, &payload, None, 2, false).expect("complete -> blocked");
    assert_eq!(c1["status"], "blocked");
    assert_eq!(c1["revision"], 3);

    // Exact idempotent replay at base_revision=2 succeeds even though Run is terminal (rev unchanged = 3)
    let replay = cmd_complete(&run_file, &att, &payload, None, 2, false).expect("exact idempotent replay must succeed");
    assert_eq!(replay["revision"], 3);
    assert_eq!(replay["idempotent_replay"], true);

    // Conflicting payload at base_revision=2 must be rejected (exit 1)
    let tampered = json!({"outcome":"ok","outputs":{},"facts":{"extra":1}}).to_string();
    let err = cmd_complete(&run_file, &att, &tampered, None, 2, false).expect_err("conflicting replay must fail");
    assert_eq!(err.exit_code, 1);
    assert_eq!(cmd_status(&run_file).unwrap()["revision"], 3);
}

#[test]
fn test_i3_terminal_immutability() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    write(root, "stop.md", "manual stop");
    write(
        root,
        "wf.twl",
        r#"
workflow "i3" {
  entry = a
  node a { execution = "coordinator" skill = "s" on "ok" -> finish }
}
"#,
    );
    let req = json!({"owner":"coord","scope":["docs"],"params":{}}).to_string();
    let init = cmd_init(root, &root.join("wf.twl"), "r1", &req, false).expect("init");
    let run_file = root.join(init["run_ref"].as_str().unwrap());
    cmd_stop(&run_file, "stop.md", 1).expect("stop");
    let before = fs::read_to_string(&run_file).unwrap();

    // All non-idempotent mutating commands on terminal Run return exit_code 3 with zero mutation
    assert_eq!(cmd_begin(&run_file, "a", 2).unwrap_err().exit_code, 3);
    assert_eq!(cmd_amend(&run_file, &["src".into()], "stop.md", 2).unwrap_err().exit_code, 3);
    assert_eq!(cmd_stop(&run_file, "stop.md", 2).unwrap_err().exit_code, 3);
    assert_eq!(cmd_finish(&run_file, 2).unwrap_err().exit_code, 3);
    assert_eq!(fs::read_to_string(&run_file).unwrap(), before);
}

#[test]
fn test_i4_scope_and_lock_exclusion() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    write(root, "src/lib.rs", "pub fn f() {}");
    write(root, "docs/a.md", "doc");
    write(
        root,
        "wf.twl",
        r#"
workflow "i4" {
  entry = [w_src, r_src, lock_a, lock_b, ro_all, ro_docs, w_docs]
  node w_src   { execution = "coordinator" skill = "s" write_scope = ["src"] on "ok" -> finish }
  node r_src   { execution = "delegated"   skill = "s" read_scope  = ["src"] readonly = true on "ok" -> finish }
  node lock_a  { execution = "coordinator" skill = "s" locks = ["cargo-target"] on "ok" -> finish }
  node lock_b  { execution = "coordinator" skill = "s" locks = ["cargo-target"] on "ok" -> finish }
  node ro_all  { execution = "delegated"   skill = "s" read_scope = ["."]    readonly = true outputs = ["rep"] on "ok" -> finish }
  node ro_docs { execution = "delegated"   skill = "s" read_scope = ["docs"] readonly = true outputs = ["rep"] on "ok" -> finish }
  node w_docs  { execution = "coordinator" skill = "s" write_scope = ["docs"] outputs = ["out"] on "ok" -> finish }
}
"#,
    );
    let req = json!({"owner":"coord","scope":["docs","src"],"params":{}}).to_string();
    let init = cmd_init(root, &root.join("wf.twl"), "r1", &req, false).expect("init");
    let run_file = root.join(init["run_ref"].as_str().unwrap());

    // Begin w_src -> overlapping r_src must be rejected
    let bw = cmd_begin(&run_file, "w_src", 1).expect("begin w_src");
    assert!(cmd_begin(&run_file, "r_src", 2).is_err());

    // Begin lock_a -> shared lock_b must be rejected
    cmd_begin(&run_file, "lock_a", 2).expect("begin lock_a");
    assert!(cmd_begin(&run_file, "lock_b", 3).is_err());

    // Disjoint ro_docs can run concurrently with w_src, output to run_dir succeeds, output to docs/ rejected
    let bro = cmd_begin(&run_file, "ro_docs", 3).expect("begin ro_docs");
    let att_ro = bro["attempt"]["id"].as_str().unwrap().to_string();
    write(root, "src/lib.rs", "pub fn f() { /* modified by w_src */ }");
    write(root, "docs/tamper.md", "illegal");
    let run_dir = ".tea-workflow/runs/i4/r1";
    write(root, &format!("{run_dir}/review.md"), "ok report");
    let exec = json!({"body":"rev-1","mode":"delegated"}).to_string();
    assert!(
        cmd_complete(
            &run_file,
            &att_ro,
            &json!({"outcome":"ok","outputs":{"rep":"docs/tamper.md"},"facts":{}}).to_string(),
            Some(&exec),
            4,
            false
        )
        .is_err()
    );
    cmd_complete(
        &run_file,
        &att_ro,
        &json!({"outcome":"ok","outputs":{"rep":format!("{run_dir}/review.md")},"facts":{}}).to_string(),
        Some(&exec),
        4,
        false,
    )
    .expect("readonly output to run_dir succeeds during disjoint src write");

    // Finish w_src so ro_all (read_scope=["."]) has no write/read conflict, verify "." excludes runs_dir
    cmd_complete(
        &run_file,
        bw["attempt"]["id"].as_str().unwrap(),
        &json!({"outcome":"ok","outputs":{},"facts":{}}).to_string(),
        None,
        5,
        false,
    )
    .expect("complete w_src");
    let ball = cmd_begin(&run_file, "ro_all", 6).expect("begin ro_all");
    write(root, &format!("{run_dir}/full-review.md"), "full");
    cmd_complete(
        &run_file,
        ball["attempt"]["id"].as_str().unwrap(),
        &json!({"outcome":"ok","outputs":{"rep":format!("{run_dir}/full-review.md")},"facts":{}}).to_string(),
        Some(&json!({"body":"rev-2","mode":"delegated"}).to_string()),
        7,
        false,
    )
    .expect("read_scope=['.'] readonly output to run_dir must succeed");

    // Non-readonly w_docs trying to output into src/ (outside its own write_scope even though in Run.request.scope) must fail
    let bwd = cmd_begin(&run_file, "w_docs", 8).expect("begin w_docs");
    write(root, "src/outside.rs", "bad");
    assert!(
        cmd_complete(
            &run_file,
            bwd["attempt"]["id"].as_str().unwrap(),
            &json!({"outcome":"ok","outputs":{"out":"src/outside.rs"},"facts":{}}).to_string(),
            None,
            9,
            false,
        )
        .is_err()
    );
}

#[test]
fn test_i5_identity_isolation_across_recovery() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    write(
        root,
        "wf.twl",
        r#"
workflow "i5" {
  entry = prod
  node prod { execution = "delegated" skill = "p" max_visits = 2 on "ok" -> rev }
  node rev  { execution = "delegated" skill = "r" distinct_from = [run.owner, node.prod.executors, self.prior_executors] max_visits = 2 on "ok" -> finish }
}
"#,
    );
    let req = json!({"owner":"coord","scope":["docs"],"params":{}}).to_string();
    let init = cmd_init(root, &root.join("wf.twl"), "r1", &req, false).expect("init");
    let run_file = root.join(init["run_ref"].as_str().unwrap());

    // Skip bind on prod and complete directly with --execution => must record in prod.executors
    let b1 = cmd_begin(&run_file, "prod", 1).expect("begin prod");
    let att1 = b1["attempt"]["id"].as_str().unwrap().to_string();
    cmd_complete(
        &run_file,
        &att1,
        &json!({"outcome":"ok","outputs":{},"facts":{}}).to_string(),
        Some(&json!({"body":"agent-x","mode":"delegated"}).to_string()),
        2,
        false,
    )
    .expect("direct complete prod");

    // Begin rev: reusing agent-x must be rejected; binding agent-y and passing conflicting agent-z at complete must be rejected
    let b2 = cmd_begin(&run_file, "rev", 3).expect("begin rev");
    let att2 = b2["attempt"]["id"].as_str().unwrap().to_string();
    assert!(cmd_bind(&run_file, &att2, &json!({"body":"agent-x","mode":"delegated"}).to_string(), 4).is_err());
    cmd_bind(&run_file, &att2, &json!({"body":"agent-y","mode":"delegated"}).to_string(), 4).expect("bind agent-y");
    assert!(
        cmd_complete(
            &run_file,
            &att2,
            &json!({"outcome":"ok","outputs":{},"facts":{}}).to_string(),
            Some(&json!({"body":"agent-z","mode":"delegated"}).to_string()),
            5,
            false,
        )
        .is_err()
    );
    // Recover not_dispatched on bound must fail; completing with matching agent-y succeeds
    assert!(cmd_recover(&run_file, &att2, "not_dispatched", 5).is_err());
    cmd_complete(&run_file, &att2, &json!({"outcome":"ok","outputs":{},"facts":{}}).to_string(), None, 5, false)
        .expect("complete rev");
}

#[test]
fn test_i6_bounded_visits_and_budget_convergence() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    write(
        root,
        "wf.twl",
        r#"
workflow "i6" {
  budget = 1
  entry  = a
  node a {
    execution  = "coordinator"
    skill      = "s"
    max_visits = 2
    on "ok" -> a cost 1
    on "failed" -> block("node_failed")
  }
}
"#,
    );
    let req = json!({"owner":"coord","scope":["docs"],"params":{}}).to_string();
    let init = cmd_init(root, &root.join("wf.twl"), "r1", &req, false).expect("init");
    let run_file = root.join(init["run_ref"].as_str().unwrap());

    // Visit 1 -> cost 1 (budget 1/1), loops to a
    let b1 = cmd_begin(&run_file, "a", 1).expect("begin 1");
    let c1 = cmd_complete(
        &run_file,
        b1["attempt"]["id"].as_str().unwrap(),
        &json!({"outcome":"ok","outputs":{},"facts":{}}).to_string(),
        None,
        2,
        false,
    )
    .expect("complete 1");
    assert_eq!(c1["status"], "active");

    // Visit 2 -> attempting cost 1 exceeds budget=1 -> atomically blocked
    let b2 = cmd_begin(&run_file, "a", 3).expect("begin 2");
    let c2 = cmd_complete(
        &run_file,
        b2["attempt"]["id"].as_str().unwrap(),
        &json!({"outcome":"ok","outputs":{},"facts":{}}).to_string(),
        None,
        4,
        false,
    )
    .expect("complete 2 -> blocked");
    assert_eq!(c2["status"], "blocked");

    // Failed outcome path in separate run
    let init2 = cmd_init(root, &root.join("wf.twl"), "r2", &req, false).expect("init r2");
    let rf2 = root.join(init2["run_ref"].as_str().unwrap());
    let bf = cmd_begin(&rf2, "a", 1).expect("begin r2");
    let cf = cmd_complete(
        &rf2,
        bf["attempt"]["id"].as_str().unwrap(),
        &json!({"outcome":"failed","outputs":{},"facts":{}}).to_string(),
        None,
        2,
        false,
    )
    .expect("complete failed");
    assert_eq!(cf["status"], "blocked");
    assert_eq!(cf["block_reason"], "node_failed");
}

#[test]
fn test_i7_batch_sibling_drift_and_round_isolation() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    write(root, "docs/shared.md", "v1");
    write(
        root,
        "wf.twl",
        r#"
workflow "i7" {
  budget = 5
  entry  = [seed, extra]
  node seed {
    execution = "coordinator"
    skill     = "s"
    facts { items: list }
    on "ok" -> workers
  }
  node extra {
    execution = "coordinator"
    skill     = "s"
    facts { items: list }
    on "ok" -> workers
  }
  fanout workers {
    items      = facts.items
    join       = merge
    execution  = "delegated"
    skill      = "w"
    read_scope = ["docs"]
    readonly   = true
    max_visits = 2
  }
  node merge {
    execution = "coordinator"
    skill     = "m"
    on "ok" -> finish
  }
}
"#,
    );
    let req = json!({"owner":"coord","scope":["docs"],"params":{}}).to_string();
    let init = cmd_init(root, &root.join("wf.twl"), "r1", &req, false).expect("init");
    let run_file = root.join(init["run_ref"].as_str().unwrap());

    // Seed spawns workers[a] and workers[b]
    let bs = cmd_begin(&run_file, "seed", 1).expect("begin seed");
    let items = json!([{"id":"a"},{"id":"b"}]);
    cmd_complete(
        &run_file,
        bs["attempt"]["id"].as_str().unwrap(),
        &json!({"outcome":"ok","outputs":{},"facts":{"items":items}}).to_string(),
        None,
        2,
        false,
    )
    .expect("seed spawns fanout");

    // Serial round isolation: parallel branch `extra` trying to re-trigger `workers` while children are ready must be rejected
    let be = cmd_begin(&run_file, "extra", 3).expect("begin extra");
    assert!(
        cmd_complete(
            &run_file,
            be["attempt"]["id"].as_str().unwrap(),
            &json!({"outcome":"ok","outputs":{},"facts":{"items":[{"id":"c"}]}}).to_string(),
            None,
            4,
            false
        )
        .is_err()
    );

    // Begin both siblings; complete workers[a]; mutate docs/shared.md; complete workers[b] -> blocked(batch_input_drift)
    let ba = cmd_begin(&run_file, "workers[a]", 4).expect("begin a");
    let bb = cmd_begin(&run_file, "workers[b]", 5).expect("begin b");
    cmd_complete(
        &run_file,
        ba["attempt"]["id"].as_str().unwrap(),
        &json!({"outcome":"ok","outputs":{},"facts":{}}).to_string(),
        Some(&json!({"body":"w1","mode":"delegated"}).to_string()),
        6,
        false,
    )
    .expect("complete a");
    write(root, "docs/shared.md", "v2-drifted");
    let cb = cmd_complete(
        &run_file,
        bb["attempt"]["id"].as_str().unwrap(),
        &json!({"outcome":"ok","outputs":{},"facts":{}}).to_string(),
        Some(&json!({"body":"w2","mode":"delegated"}).to_string()),
        7,
        false,
    )
    .expect("sibling drift commits blocked");
    assert_eq!(cb["status"], "blocked");
    assert_eq!(cb["block_reason"], "batch_input_drift");
}

#[test]
fn test_i8_decision_consistency_and_finish_guard() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    write(
        root,
        "wf.twl",
        r#"
workflow "i8" {
  entry = [branch_a, branch_b]
  node branch_a {
    execution = "coordinator"
    skill     = "sa"
    max_visits = 2
    on "ok"             -> finish
    on "needs_decision" -> pause
  }
  node branch_b {
    execution = "coordinator"
    skill     = "sb"
    facts { hit_a: bool }
    on "ok" when facts.hit_a == true -> branch_a
    on "ok" -> finish
  }
}
"#,
    );
    let req = json!({"owner":"coord","scope":["docs"],"params":{}}).to_string();
    let init = cmd_init(root, &root.join("wf.twl"), "r1", &req, false).expect("init");
    let run_file = root.join(init["run_ref"].as_str().unwrap());

    let ba = cmd_begin(&run_file, "branch_a", 1).expect("begin a");
    let bb = cmd_begin(&run_file, "branch_b", 2).expect("begin b");

    // branch_a pauses with non-empty decision_prompt
    let pa = cmd_complete(
        &run_file,
        ba["attempt"]["id"].as_str().unwrap(),
        &json!({"outcome":"needs_decision","outputs":{},"facts":{},"decision_prompt":{"question":"approve?"}})
            .to_string(),
        None,
        3,
        false,
    )
    .expect("pause a");
    let dec_id = pa["decision"]["id"].as_str().unwrap().to_string();

    // Target-node active-state guard: activating waiting_decision branch_a must fail (exit 1, zero mutation)
    assert!(
        cmd_complete(
            &run_file,
            bb["attempt"]["id"].as_str().unwrap(),
            &json!({"outcome":"ok","outputs":{},"facts":{"hit_a":true}}).to_string(),
            None,
            4,
            false,
        )
        .is_err()
    );

    // branch_b reaches -> finish while branch_a is waiting_decision (must stay active, not deadlock!)
    let cb = cmd_complete(
        &run_file,
        bb["attempt"]["id"].as_str().unwrap(),
        &json!({"outcome":"ok","outputs":{},"facts":{"hit_a":false}}).to_string(),
        None,
        4,
        false,
    )
    .expect("branch_b reaches finish");
    assert_eq!(cb["status"], "active");

    // Premature finish must fail with exit 2 while pending decision exists
    assert_eq!(cmd_finish(&run_file, 5).unwrap_err().exit_code, 2);

    // Answer decision -> branch_a returns to ready -> next begin injects decision_answer into envelope -> complete -> finish
    cmd_answer(&run_file, &dec_id, &json!({"choice":"yes"}).to_string(), 5).expect("answer");
    let ba2 = cmd_begin(&run_file, "branch_a", 6).expect("re-begin a");
    assert_eq!(ba2["envelope"]["decision_answer"], json!({"choice":"yes"}));
    cmd_complete(
        &run_file,
        ba2["attempt"]["id"].as_str().unwrap(),
        &json!({"outcome":"ok","outputs":{},"facts":{}}).to_string(),
        None,
        7,
        false,
    )
    .expect("complete a");

    let fin = cmd_finish(&run_file, 8).expect("explicit finish");
    assert_eq!(fin["status"], "completed");
}

#[test]
fn test_template_exit_when_uses_completing_node_fresh_facts() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    write(
        root,
        "wf.twl",
        r#"
template rev_stage() {
  entry = work
  node work {
    execution  = "coordinator"
    skill      = "w"
    max_visits = 3
    on "ok" -> review
  }
  node review {
    execution     = "delegated"
    skill         = "r"
    distinct_from = [run.owner]
    max_visits    = 3
    facts { verdict: enum("pass", "fail") }
    on "ok" when facts.verdict == "pass" -> exit
    on "ok" -> work cost 1
  }
}
workflow "exit-facts" {
  budget = 3
  entry  = stage.entry
  use rev_stage as stage {}
  on stage.exit when node.stage.review.facts.verdict == "pass" -> finish
  on stage.exit -> block("did_not_exit")
}
"#,
    );
    let req = json!({"owner":"coord","scope":["docs"],"params":{}}).to_string();

    // Round-1 direct pass must read fresh submitted facts (not empty pre-commit facts)
    let init1 = cmd_init(root, &root.join("wf.twl"), "r1", &req, false).unwrap();
    let rf1 = root.join(init1["run_ref"].as_str().unwrap());
    let bw = cmd_begin(&rf1, "stage.work", 1).unwrap();
    cmd_complete(
        &rf1,
        bw["attempt"]["id"].as_str().unwrap(),
        &json!({"outcome":"ok","outputs":{},"facts":{}}).to_string(),
        None,
        2,
        false,
    )
    .unwrap();
    let br = cmd_begin(&rf1, "stage.review", 3).unwrap();
    let cr = cmd_complete(
        &rf1,
        br["attempt"]["id"].as_str().unwrap(),
        &json!({"outcome":"ok","outputs":{},"facts":{"verdict":"pass"}}).to_string(),
        Some(&json!({"body":"rev-1","mode":"delegated"}).to_string()),
        4,
        false,
    )
    .unwrap();
    assert_eq!(cr["finish_reached"], true);
    assert_eq!(cmd_finish(&rf1, 5).unwrap()["status"], "completed");

    // Round-2 fail -> rework -> pass must read fresh round-2 facts (not stale round-1 "fail")
    let init2 = cmd_init(root, &root.join("wf.twl"), "r2", &req, false).unwrap();
    let rf2 = root.join(init2["run_ref"].as_str().unwrap());
    let bw1 = cmd_begin(&rf2, "stage.work", 1).unwrap();
    cmd_complete(
        &rf2,
        bw1["attempt"]["id"].as_str().unwrap(),
        &json!({"outcome":"ok","outputs":{},"facts":{}}).to_string(),
        None,
        2,
        false,
    )
    .unwrap();
    let br1 = cmd_begin(&rf2, "stage.review", 3).unwrap();
    cmd_complete(
        &rf2,
        br1["attempt"]["id"].as_str().unwrap(),
        &json!({"outcome":"ok","outputs":{},"facts":{"verdict":"fail"}}).to_string(),
        Some(&json!({"body":"rev-1","mode":"delegated"}).to_string()),
        4,
        false,
    )
    .unwrap();
    let bw2 = cmd_begin(&rf2, "stage.work", 5).unwrap();
    cmd_complete(
        &rf2,
        bw2["attempt"]["id"].as_str().unwrap(),
        &json!({"outcome":"ok","outputs":{},"facts":{}}).to_string(),
        None,
        6,
        false,
    )
    .unwrap();
    let br2 = cmd_begin(&rf2, "stage.review", 7).unwrap();
    let cr2 = cmd_complete(
        &rf2,
        br2["attempt"]["id"].as_str().unwrap(),
        &json!({"outcome":"ok","outputs":{},"facts":{"verdict":"pass"}}).to_string(),
        Some(&json!({"body":"rev-2","mode":"delegated"}).to_string()),
        8,
        false,
    )
    .unwrap();
    assert_eq!(cr2["finish_reached"], true);
    assert_eq!(cmd_finish(&rf2, 9).unwrap()["status"], "completed");
}

#[test]
fn test_distinct_from_self_fanout_and_node_executors_allows_bound_completion() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    write(
        root,
        "wf.twl",
        r#"
workflow "self-distinct" {
  entry = seed
  node seed {
    execution = "coordinator"
    skill     = "s"
    facts { items: list }
    on "ok" -> w
  }
  fanout w {
    items         = facts.items
    join          = gate
    execution     = "delegated"
    skill         = "w"
    distinct_from = [run.owner, fanout.w.executors]
  }
  node gate {
    execution     = "delegated"
    skill         = "g"
    distinct_from = [run.owner, node.gate.executors]
    max_visits    = 2
    facts { done: bool }
    on "ok" when facts.done == true -> finish
    on "ok" -> gate
  }
}
"#,
    );
    let req = json!({"owner":"coord","scope":["docs"],"params":{}}).to_string();
    let init = cmd_init(root, &root.join("wf.twl"), "r1", &req, false).unwrap();
    let rf = root.join(init["run_ref"].as_str().unwrap());

    let bs = cmd_begin(&rf, "seed", 1).unwrap();
    cmd_complete(
        &rf,
        bs["attempt"]["id"].as_str().unwrap(),
        &json!({"outcome":"ok","outputs":{},"facts":{"items":[{"id":"a"},{"id":"b"}]}}).to_string(),
        None,
        2,
        false,
    )
    .unwrap();

    // Bind w[a]#1 to worker-1 -> sibling w[b]#1 must NOT reuse worker-1, while w[a]#1 MUST complete cleanly
    let ba = cmd_begin(&rf, "w[a]", 3).unwrap();
    let att_a = ba["attempt"]["id"].as_str().unwrap().to_string();
    cmd_bind(&rf, &att_a, &json!({"body":"worker-1","mode":"delegated"}).to_string(), 4).unwrap();

    let bb = cmd_begin(&rf, "w[b]", 5).unwrap();
    let att_b = bb["attempt"]["id"].as_str().unwrap().to_string();
    assert!(cmd_bind(&rf, &att_b, &json!({"body":"worker-1","mode":"delegated"}).to_string(), 6).is_err());

    cmd_complete(&rf, &att_a, &json!({"outcome":"ok","outputs":{},"facts":{}}).to_string(), None, 6, false)
        .expect("bound fanout child must complete without self-conflict");
    cmd_bind(&rf, &att_b, &json!({"body":"worker-2","mode":"delegated"}).to_string(), 7).unwrap();
    cmd_complete(&rf, &att_b, &json!({"outcome":"ok","outputs":{},"facts":{}}).to_string(), None, 8, false).unwrap();

    // node.gate.executors: bound gate#1 completes cleanly, gate#2 rejects reusing gate-1 but accepts gate-2
    let bg1 = cmd_begin(&rf, "gate", 9).unwrap();
    let att_g1 = bg1["attempt"]["id"].as_str().unwrap().to_string();
    cmd_bind(&rf, &att_g1, &json!({"body":"gate-1","mode":"delegated"}).to_string(), 10).unwrap();
    cmd_complete(
        &rf,
        &att_g1,
        &json!({"outcome":"ok","outputs":{},"facts":{"done":false}}).to_string(),
        None,
        11,
        false,
    )
    .expect("bound node with node.<self>.executors must complete cleanly");

    let bg2 = cmd_begin(&rf, "gate", 12).unwrap();
    let att_g2 = bg2["attempt"]["id"].as_str().unwrap().to_string();
    assert!(cmd_bind(&rf, &att_g2, &json!({"body":"gate-1","mode":"delegated"}).to_string(), 13).is_err());
    cmd_bind(&rf, &att_g2, &json!({"body":"gate-2","mode":"delegated"}).to_string(), 13).unwrap();
    cmd_complete(
        &rf,
        &att_g2,
        &json!({"outcome":"ok","outputs":{},"facts":{"done":true}}).to_string(),
        None,
        14,
        false,
    )
    .unwrap();
    assert_eq!(cmd_finish(&rf, 15).unwrap()["status"], "completed");
}

#[test]
fn test_latest_answered_decision_orders_numerically_past_ten() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    write(
        root,
        "wf.twl",
        r#"
workflow "dec10" {
  entry = a
  node a {
    execution  = "coordinator"
    skill      = "s"
    max_visits = 2
    on "ok"             -> finish
    on "needs_decision" -> pause
  }
}
"#,
    );
    let req = json!({"owner":"coord","scope":["docs"],"params":{}}).to_string();
    let init = cmd_init(root, &root.join("wf.twl"), "r1", &req, false).unwrap();
    let rf = root.join(init["run_ref"].as_str().unwrap());
    let mut rev = 1u64;

    for round in 1..=10 {
        let b = cmd_begin(&rf, "a", rev).unwrap();
        rev = b["revision"].as_u64().unwrap();
        let p = cmd_complete(
            &rf,
            b["attempt"]["id"].as_str().unwrap(),
            &json!({"outcome":"needs_decision","outputs":{},"facts":{},"decision_prompt":{"round":round}}).to_string(),
            None,
            rev,
            false,
        )
        .unwrap();
        rev = p["revision"].as_u64().unwrap();
        let dec_id = p["decision"]["id"].as_str().unwrap().to_string();
        assert_eq!(dec_id, format!("dec-{round}"));
        let ans = cmd_answer(&rf, &dec_id, &json!({"round":round}).to_string(), rev).unwrap();
        rev = ans["revision"].as_u64().unwrap();
    }

    let b11 = cmd_begin(&rf, "a", rev).unwrap();
    assert_eq!(b11["envelope"]["decision_answer"], json!({"round": 10}));
}

#[test]
fn test_write_scope_from_request_tracks_authorized_scope_and_i4_concurrency() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    write(root, "enhancements/demo/plan.md", "plan");
    write(root, "src/lib.rs", "fn main() {}");
    write(root, "approve.md", "approved");
    write(
        root,
        "wf.twl",
        r#"
workflow "req-scope" {
  entry = [writer, reader_demo, reader_src]
  node writer {
    execution   = "coordinator"
    skill       = "w"
    outputs     = ["out"]
    write_scope = request.scope
    on "ok" -> finish
  }
  node reader_demo {
    execution  = "delegated"
    skill      = "r"
    read_scope = ["enhancements/demo"]
    readonly   = true
    on "ok" -> finish
  }
  node reader_src {
    execution  = "delegated"
    skill      = "r"
    read_scope = ["src"]
    readonly   = true
    on "ok" -> finish
  }
}
"#,
    );
    let req = json!({"owner":"coord","scope":["enhancements/demo"],"params":{}}).to_string();
    let init = cmd_init(root, &root.join("wf.twl"), "r1", &req, false).unwrap();
    let rf = root.join(init["run_ref"].as_str().unwrap());

    // Begin writer: envelope.write_scope resolves to ["enhancements/demo"], blocks reader_demo (I4), allows disjoint reader_src
    let bw = cmd_begin(&rf, "writer", 1).unwrap();
    assert_eq!(bw["envelope"]["write_scope"], json!(["enhancements/demo"]));
    assert!(
        cmd_begin(&rf, "reader_demo", 2).is_err(),
        "overlapping reader_demo must conflict with write_scope = request.scope"
    );
    let brs = cmd_begin(&rf, "reader_src", 2).expect("disjoint reader_src must be allowed");

    // I4: amend_scope adding "src" while both writer (write_scope=request.scope) and reader_src (read_scope=["src"]) are active MUST fail with zero mutation
    assert!(
        cmd_amend(&rf, &["src".into()], "approve.md", 3).is_err(),
        "amend expanding active request.scope into active reader_src must violate I4"
    );
    assert_eq!(cmd_status(&rf).unwrap()["revision"], 3, "rejected amend must not bump revision");

    cmd_complete(
        &rf,
        brs["attempt"]["id"].as_str().unwrap(),
        &json!({"outcome":"ok","outputs":{},"facts":{}}).to_string(),
        Some(&json!({"body":"rev-1","mode":"delegated"}).to_string()),
        3,
        false,
    )
    .unwrap();

    // Output outside request.scope ("src/lib.rs") fails; output inside request.scope ("enhancements/demo/plan.md") succeeds
    let att_w = bw["attempt"]["id"].as_str().unwrap().to_string();
    assert!(
        cmd_complete(
            &rf,
            &att_w,
            &json!({"outcome":"ok","outputs":{"out":"src/lib.rs"},"facts":{}}).to_string(),
            None,
            4,
            false
        )
        .is_err()
    );
    cmd_amend(&rf, &["src".into()], "approve.md", 4).expect("amend after reader_src completes must succeed");
    cmd_complete(
        &rf,
        &att_w,
        &json!({"outcome":"ok","outputs":{"out":"enhancements/demo/plan.md"},"facts":{}}).to_string(),
        None,
        5,
        false,
    )
    .expect("output inside Run.request.scope must succeed");
}
