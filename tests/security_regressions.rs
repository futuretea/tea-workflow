use serde_json::json;
use std::fs;
use std::path::Path;
#[cfg(unix)]
use tea_workflow::commands::{cmd_amend, cmd_status, cmd_stop};
use tea_workflow::commands::{cmd_begin, cmd_complete, cmd_init};
use tea_workflow::twl::compile_file;
use tempfile::TempDir;

fn write(root: &Path, rel: &str, content: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, content).unwrap();
}

#[test]
fn enforces_passive_control_plane_zero_subprocess_in_src() {
    let src_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    fn scan(dir: &Path) {
        for entry in fs::read_dir(dir).unwrap() {
            let p = entry.unwrap().path();
            if p.is_dir() {
                scan(&p);
            } else if p.extension().and_then(|e| e.to_str()) == Some("rs") {
                let text = fs::read_to_string(&p).unwrap();
                assert!(!text.contains("std::process::Command"), "forbidden Command execution in {}", p.display());
            }
        }
    }
    scan(&src_dir);
}

#[test]
fn rejects_unsafe_import_paths_and_fanout_item_injection() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    let abs_in_repo = format!(" {}/ok.twl", root.display());
    write(
        root,
        "ok.twl",
        "template t() { entry = a\n node a { execution = \"coordinator\" skill = \"s\" on \"ok\" -> exit } }\n",
    );
    for bad_import in [
        "../escape.twl",
        "/etc/passwd",
        "C:\\evil.twl",
        "lib\\a.twl",
        "bad\x07.twl",
        "'../escape.twl'",
        "`../escape.twl`",
        " /etc/passwd",
        abs_in_repo.as_str(),
    ] {
        write(
            root,
            "bad.twl",
            &format!(
                "import \"{bad_import}\" as x\nworkflow \"w\" {{ entry = a\n node a {{ execution = \"coordinator\"\n skill = \"s\"\n on \"ok\" -> finish }} }}\n"
            ),
        );
        assert!(compile_file(root, &root.join("bad.twl")).is_err(), "import '{bad_import}' must be rejected");
    }

    // Fanout item injection: unknown key, readonly write_scope escalation, scope escape, scalar in inputs
    write(root, "docs/ok.md", "ok");
    write(
        root,
        "fan.twl",
        r#"
workflow "fan-sec" {
  entry = seed
  node seed {
    execution = "coordinator"
    skill     = "s"
    facts { items: list }
    on "ok" -> w
  }
  fanout w {
    items      = facts.items
    join       = done
    execution  = "delegated"
    skill      = "w"
    read_scope = ["docs"]
    readonly   = true
  }
  node done { execution = "coordinator" skill = "s" on "ok" -> finish }
}
"#,
    );
    let req = json!({"owner":"coord","scope":["docs"],"params":{}}).to_string();
    let init = cmd_init(root, &root.join("fan.twl"), "r1", &req, false).unwrap();
    let rf = root.join(init["run_ref"].as_str().unwrap());
    let b = cmd_begin(&rf, "seed", 1).unwrap();
    let att = b["attempt"]["id"].as_str().unwrap().to_string();

    for bad_items in [
        json!([{"id":"a","unknown_key":1}]),
        json!([{"id":"a","write_scope":["docs"]}]),
        json!([{"id":"../bad"}]),
        json!([{"id":"a"},{"id":"a"}]),
        json!([{"id":"a","inputs":{"count":42}}]),
        json!([{"id":"a","inputs":{"f":"'../secret.txt'"}}]),
        json!([]),
    ] {
        assert!(
            cmd_complete(
                &rf,
                &att,
                &json!({"outcome":"ok","outputs":{},"facts":{"items":bad_items}}).to_string(),
                None,
                2,
                false
            )
            .is_err(),
            "malicious fanout items {bad_items} must be rejected"
        );
    }

    #[cfg(unix)]
    {
        let outside = TempDir::new().unwrap();
        let ext = outside.path().join("ext.md");
        fs::write(&ext, "external").unwrap();
        std::os::unix::fs::symlink(&ext, root.join("docs/sym_in.md")).unwrap();
        assert!(
            cmd_complete(
                &rf,
                &att,
                &json!({"outcome":"ok","outputs":{},"facts":{"items":[{"id":"a","inputs":{"f":"docs/sym_in.md"}}]}})
                    .to_string(),
                None,
                2,
                false
            )
            .is_err(),
            "symlinked fanout item input must be rejected before committing run.json"
        );
        assert_eq!(cmd_status(&rf).unwrap()["revision"], 2, "failed fanout complete must not mutate revision");
    }
}

