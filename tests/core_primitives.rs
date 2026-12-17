use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use tea_workflow::commands::{cmd_amend, cmd_begin, cmd_bind, cmd_complete, cmd_init, cmd_recover};
use tea_workflow::ir::{ExprContext, ExprIr, eval_bool, validate_field_value};
use tea_workflow::twl::ast::{BinaryOp, FieldType};
use tempfile::TempDir;

fn write(root: &Path, rel: &str, content: &str) {
    let p = root.join(rel);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(p, content).unwrap();
}

#[test]
fn evaluates_expressions_and_validates_fact_types() {
    let mut ctx = ExprContext { budget_used: 1, budget_limit: Some(3), ..Default::default() };
    ctx.request.insert("mode".into(), json!("strict"));
    ctx.facts.insert("verdict".into(), json!("pass"));
    ctx.facts.insert("blockers".into(), json!(0));
    ctx.node_visits.insert("review".into(), 2);

    let expr = ExprIr::Binary {
        op: BinaryOp::And,
        left: Box::new(ExprIr::Binary {
            op: BinaryOp::Eq,
            left: Box::new(ExprIr::Path { path: "facts.verdict".into() }),
            right: Box::new(ExprIr::Literal { value: json!("pass") }),
        }),
        right: Box::new(ExprIr::Binary {
            op: BinaryOp::Lt,
            left: Box::new(ExprIr::Path { path: "budget.used".into() }),
            right: Box::new(ExprIr::Path { path: "budget.limit".into() }),
        }),
    };
    assert!(eval_bool(&expr, &ctx));
    assert!(eval_bool(&ExprIr::Exists { path: "request.mode".into() }, &ctx));
    assert!(!eval_bool(&ExprIr::Exists { path: "request.missing".into() }, &ctx));

    let enum_ty = FieldType::Enum { values: vec!["pass".into(), "fail".into()] };
    assert!(validate_field_value("verdict", &enum_ty, &json!("pass"), None).is_ok());
    assert!(validate_field_value("verdict", &enum_ty, &json!("maybe"), None).is_err());
    assert!(validate_field_value("blockers", &FieldType::Int, &json!("zero"), None).is_err());
    assert!(validate_field_value("p", &FieldType::Path, &json!("../escape.txt"), None).is_err());
}

#[test]
fn rejects_interrupted_producer_reuse_and_invalid_facts_without_mutating_state() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    write(root, "docs/spec.md", "initial spec");
    write(
        root,
        "wf.twl",
        r#"
workflow "core-prim" {
  entry = write
  node write {
    execution   = "delegated"
    skill       = "author"
    outputs     = ["doc_ref"]
    write_scope = ["docs"]
    max_visits  = 2
    on "ok" -> review
  }
  node review {
    execution     = "delegated"
    skill         = "reviewer"
    inputs { doc = node.write.outputs.doc_ref }
    outputs       = ["report_ref"]
    read_scope    = ["docs"]
    readonly      = true
    distinct_from = [run.owner, node.write.executors, self.prior_executors]
    facts {
      verdict: enum("pass", "fail")
      blockers: int
    }
    on "ok" -> finish
  }
}
"#,
    );

    let req = json!({ "owner": "coord-1", "scope": ["docs"], "params": {} }).to_string();
    let init = cmd_init(root, &root.join("wf.twl"), "r1", &req, false).expect("init");
    let run_file = root.join(init["run_ref"].as_str().unwrap());

    // Begin write, bind agent-a, recover as interrupted -> agent-a remains in write.executors
    let b1 = cmd_begin(&run_file, "write", 1).expect("begin write");
    let att1 = b1["attempt"]["id"].as_str().unwrap().to_string();
    cmd_bind(&run_file, &att1, &json!({"body":"agent-a","mode":"delegated"}).to_string(), 2).expect("bind");
    cmd_recover(&run_file, &att1, "interrupted", 3).expect("recover interrupted");

    // Re-run write with agent-b and complete
    let b2 = cmd_begin(&run_file, "write", 4).expect("re-begin write");
    let att2 = b2["attempt"]["id"].as_str().unwrap().to_string();
    write(root, "docs/out.md", "draft");
    cmd_complete(
        &run_file,
        &att2,
        &json!({"outcome":"ok","outputs":{"doc_ref":"docs/out.md"},"facts":{}}).to_string(),
        Some(&json!({"body":"agent-b","mode":"delegated"}).to_string()),
        5,
        false,
    )
    .expect("complete write");

    // Begin review; binding interrupted agent-a OR direct-completed agent-b must fail without mutating revision
    let br = cmd_begin(&run_file, "review", 6).expect("begin review");
    let attr = br["attempt"]["id"].as_str().unwrap().to_string();
    let before = fs::read_to_string(&run_file).unwrap();
    assert!(cmd_bind(&run_file, &attr, &json!({"body":"agent-a","mode":"delegated"}).to_string(), 7).is_err());
    assert!(cmd_bind(&run_file, &attr, &json!({"body":"agent-b","mode":"delegated"}).to_string(), 7).is_err());
    assert_eq!(fs::read_to_string(&run_file).unwrap(), before);

    // Bind independent agent-c; invalid enum facts must fail atomically
    cmd_bind(&run_file, &attr, &json!({"body":"agent-c","mode":"delegated"}).to_string(), 7).expect("bind agent-c");
    let run_dir = ".tea-workflow/runs/core-prim/r1";
    write(root, &format!("{run_dir}/rep.md"), "review");
    let before_bad = fs::read_to_string(&run_file).unwrap();
    assert!(
        cmd_complete(
            &run_file,
            &attr,
            &json!({"outcome":"ok","outputs":{"report_ref":format!("{run_dir}/rep.md")},"facts":{"verdict":"maybe","blockers":0}}).to_string(),
            None,
            8,
            false,
        )
        .is_err()
    );
    assert_eq!(fs::read_to_string(&run_file).unwrap(), before_bad);
}

