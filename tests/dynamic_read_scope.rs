use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use tea_workflow::commands::{cmd_amend, cmd_begin, cmd_complete, cmd_init};
use tea_workflow::twl::compile_file;
use tempfile::TempDir;

const FLOW: &str = r#"
workflow "sample" {
  entry = [select, edit]
  node select {
    execution = "coordinator" skill = "select" outputs = ["files"]
    on "ok" -> inspect
  }
  node inspect {
    execution = "coordinator" skill = "inspect" readonly = true
    inputs { guide = "guide.md" }
    read_scope = ["common"]
    read_scope_from = upstream.outputs.files
    on "ok" -> finish
  }
  node edit { execution = "coordinator" skill = "edit" write_scope = request.scope on "ok" -> finish }
}
"#;
const MANIFEST: &str = ".tea-workflow/runs/sample/r1/paths.txt";
const OK: &str = r#"{"outcome":"ok"}"#;

fn write(root: &Path, name: &str, data: &str) {
    let file = root.join(name);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, data).unwrap();
}

fn init(root: &Path, workflow: &str, scope: &str) -> PathBuf {
    write(root, "wf.twl", workflow);
    write(root, "guide.md", "guide");
    write(root, "common", "data");
    write(root, "src/a", "original");
    let req = json!({"owner":"owner", "scope":[scope]});
    let res = cmd_init(root, &root.join("wf.twl"), "r1", &req.to_string(), false).unwrap();
    root.join(res["run_ref"].as_str().unwrap())
}

fn ready(root: &Path, scope: &str, text: &str) -> PathBuf {
    let run = init(root, FLOW, scope);
    cmd_begin(&run, "select", 1).unwrap();
    write(root, MANIFEST, text);
    let result = json!({"outcome":"ok","outputs":{"files":MANIFEST}});
    cmd_complete(&run, "select#1", &result.to_string(), None, 2, false).unwrap();
    run
}

#[test]
fn rejects_invalid_bindings_and_missing_upstream_outputs() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    for workflow in [
        FLOW.replace("upstream.outputs.files", "upstream.outputs.absent"),
        FLOW.replace("upstream.outputs.files", "request.scope"),
        FLOW.replace("upstream.outputs.files", "true"),
        FLOW.replace("[select, edit]", "[select, edit, inspect]"),
        FLOW.replace("on \"ok\" -> finish }", "on \"ok\" -> inspect }"),
    ] {
        write(root, "wf.twl", &workflow);
        let err = compile_file(root, &root.join("wf.twl")).unwrap_err();
        assert!(err.message.contains("upstream"), "{}", err.message);
    }
}

#[test]
fn duplicate_scope_sources_are_rejected_on_nodes_and_fanouts() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("wf.twl");
    for flow in [FLOW, BATCH] {
        let duplicate = flow.replace("read_scope_from =", "read_scope_from = true read_scope_from =");
        write(tmp.path(), "wf.twl", &duplicate);
        assert!(compile_file(tmp.path(), &path).unwrap_err().message.contains("duplicate read_scope_from"));
    }
}

#[test]
fn freezes_only_explicit_roots_and_ignores_unrelated_changes() {
    for text in [r#"["src/a", "./src/a"]"#, r#"{"files":["src/a"]}"#, "- `src/a`\r\n\n* src/a\n"] {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        let run = ready(root, "out", text);
        #[cfg(unix)]
        std::os::unix::fs::symlink("src", root.join("unrelated")).unwrap();
        let begun = cmd_begin(&run, "inspect", 3).unwrap();
        let expected = json!([MANIFEST, "common", "guide.md", "src/a"]);
        assert_eq!(begun["envelope"]["read_scope_manifest"], MANIFEST);
        assert_eq!(begun["envelope"]["read_scope"], expected);
        assert_eq!(begun["attempt"]["input_snapshot"]["refs"], expected);
        write(root, "src/b", "unrelated");
        let done = cmd_complete(&run, "inspect#1", OK, None, 4, false).unwrap();
        assert_eq!(done["finish_reached"], true);
    }
}

#[test]
fn invalid_manifests_do_not_start_an_attempt_or_change_the_run() {
    for text in [
        "",
        "[]",
        "{}",
        "[",
        "[1]",
        r#"[["src/a"]]"#,
        r#"["src/a", ""]"#,
        "missing",
        "../src",
        "/src",
        "a:b",
        "a\\b",
        "src/\0a",
    ] {
        let tmp = TempDir::new().unwrap();
        let run = ready(tmp.path(), "out", text);
        let before = fs::read(&run).unwrap();
        assert!(cmd_begin(&run, "inspect", 3).is_err(), "accepted {text:?}");
        assert_eq!(fs::read(&run).unwrap(), before);
    }
}

#[cfg(unix)]
#[test]
fn explicit_or_nested_symlinks_are_rejected() {
    for text in ["src/link", "src", "src/link/a"] {
        let tmp = TempDir::new().unwrap();
        let run = ready(tmp.path(), "out", text);
        std::os::unix::fs::symlink(".", tmp.path().join("src/link")).unwrap();
        assert!(cmd_begin(&run, "inspect", 3).unwrap_err().message.contains("symlink"));
    }
}

