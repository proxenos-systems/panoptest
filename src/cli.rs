// SPDX-License-Identifier: MIT OR Apache-2.0
//! The clap surface for the frozen v0 CLI, and per-command dispatch.
//!
//! Commands land across M2; anything not yet implemented exits with a usage
//! error (1), never a fake verdict. `mcp` stays a stub until M3.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use clap::{Args, Parser, Subcommand, ValueEnum};
use time::OffsetDateTime;

use crate::parsers::{self, ParseOutcome};
use crate::runner::{self, RawResult, RunSpec};
use crate::store::{RunRecord, RunState, Store, env_names, now_rfc3339};
use crate::verdict::{Reason, decide};
use crate::{config, exit, report, template};

#[derive(Parser)]
#[command(
    name = "panoptest",
    version,
    about = "Evidence-grade test orchestration for agent-driven development",
    arg_required_else_help = true
)]
pub struct Cli {
    #[command(subcommand)]
    pub cmd: Cmd,
}

#[derive(Subcommand)]
pub enum Cmd {
    /// Scaffold panoptest.toml and the run-store gitignore entry
    Init,
    /// List registered suites
    List,
    /// Run a suite and print a compact verdict
    Run(RunArgs),
    /// List recent runs
    Runs,
    /// Show a stored run's verdict
    Show(ShowArgs),
    /// Bounded retrieval from a stored run
    Output(OutputArgs),
    /// Serve the MCP stdio facade (M3)
    Mcp,
}

#[derive(Args)]
pub struct RunArgs {
    /// Name of a suite registered in panoptest.toml
    pub suite: String,
    /// Suite parameter, repeatable (e.g. --param package=scanner)
    #[arg(long = "param", value_name = "K=V")]
    pub params: Vec<String>,
    /// Emit the full verdict object as JSON instead of the compact text
    #[arg(long)]
    pub json: bool,
}

#[derive(Args)]
pub struct ShowArgs {
    /// A run id as printed by `panoptest runs`
    pub run_id: String,
    /// Emit the full verdict object as JSON instead of the compact text
    #[arg(long)]
    pub json: bool,
}

#[derive(Copy, Clone, PartialEq, Eq, ValueEnum)]
pub enum Stream {
    Stdout,
    Stderr,
    Artifact,
}

#[derive(Args)]
pub struct OutputArgs {
    /// A run id as printed by `panoptest runs`
    pub run_id: String,
    /// Which stored stream to read
    #[arg(long, value_enum, default_value = "stdout")]
    pub stream: Stream,
    /// Artifact path relative to the run's artifacts/ dir (with --stream artifact)
    #[arg(long, value_name = "REL")]
    pub path: Option<String>,
    /// Keep only lines matching this regex
    #[arg(long, value_name = "RE")]
    pub grep: Option<String>,
    /// Keep only the first N lines
    #[arg(long, value_name = "N", conflicts_with = "tail")]
    pub head: Option<u64>,
    /// Keep only the last N lines
    #[arg(long, value_name = "N")]
    pub tail: Option<u64>,
    /// Byte cap on the emitted excerpt (truncated on a char boundary)
    #[arg(long, value_name = "B")]
    pub max_bytes: Option<u64>,
}

/// Run one parsed command to completion and return the process exit code.
pub fn dispatch(cli: Cli) -> u8 {
    let outcome = match cli.cmd {
        Cmd::Init => cmd_init().map(|()| exit::EXPECTATION_MET),
        Cmd::List => cmd_list().map(|()| exit::EXPECTATION_MET),
        Cmd::Run(args) => cmd_run(args),
        Cmd::Runs => cmd_runs().map(|()| exit::EXPECTATION_MET),
        Cmd::Show(args) => cmd_show(args),
        Cmd::Output(args) => cmd_output(args).map(|()| exit::EXPECTATION_MET),
        Cmd::Mcp => unimplemented("mcp"),
    };
    match outcome {
        Ok(code) => code,
        Err(msg) => {
            eprintln!("panoptest: {msg}");
            exit::USAGE_ERROR
        }
    }
}

fn unimplemented(name: &str) -> Result<u8, String> {
    Err(format!(
        "`{name}` is not implemented yet (M2/M3 — see docs/kickoff-v0.md)"
    ))
}

fn current_dir() -> Result<std::path::PathBuf, String> {
    std::env::current_dir().map_err(|e| format!("cannot determine the working directory: {e}"))
}

/// Load the registry for the repo containing the working directory.
fn load_registry() -> Result<config::Registry, String> {
    let cwd = current_dir()?;
    let root = config::discover_root(&cwd).map_err(|e| e.to_string())?;
    config::load(&root).map_err(|e| e.to_string())
}

const INIT_TEMPLATE: &str = "\
schema = 1

