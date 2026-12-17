use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_tea-workflow")
}

fn write(root: &Path, rel: &str, content: &str) {
    let p = root.join(rel);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(p, content).unwrap();
}

fn run_cli(args: &[&str]) -> (i32, String, String) {
    let out = Command::new(bin()).args(args).output().expect("run tea-workflow binary");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

#[test]
fn exercises_cli_subcommands_exit_codes_and_rejects_unknown_commands_and_state() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let root_s = root.to_str().unwrap();

    write(root, "approval.md", "scope approved");
    write(root, "stop.md", "stopped manually");
    write(
        root,
        "wf.twl",
        r#"
workflow "cli-demo" {
  entry = draft
  node draft {
    execution   = "coordinator"
    skill       = "author"
    outputs     = ["doc_ref"]
    write_scope = ["docs"]
    on "ok"             -> review
    on "needs_decision" -> pause
  }
  node review {
    execution     = "delegated"
    skill         = "reviewer"
    inputs { doc = node.draft.outputs.doc_ref }
    outputs       = ["report_ref"]
    read_scope    = ["docs"]
    readonly      = true
    distinct_from = [run.owner, node.draft.executors]
    on "ok" -> finish
  }
}
"#,
    );
    let wf_path = root.join("wf.twl");
    let wf_s = wf_path.to_str().unwrap();

    // 1. validate-def
    let (code, stdout, _) = run_cli(&["validate-def", wf_s, "--repo-root", root_s, "--json"]);
    assert_eq!(code, 0);
    let v: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(v["schema_version"], "twl.ir.v1");

    // 2. compile-def
    let (code, stdout, _) = run_cli(&["compile-def", wf_s, "--repo-root", root_s]);
    assert_eq!(code, 0);
    let ir: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(ir["schema_version"], "twl.ir.v1");
    assert_eq!(ir["id"], "cli-demo");

    // 3. init
    let req = json!({"owner":"coord-1","scope":["docs"],"params":{}}).to_string();
    let (code, stdout, _) =
        run_cli(&["init", "--workflow", wf_s, "--repo-root", root_s, "--run-id", "r1", "--request", &req, "--json"]);
    assert_eq!(code, 0);
    let init: Value = serde_json::from_str(&stdout).unwrap();
    let run_file = root.join(init["run_ref"].as_str().unwrap());
    let rf_s = run_file.to_str().unwrap();

    // 4. status & 5. next
    let (code, stdout, _) = run_cli(&["status", "--run", rf_s, "--json"]);
    assert_eq!(code, 0);
    assert_eq!(serde_json::from_str::<Value>(&stdout).unwrap()["status"], "active");
    let (code, stdout, _) = run_cli(&["next", "--run", rf_s, "--json"]);
    assert_eq!(code, 0);
    assert_eq!(serde_json::from_str::<Value>(&stdout).unwrap()["ready"][0]["node_id"], "draft");

    // Premature finish -> exit 2
    let (code, _, _) = run_cli(&["finish", "--run", rf_s, "--revision", "1", "--json"]);
    assert_eq!(code, 2);

    // 6. begin --node draft (rev 1 -> 2), pause -> 10. answer -> re-begin -> complete
    let (code, stdout, _) = run_cli(&["begin", "--run", rf_s, "--node", "draft", "--revision", "1", "--json"]);
    assert_eq!(code, 0);
    let att1 = serde_json::from_str::<Value>(&stdout).unwrap()["attempt"]["id"].as_str().unwrap().to_string();
    let (code, stdout, _) = run_cli(&[
        "complete",
        "--run",
        rf_s,
        "--attempt",
        &att1,
        "--revision",
        "2",
        "--result",
        r#"{"outcome":"needs_decision","outputs":{},"facts":{},"decision_prompt":"proceed?"}"#,
        "--json",
    ]);
    assert_eq!(code, 0);
    let dec_id = serde_json::from_str::<Value>(&stdout).unwrap()["decision"]["id"].as_str().unwrap().to_string();

    let (code, _, _) = run_cli(&[
        "answer",
        "--run",
        rf_s,
        "--decision",
        &dec_id,
        "--payload",
        r#"{"ok":true}"#,
        "--revision",
        "3",
        "--json",
    ]);
    assert_eq!(code, 0);

    // 11. amend
    let (code, _, _) = run_cli(&[
        "amend",
        "--run",
        rf_s,
        "--add-scope",
        "src",
        "--source-ref",
        "approval.md",
        "--revision",
        "4",
        "--json",
    ]);
    assert_eq!(code, 0);

    // Begin draft again (rev 5 -> 6), complete draft (rev 6 -> 7)
    let (code, stdout, _) = run_cli(&["begin", "--run", rf_s, "--node", "draft", "--revision", "5", "--json"]);
    assert_eq!(code, 0);
    let att2 = serde_json::from_str::<Value>(&stdout).unwrap()["attempt"]["id"].as_str().unwrap().to_string();
    write(root, "docs/draft.md", "content");
    let (code, _, _) = run_cli(&[
        "complete",
        "--run",
        rf_s,
        "--attempt",
        &att2,
        "--revision",
        "6",
        "--result",
        r#"{"outcome":"ok","outputs":{"doc_ref":"docs/draft.md"},"facts":{}}"#,
        "--json",
    ]);
    assert_eq!(code, 0);

    // Begin review (rev 7 -> 8), 9. recover not_dispatched (rev 8 -> 9), re-begin (rev 9 -> 10), 7. bind (rev 10 -> 11), 8. complete (rev 11 -> 12)
    let (code, stdout, _) = run_cli(&["begin", "--run", rf_s, "--node", "review", "--revision", "7", "--json"]);
    assert_eq!(code, 0);
    let attr1 = serde_json::from_str::<Value>(&stdout).unwrap()["attempt"]["id"].as_str().unwrap().to_string();
    let (code, _, _) = run_cli(&[
        "recover",
        "--run",
        rf_s,
        "--attempt",
        &attr1,
        "--reason",
        "not_dispatched",
        "--revision",
        "8",
        "--json",
    ]);
    assert_eq!(code, 0);

    let (code, stdout, _) = run_cli(&["begin", "--run", rf_s, "--node", "review", "--revision", "9", "--json"]);
    assert_eq!(code, 0);
    let attr2 = serde_json::from_str::<Value>(&stdout).unwrap()["attempt"]["id"].as_str().unwrap().to_string();
    let (code, _, _) = run_cli(&[
        "bind",
        "--run",
        rf_s,
        "--attempt",
        &attr2,
        "--revision",
        "10",
        "--execution",
        r#"{"body":"reviewer-1","mode":"delegated"}"#,
        "--json",
    ]);
    assert_eq!(code, 0);
    write(root, ".tea-workflow/runs/cli-demo/r1/report.md", "lgtm");
    let (code, _, _) = run_cli(&[
        "complete",
        "--run",
        rf_s,
        "--attempt",
        &attr2,
        "--revision",
        "11",
        "--result",
        r#"{"outcome":"ok","outputs":{"report_ref":".tea-workflow/runs/cli-demo/r1/report.md"},"facts":{}}"#,
        "--json",
    ]);
    assert_eq!(code, 0);

    // 13. finish -> completed (rev 12 -> 13)
    let (code, stdout, _) = run_cli(&["finish", "--run", rf_s, "--revision", "12", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(serde_json::from_str::<Value>(&stdout).unwrap()["status"], "completed");

    // Mutating terminal run -> exit 3
    let (code, _, _) = run_cli(&["finish", "--run", rf_s, "--revision", "13", "--json"]);
    assert_eq!(code, 3);

    // 12. stop on a second run
    let (code, stdout, _) =
        run_cli(&["init", "--workflow", wf_s, "--repo-root", root_s, "--run-id", "r2", "--request", &req, "--json"]);
    assert_eq!(code, 0);
    let rf2 = root.join(serde_json::from_str::<Value>(&stdout).unwrap()["run_ref"].as_str().unwrap());
    let (code, stdout, _) =
        run_cli(&["stop", "--run", rf2.to_str().unwrap(), "--reason-ref", "stop.md", "--revision", "1", "--json"]);
    assert_eq!(code, 0);
    assert_eq!(serde_json::from_str::<Value>(&stdout).unwrap()["status"], "stopped");

    // 14. ledger
    let runs_root = root.join(".tea-workflow/runs");
    let (code, stdout, _) = run_cli(&["ledger", "--runs-root", runs_root.to_str().unwrap(), "--json"]);
    assert_eq!(code, 0);
    let led: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(led["runs_total"], 2);
    assert_eq!(led["scope_amendments"], 1);
    assert!(led.get("stages").is_none());

    // Unknown subcommands must be rejected by CLI
    for unknown in ["unknown-cmd", "nonexistent-subcommand"] {
        let (code, _, _) = run_cli(&[unknown]);
        assert_ne!(code, 0, "unknown subcommand {unknown} must be rejected");
    }

    // Unsupported run.json schema_version must fail-closed (exit 1)
    let unsupported = root.join("unsupported-run.json");
    fs::write(&unsupported, r#"{"schema_version":"unsupported.run.v0","status":"active"}"#).unwrap();
    let (code, _, stderr) = run_cli(&["status", "--run", unsupported.to_str().unwrap(), "--json"]);
    assert_eq!(code, 1);
    assert!(stderr.contains("unsupported run state schema_version"));
}