#[test]
fn amends_authorized_write_scope_with_frozen_source_evidence() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    write(root, "approval.md", "approved src scope");
    write(
        root,
        "wf.twl",
        r#"
workflow "amend-demo" {
  entry = code
  node code {
    execution   = "coordinator"
    skill       = "coder"
    write_scope = ["src"]
    on "ok" -> finish
  }
}
"#,
    );
    let req = json!({ "owner": "coord-1", "scope": ["docs"], "params": {} }).to_string();
    let init = cmd_init(root, &root.join("wf.twl"), "r1", &req, false).expect("init");
    let run_file = root.join(init["run_ref"].as_str().unwrap());

    // Without amend, src is outside authorized scope
    assert!(cmd_begin(&run_file, "code", 1).is_err());
    // Amend adds src with approval.md evidence
    let am = cmd_amend(&run_file, &["src".into()], "approval.md", 1).expect("amend");
    assert_eq!(am["revision"], 2);
    // Now begin succeeds
    let res = cmd_begin(&run_file, "code", 2).expect("begin after amend");
    assert_eq!(res["revision"], 3);
    let _: BTreeMap<String, Value> = BTreeMap::new();
}

#[test]
fn optional_facts_may_be_omitted_on_ok_but_are_type_checked_when_provided() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    write(
        root,
        "wf.twl",
        r#"
workflow "opt-facts-rt" {
  entry = intake
  node intake {
    execution = "coordinator"
    skill     = "s"
    facts {
      tasks: list
      red_tasks?: list
    }
    on "ok" when exists(facts.red_tasks) -> red
    on "ok" -> green
  }
  fanout red {
    items     = facts.red_tasks
    join      = green
    execution = "delegated"
    skill     = "tdd"
    facts {
      note?: string
    }
  }
  node green {
    execution = "coordinator"
    skill     = "impl"
    on "ok" -> finish
  }
}
"#,
    );
    let req = json!({ "owner": "coord-1", "scope": ["docs"], "params": {} }).to_string();

    // Run 1: omit optional red_tasks -> succeeds and routes directly to green
    let init1 = cmd_init(root, &root.join("wf.twl"), "r1", &req, true).expect("init r1");
    let rf1 = root.join(init1["run_ref"].as_str().unwrap());
    let att1 = init1["next_begun"]["attempt"]["id"].as_str().unwrap().to_string();
    // Invalid type for optional red_tasks must fail atomically
    let bad = cmd_complete(
        &rf1,
        &att1,
        &json!({"outcome":"ok","outputs":{},"facts":{"tasks":[{"id":"t1"}],"red_tasks":"not-a-list"}}).to_string(),
        None,
        2,
        false,
    );
    assert!(bad.is_err(), "wrong type for optional fact must fail");
    // Omitting red_tasks succeeds and routes to green
    let ok1 = cmd_complete(
        &rf1,
        &att1,
        &json!({"outcome":"ok","outputs":{},"facts":{"tasks":[{"id":"t1"}]}}).to_string(),
        None,
        2,
        true,
    )
    .expect("omitting optional fact must succeed");
    assert_eq!(ok1["next_begun"]["attempt"]["node_id"], "green");

    // Run 2: provide valid optional red_tasks -> routes to fanout red, where fanout child also has optional fact
    let init2 = cmd_init(root, &root.join("wf.twl"), "r2", &req, true).expect("init r2");
    let rf2 = root.join(init2["run_ref"].as_str().unwrap());
    let att2 = init2["next_begun"]["attempt"]["id"].as_str().unwrap().to_string();
    let ok2 = cmd_complete(
        &rf2,
        &att2,
        &json!({"outcome":"ok","outputs":{},"facts":{"tasks":[{"id":"t1"}],"red_tasks":[{"id":"r1"}]}}).to_string(),
        None,
        2,
        true,
    )
    .expect("valid optional fact must route to fanout");
    assert_eq!(ok2["next_begun"]["attempt"]["node_id"], "red[r1]");
    let red_att = ok2["next_begun"]["attempt"]["id"].as_str().unwrap().to_string();
    // Fanout child: wrong type for optional note? fails; omitting note? succeeds
    assert!(
        cmd_complete(
            &rf2,
            &red_att,
            &json!({"outcome":"ok","outputs":{},"facts":{"note":123}}).to_string(),
            Some(&json!({"body":"w1","mode":"delegated"}).to_string()),
            4,
            false,
        )
        .is_err()
    );
    cmd_complete(
        &rf2,
        &red_att,
        &json!({"outcome":"ok","outputs":{},"facts":{}}).to_string(),
        Some(&json!({"body":"w1","mode":"delegated"}).to_string()),
        4,
        false,
    )
    .expect("omitting optional fact on fanout child must succeed");
}

