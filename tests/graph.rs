use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use tempfile::TempDir;

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_tea-workflow"))
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn run_cli(args: &[&str]) -> (i32, String, String) {
    let out = Command::new(bin()).args(args).output().expect("spawn tea-workflow");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

#[test]
fn graph_renders_mermaid_and_dot_for_examples_with_subgraphs_and_fanout() {
    let root = repo_root();
    let root_s = root.to_str().unwrap();

    // 1. Modular + fanout workflow in Mermaid
    let (code, mmd, err) = run_cli(&["graph", "examples/full-delivery.twl", "--repo-root", root_s]);
    assert_eq!(code, 0, "stderr: {err}");
    assert!(mmd.starts_with("flowchart TD\n"));
    assert!(mmd.contains("subgraph "));
    assert!(mmd.contains("(((\"finish\")))"));
    // Semantic ok->block stays visible, while boilerplate pause / failed->block stay hidden by default
    assert!(mmd.contains("block: readiness_rejected"));
    assert!(!mmd.contains("\"pause\""));
    assert!(!mmd.contains("block: audit_failed"));

    // With --all-edges, pause and failed->block edges appear
    let (code, mmd_all, err) = run_cli(&["graph", "examples/full-delivery.twl", "--repo-root", root_s, "--all-edges"]);
    assert_eq!(code, 0, "stderr: {err}");
    assert!(mmd_all.contains("\"pause\""));
    assert!(mmd_all.contains("block: audit_failed"));

    // 2. Graphviz DOT format with fanout hexagon + dashed join + clusters
    let (code, dot, err) = run_cli(&["graph", "examples/full-delivery.twl", "--repo-root", root_s, "--format", "dot"]);
    assert_eq!(code, 0, "stderr: {err}");
    assert!(dot.starts_with("digraph \"full-delivery\" {\n"));
    assert!(dot.contains("subgraph cluster_"));
    assert!(dot.contains("shape=hexagon"));
    assert!(dot.contains("label=\"join\", style=dashed"));
    assert!(dot.ends_with("}\n"));
}

#[test]
fn graph_overlays_live_run_status_and_dynamic_fanout_children() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    let root_s = root.to_str().unwrap();

    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/a.rs"), "// a\n").unwrap();
    fs::write(root.join("src/b.rs"), "// b\n").unwrap();
    fs::write(root.join("req.md"), "# req\n").unwrap();

    let twl = r#"
workflow "fan-live" {
  entry = plan
  request {
    required = ["request_ref"]
    types { request_ref: path }
  }
  node plan {
    execution = "coordinator"
    skill     = "planner"
    outputs   = ["plan_ref"]
    facts { tasks: list }
    on "ok" -> work
  }
  fanout work {
    items       = facts.tasks
    join        = done_join
    execution   = "delegated"
    skill       = "coder"
    outputs     = ["out_ref"]
    write_scope = request.scope
  }
  node done_join {
    execution = "coordinator"
    skill     = "verify"
    outputs   = ["join_ref"]
    on "ok" -> finish
  }
}
"#;
    fs::write(root.join("wf.twl"), twl).unwrap();

    let (code, out, err) = run_cli(&[
        "init",
        "--workflow",
        "wf.twl",
        "--repo-root",
        root_s,
        "--run-id",
        "r1",
        "--request",
        r#"{"owner":"coord-1","scope":["src"],"params":{"request_ref":"req.md"}}"#,
        "--begin-next",
        "--json",
    ]);
    assert_eq!(code, 0, "init stderr: {err}");
    let init_v: Value = serde_json::from_str(&out).unwrap();
    let run_path = root.join(init_v["run_ref"].as_str().unwrap());
    let run_s = run_path.to_str().unwrap();
    let att_id = init_v["next_begun"]["attempt"]["id"].as_str().unwrap();
    let rev = init_v["revision"].as_u64().unwrap().to_string();

    let plan_ref = ".tea-workflow/runs/fan-live/r1/plan.md";
    fs::write(root.join(plan_ref), "plan\n").unwrap();
    let res_payload = serde_json::json!({
        "outcome": "ok",
        "outputs": { "plan_ref": plan_ref },
        "facts": {
            "tasks": [
                { "id": "a.rs", "write_scope": ["src/a.rs"] },
                { "id": "b.rs", "write_scope": ["src/b.rs"] }
            ]
        }
    })
    .to_string();
    let (code, _, err) =
        run_cli(&["complete", "--run", run_s, "--attempt", att_id, "--result", &res_payload, "--revision", &rev]);
    assert_eq!(code, 0, "complete stderr: {err}");

    // Render live Mermaid from --run (dotted fanout item IDs stay ungrouped, never split on '.')
    let (code, mmd, err) = run_cli(&["graph", "--run", run_s, "--format", "mermaid"]);
    assert_eq!(code, 0, "graph mermaid stderr: {err}");
    assert!(mmd.contains("(done v1)"));
    assert!(mmd.contains("work[a.rs]"));
    assert!(mmd.contains("work[b.rs]"));
    assert!(!mmd.contains("subgraph "), "dotted fanout child IDs must not create fake subgraphs: {mmd}");
    assert!(mmd.contains("classDef st_done"));
    assert!(mmd.contains("st_ready"));

    // Render live DOT from --run
    let (code, dot, err) = run_cli(&["graph", "--run", run_s, "--format", "dot"]);
    assert_eq!(code, 0, "graph dot stderr: {err}");
    assert!(dot.contains("fillcolor=\"#dcfce7\""));
    assert!(dot.contains("fillcolor=\"#fef9c3\""));
    assert!(dot.contains("work[a.rs]"));
    assert!(!dot.contains("subgraph cluster_"), "dotted fanout child IDs must not create fake clusters: {dot}");
}