# Register suites here. Example:
#
# [suite.tests]
# cmd = [\"cargo\", \"nextest\", \"run\"]
# parser = \"nextest\"        # mutants | nextest | generic  (required)
# expect = \"pass\"           # pass | fail | all-caught     (default: pass)
# timeout = \"15m\"           # optional wall-clock cap
# description = \"the full test suite\"
";

const GITIGNORE_LINE: &str = "/.panoptest/";

fn cmd_init() -> Result<(), String> {
    let cwd = current_dir()?;
    let manifest = cwd.join("panoptest.toml");
    if manifest.exists() {
        return Err("panoptest.toml already exists here; not overwriting".to_string());
    }
    std::fs::write(&manifest, INIT_TEMPLATE)
        .map_err(|e| format!("cannot write panoptest.toml: {e}"))?;
    println!("created panoptest.toml");
    if append_gitignore_line(&cwd.join(".gitignore"))
        .map_err(|e| format!("cannot update .gitignore: {e}"))?
    {
        println!("added {GITIGNORE_LINE} to .gitignore");
    }
    Ok(())
}

/// Append the run-store ignore line unless it is already present. Returns
/// whether a line was added.
fn append_gitignore_line(path: &Path) -> std::io::Result<bool> {
    let existing = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    if existing.lines().any(|l| l.trim() == GITIGNORE_LINE) {
        return Ok(false);
    }
    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(GITIGNORE_LINE);
    updated.push('\n');
    std::fs::write(path, updated)?;
    Ok(true)
}

fn cmd_runs() -> Result<(), String> {
    let registry = load_registry()?;
    let store = Store::open(&registry.root);
    let ids = store.list().map_err(|e| e.to_string())?;
    if ids.is_empty() {
        println!("no stored runs");
        return Ok(());
    }
    let now = OffsetDateTime::now_utc();
    for id in ids {
        match store.read_record(&id) {
            Ok(record) => {
                let state = match record.state(now) {
                    RunState::Finished => record
                        .verdict
                        .as_ref()
                        .map(report::verdict_label)
                        .unwrap_or_else(|| "interrupted".to_string()),
                    RunState::Running => "running".to_string(),
                    RunState::Interrupted => "interrupted".to_string(),
                };
                let duration = record
                    .duration_secs
                    .map(|s| format!("  {}", report::format_duration(s)))
                    .unwrap_or_default();
                println!("{id}  {}  {state}{duration}", record.suite);
            }
            Err(_) => println!("{id}  (unreadable meta.json)"),
        }
    }
    Ok(())
}

fn cmd_run(args: RunArgs) -> Result<u8, String> {
    let registry = load_registry()?;
    let suite = registry.suite(&args.suite).map_err(|e| e.to_string())?;
    let mut given = BTreeMap::new();
    for pair in &args.params {
        let Some((key, value)) = pair.split_once('=') else {
            return Err(format!("--param `{pair}` must be NAME=VALUE"));
        };
        if !suite.params.iter().any(|p| p == key) {
            return Err(format!("suite `{}` declares no param `{key}`", suite.name));
        }
        given.insert(key.to_string(), value.to_string());
    }
    let argv =
        template::render_argv(&suite.cmd, &suite.params, &given).map_err(|e| e.to_string())?;
    let cwd = registry.root.join(&suite.cwd);
    if !cwd.is_dir() {
        return Err(format!(
            "suite `{}`: cwd `{}` does not exist under the repo root",
            suite.name, suite.cwd
        ));
    }

    let store = Store::open(&registry.root);
    let run_id = Store::new_run_id();
    let run_dir = store.create_run_dir(&run_id).map_err(|e| e.to_string())?;
    store.prune(registry.retention_runs, &run_id);

    let mut env = suite.env.clone();
    let prepared = parsers::prepare(suite.parser, &run_dir, &cwd, &argv, &mut env)?;

    // The started record lands before the spawn: a crash mid-run still
    // leaves an inspectable dir that reads as running/interrupted.
    let mut record = RunRecord {
        schema: 1,
        run_id: run_id.clone(),
        suite: suite.name.clone(),
        argv: argv.clone(),
        cwd: suite.cwd.clone(),
        env_names: env_names(&env),
        started: now_rfc3339(),
        finished: None,
        duration_secs: None,
        tool_exit: None,
        verdict: None,
    };
    store.write_record(&record).map_err(|e| e.to_string())?;

    let spec = RunSpec {
        argv,
        cwd,
        env,
        timeout: suite.timeout,
    };
    let (raw, outcome) = match runner::execute(&spec, &run_dir) {
        // A timed-out run's artifacts may be half-written: the parser never
        // sees them.
        Ok(raw) if raw.timed_out => (raw, ParseOutcome::Broken(Reason::Timeout)),
        Ok(raw) => {
            let outcome = parsers::parse(&prepared, &run_dir, raw.tool_exit);
            (raw, outcome)
        }
        Err(err) => {
            let reason = match err {
                runner::RunnerError::Spawn(_, _) => Reason::SpawnFailed,
                _ => Reason::ToolError,
            };
            eprintln!("panoptest: {err}");
            let raw = RawResult {
                tool_exit: None,
                timed_out: false,
                duration_secs: 0.0,
            };
            (raw, ParseOutcome::Broken(reason))
        }
    };

    record.verdict = Some(decide(suite.expect, &outcome, &raw));
    record.finished = Some(now_rfc3339());
    record.duration_secs = Some(raw.duration_secs);
    record.tool_exit = raw.tool_exit;
    store.write_record(&record).map_err(|e| e.to_string())?;

    if args.json {
        println!("{}", report::render_json(&record));
    } else {
        print!("{}", report::render_compact(&record));
    }
    Ok(record.verdict.as_ref().expect("just set").exit_code())
}

