use std::fs;
use std::path::Path;
use tea_workflow::ir::{DistinctFromExpr, EdgeTarget, IR_SCHEMA_VERSION, InputBinding};
use tea_workflow::twl::compile_file;
use tempfile::TempDir;

fn write(root: &Path, rel: &str, content: &str) {
    let p = root.join(rel);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(p, content).unwrap();
}

#[test]
fn compiles_two_level_nested_templates_with_exit_rewiring_deterministically() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    write(
        root,
        "lib/inner.twl",
        r#"
template write_and_check(w_skill, r_skill, rounds = 2) {
  entry = write
  node write {
    execution   = "coordinator"
    skill       = w_skill
    outputs     = ["doc_ref"]
    write_scope = ["docs"]
    max_visits  = rounds
    on "ok" -> review
  }
  node review {
    execution     = "delegated"
    skill         = r_skill
    inputs {
      doc = node.write.outputs.doc_ref
    }
    outputs       = ["report_ref"]
    read_scope    = ["docs"]
    readonly      = true
    distinct_from = [run.owner, node.write.executors, self.prior_executors]
    max_visits    = rounds
    facts {
      verdict: enum("pass", "fail")
      blockers: int
    }
    on "ok" when facts.verdict == "pass" && facts.blockers == 0 -> exit cost 1
    on "ok" -> write cost 1
  }
}
"#,
    );

    write(
        root,
        "lib/outer.twl",
        r#"
import "./inner.twl" as inner

template delivery_pair(w_skill, r_skill) {
  entry = stage1.entry
  use inner.write_and_check as stage1 {
    w_skill = w_skill
    r_skill = r_skill
    rounds  = 3
  }
  on stage1.exit -> stage2.entry

  use inner.write_and_check as stage2 {
    w_skill = w_skill
    r_skill = r_skill
    rounds  = 2
  }
  on stage2.exit when node.stage2.review.facts.verdict == "pass" -> exit cost 2
}
"#,
    );

    write(
        root,
        "workflows/main.twl",
        r#"
import "lib/outer.twl" as outer

workflow "nested-demo" {
  runs_dir = ".tea-workflow/runs"
  budget   = 6
  entry    = flow.entry

  request {
    required = ["spec_ref"]
    types {
      spec_ref: path
    }
    meta { owner_team = "core" }
  }

  use outer.delivery_pair as flow {
    w_skill = "author"
    r_skill = "reviewer"
  }
  on flow.exit -> finish

  meta { tier = "v1" }
}
"#,
    );

    let ir1 = compile_file(root, &root.join("workflows/main.twl")).expect("valid nested TWL must compile");
    let ir2 = compile_file(root, &root.join("workflows/main.twl")).expect("must compile deterministically");
    assert_eq!(serde_json::to_string(&ir1).unwrap(), serde_json::to_string(&ir2).unwrap());
    assert_eq!(ir1.schema_version, IR_SCHEMA_VERSION);
    assert_eq!(ir1.entry, vec!["flow.stage1.write"]);
    assert_eq!(ir1.meta.get("tier").and_then(|v| v.as_str()), Some("v1"));

    // Verify namespaced input & distinct_from remapping without collision between stage1 and stage2
    let s1_rev = ir1.nodes.get("flow.stage1.review").expect("stage1.review present");
    assert_eq!(
        s1_rev.inputs.get("doc"),
        Some(&InputBinding::NodeOutput { node_id: "flow.stage1.write".into(), output_key: "doc_ref".into() })
    );
    assert!(s1_rev.distinct_from.contains(&DistinctFromExpr::NodeExecutors { node_id: "flow.stage1.write".into() }));
    assert_eq!(s1_rev.edges[0].target, EdgeTarget::Node { node_id: "flow.stage2.write".into() });
    assert_eq!(s1_rev.edges[0].cost, 1);

    let s2_rev = ir1.nodes.get("flow.stage2.review").expect("stage2.review present");
    assert_eq!(s2_rev.edges[0].target, EdgeTarget::Finish);
    assert_eq!(s2_rev.edges[0].cost, 3); // 1 (inner) + 2 (outer) + 0 (workflow)
    assert!(s2_rev.edges[0].condition.is_some());
}

