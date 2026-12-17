use serde_json::json;
use std::fs;
use std::path::Path;
use tea_workflow::commands::{
    cmd_begin, cmd_bind, cmd_compile_def, cmd_complete, cmd_finish, cmd_init, cmd_validate_def,
};
use tempfile::TempDir;

fn copy_examples(dest: &Path) {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"));
    for rel in [
        "examples/lib/review-cycle.twl",
        "examples/minimal-review.twl",
        "examples/code-and-review.twl",
        "examples/full-delivery.twl",
    ] {
        let target = dest.join(rel);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::copy(repo.join(rel), target).unwrap();
    }
}

fn write(root: &Path, rel: &str, content: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, content).unwrap();
}

#[test]
fn validates_compiles_and_runs_all_three_repository_twl_examples_end_to_end() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    copy_examples(root);
    write(root, "docs/request.md", "# Request");
    write(root, "docs/spec.md", "# Spec");

    // Verify validate-def and deterministic compile-def on all 3 examples
    for ex in ["examples/minimal-review.twl", "examples/code-and-review.twl", "examples/full-delivery.twl"] {
        let p = root.join(ex);
        let v = cmd_validate_def(root, &p).expect("example must validate");
        assert_eq!(v["ok"], true);
        let ir1 = cmd_compile_def(root, &p).expect("compile 1");
        let ir2 = cmd_compile_def(root, &p).expect("compile 2");
        assert_eq!(serde_json::to_string(&ir1).unwrap(), serde_json::to_string(&ir2).unwrap());
    }

    // 1. Run minimal-review.twl end-to-end (with 1 rework round then pass -> finish)
    run_minimal_review(root);
    // 2. Run code-and-review.twl end-to-end
    run_code_and_review(root);
    // 3. Run full-delivery.twl end-to-end (plan cycle -> code cycle -> parallel fanout audits -> join -> finish)
    run_full_delivery(root);
}

fn run_minimal_review(root: &Path) {
    let req = json!({"owner":"coord","scope":["docs"],"params":{"request_ref":"docs/request.md"}}).to_string();
    let init = cmd_init(root, &root.join("examples/minimal-review.twl"), "min-1", &req, false).unwrap();
    let rf = root.join(init["run_ref"].as_str().unwrap());
    let run_dir = ".tea-workflow/runs/minimal-review/min-1";

    // Round 1: write -> review (fail) -> gate loops to write (cost 1)
    let b1 = cmd_begin(&rf, "draft.write", 1).unwrap();
    write(root, "docs/draft.md", "v1");
    cmd_complete(
        &rf,
        b1["attempt"]["id"].as_str().unwrap(),
        &json!({"outcome":"ok","outputs":{"doc_ref":"docs/draft.md"},"facts":{}}).to_string(),
        None,
        2,
        false,
    )
    .unwrap();

    let b2 = cmd_begin(&rf, "draft.review", 3).unwrap();
    let att2 = b2["attempt"]["id"].as_str().unwrap().to_string();
    cmd_bind(&rf, &att2, &json!({"body":"rev-1","mode":"delegated"}).to_string(), 4).unwrap();
    write(root, &format!("{run_dir}/rev1.md"), "needs fix");
    cmd_complete(&rf, &att2, &json!({"outcome":"ok","outputs":{"review_report_ref":format!("{run_dir}/rev1.md")},"facts":{"verdict":"fail","blockers":1}}).to_string(), None, 5, false).unwrap();

    let b3 = cmd_begin(&rf, "draft.gate", 6).unwrap();
    cmd_complete(
        &rf,
        b3["attempt"]["id"].as_str().unwrap(),
        &json!({"outcome":"ok","outputs":{},"facts":{}}).to_string(),
        None,
        7,
        false,
    )
    .unwrap();

    // Round 2: write -> review (fresh rev-2, pass) -> gate -> finish_reached -> explicit finish
    let b4 = cmd_begin(&rf, "draft.write", 8).unwrap();
    write(root, "docs/draft.md", "v2");
    cmd_complete(
        &rf,
        b4["attempt"]["id"].as_str().unwrap(),
        &json!({"outcome":"ok","outputs":{"doc_ref":"docs/draft.md"},"facts":{}}).to_string(),
        None,
        9,
        false,
    )
    .unwrap();

    let b5 = cmd_begin(&rf, "draft.review", 10).unwrap();
    let att5 = b5["attempt"]["id"].as_str().unwrap().to_string();
    // Reusing prior reviewer rev-1 must fail distinct_from self.prior_executors
    assert!(cmd_bind(&rf, &att5, &json!({"body":"rev-1","mode":"delegated"}).to_string(), 11).is_err());
    cmd_bind(&rf, &att5, &json!({"body":"rev-2","mode":"delegated"}).to_string(), 11).unwrap();
    write(root, &format!("{run_dir}/rev2.md"), "lgtm");
    cmd_complete(&rf, &att5, &json!({"outcome":"ok","outputs":{"review_report_ref":format!("{run_dir}/rev2.md")},"facts":{"verdict":"pass","blockers":0}}).to_string(), None, 12, false).unwrap();

    let b6 = cmd_begin(&rf, "draft.gate", 13).unwrap();
    cmd_complete(
        &rf,
        b6["attempt"]["id"].as_str().unwrap(),
        &json!({"outcome":"ok","outputs":{},"facts":{}}).to_string(),
        None,
        14,
        false,
    )
    .unwrap();
    let fin = cmd_finish(&rf, 15).unwrap();
    assert_eq!(fin["status"], "completed");
}