#[cfg(unix)]
#[test]
fn rejects_symlinks_on_run_state_lock_inputs_outputs_amend_stop_and_sets_0600_mode() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let tmp = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    let root = tmp.path();
    let secret = outside.path().join("secret.txt");
    fs::write(&secret, "top-secret").unwrap();

    write(root, "docs/in.md", "safe input");
    write(
        root,
        "sec.twl",
        r#"
workflow "sec" {
  entry = a
  node a {
    execution   = "coordinator"
    skill       = "s"
    inputs { inp = "docs/in.md" }
    outputs     = ["out"]
    write_scope = ["docs"]
    on "ok" -> finish
  }
}
"#,
    );
    let req = json!({"owner":"coord","scope":["docs"],"params":{}}).to_string();
    let init = cmd_init(root, &root.join("sec.twl"), "r1", &req, false).unwrap();
    let rf = root.join(init["run_ref"].as_str().unwrap());

    // Verify 0o600 permissions on run.json and .run.lock
    let run_mode = fs::metadata(&rf).unwrap().permissions().mode() & 0o777;
    assert_eq!(run_mode, 0o600, "run.json must be 0o600");
    let lock_path = rf.with_file_name(".run.lock");
    let lock_mode = fs::metadata(&lock_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(lock_mode, 0o600, ".run.lock must be 0o600");

    // Symlink output, amend source_ref, stop reason_ref must be rejected
    symlink(&secret, root.join("docs/sym_out.md")).unwrap();
    assert!(cmd_amend(&rf, &["src".into()], "docs/sym_out.md", 1).is_err());
    assert!(cmd_stop(&rf, "docs/sym_out.md", 1).is_err());
    let b = cmd_begin(&rf, "a", 1).unwrap();
    assert!(
        cmd_complete(
            &rf,
            b["attempt"]["id"].as_str().unwrap(),
            &json!({"outcome":"ok","outputs":{"out":"docs/sym_out.md"},"facts":{}}).to_string(),
            None,
            2,
            false
        )
        .is_err()
    );

    // Symlink .run.lock rejected
    fs::remove_file(&lock_path).unwrap();
    symlink(&secret, &lock_path).unwrap();
    assert!(cmd_amend(&rf, &["src".into()], "docs/in.md", 2).is_err());
    fs::remove_file(&lock_path).unwrap();

    // Symlink run.json rejected
    let sym_run = root.join("sym-run.json");
    symlink(&rf, &sym_run).unwrap();
    assert!(cmd_status(&sym_run).is_err());

    // Symlinked parent dir inside repo pointing to run dir must be rejected on status & write commands
    let sym_dir = root.join("sym-run-dir");
    symlink(rf.parent().unwrap(), &sym_dir).unwrap();
    assert!(cmd_status(&sym_dir.join("run.json")).is_err());
    assert!(cmd_begin(&sym_dir.join("run.json"), "a", 2).is_err());

    // Existing-run write command on unverified external file must fail BEFORE creating .run.lock
    let ext_dir = TempDir::new().unwrap();
    let ext_run = ext_dir.path().join("run.json");
    fs::write(&ext_run, "{}").unwrap();
    assert!(cmd_begin(&ext_run, "a", 1).is_err());
    assert!(!ext_dir.path().join(".run.lock").exists(), "must not create .run.lock before verifying run state");
}

#[cfg(unix)]
#[test]
fn rejects_symlinked_runs_dir_on_init_with_zero_external_writes() {
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    let root = tmp.path();
    write(
        root,
        "wf.twl",
        r#"
workflow "sym-init" {
  entry = a
  node a { execution = "coordinator" skill = "s" on "ok" -> finish }
}
"#,
    );
    fs::create_dir_all(root.join(".tea-workflow")).unwrap();
    symlink(outside.path(), root.join(".tea-workflow/runs")).unwrap();

    let req = json!({"owner":"coord","scope":["docs"],"params":{}}).to_string();
    assert!(cmd_init(root, &root.join("wf.twl"), "r1", &req, false).is_err(), "symlinked runs_dir must fail init");
    assert_eq!(
        fs::read_dir(outside.path()).unwrap().count(),
        0,
        "symlinked runs_dir must create zero dirs/locks/files outside repo_root"
    );
}