#[test]
fn test_i9_static_closure_path_safety_and_strict_fields() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    // 1. Parent traversal '..' import
    write(
        root,
        "parent.twl",
        "import \"../secret.twl\" as s\nworkflow \"x\" { entry = a\n node a { execution = \"coordinator\"\n skill = \"s\"\n on \"ok\" -> finish } }\n",
    );
    let err = compile_file(root, &root.join("parent.twl")).expect_err(".. import must be rejected");
    assert!(err.issues.iter().any(|i| i.code == "unsafe-import-path"));

    // 2. Absolute import path
    write(
        root,
        "abs.twl",
        "import \"/etc/passwd\" as s\nworkflow \"x\" { entry = a\n node a { execution = \"coordinator\"\n skill = \"s\"\n on \"ok\" -> finish } }\n",
    );
    assert!(compile_file(root, &root.join("abs.twl")).is_err());

    // 3. Symlink import target
    #[cfg(unix)]
    {
        let outside = TempDir::new().unwrap();
        let target = outside.path().join("outside.twl");
        fs::write(
            &target,
            "template t() { entry = a\n node a { execution = \"coordinator\"\n skill = \"s\"\n on \"ok\" -> exit } }\n",
        )
        .unwrap();
        std::os::unix::fs::symlink(&target, root.join("sym.twl")).unwrap();
        write(
            root,
            "use_sym.twl",
            "import \"./sym.twl\" as s\nworkflow \"x\" { entry = m.entry\n use s.t as m {}\n on m.exit -> finish }\n",
        );
        assert!(compile_file(root, &root.join("use_sym.twl")).is_err());
    }

    // 4. Cyclic import
    write(
        root,
        "a.twl",
        "import \"./b.twl\" as b\nworkflow \"x\" { entry = n\n node n { execution = \"coordinator\"\n skill = \"s\"\n on \"ok\" -> finish } }\n",
    );
    write(
        root,
        "b.twl",
        "import \"./a.twl\" as a\ntemplate t() { entry = n\n node n { execution = \"coordinator\"\n skill = \"s\"\n on \"ok\" -> exit } }\n",
    );
    let cyc = compile_file(root, &root.join("a.twl")).expect_err("cyclic import must fail");
    assert!(cyc.issues.iter().any(|i| i.code == "cyclic-import"));

    // 5. Unwired template exit
    write(
        root,
        "unwired.twl",
        r#"
template t() {
  entry = a
  node a { execution = "coordinator" skill = "s" on "ok" -> exit }
}
workflow "x" {
  entry = m.entry
  use t as m {}
}
"#,
    );
    let unwired = compile_file(root, &root.join("unwired.twl")).expect_err("unwired exit must fail");
    assert!(unwired.issues.iter().any(|i| i.code == "unwired-template-exit"));
}

#[test]
fn rejects_non_path_request_in_inputs_coordinator_distinct_and_readonly_violations() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    // Non-path request param bound into inputs
    write(
        root,
        "scalar_in.twl",
        r#"
workflow "x" {
  entry = a
  request {
    types { mode: string }
  }
  node a {
    execution = "coordinator"
    skill     = "s"
    inputs { m = request.mode }
    on "ok" -> finish
  }
}
"#,
    );
    let err = compile_file(root, &root.join("scalar_in.twl")).expect_err("non-path request input must fail");
    assert!(err.issues.iter().any(|i| i.code == "invalid-input-binding"));

    // Coordinator with run.owner in distinct_from
    write(
        root,
        "coord_distinct.twl",
        r#"
workflow "x" {
  entry = a
  node a {
    execution     = "coordinator"
    skill         = "s"
    distinct_from = [run.owner]
    on "ok" -> finish
  }
}
"#,
    );
    let err = compile_file(root, &root.join("coord_distinct.twl"))
        .expect_err("coordinator distinct_from run.owner must fail");
    assert!(err.issues.iter().any(|i| i.code == "invalid-distinct-from"));

    // readonly = true with non-empty write_scope or empty read_scope
    write(
        root,
        "ro_write.twl",
        r#"
workflow "x" {
  entry = a
  node a {
    execution   = "delegated"
    skill       = "s"
    read_scope  = ["docs"]
    write_scope = ["docs"]
    readonly    = true
    on "ok" -> finish
  }
}
"#,
    );
    let err = compile_file(root, &root.join("ro_write.twl")).expect_err("readonly with write_scope must fail");
    assert!(err.issues.iter().any(|i| i.code == "invalid-readonly-scope"));

    write(
        root,
        "ro_empty_read.twl",
        r#"
workflow "x" {
  entry = a
  node a {
    execution = "delegated"
    skill     = "s"
    readonly  = true
    on "ok" -> finish
  }
}
"#,
    );
    let err = compile_file(root, &root.join("ro_empty_read.twl")).expect_err("readonly without read_scope must fail");
    assert!(err.issues.iter().any(|i| i.code == "invalid-readonly-scope"));
}