fn run_code_and_review(root: &Path) {
    let req = json!({"owner":"coord","scope":["src"],"params":{"spec_ref":"docs/spec.md"}}).to_string();
    let init = cmd_init(root, &root.join("examples/code-and-review.twl"), "car-1", &req, false).unwrap();
    let rf = root.join(init["run_ref"].as_str().unwrap());
    let run_dir = ".tea-workflow/runs/code-and-review/car-1";

    let b0 = cmd_begin(&rf, "intake", 1).unwrap();
    cmd_complete(
        &rf,
        b0["attempt"]["id"].as_str().unwrap(),
        &json!({"outcome":"ok","outputs":{},"facts":{}}).to_string(),
        None,
        2,
        false,
    )
    .unwrap();

    let b1 = cmd_begin(&rf, "impl.write", 3).unwrap();
    write(root, "src/feat.rs", "pub fn ok() {}");
    cmd_complete(
        &rf,
        b1["attempt"]["id"].as_str().unwrap(),
        &json!({"outcome":"ok","outputs":{"doc_ref":"src/feat.rs"},"facts":{}}).to_string(),
        None,
        4,
        false,
    )
    .unwrap();

    let b2 = cmd_begin(&rf, "impl.review", 5).unwrap();
    write(root, &format!("{run_dir}/code-rev.md"), "pass");
    cmd_complete(
        &rf,
        b2["attempt"]["id"].as_str().unwrap(),
        &json!({"outcome":"ok","outputs":{"review_report_ref":format!("{run_dir}/code-rev.md")},"facts":{"verdict":"pass","blockers":0}}).to_string(),
        Some(&json!({"body":"code-rev-1","mode":"delegated"}).to_string()),
        6,
        false,
    )
    .unwrap();

    let b3 = cmd_begin(&rf, "impl.gate", 7).unwrap();
    cmd_complete(
        &rf,
        b3["attempt"]["id"].as_str().unwrap(),
        &json!({"outcome":"ok","outputs":{},"facts":{}}).to_string(),
        None,
        8,
        false,
    )
    .unwrap();
    assert_eq!(cmd_finish(&rf, 9).unwrap()["status"], "completed");
}