fn cmd_show(args: ShowArgs) -> Result<u8, String> {
    let registry = load_registry()?;
    let store = Store::open(&registry.root);
    let record = store.read_record(&args.run_id).map_err(|e| e.to_string())?;
    match record.state(OffsetDateTime::now_utc()) {
        RunState::Finished => {
            if args.json {
                println!("{}", report::render_json(&record));
            } else {
                print!("{}", report::render_compact(&record));
            }
            Ok(record
                .verdict
                .as_ref()
                .expect("finished implies a verdict")
                .exit_code())
        }
        RunState::Running => {
            eprintln!(
                "panoptest: run {} is still running (started {}); no verdict yet",
                record.run_id, record.started
            );
            Ok(exit::USAGE_ERROR)
        }
        RunState::Interrupted => {
            if args.json {
                println!("{}", report::render_json(&record));
            } else {
                println!(
                    "run {}: INSTRUMENT ERROR (interrupted) — the run ended without a verdict",
                    record.run_id
                );
            }
            Ok(exit::INSTRUMENT_ERROR)
        }
    }
}

/// Reject absolute paths and any non-plain component (`..`, prefixes):
/// artifact retrieval must never read outside the run's artifacts dir.
fn artifact_rel(rel: &str) -> Result<std::path::PathBuf, String> {
    let path = Path::new(rel);
    let plain = !path.is_absolute()
        && path
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)));
    if !plain {
        return Err(format!(
            "--path `{rel}` must be a plain relative path inside artifacts/"
        ));
    }
    Ok(path.to_path_buf())
}

fn cmd_output(args: OutputArgs) -> Result<(), String> {
    let registry = load_registry()?;
    let store = Store::open(&registry.root);
    // A typed unknown-run error beats ENOENT noise.
    store.read_record(&args.run_id).map_err(|e| e.to_string())?;
    let run_dir = store.run_dir(&args.run_id);
    let path = match args.stream {
        Stream::Artifact => {
            let rel = args
                .path
                .as_deref()
                .ok_or("--stream artifact needs --path <REL>")?;
            run_dir.join("artifacts").join(artifact_rel(rel)?)
        }
        stream => {
            if args.path.is_some() {
                return Err("--path only applies to --stream artifact".to_string());
            }
            run_dir.join(match stream {
                Stream::Stdout => "stdout.log",
                Stream::Stderr => "stderr.log",
                Stream::Artifact => unreachable!(),
            })
        }
    };
    let bytes =
        std::fs::read(&path).map_err(|e| format!("cannot read `{}`: {e}", path.display()))?;
    let source = String::from_utf8_lossy(&bytes);
    let selection = crate::output::Selection {
        grep: args
            .grep
            .as_deref()
            .map(regex::Regex::new)
            .transpose()
            .map_err(|e| format!("bad --grep regex: {e}"))?,
        head: args.head.map(|n| n as usize),
        tail: args.tail.map(|n| n as usize),
        max_bytes: args.max_bytes.map(|n| n as usize),
    };
    let excerpt = crate::output::excerpt(&source, &selection);
    print!("{}", excerpt.text);
    if excerpt.truncated {
        // The marker goes to stderr so stdout stays clean excerpt data.
        eprintln!(
            "[truncated: showing {} of {} bytes]",
            excerpt.text.len(),
            excerpt.total_bytes
        );
    }
    Ok(())
}

fn cmd_list() -> Result<(), String> {
    let registry = load_registry()?;
    if registry.suites.is_empty() {
        println!(
            "no suites registered in {}",
            registry.root.join("panoptest.toml").display()
        );
        return Ok(());
    }
    let width = registry.suites.keys().map(|n| n.len()).max().unwrap_or(0);
    for suite in registry.suites.values() {
        let mut line = format!(
            "{:width$}  {}/{}",
            suite.name,
            suite.parser.as_str(),
            suite.expect.as_str(),
        );
        if !suite.params.is_empty() {
            let _ = write!(line, "  params: {}", suite.params.join(", "));
        }
        if let Some(desc) = &suite.description {
            let _ = write!(line, "  — {desc}");
        }
        println!("{line}");
    }
    Ok(())
}