#[test]
fn enforces_depth_node_and_edge_expansion_hard_caps() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    // Recursive template exceeding depth 16
    write(
        root,
        "deep.twl",
        r#"
template rec() {
  entry = sub.entry
  use rec as sub {}
  on sub.exit -> exit
}
workflow "x" {
  entry = top.entry
  use rec as top {}
  on top.exit -> finish
}
"#,
    );
    let err = compile_file(root, &root.join("deep.twl")).expect_err("deep recursion must fail");
    assert!(err.issues.iter().any(|i| i.code == "depth-limit-exceeded"));

    // Combinatorial exit rewiring exceeding 1024 edges (4 * 4 * 4 * 4 * 4 = 1024 + extra)
    write(
        root,
        "edges.twl",
        r#"
template leaf() {
  entry = a
  node a {
    execution = "coordinator"
    skill = "s"
    on "ok" when facts.v == 1 -> exit
    on "ok" when facts.v == 2 -> exit
    on "ok" when facts.v == 3 -> exit
    on "ok" when facts.v == 4 -> exit
    on "ok" -> exit
  }
}
template layer1() {
  entry = sub.entry
  use leaf as sub {}
  on sub.exit when facts.v == 1 -> exit
  on sub.exit when facts.v == 2 -> exit
  on sub.exit when facts.v == 3 -> exit
  on sub.exit when facts.v == 4 -> exit
  on sub.exit -> exit
}
template layer2() {
  entry = sub.entry
  use layer1 as sub {}
  on sub.exit when facts.v == 1 -> exit
  on sub.exit when facts.v == 2 -> exit
  on sub.exit when facts.v == 3 -> exit
  on sub.exit when facts.v == 4 -> exit
  on sub.exit -> exit
}
template layer3() {
  entry = sub.entry
  use layer2 as sub {}
  on sub.exit when facts.v == 1 -> exit
  on sub.exit when facts.v == 2 -> exit
  on sub.exit when facts.v == 3 -> exit
  on sub.exit when facts.v == 4 -> exit
  on sub.exit -> exit
}
workflow "edge-bomb" {
  entry = top.entry
  use layer3 as top {}
  on top.exit when facts.v == 1 -> finish
  on top.exit -> finish
}
"#,
    );
    let err = compile_file(root, &root.join("edges.twl")).expect_err("edge explosion > 1024 must fail");
    assert!(err.issues.iter().any(|i| i.code == "edge-limit-exceeded"));

    // Node expansion cap (> 256 nodes): 17 instances * 16 nodes = 272 > 256
    let mut node_bomb = String::from("template block16() {\n  entry = n0\n");
    for i in 0..16 {
        let next = if i + 1 < 16 { format!("n{}", i + 1) } else { "exit".into() };
        node_bomb
            .push_str(&format!("  node n{i} {{ execution = \"coordinator\" skill = \"s\" on \"ok\" -> {next} }}\n"));
    }
    node_bomb.push_str("}\nworkflow \"node-bomb\" {\n  entry = u0.entry\n");
    for i in 0..17 {
        node_bomb.push_str(&format!("  use block16 as u{i} {{}}\n"));
        let next = if i + 1 < 17 { format!("u{}.entry", i + 1) } else { "finish".into() };
        node_bomb.push_str(&format!("  on u{i}.exit -> {next}\n"));
    }
    node_bomb.push_str("}\n");
    write(root, "node_bomb.twl", &node_bomb);
    let err = compile_file(root, &root.join("node_bomb.twl")).expect_err("node explosion > 256 must fail");
    assert!(err.issues.iter().any(|i| i.code == "node-limit-exceeded"));

    // Intermediate exit-rule multiplication inside collect_exit_rules_for_use (5^5 = 3125 > 1024, even with no leaf -> exit)
    write(
        root,
        "exit_mult.twl",
        r#"
template leaf() {
  entry = a
  node a { execution = "coordinator" skill = "s" on "ok" -> finish }
}
template m1() {
  entry = sub.entry
  use leaf as sub {}
  on sub.exit when facts.v == 1 -> exit
  on sub.exit when facts.v == 2 -> exit
  on sub.exit when facts.v == 3 -> exit
  on sub.exit when facts.v == 4 -> exit
  on sub.exit -> exit
}
template m2() {
  entry = sub.entry
  use m1 as sub {}
  on sub.exit when facts.v == 1 -> exit
  on sub.exit when facts.v == 2 -> exit
  on sub.exit when facts.v == 3 -> exit
  on sub.exit when facts.v == 4 -> exit
  on sub.exit -> exit
}
template m3() {
  entry = sub.entry
  use m2 as sub {}
  on sub.exit when facts.v == 1 -> exit
  on sub.exit when facts.v == 2 -> exit
  on sub.exit when facts.v == 3 -> exit
  on sub.exit when facts.v == 4 -> exit
  on sub.exit -> exit
}
template m4() {
  entry = sub.entry
  use m3 as sub {}
  on sub.exit when facts.v == 1 -> exit
  on sub.exit when facts.v == 2 -> exit
  on sub.exit when facts.v == 3 -> exit
  on sub.exit when facts.v == 4 -> exit
  on sub.exit -> exit
}
template m5() {
  entry = sub.entry
  use m4 as sub {}
  on sub.exit when facts.v == 1 -> exit
  on sub.exit when facts.v == 2 -> exit
  on sub.exit when facts.v == 3 -> exit
  on sub.exit when facts.v == 4 -> exit
  on sub.exit -> exit
}
workflow "exit-mult" {
  entry = top.entry
  use m5 as top {}
  on top.exit -> finish
}
"#,
    );
    let err = compile_file(root, &root.join("exit_mult.twl")).expect_err("exit-rule amplification must fail closed");
    assert!(err.issues.iter().any(|i| i.code == "edge-limit-exceeded"));

    // Template parameter ValueExpr amplification (4^10 = 1,048,576 nodes -> rejected at > 1024)
    let mut val_bomb = String::from(
        "template v0(x) {\n  entry = a\n  node a { execution = \"coordinator\" skill = \"s\" meta { v = x } on \"ok\" -> exit }\n}\n",
    );
    for i in 1..=10 {
        val_bomb.push_str(&format!(
            "template v{i}(x) {{\n  entry = sub.entry\n  use v{} as sub {{ x = [x, x, x, x] }}\n  on sub.exit -> exit\n}}\n",
            i - 1
        ));
    }
    val_bomb.push_str(
        "workflow \"val-bomb\" {\n  entry = top.entry\n  use v10 as top { x = \"a\" }\n  on top.exit -> finish\n}\n",
    );
    write(root, "val_bomb.twl", &val_bomb);
    let err = compile_file(root, &root.join("val_bomb.twl")).expect_err("parameter value bomb must fail closed");
    assert!(err.issues.iter().any(|i| i.code == "value-limit-exceeded"));
}