#[test]
fn graph_escapes_special_chars_dedups_ids_and_preserves_conditional_pause() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    let root_s = root.to_str().unwrap();

    let twl = r#"
workflow "esc-test" {
  entry = a-b
  node a-b {
    execution = "coordinator"
    skill     = "s\"1\\<>&\r\nline2\rend"
    outputs   = ["o1"]
    facts {
      score: int
      ask:   bool
    }
    on "ok" when facts.ask == true -> pause
    on "ok" when facts.score < 3 && facts.score > 0 -> a_b
    on "ok" -> block("bad\"reason\r\nnext")
    on "needs_decision" -> pause
    on "failed" -> block("boilerplate_fail")
  }
  node a_b {
    execution = "coordinator"
    skill     = "s2"
    outputs   = ["o2"]
    on "ok" -> finish
  }
}
"#;
    fs::write(root.join("esc.twl"), twl).unwrap();

    let (code, mmd, err) = run_cli(&["graph", "esc.twl", "--repo-root", root_s, "--format", "mermaid"]);
    assert_eq!(code, 0, "mermaid stderr: {err}");
    // No raw CR characters in Mermaid output
    assert!(!mmd.contains('\r'), "Mermaid output must not contain raw CR: {mmd:?}");
    assert!(mmd.contains("#quot;"));
    assert!(mmd.contains("&lt;"));
    assert!(mmd.contains("&gt;"));
    assert!(mmd.contains("&amp;"));
    assert!(mmd.contains("<br/>"));
    // Both colliding sanitized IDs (a-b and a_b) get distinct graph IDs
    assert!(mmd.contains("n_node_a_b["));
    assert!(mmd.contains("n_node_a_b_2["));
    // Conditional ok->pause stays visible; boilerplate failed->block stays hidden
    assert!(mmd.contains("facts.ask == true"));
    assert!(mmd.contains("n_pause"));
    assert!(!mmd.contains("boilerplate_fail"));

    let (code, dot, err) = run_cli(&["graph", "esc.twl", "--repo-root", root_s, "--format", "dot"]);
    assert_eq!(code, 0, "dot stderr: {err}");
    assert!(!dot.contains('\r'), "DOT output must not contain raw CR: {dot:?}");
    assert!(dot.contains("\\\""));
    assert!(dot.contains("\\\\"));
    assert!(dot.contains("\\n"));
}

#[test]
fn graph_rejects_invalid_arguments_formats_and_symlinked_run() {
    let (code, _, err) = run_cli(&["graph"]);
    assert_eq!(code, 1);
    assert!(err.contains("must provide either <FILE> or --run <RUN>"));

    let (code, _, err) = run_cli(&["graph", "examples/minimal-review.twl", "--format", "svg"]);
    assert_eq!(code, 1);
    assert!(err.contains("unsupported graph format 'svg'"));

    let (code, _, err) = run_cli(&["graph", "examples/minimal-review.twl", "--run", "some/run.json"]);
    assert_eq!(code, 1);
    assert!(err.contains("cannot pass both <FILE> and --run <RUN>"));

    let (code, _, _) = run_cli(&["graph", "nonexistent.twl"]);
    assert_eq!(code, 1);

    #[cfg(unix)]
    {
        let dir = TempDir::new().unwrap();
        let real = dir.path().join("real.json");
        let link = dir.path().join("link.json");
        fs::write(&real, "{}").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let (code, _, err) = run_cli(&["graph", "--run", link.to_str().unwrap()]);
        assert_eq!(code, 1);
        assert!(err.to_lowercase().contains("symlink"), "stderr: {err}");
    }
}