#[test]
fn revisited_node_clears_omitted_optional_facts_for_downstream_checks() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    write(
        root,
        "wf.twl",
        r#"
workflow "revisit-opt" {
  entry = producer
  node producer {
    execution  = "coordinator"
    skill      = "s"
    max_visits = 2
    facts {
      round: int
      flag?: bool
    }
    on "ok" -> checker
  }
  node checker {
    execution  = "coordinator"
    skill      = "c"
    max_visits = 2
    on "ok" when node.producer.facts.round == 1 && exists(node.producer.facts.flag) -> producer
    on "ok" when node.producer.facts.round == 2 && !exists(node.producer.facts.flag) -> finish
    on "ok" -> block("stale_optional_fact")
  }
}
"#,
    );
    let req = json!({ "owner": "coord-1", "scope": ["docs"], "params": {} }).to_string();
    let init = cmd_init(root, &root.join("wf.twl"), "r1", &req, true).expect("init");
    let rf = root.join(init["run_ref"].as_str().unwrap());

    // Visit 1: producer submits optional flag=true -> checker sees exists(flag) and loops back
    let p1 = init["next_begun"]["attempt"]["id"].as_str().unwrap().to_string();
    let c1_next = cmd_complete(
        &rf,
        &p1,
        &json!({"outcome":"ok","outputs":{},"facts":{"round":1,"flag":true}}).to_string(),
        None,
        2,
        true,
    )
    .expect("p1");
    let c1 = c1_next["next_begun"]["attempt"]["id"].as_str().unwrap().to_string();
    let p2_next = cmd_complete(&rf, &c1, &json!({"outcome":"ok","outputs":{},"facts":{}}).to_string(), None, 4, true)
        .expect("c1 loops to producer");
    assert_eq!(p2_next["next_begun"]["attempt"]["node_id"], "producer");

    // Visit 2: producer omits optional flag -> checker MUST observe !exists(flag) and reach finish (not stale block)
    let p2 = p2_next["next_begun"]["attempt"]["id"].as_str().unwrap().to_string();
    let c2_next =
        cmd_complete(&rf, &p2, &json!({"outcome":"ok","outputs":{},"facts":{"round":2}}).to_string(), None, 6, true)
            .expect("p2");
    let c2 = c2_next["next_begun"]["attempt"]["id"].as_str().unwrap().to_string();
    let done = cmd_complete(&rf, &c2, &json!({"outcome":"ok","outputs":{},"facts":{}}).to_string(), None, 8, false)
        .expect("c2 must reach finish without stale optional fact");
    assert_eq!(done["finish_reached"], true);
    assert_eq!(done["status"], "active");
}