#[test]
fn rejects_nested_unwired_exit_workflow_exit_unknown_use_and_wrapped_paths() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    // 1. Nested unwired template exit (inner -> exit, outer forwards on sub.exit -> exit, workflow omits on top.exit)
    write(
        root,
        "nested_unwired.twl",
        r#"
template sub() {
  entry = a
  node a { execution = "coordinator" skill = "s" on "ok" -> exit }
}
template top() {
  entry = s.entry
  use sub as s {}
  on s.exit -> exit
}
workflow "x" {
  entry = t.entry
  use top as t {}
}
"#,
    );
    let err = compile_file(root, &root.join("nested_unwired.twl")).expect_err("nested unwired exit must fail");
    assert!(err.issues.iter().any(|i| i.code == "unwired-template-exit"));

    // 2. Workflow-level node -> exit
    write(
        root,
        "wf_node_exit.twl",
        r#"
workflow "x" {
  entry = a
  node a { execution = "coordinator" skill = "s" on "ok" -> exit }
}
"#,
    );
    let err = compile_file(root, &root.join("wf_node_exit.twl")).expect_err("workflow node -> exit must fail");
    assert!(err.issues.iter().any(|i| i.code == "invalid-target"));

    // 3. Workflow-level on m.exit -> exit
    write(
        root,
        "wf_use_exit.twl",
        r#"
template t() {
  entry = a
  node a { execution = "coordinator" skill = "s" on "ok" -> exit }
}
workflow "x" {
  entry = m.entry
  use t as m {}
  on m.exit -> exit
}
"#,
    );
    let err = compile_file(root, &root.join("wf_use_exit.twl")).expect_err("workflow on m.exit -> exit must fail");
    assert!(err.issues.iter().any(|i| i.code == "invalid-target"));

    // 4. Undeclared on ghost.exit -> finish
    write(
        root,
        "ghost_use.twl",
        r#"
workflow "x" {
  entry = a
  node a { execution = "coordinator" skill = "s" on "ok" -> finish }
  on ghost.exit -> finish
}
"#,
    );
    let err = compile_file(root, &root.join("ghost_use.twl")).expect_err("undeclared on ghost.exit must fail");
    assert!(err.issues.iter().any(|i| i.code == "unknown-use"));

    // 5. Quote/backtick/space-wrapped '..' and absolute paths in inputs & read_scope
    for bad_path in ["'../etc/passwd'", "`../etc/passwd`", "'/etc/passwd'", " /etc/passwd"] {
        write(
            root,
            "wrapped_in.twl",
            &format!(
                "workflow \"x\" {{\n  entry = a\n  node a {{\n    execution = \"coordinator\"\n    skill = \"s\"\n    inputs {{ f = \"{bad_path}\" }}\n    on \"ok\" -> finish\n  }}\n}}\n"
            ),
        );
        assert!(compile_file(root, &root.join("wrapped_in.twl")).is_err(), "wrapped input '{bad_path}' must fail");
        write(
            root,
            "wrapped_scope.twl",
            &format!(
                "workflow \"x\" {{\n  entry = a\n  node a {{\n    execution = \"delegated\"\n    skill = \"s\"\n    read_scope = [\"{bad_path}\"]\n    on \"ok\" -> finish\n  }}\n}}\n"
            ),
        );
        assert!(compile_file(root, &root.join("wrapped_scope.twl")).is_err(), "wrapped scope '{bad_path}' must fail");
    }
}