fn run_full_delivery(root: &Path) {
    let req = json!({"owner":"coord","scope":["docs","src"],"params":{"request_ref":"docs/request.md"}}).to_string();
    let init = cmd_init(root, &root.join("examples/full-delivery.twl"), "full-1", &req, false).unwrap();
    let rf = root.join(init["run_ref"].as_str().unwrap());
    let run_dir = ".tea-workflow/runs/full-delivery/full-1";
    let mut rev = 1u64;

    // Plan cycle
    let b = cmd_begin(&rf, "plan.write", rev).unwrap();
    rev += 1;
    write(root, "docs/plan.md", "plan");
    cmd_complete(
        &rf,
        b["attempt"]["id"].as_str().unwrap(),
        &json!({"outcome":"ok","outputs":{"doc_ref":"docs/plan.md"},"facts":{}}).to_string(),
        None,
        rev,
        false,
    )
    .unwrap();
    rev += 1;

    let b = cmd_begin(&rf, "plan.review", rev).unwrap();
    rev += 1;
    write(root, &format!("{run_dir}/plan-rev.md"), "pass");
    cmd_complete(&rf, b["attempt"]["id"].as_str().unwrap(), &json!({"outcome":"ok","outputs":{"review_report_ref":format!("{run_dir}/plan-rev.md")},"facts":{"verdict":"pass","blockers":0}}).to_string(), Some(&json!({"body":"plan-rev-1","mode":"delegated"}).to_string()), rev, false).unwrap();
    rev += 1;

    let b = cmd_begin(&rf, "plan.gate", rev).unwrap();
    rev += 1;
    cmd_complete(
        &rf,
        b["attempt"]["id"].as_str().unwrap(),
        &json!({"outcome":"ok","outputs":{},"facts":{}}).to_string(),
        None,
        rev,
        false,
    )
    .unwrap();
    rev += 1;

    // Code cycle
    let b = cmd_begin(&rf, "code.write", rev).unwrap();
    rev += 1;
    write(root, "src/app.rs", "fn main() {}");
    cmd_complete(
        &rf,
        b["attempt"]["id"].as_str().unwrap(),
        &json!({"outcome":"ok","outputs":{"doc_ref":"src/app.rs"},"facts":{}}).to_string(),
        None,
        rev,
        false,
    )
    .unwrap();
    rev += 1;

    let b = cmd_begin(&rf, "code.review", rev).unwrap();
    rev += 1;
    write(root, &format!("{run_dir}/code-rev.md"), "pass");
    cmd_complete(&rf, b["attempt"]["id"].as_str().unwrap(), &json!({"outcome":"ok","outputs":{"review_report_ref":format!("{run_dir}/code-rev.md")},"facts":{"verdict":"pass","blockers":0}}).to_string(), Some(&json!({"body":"code-rev-1","mode":"delegated"}).to_string()), rev, false).unwrap();
    rev += 1;

    let b = cmd_begin(&rf, "code.gate", rev).unwrap();
    rev += 1;
    cmd_complete(
        &rf,
        b["attempt"]["id"].as_str().unwrap(),
        &json!({"outcome":"ok","outputs":{},"facts":{}}).to_string(),
        None,
        rev,
        false,
    )
    .unwrap();
    rev += 1;

    // Fanout audits (code + security in parallel, read_scope=["."])
    let b = cmd_begin(&rf, "prepare_audits", rev).unwrap();
    rev += 1;
    let slices = json!([
        {"id": "code", "skill": "review-code", "meta": {"focus": "correctness"}},
        {"id": "security", "skill": "review-security", "meta": {"focus": "boundaries"}}
    ]);
    cmd_complete(
        &rf,
        b["attempt"]["id"].as_str().unwrap(),
        &json!({"outcome":"ok","outputs":{},"facts":{"audit_slices":slices}}).to_string(),
        None,
        rev,
        false,
    )
    .unwrap();
    rev += 1;

    let ba = cmd_begin(&rf, "audits[code]", rev).unwrap();
    rev += 1;
    let bs = cmd_begin(&rf, "audits[security]", rev).unwrap();
    rev += 1;
    write(root, &format!("{run_dir}/audit-code.md"), "clean");
    write(root, &format!("{run_dir}/audit-sec.md"), "clean");
    cmd_complete(
        &rf,
        ba["attempt"]["id"].as_str().unwrap(),
        &json!({"outcome":"ok","outputs":{"audit_report_ref":format!("{run_dir}/audit-code.md")},"facts":{}})
            .to_string(),
        Some(&json!({"body":"auditor-1","mode":"delegated"}).to_string()),
        rev,
        false,
    )
    .unwrap();
    rev += 1;
    cmd_complete(
        &rf,
        bs["attempt"]["id"].as_str().unwrap(),
        &json!({"outcome":"ok","outputs":{"audit_report_ref":format!("{run_dir}/audit-sec.md")},"facts":{}})
            .to_string(),
        Some(&json!({"body":"auditor-2","mode":"delegated"}).to_string()),
        rev,
        false,
    )
    .unwrap();
    rev += 1;

    // Join readiness_gate reads fanout.audits.outputs.audit_report_ref -> finish
    let bg = cmd_begin(&rf, "readiness_gate", rev).unwrap();
    rev += 1;
    assert_eq!(bg["envelope"]["inputs"]["reports"].as_array().unwrap().len(), 2);
    cmd_complete(
        &rf,
        bg["attempt"]["id"].as_str().unwrap(),
        &json!({"outcome":"ok","outputs":{},"facts":{"ready":true}}).to_string(),
        None,
        rev,
        false,
    )
    .unwrap();
    rev += 1;

    assert_eq!(cmd_finish(&rf, rev).unwrap()["status"], "completed");
}
