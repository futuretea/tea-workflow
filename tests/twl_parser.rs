use tea_workflow::twl::ast::{BinaryOp, EdgeTargetAst, Expr, FieldType, ValueExpr};
use tea_workflow::twl::parse_source;

#[test]
fn parses_full_twl_workflow_template_fanout_and_meta() {
    let src = r#"
# Header comment
import "./lib/review-cycle.twl" as rc

template local_step(step_skill, rounds = 2) {
  entry = work
  node work {
    execution   = "coordinator"
    skill       = step_skill
    goal        = "produce draft"
    inputs {
      spec = request.spec_ref
      guide = "docs/guide.md"
    }
    outputs     = ["doc_ref"]
    read_scope  = ["docs"]
    write_scope = ["docs"]
    locks       = ["doc-lock"]
    readonly    = false
    distinct_from = [run.owner, self.prior_executors]
    max_visits  = rounds
    facts {
      verdict: enum("pass", "fail")
      blockers: int
      score: float
      ok_flag: bool
      items: list
      doc: path
      refs: list<path>
    }
    on "ok" when facts.verdict == "pass" && facts.blockers == 0 -> exit cost 1
    on "needs_decision" -> pause
    on "failed" -> block("work_failed")
    meta {
      owner = "team-a"
      priority = 1
    }
  }
}

workflow "full-demo" {
  runs_dir = ".tea-workflow/runs"
  budget   = 5
  entry    = [draft.entry, audit]

  request {
    required = ["spec_ref"]
    defaults {
      mode = "strict"
    }
    types {
      spec_ref: path
      mode: enum("strict", "fast")
    }
    meta {
      owner_team = "platform"
    }
  }

  use rc.review_cycle as draft {
    writer_skill   = "author"
    reviewer_skill = "reviewer"
    max_rounds     = 3
  }
  on draft.exit when node.draft.review.facts.verdict == "pass" -> workers cost 1

  fanout workers {
    items         = node.draft.write.facts.items
    join          = merge
    execution     = "delegated"
    skill         = "worker"
    outputs       = ["report_ref"]
    read_scope    = ["src"]
    readonly      = true
    distinct_from = [run.owner, fanout.workers.prior_executors]
    max_visits    = 2
    on "needs_decision" -> pause
  }

  node merge {
    execution = "coordinator"
    skill     = "merger"
    inputs {
      reports = fanout.workers.outputs.report_ref
    }
    on "ok" -> finish
  }

  node audit {
    execution  = "delegated"
    skill      = "auditor"
    read_scope = ["."]
    readonly   = true
    on "ok" -> finish
  }

  meta {
    tier = "core"
  }
}
"#;

    let ast = parse_source("demo.twl", src).expect("valid TWL source must parse");
    assert_eq!(ast.imports.len(), 1);
    assert_eq!(ast.imports[0].path, "./lib/review-cycle.twl");
    assert_eq!(ast.imports[0].alias, "rc");

    assert_eq!(ast.templates.len(), 1);
    let tmpl = &ast.templates[0];
    assert_eq!(tmpl.name, "local_step");
    assert_eq!(tmpl.params.len(), 2);
    assert_eq!(tmpl.params[1].default, Some(ValueExpr::Int(2)));
    assert_eq!(tmpl.body.nodes.len(), 1);
    let work = &tmpl.body.nodes[0];
    assert_eq!(work.inputs.len(), 2);
    assert_eq!(work.facts.get("verdict"), Some(&FieldType::Enum { values: vec!["pass".into(), "fail".into()] }));
    assert_eq!(work.facts.get("refs"), Some(&FieldType::ListPath));
    assert_eq!(work.edges.len(), 3);
    assert_eq!(work.edges[0].cost, 1);
    assert_eq!(work.edges[0].target, EdgeTargetAst::Exit);
    assert_eq!(work.edges[1].target, EdgeTargetAst::Pause);
    assert_eq!(work.edges[2].target, EdgeTargetAst::Block("work_failed".into()));

    assert_eq!(ast.workflows.len(), 1);
    let wf = &ast.workflows[0];
    assert_eq!(wf.id, "full-demo");
    assert_eq!(wf.budget, Some(5));
    assert_eq!(wf.body.entry.as_ref().unwrap().targets, vec!["draft.entry", "audit"]);
    assert_eq!(wf.body.uses.len(), 1);
    assert_eq!(wf.body.exit_edges.len(), 1);
    assert_eq!(wf.body.fanouts.len(), 1);
    assert_eq!(wf.body.nodes.len(), 2);
}