#[test]
fn compiles_external_workflow_bundle_with_confined_imports_and_request_scope_write_scope() {
    let repo = TempDir::new().unwrap();
    let bundle = TempDir::new().unwrap();
    write(
        bundle.path(),
        "lib/shared.twl",
        r#"
template write_stage() {
  entry = w
  node w {
    execution   = "coordinator"
    skill       = "writer"
    outputs     = ["doc"]
    write_scope = request.scope
    on "ok" -> exit
  }
}
"#,
    );
    write(
        bundle.path(),
        "entry.twl",
        r#"
import "./lib/shared.twl" as s
workflow "ext-bundle" {
  entry = st.entry
  use s.write_stage as st {}
  on st.exit -> finish
}
"#,
    );

    let ir = compile_file(repo.path(), &bundle.path().join("entry.twl")).expect("external bundle must compile");
    assert_eq!(ir.id, "ext-bundle");
    assert!(ir.nodes["st.w"].write_scope_from_request);

    // External bundle importing ../escape.twl must still fail closed
    write(
        bundle.path(),
        "escape.twl",
        "import \"../secret.twl\" as s\nworkflow \"x\" { entry = a\n node a { execution = \"coordinator\" skill = \"s\" on \"ok\" -> finish } }\n",
    );
    assert!(compile_file(repo.path(), &bundle.path().join("escape.twl")).is_err());

    // readonly = true with write_scope = request.scope must be rejected at compile time
    write(
        bundle.path(),
        "bad_ro.twl",
        r#"
workflow "bad-ro" {
  entry = a
  node a {
    execution   = "delegated"
    skill       = "s"
    read_scope  = ["."]
    write_scope = request.scope
    readonly    = true
    on "ok" -> finish
  }
}
"#,
    );
    let err =
        compile_file(repo.path(), &bundle.path().join("bad_ro.twl")).expect_err("readonly + request.scope must fail");
    assert!(err.issues.iter().any(|i| i.code == "invalid-readonly-scope"));

    // External path containing '..' must be rejected
    write(bundle.path(), "sub/dummy.txt", "x");
    let dotdot_path = bundle.path().join("sub").join("..").join("entry.twl");
    assert!(compile_file(repo.path(), &dotdot_path).is_err(), "'..' in external workflow path must fail");

    // In-repo symlinked directory reached via canonicalized root alias must NOT bypass repo confinement
    #[cfg(unix)]
    {
        let outside = TempDir::new().unwrap();
        write(
            outside.path(),
            "evil.twl",
            "workflow \"evil\" { entry = a\n node a { execution = \"coordinator\" skill = \"s\" on \"ok\" -> finish } }\n",
        );
        std::os::unix::fs::symlink(outside.path(), repo.path().join("link_dir")).unwrap();
        let canonical_repo = fs::canonicalize(repo.path()).unwrap();
        let aliased_link_file = canonical_repo.join("link_dir/evil.twl");
        assert!(
            compile_file(repo.path(), &aliased_link_file).is_err(),
            "in-repo symlinked directory via canonicalized root must fail"
        );
    }
}