#[test]
fn manifest_is_bound_at_activation_and_drift_invalidates_the_attempt() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let run = ready(root, "out", "src");
    write(root, MANIFEST, "common");
    assert!(cmd_begin(&run, "inspect", 3).unwrap_err().message.contains("manifest changed"));
    write(root, MANIFEST, "src");
    for i in 0..5 {
        let rev = 3 + i * 2;
        let begin = cmd_begin(&run, "inspect", rev).unwrap();
        match i {
            0 => write(root, "src/a", "changed"),
            1 => write(root, "src/b", "added"),
            2 => fs::remove_file(root.join("src/b")).unwrap(),
            3 => {
                fs::remove_file(root.join("src/a")).unwrap();
                fs::create_dir(root.join("src/a")).unwrap();
            }
            _ => write(root, MANIFEST, "common"),
        }
        let id = begin["attempt"]["id"].as_str().unwrap();
        let res = cmd_complete(&run, id, OK, None, rev + 1, false).unwrap();
        assert_eq!(res["attempt"]["invalidation_reason"], "input_drift");
    }
}

#[test]
fn ignored_directory_names_do_not_hide_regular_files_or_type_changes() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let run = ready(root, "out", "src");
    write(root, "src/target", "one");
    write(root, "src/dist/data", "ignored");
    for i in 0..3 {
        let rev = 3 + i * 2;
        let attempt = cmd_begin(&run, "inspect", rev).unwrap();
        match i {
            0 => write(root, "src/target", "two"),
            1 => {
                fs::remove_file(root.join("src/target")).unwrap();
                write(root, "src/target/data", "ignored");
            }
            _ => write(root, "src/dist/data", "updated"),
        }
        let id = attempt["attempt"]["id"].as_str().unwrap();
        let res = cmd_complete(&run, id, OK, None, rev + 1, false).unwrap();
        if i == 2 {
            assert_eq!(res["finish_reached"], true);
        } else {
            assert_eq!(res["attempt"]["invalidation_reason"], "input_drift");
        }
    }
}

#[test]
fn writers_and_amendments_use_the_frozen_read_set_in_both_directions() {
    for scope in ["src", "guide.md", MANIFEST] {
        for (first, second) in [("inspect", "edit"), ("edit", "inspect")] {
            let tmp = TempDir::new().unwrap();
            let run = ready(tmp.path(), scope, "src/a");
            cmd_begin(&run, first, 3).unwrap();
            assert!(cmd_begin(&run, second, 4).unwrap_err().message.contains("scope conflict"));
        }
    }
    let tmp = TempDir::new().unwrap();
    let run = ready(tmp.path(), "out", "src");
    cmd_begin(&run, "inspect", 3).unwrap();
    cmd_begin(&run, "edit", 4).unwrap();
    write(tmp.path(), MANIFEST, "guide.md");
    let before = fs::read(&run).unwrap();
    let err = cmd_amend(&run, &["src/new".into()], "guide.md", 5).unwrap_err();
    assert!(err.message.contains("scope conflict"));
    assert_eq!(fs::read(&run).unwrap(), before);
}

#[test]
fn static_scope_still_excludes_run_state_from_directory_walks() {
    let tmp = TempDir::new().unwrap();
    let flow = FLOW
        .replace("read_scope_from = upstream.outputs.files", "")
        .replace("[\"common\"]", r#"[".tea-workflow/runs/sample/r1"]"#);
    let run = init(tmp.path(), &flow, "out");
    cmd_begin(&run, "select", 1).unwrap();
    write(tmp.path(), MANIFEST, "src");
    let payload = json!({"outcome":"ok","outputs":{"files":MANIFEST}});
    cmd_complete(&run, "select#1", &payload.to_string(), None, 2, false).unwrap();
    cmd_begin(&run, "inspect", 3).unwrap();
    assert_eq!(cmd_complete(&run, "inspect#1", OK, None, 4, false).unwrap()["finish_reached"], true);
}

#[test]
fn live_state_cannot_be_part_of_a_manifest_snapshot() {
    for member in [
        ".tea-workflow/runs",
        ".tea-workflow/runs/sample",
        ".tea-workflow/runs/sample/r1",
        ".tea-workflow/runs/sample/r1/run.json",
    ] {
        let tmp = TempDir::new().unwrap();
        let run = ready(tmp.path(), "out", member);
        let before = fs::read(&run).unwrap();
        let err = cmd_begin(&run, "inspect", 3).unwrap_err();
        assert!(err.message.contains("current run state"));
        assert_eq!(fs::read(&run).unwrap(), before);
    }
}

#[test]
fn explicit_evidence_under_runs_is_frozen_and_protected_from_readonly_outputs() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let dir = ".tea-workflow/runs/sample/r1/proofs";
    let file = format!("{dir}/report");
    let run = ready(root, "out", dir);
    write(root, &file, "evidence");
    cmd_begin(&run, "inspect", 3).unwrap();
    for path in [MANIFEST, &file] {
        let payload = json!({"outcome":"ok","outputs":{"report":path}});
        let err = cmd_complete(&run, "inspect#1", &payload.to_string(), None, 4, false).unwrap_err();
        assert!(err.message.contains("readonly"));
    }
    write(root, &file, "changed");
    let done = cmd_complete(&run, "inspect#1", OK, None, 4, false).unwrap();
    assert_eq!(done["attempt"]["invalidation_reason"], "input_drift");
}