#[test]
fn parses_expression_precedence_exists_and_in_operator() {
    let src = r#"
workflow "expr-test" {
  entry = check
  node check {
    execution = "coordinator"
    skill     = "checker"
    on "ok" when !exists(request.skip) && (facts.count >= 2 || facts.tag in ["a", "b"]) && budget.used < budget.limit -> finish
  }
}
"#;
    let ast = parse_source("expr.twl", src).expect("expression should parse");
    let cond = ast.workflows[0].body.nodes[0].edges[0].condition.as_ref().expect("condition present");
    match cond {
        Expr::Binary { op: BinaryOp::And, left, right } => {
            assert!(matches!(right.as_ref(), Expr::Binary { op: BinaryOp::Lt, .. }));
            match left.as_ref() {
                Expr::Binary { op: BinaryOp::And, left: not_exists, right: grouped_or } => {
                    assert!(
                        matches!(not_exists.as_ref(), Expr::Not(inner) if matches!(inner.as_ref(), Expr::Exists(p) if p == "request.skip"))
                    );
                    assert!(matches!(grouped_or.as_ref(), Expr::Binary { op: BinaryOp::Or, .. }));
                }
                other => panic!("unexpected left AST: {other:?}"),
            }
        }
        other => panic!("unexpected root AST: {other:?}"),
    }
}

#[test]
fn reports_exact_file_line_and_col_for_missing_brace() {
    let src = "workflow \"broken\" {\n  entry = a\n  node a {\n    execution = \"coordinator\"\n    skill = \"s\"\n    on \"ok\" -> finish\n    node b {}\n";
    let err = parse_source("broken.twl", src).expect_err("missing closing brace must fail");
    let issue = err.issues.first().expect("must emit structured issue with span");
    let span = issue.span.as_ref().expect("must include Span");
    assert_eq!(span.file, "broken.twl");
    assert_eq!(span.line, 7);
    assert_eq!(span.col, 5);
    assert!(err.format(false).contains("broken.twl:7:5") || issue.detail.contains("broken.twl:7:5"));
}

#[test]
fn rejects_undeclared_attribute_outside_meta_with_span() {
    let src = r#"
workflow "strict" {
  entry = a
  node a {
    execution  = "coordinator"
    skill      = "s"
    max_reworks = 3
    on "ok" -> finish
  }
}
"#;
    let err = parse_source("strict.twl", src).expect_err("undeclared field must fail");
    assert!(err.issues.iter().any(|i| i.code == "unknown-field" && i.field.contains("max_reworks")));
    assert!(err.issues[0].span.is_some());
}

#[test]
fn rejects_unterminated_string_and_invalid_token_with_span() {
    let err = parse_source("bad_str.twl", "workflow \"unterminated\n").expect_err("must fail");
    assert!(err.issues.iter().any(|i| i.span.as_ref().is_some_and(|s| s.file == "bad_str.twl" && s.line == 1)));

    let err2 = parse_source("bad_tok.twl", "workflow \"ok\" {\n  @bad = 1\n}\n").expect_err("must fail");
    assert!(err2.issues.iter().any(|i| i.span.as_ref().is_some_and(|s| s.file == "bad_tok.twl" && s.line == 2)));
}

#[test]
fn parses_optional_facts_syntax_and_rejects_optional_marker_in_request_types() {
    let src = r#"
workflow "opt-facts" {
  entry = intake
  node intake {
    execution = "coordinator"
    skill     = "s"
    facts {
      tasks: list
      red_tasks?: list
    }
    on "ok" when exists(facts.red_tasks) -> finish
    on "ok" -> finish
  }
}
"#;
    let ast = parse_source("opt.twl", src).expect("optional fact syntax must parse");
    let node = &ast.workflows[0].body.nodes[0];
    assert_eq!(node.facts.get("tasks"), Some(&FieldType::List));
    assert_eq!(node.facts.get("red_tasks"), Some(&FieldType::List));
    assert!(!node.optional_facts.contains("tasks"));
    assert!(node.optional_facts.contains("red_tasks"));

    let bad_req = r#"
workflow "bad-req" {
  entry = a
  request {
    types {
      mode?: string
    }
  }
  node a { execution = "coordinator" skill = "s" on "ok" -> finish }
}
"#;
    assert!(parse_source("bad_req.twl", bad_req).is_err(), "request.types must not accept '?'");
}