#[test]
fn enforces_strict_expression_types_declared_paths_and_enum_values() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    let cases = [
        (
            "undeclared_request.twl",
            "undeclared-expr-path",
            r#"
workflow "x" {
  entry = a
  request { types { mode: string } }
  node a {
    execution = "coordinator"
    skill     = "s"
    on "ok" when request.mdoe == "a" -> finish
    on "ok" -> finish
  }
}
"#,
        ),
        (
            "undeclared_exists.twl",
            "undeclared-expr-path",
            r#"
workflow "x" {
  entry = a
  node a {
    execution = "coordinator"
    skill     = "s"
    on "ok" when exists(facts.missing) -> finish
    on "ok" -> finish
  }
}
"#,
        ),
        (
            "undeclared_node_fact.twl",
            "undeclared-expr-path",
            r#"
workflow "x" {
  entry = a
  node a {
    execution = "coordinator"
    skill     = "s"
    facts { verdict: enum("pass", "fail") }
    on "ok" -> b
  }
  node b {
    execution = "coordinator"
    skill     = "s"
    on "ok" when node.a.facts.typo == "pass" -> finish
    on "ok" -> finish
  }
}
"#,
        ),
        (
            "invalid_enum_eq.twl",
            "invalid-enum-value",
            r#"
workflow "x" {
  entry = a
  node a {
    execution = "coordinator"
    skill     = "s"
    facts { verdict: enum("pass", "fail") }
    on "ok" when facts.verdict == "maybe" -> finish
    on "ok" -> finish
  }
}
"#,
        ),
        (
            "invalid_enum_in.twl",
            "invalid-enum-value",
            r#"
workflow "x" {
  entry = a
  node a {
    execution = "coordinator"
    skill     = "s"
    facts { verdict: enum("pass", "fail") }
    on "ok" when facts.verdict in ["pass", "typo"] -> finish
    on "ok" -> finish
  }
}
"#,
        ),
        (
            "int_vs_string_eq.twl",
            "expr-type-mismatch",
            r#"
workflow "x" {
  entry = a
  node a {
    execution = "coordinator"
    skill     = "s"
    facts { blockers: int }
    on "ok" when facts.blockers == "0" -> finish
    on "ok" -> finish
  }
}
"#,
        ),
        (
            "non_numeric_ord.twl",
            "expr-type-mismatch",
            r#"
workflow "x" {
  entry = a
  node a {
    execution = "coordinator"
    skill     = "s"
    facts { passed: bool }
    on "ok" when facts.passed > 0 -> finish
    on "ok" -> finish
  }
}
"#,
        ),
        (
            "non_bool_not.twl",
            "expr-type-mismatch",
            r#"
workflow "x" {
  entry = a
  node a {
    execution = "coordinator"
    skill     = "s"
    facts { count: int }
    on "ok" when !facts.count -> finish
    on "ok" -> finish
  }
}
"#,
        ),
        (
            "non_bool_when.twl",
            "expr-type-mismatch",
            r#"
workflow "x" {
  entry = a
  node a {
    execution = "coordinator"
    skill     = "s"
    facts { count: int }
    on "ok" when facts.count -> finish
    on "ok" -> finish
  }
}
"#,
        ),
        (
            "non_list_in_rhs.twl",
            "expr-type-mismatch",
            r#"
workflow "x" {
  entry = a
  node a {
    execution = "coordinator"
    skill     = "s"
    facts { tag: string }
    on "ok" when facts.tag in "abc" -> finish
    on "ok" -> finish
  }
}
"#,
        ),
        (
            "non_list_fanout_items.twl",
            "expr-type-mismatch",
            r#"
workflow "x" {
  entry = a
  node a {
    execution = "coordinator"
    skill     = "s"
    facts { count: int }
    on "ok" -> f
  }
  fanout f {
    items     = facts.count
    join      = b
    execution = "delegated"
    skill     = "w"
  }
  node b { execution = "coordinator" skill = "s" on "ok" -> finish }
}
"#,
        ),
        (
            "partial_fanout_activator_missing_fact.twl",
            "undeclared-expr-path",
            r#"
workflow "x" {
  entry = [a, b]
  node a {
    execution = "coordinator"
    skill     = "s"
    facts { items: list }
    on "ok" -> f
  }
  node b {
    execution = "coordinator"
    skill     = "s"
    on "ok" -> f
  }
  fanout f {
    items     = facts.items
    join      = c
    execution = "delegated"
    skill     = "w"
  }
  node c { execution = "coordinator" skill = "s" on "ok" -> finish }
}
"#,
        ),
        (
            "bad_request_default.twl",
            "type-mismatch",
            r#"
workflow "x" {
  entry = a
  request {
    defaults { mode = "invalid" }
    types { mode: enum("fast", "full") }
  }
  node a { execution = "coordinator" skill = "s" on "ok" -> finish }
}
"#,
        ),
        (
            "undeclared_request_default.twl",
            "undeclared-request-default",
            r#"
workflow "x" {
  entry = a
  request {
    defaults { mdoe = "fast" }
    types { mode: enum("fast", "full") }
  }
  node a { execution = "coordinator" skill = "s" on "ok" -> finish }
}
"#,
        ),
        (
            "list_path_fanout_items.twl",
            "expr-type-mismatch",
            r#"
workflow "x" {
  entry = a
  request {
    types { files: list<path> }
  }
  node a {
    execution = "coordinator"
    skill     = "s"
    on "ok" -> f
  }
  fanout f {
    items     = request.files
    join      = b
    execution = "delegated"
    skill     = "w"
  }
  node b { execution = "coordinator" skill = "s" on "ok" -> finish }
}
"#,
        ),
        (
            "scalar_list_lit_fanout_items.twl",
            "expr-type-mismatch",
            r#"
workflow "x" {
  entry = a
  node a { execution = "coordinator" skill = "s" on "ok" -> f }
  fanout f {
    items     = ["a", "b"]
    join      = b
    execution = "delegated"
    skill     = "w"
  }
  node b { execution = "coordinator" skill = "s" on "ok" -> finish }
}
"#,
        ),
        (
            "list_path_eq_int_list.twl",
            "expr-type-mismatch",
            r#"
workflow "x" {
  entry = a
  request { types { files: list<path> } }
  node a {
    execution = "coordinator"
    skill     = "s"
    on "ok" when request.files == [1, 2] -> finish
    on "ok" -> finish
  }
}
"#,
        ),
        (
            "template_exit_when_bad_enum.twl",
            "invalid-enum-value",
            r#"
template stage() {
  entry = rev
  node rev {
    execution = "coordinator"
    skill     = "s"
    facts { verdict: enum("pass", "fail") }
    on "ok" -> exit
  }
}
workflow "x" {
  entry = st.entry
  use stage as st {}
  on st.exit when node.st.rev.facts.verdict == "maybe" -> finish
  on st.exit -> block("failed")
}
"#,
        ),
    ];

    for (name, expected_code, src) in cases {
        write(root, name, src);
        let err = compile_file(root, &root.join(name)).unwrap_err();
        assert!(
            err.issues.iter().any(|i| i.code == expected_code),
            "{name}: expected issue '{expected_code}', got {:?}",
            err.issues
        );
    }

    // twl.ir.v1 backward compatibility: legacy JSON without optional_facts deserializes cleanly,
    // and empty optional_facts is omitted when serializing.
    let legacy_node_json = serde_json::json!({
        "id": "a",
        "execution": "coordinator",
        "skill": "s",
        "readonly": false,
        "max_visits": 1,
        "facts": { "verdict": { "kind": "enum", "values": ["pass", "fail"] } },
        "edges": [{ "outcome": "ok", "target": { "kind": "finish" } }]
    });
    let parsed_node: tea_workflow::ir::NodeSpec =
        serde_json::from_value(legacy_node_json).expect("legacy NodeSpec without optional_facts must deserialize");
    assert!(parsed_node.optional_facts.is_empty());
    let serialized = serde_json::to_value(&parsed_node).unwrap();
    assert!(serialized.get("optional_facts").is_none(), "empty optional_facts must be omitted in JSON");

    // Positive strict expression cases: optional fact, enum in list, numeric widening, path == string, visits/budget
    write(
        root,
        "valid_exprs.twl",
        r#"
workflow "valid-exprs" {
  budget = 5
  entry  = start
  request {
    defaults { mode = "fast" }
    types {
      spec_ref: path
      mode:     enum("fast", "full")
      ratio:    float
    }
  }
  node start {
    execution = "coordinator"
    skill     = "s"
    facts {
      verdict: enum("pass", "fail")
      score:   int
      extra?:  list
    }
    on "ok" when exists(facts.extra) && request.mode in ["fast", "full"] && facts.score >= 1 && request.ratio <= 1.5 && request.spec_ref != "" && node.start.visits < 2 && budget.used < budget.limit -> workers
    on "ok" when "pass" == facts.verdict -> finish
    on "ok" -> block("rejected")
  }
  fanout workers {
    items     = facts.extra
    join      = done
    execution = "delegated"
    skill     = "w"
  }
  node done {
    execution = "coordinator"
    skill     = "s"
    on "ok" -> finish
  }
}
"#,
    );
    compile_file(root, &root.join("valid_exprs.twl")).expect("valid strict expressions must compile");
}

