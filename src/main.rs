use clap::{Parser, Subcommand};
use serde_json::Value;
use std::io::Read;
use std::path::PathBuf;
use tea_workflow::commands::{
    cmd_amend, cmd_answer, cmd_begin, cmd_bind, cmd_compile_def, cmd_complete, cmd_finish, cmd_init, cmd_next,
    cmd_recover, cmd_status, cmd_stop, cmd_validate_def,
};
use tea_workflow::errors::{Result, WfError};
use tea_workflow::graph::{GraphFormat, GraphOptions, cmd_graph};
use tea_workflow::ledger::cmd_ledger;

#[derive(Parser)]
#[command(name = "tea-workflow", version, about = "Passive declarative TWL workflow control-plane CLI")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Validate a TWL workflow definition (.twl)
    ValidateDef {
        file: PathBuf,
        #[arg(long, default_value = ".")]
        repo_root: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Compile a TWL workflow definition (.twl) into frozen twl.ir.v1 JSON
    CompileDef {
        file: PathBuf,
        #[arg(long, default_value = ".")]
        repo_root: PathBuf,
    },
    /// Render a TWL workflow (.twl) or run state (--run) as a Mermaid or Graphviz DOT diagram
    Graph {
        /// Path to a .twl workflow definition (mutually exclusive with --run)
        file: Option<PathBuf>,
        /// Path to an existing run.json to render with live node statuses
        #[arg(long)]
        run: Option<PathBuf>,
        #[arg(long, default_value = ".")]
        repo_root: PathBuf,
        /// Diagram format: mermaid or dot
        #[arg(long, default_value = "mermaid")]
        format: String,
        /// Include pause (needs_decision) and default failed->block edges
        #[arg(long)]
        all_edges: bool,
    },
    /// Initialize a new run from a TWL workflow definition
    Init {
        #[arg(long)]
        workflow: PathBuf,
        #[arg(long, default_value = ".")]
        repo_root: PathBuf,
        #[arg(long)]
        run_id: String,
        #[arg(long)]
        request: String,
        #[arg(long)]
        begin_next: bool,
        #[arg(long)]
        json: bool,
    },
    /// Inspect run status and active nodes
    Status {
        #[arg(long)]
        run: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// List currently ready nodes
    Next {
        #[arg(long)]
        run: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Begin an attempt on a ready node
    Begin {
        #[arg(long)]
        run: PathBuf,
        #[arg(long)]
        node: String,
        #[arg(long)]
        revision: u64,
        #[arg(long)]
        json: bool,
    },
    /// Bind a delegated execution identity to a prepared attempt
    Bind {
        #[arg(long)]
        run: PathBuf,
        #[arg(long)]
        attempt: String,
        #[arg(long)]
        execution: String,
        #[arg(long)]
        revision: u64,
        #[arg(long)]
        json: bool,
    },
    /// Complete an active attempt with outputs, facts, and outcome
    Complete {
        #[arg(long)]
        run: PathBuf,
        #[arg(long)]
        attempt: String,
        #[arg(long)]
        result: String,
        #[arg(long)]
        execution: Option<String>,
        #[arg(long)]
        revision: u64,
        #[arg(long)]
        begin_next: bool,
        #[arg(long)]
        json: bool,
    },
    /// Recover an active attempt as not_dispatched or interrupted
    Recover {
        #[arg(long)]
        run: PathBuf,
        #[arg(long)]
        attempt: String,
        #[arg(long)]
        reason: String,
        #[arg(long)]
        revision: u64,
        #[arg(long)]
        json: bool,
    },
    /// Answer a pending human decision and return the node to ready
    Answer {
        #[arg(long)]
        run: PathBuf,
        #[arg(long)]
        decision: String,
        #[arg(long)]
        payload: String,
        #[arg(long)]
        revision: u64,
        #[arg(long)]
        json: bool,
    },
    /// Amend authorized run write scope with frozen source evidence
    Amend {
        #[arg(long)]
        run: PathBuf,
        #[arg(long = "add-scope", required = true)]
        add_scope: Vec<String>,
        #[arg(long)]
        source_ref: String,
        #[arg(long)]
        revision: u64,
        #[arg(long)]
        json: bool,
    },
    /// Stop an active run with a frozen reason file
    Stop {
        #[arg(long)]
        run: PathBuf,
        #[arg(long)]
        reason_ref: String,
        #[arg(long)]
        revision: u64,
        #[arg(long)]
        json: bool,
    },
    /// Mark an active run as completed once finish_reached and all nodes/decisions are settled
    Finish {
        #[arg(long)]
        run: PathBuf,
        #[arg(long)]
        revision: u64,
        #[arg(long)]
        json: bool,
    },
    /// Aggregate read-only generic workflow metrics across runs
    Ledger {
        #[arg(long, default_value = ".tea-workflow/runs")]
        runs_root: PathBuf,
        #[arg(long)]
        json: bool,
    },
}

enum Output {
    Json(Value),
    Raw(String),
}

fn main() {
    let cli = Cli::parse();
    let as_json = wants_json(&cli.command);
    match dispatch(cli.command) {
        Ok(Output::Json(val)) => print_output(&val, as_json),
        Ok(Output::Raw(text)) => print!("{text}"),
        Err(err) => {
            eprint!("{}", err.format(as_json));
            std::process::exit(err.exit_code);
        }
    }
}

fn wants_json(cmd: &Commands) -> bool {
    match cmd {
        Commands::CompileDef { .. } => true,
        Commands::Graph { .. } => false,
        Commands::ValidateDef { json, .. }
        | Commands::Init { json, .. }
        | Commands::Status { json, .. }
        | Commands::Next { json, .. }
        | Commands::Begin { json, .. }
        | Commands::Bind { json, .. }
        | Commands::Complete { json, .. }
        | Commands::Recover { json, .. }
        | Commands::Answer { json, .. }
        | Commands::Amend { json, .. }
        | Commands::Stop { json, .. }
        | Commands::Finish { json, .. }
        | Commands::Ledger { json, .. } => *json,
    }
}

fn dispatch(cmd: Commands) -> Result<Output> {
    match cmd {
        Commands::Graph { file, run, repo_root, format, all_edges } => {
            let opts = GraphOptions { format: GraphFormat::parse(&format)?, all_edges };
            cmd_graph(&repo_root, file.as_deref(), run.as_deref(), opts).map(Output::Raw)
        }
        Commands::ValidateDef { file, repo_root, .. } => cmd_validate_def(&repo_root, &file).map(Output::Json),
        Commands::CompileDef { file, repo_root } => {
            let wf = cmd_compile_def(&repo_root, &file)?;
            serde_json::to_value(wf).map(Output::Json).map_err(|e| WfError::msg(format!("failed to serialize IR: {e}")))
        }
        Commands::Status { run, .. } => cmd_status(&run).map(Output::Json),
        Commands::Next { run, .. } => cmd_next(&run).map(Output::Json),
        Commands::Ledger { runs_root, .. } => cmd_ledger(&runs_root).map(Output::Json),
        other => dispatch_mutation(other).map(Output::Json),
    }
}

fn dispatch_mutation(cmd: Commands) -> Result<Value> {
    match cmd {
        Commands::Init { workflow, repo_root, run_id, request, begin_next, .. } => {
            let raw = read_stdin_if_dash(&request)?;
            cmd_init(&repo_root, &workflow, &run_id, &raw, begin_next)
        }
        Commands::Begin { run, node, revision, .. } => cmd_begin(&run, &node, revision),
        Commands::Bind { run, attempt, execution, revision, .. } => {
            let raw = read_stdin_if_dash(&execution)?;
            cmd_bind(&run, &attempt, &raw, revision)
        }
        Commands::Complete { run, attempt, result, execution, revision, begin_next, .. } => {
            let res_raw = read_stdin_if_dash(&result)?;
            let exec_raw = execution.map(|e| read_stdin_if_dash(&e)).transpose()?;
            cmd_complete(&run, &attempt, &res_raw, exec_raw.as_deref(), revision, begin_next)
        }
        Commands::Recover { run, attempt, reason, revision, .. } => cmd_recover(&run, &attempt, &reason, revision),
        Commands::Answer { run, decision, payload, revision, .. } => {
            let raw = read_stdin_if_dash(&payload)?;
            cmd_answer(&run, &decision, &raw, revision)
        }
        Commands::Amend { run, add_scope, source_ref, revision, .. } => {
            cmd_amend(&run, &add_scope, &source_ref, revision)
        }
        Commands::Stop { run, reason_ref, revision, .. } => cmd_stop(&run, &reason_ref, revision),
        Commands::Finish { run, revision, .. } => cmd_finish(&run, revision),
        _ => unreachable!(),
    }
}

fn read_stdin_if_dash(arg: &str) -> Result<String> {
    if arg != "-" {
        return Ok(arg.to_string());
    }
    let mut buf = String::new();
    std::io::stdin()
        .read_to_string(&mut buf)
        .map_err(|e| WfError::msg(format!("failed to read stdin payload: {e}")))?;
    Ok(buf)
}

fn print_output(val: &Value, as_json: bool) {
    if as_json {
        println!("{}", serde_json::to_string_pretty(val).unwrap_or_default());
        return;
    }
    if let Some(obj) = val.as_object() {
        for (k, v) in obj {
            if v.is_string() || v.is_number() || v.is_boolean() {
                println!("{k}: {v}");
            } else {
                println!("{k}: {}", serde_json::to_string(v).unwrap_or_default());
            }
        }
    } else {
        println!("{val}");
    }
}