const BATCH: &str = r#"
workflow "sample" {
  entry = select
  node select {
    execution = "coordinator" skill = "select" outputs = ["files"] facts { items: list }
    max_visits = 2 on "ok" -> work
  }
  fanout work {
    execution = "coordinator" skill = "work" readonly = true max_visits = 2
    read_scope_from = upstream.outputs.files items = facts.items join = collect
  }
  node collect {
    execution = "coordinator" skill = "collect" max_visits = 2
    on "ok" when node.select.visits == 1 -> select
    on "ok" -> finish
  }
}
"#;

fn dispatch(run: &Path, rev: u64, manifest: &str, items: Value) {
    let started = cmd_begin(run, "select", rev).unwrap();
    let payload = json!({"outcome":"ok","outputs":{"files":manifest},"facts":{"items":items}});
    let id = started["attempt"]["id"].as_str().unwrap();
    cmd_complete(run, id, &payload.to_string(), None, rev + 1, false).unwrap();
}

#[test]
fn fanout_items_cannot_replace_explicit_inputs() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let flow = BATCH.replace("join = collect", r#"join = collect inputs { guide = "guide.md" }"#);
    let run = init(root, &flow, "out");
    write(root, MANIFEST, "src/a");
    cmd_begin(&run, "select", 1).unwrap();
    let before = fs::read(&run).unwrap();
    for inputs in [json!({"guide":"common"}), json!({"extra":["common"],"extra[0]":"guide.md"})] {
        let result =
            json!({"outcome":"ok","outputs":{"files":MANIFEST},"facts":{"items":[{"id":"a","inputs":inputs}]}});
        let err = cmd_complete(&run, "select#1", &result.to_string(), None, 2, false).unwrap_err();
        assert!(err.message.contains("duplicate fanout input"));
        assert_eq!(fs::read(&run).unwrap(), before);
    }
    let payload =
        json!({"outcome":"ok","outputs":{"files":MANIFEST},"facts":{"items":[{"id":"a","inputs":{"extra":"common"}}]}});
    cmd_complete(&run, "select#1", &payload.to_string(), None, 2, false).unwrap();
    let begin = cmd_begin(&run, "work[a]", 3).unwrap();
    assert_eq!(begin["envelope"]["read_scope"], json!([MANIFEST, "common", "guide.md", "src/a"]));
}

#[test]
fn fanout_additions_cannot_replace_common_members_and_sibling_drift_blocks() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let run = init(root, BATCH, "out");
    write(root, MANIFEST, "src/a");
    dispatch(&run, 1, MANIFEST, json!([{"id":"a","read_scope":["common"]},{"id":"b"}]));
    let a = cmd_begin(&run, "work[a]", 3).unwrap();
    assert_eq!(a["envelope"]["read_scope"], json!([MANIFEST, "common", "src/a"]));
    cmd_begin(&run, "work[b]", 4).unwrap();
    cmd_complete(&run, "work[a]#1", OK, None, 5, false).unwrap();
    write(root, "src/a", "drift");
    let result = cmd_complete(&run, "work[b]#1", OK, None, 6, false).unwrap();
    assert_eq!(result["block_reason"], "batch_input_drift");
}

#[test]
fn fanout_round_rebinds_to_new_manifest_without_stale_members() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let run = init(root, BATCH, "out");
    write(root, MANIFEST, "src/a");
    dispatch(&run, 1, MANIFEST, json!([{"id":"a"}]));
    cmd_begin(&run, "work[a]", 3).unwrap();
    cmd_complete(&run, "work[a]#1", OK, None, 4, false).unwrap();
    cmd_begin(&run, "collect", 5).unwrap();
    cmd_complete(&run, "collect#1", OK, None, 6, false).unwrap();
    let next = ".tea-workflow/runs/sample/r1/new.txt";
    write(root, next, "common");
    dispatch(&run, 7, next, json!([{"id":"a"}]));
    let a = cmd_begin(&run, "work[a]", 9).unwrap();
    assert_eq!(a["envelope"]["read_scope"], json!([next, "common"]));
    let state: Value = serde_json::from_slice(&fs::read(&run).unwrap()).unwrap();
    let attempts = &state["nodes"]["work[a]"]["attempts"];
    assert_eq!(attempts[0]["input_snapshot"]["read_scope_manifest"], MANIFEST);
    assert_eq!(attempts[1]["input_snapshot"]["read_scope_manifest"], next);
}