#[test]
fn enforces_reachability_ok_edge_and_termination_paths() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    let cases = [
        (
            "unreachable_node.twl",
            "unreachable-node",
            r#"
workflow "x" {
  entry = a
  node a { execution = "coordinator" skill = "s" on "ok" -> finish }
  node orphan { execution = "coordinator" skill = "s" on "ok" -> finish }
}
"#,
        ),
        (
            "unreachable_fanout.twl",
            "unreachable-fanout",
            r#"
workflow "x" {
  entry = a
  node a { execution = "coordinator" skill = "s" facts { items: list } on "ok" -> finish }
  fanout unused { items = facts.items join = a execution = "delegated" skill = "w" }
}
"#,
        ),
        (
            "missing_ok_edge.twl",
            "missing-ok-edge",
            r#"
workflow "x" {
  entry = a
  node a {
    execution = "coordinator"
    skill     = "s"
    on "failed" -> block("err")
  }
}
"#,
        ),
        (
            "dead_end_self_loop.twl",
            "dead-end-node",
            r#"
workflow "x" {
  entry = a
  node a {
    execution  = "coordinator"
    skill      = "s"
    max_visits = 2
    on "ok" -> a
  }
}
"#,
        ),
        (
            "dead_end_cycle.twl",
            "dead-end-node",
            r#"
workflow "x" {
  entry = a
  node a { execution = "coordinator" skill = "s" on "ok" -> b }
  node b { execution = "coordinator" skill = "s" on "ok" -> a }
}
"#,
        ),
        (
            "dead_end_pause_only.twl",
            "dead-end-node",
            r#"
workflow "x" {
  entry = a
  node a {
    execution = "coordinator"
    skill     = "s"
    on "ok" -> pause
  }
}
"#,
        ),
        (
            "dead_end_fanout_cycle.twl",
            "dead-end-node",
            r#"
workflow "x" {
  entry = a
  node a {
    execution = "coordinator"
    skill     = "s"
    facts { items: list }
    on "ok" -> f
  }
  fanout f {
    items     = facts.items
    join      = b
    execution = "delegated"
    skill     = "w"
  }
  node b {
    execution = "coordinator"
    skill     = "s"
    on "ok" -> a
  }
}
"#,
        ),
    ];

    for (name, expected_code, src) in cases {
        write(root, name, src);
        let err = compile_file(root, &root.join(name)).unwrap_err();
        assert!(
            err.issues.iter().any(|i| i.code == expected_code),
            "{name}: expected issue '{expected_code}', got {:?}",
            err.issues
        );
    }

    // Positive: fanout whose join loops back still terminates if fanout has on "failed" -> block(...)
    write(
        root,
        "fanout_block_terminates.twl",
        r#"
workflow "x" {
  entry = a
  node a {
    execution = "coordinator"
    skill     = "s"
    facts { items: list }
    on "ok" -> f
  }
  fanout f {
    items     = facts.items
    join      = b
    execution = "delegated"
    skill     = "w"
    on "failed" -> block("fanout_failed")
  }
  node b {
    execution = "coordinator"
    skill     = "s"
    on "ok" -> a
  }
}
"#,
    );
    compile_file(root, &root.join("fanout_block_terminates.twl"))
        .expect("workflow terminating via fanout block must compile");
}
