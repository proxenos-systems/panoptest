// SPDX-License-Identifier: MIT OR Apache-2.0
//! The clap surface for the frozen v0 CLI, and per-command dispatch.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

use clap::{Args, Parser, Subcommand, ValueEnum};

use crate::parsers::{self, ParseOutcome};
use crate::provenance::{self, RootSource, RunContext};
use crate::runner::{self, RawResult, RunSpec};
use crate::store::{
    GateMemberRecord, GateMemberState, Heartbeat, RunRecord, RunState, RunTarget, Store, env_names,
    now_rfc3339,
};
use crate::verdict::{Counts, Evidence, Reason, Verdict, VerdictKind, decide};
use crate::{config, exit, metrics, report, template};

#[derive(Parser)]
#[command(
    name = "panoptest",
    version,
    about = "Evidence-grade test orchestration for agent-driven development",
    arg_required_else_help = true
)]
pub struct Cli {
    /// Directory holding panoptest.toml, bypassing the upward search
    #[arg(long, global = true, value_name = "DIR")]
    pub root: Option<PathBuf>,
    /// How --root was chosen; recorded in the run. Set by the MCP facade,
    /// which knows whether it asked the client or fell back to its cwd.
    #[arg(long, global = true, value_name = "SOURCE", hide = true)]
    pub root_source: Option<RootSourceArg>,
    #[command(subcommand)]
    pub cmd: Cmd,
}

/// The clap mirror of [`RootSource`]. Kept separate so the record type
/// stays free of argv concerns; the spellings are asserted equal in
/// `provenance`.
#[derive(Copy, Clone, Debug, ValueEnum)]
pub enum RootSourceArg {
    #[value(name = "cwd")]
    Cwd,
    #[value(name = "flag")]
    Flag,
    #[value(name = "client_root")]
    ClientRoot,
    #[value(name = "call")]
    Call,
}

impl From<RootSourceArg> for RootSource {
    fn from(arg: RootSourceArg) -> Self {
        match arg {
            RootSourceArg::Cwd => RootSource::Cwd,
            RootSourceArg::Flag => RootSource::Flag,
            RootSourceArg::ClientRoot => RootSource::ClientRoot,
            RootSourceArg::Call => RootSource::Call,
        }
    }
}

#[derive(Subcommand)]
pub enum Cmd {
    /// Scaffold panoptest.toml and the run-store gitignore entry
    Init(InitArgs),
    /// List registered suites
    List,
    /// Run a suite and print a compact verdict
    Run(RunArgs),
    /// Run a named verification gate
    Check(CheckArgs),
    /// List recent runs
    Runs,
    /// Show a stored run's verdict
    Show(ShowArgs),
    /// Bounded retrieval from a stored run
    Output(OutputArgs),
    /// Serve the MCP stdio facade
    Mcp,
    /// What panoptest has caught in this repository (experimental)
    Metrics(MetricsArgs),
}

#[derive(Args)]
pub struct MetricsArgs {
    /// Only count runs that finished at or after this time: RFC 3339, or
    /// YYYY-MM-DD for midnight UTC
    #[arg(long)]
    pub since: Option<String>,
    /// Emit the summary as JSON instead of the compact text
    #[arg(long)]
    pub json: bool,
}

#[derive(Args)]
pub struct InitArgs {
    /// Also write a .mcp.json registering `panoptest mcp` (left alone if
    /// one exists); allowed in an already-initialised repo
    #[arg(long)]
    pub mcp: bool,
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
    /// Print the run id to stderr as soon as the run record exists (for
    /// supervisors that need the id before the run finishes)
    #[arg(long)]
    pub print_run_id: bool,
}

#[derive(Args)]
pub struct CheckArgs {
    /// Name of a gate registered in panoptest.toml
    pub gate: String,
    /// Gate parameter, repeatable (forwarded only to declaring suites)
    #[arg(long = "param", value_name = "K=V")]
    pub params: Vec<String>,
    /// Emit the full gate record as JSON
    #[arg(long)]
    pub json: bool,
    /// Print the gate run id to stderr once its started record exists
    #[arg(long)]
    pub print_run_id: bool,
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

impl From<Stream> for crate::output::StreamKind {
    fn from(stream: Stream) -> Self {
        match stream {
            Stream::Stdout => Self::Stdout,
            Stream::Stderr => Self::Stderr,
            Stream::Artifact => Self::Artifact,
        }
    }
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
    let selection = RootSelection {
        root: cli.root.as_deref(),
        source: cli.root_source.map(RootSource::from),
    };
    let outcome = match cli.cmd {
        Cmd::Init(args) => cmd_init(args, selection).map(|()| exit::EXPECTATION_MET),
        Cmd::List => cmd_list(selection).map(|()| exit::EXPECTATION_MET),
        Cmd::Run(args) => cmd_run(args, selection),
        Cmd::Check(args) => cmd_check(args, selection),
        Cmd::Runs => cmd_runs(selection).map(|()| exit::EXPECTATION_MET),
        Cmd::Show(args) => cmd_show(args, selection),
        Cmd::Output(args) => cmd_output(args, selection).map(|()| exit::EXPECTATION_MET),
        Cmd::Mcp => crate::mcp::serve(cli.root).map(|()| exit::EXPECTATION_MET),
        Cmd::Metrics(args) => cmd_metrics(args, selection),
    };
    match outcome {
        Ok(code) => code,
        Err(msg) => {
            eprintln!("panoptest: {msg}");
            exit::USAGE_ERROR
        }
    }
}

fn current_dir() -> Result<std::path::PathBuf, String> {
    std::env::current_dir().map_err(|e| format!("cannot determine the working directory: {e}"))
}

/// Resolve the config root: `--root` when given, else the upward search
/// from the working directory.
///
/// `--root` is the deliberate escape hatch — it names a directory outright
/// and so is not subject to the worktree boundary. Someone who spells the
/// path has said which tree they mean.
pub fn resolve_root(
    root_override: Option<&Path>,
    source_override: Option<RootSource>,
) -> Result<(PathBuf, RootSource), String> {
    match root_override {
        Some(dir) => {
            if !dir.join("panoptest.toml").is_file() {
                return Err(format!(
                    "no panoptest.toml in `{}` (--root names the directory holding it)",
                    dir.display()
                ));
            }
            // Absent a stated source this is a hand-spelled path; the
            // facade overrides it with how it actually chose.
            Ok((
                dir.to_path_buf(),
                source_override.unwrap_or(RootSource::Flag),
            ))
        }
        None => {
            let cwd = current_dir()?;
            let root = config::discover_root(&cwd).map_err(|e| e.to_string())?;
            Ok((root, RootSource::Cwd))
        }
    }
}

/// Load the registry for the resolved config root.
fn load_registry(selection: RootSelection<'_>) -> Result<config::Registry, String> {
    let (root, source) = resolve_root(selection.root, selection.source)?;
    config::load(&root, source).map_err(|e| e.to_string())
}

/// The root selection as the argv stated it, threaded to every command.
///
/// Distinct from the MCP facade's `Binding`, which describes what the
/// server resolved for one call; this is only what the caller asked for.
#[derive(Copy, Clone)]
pub struct RootSelection<'a> {
    pub root: Option<&'a Path>,
    pub source: Option<RootSource>,
}

const INIT_TEMPLATE: &str = "\
schema = 1

# Tally what panoptest catches, in this repository's .git directory, so
# `panoptest metrics` can say whether it has been helping. Local only;
# set false (or PANOPTEST_METRICS=off) to record nothing.
[metrics]
enabled = true

# Register suites here, then compose them into gates. Uncomment to start:
#
# [suite.tests]
# cmd = [\"cargo\", \"nextest\", \"run\"]
# parser = \"nextest\"        # mutants | nextest | generic | declared  (required)
# expect = \"pass\"           # pass | fail | all-caught     (default: pass)
# timeout = \"15m\"           # optional wall-clock cap
# description = \"the full test suite\"
#
# [suite.mutants]
# cmd = [\"cargo\", \"mutants\", \"--file\", \"{file}\", \"--test-tool=nextest\"]
# params = [\"file\"]         # supplied per run: --param file=src/lib.rs
# parser = \"mutants\"
# expect = \"all-caught\"
# timeout = \"45m\"
# artifact_budget = \"20G\"   # optional cap on what one run may write (off by default)
#
# [gate.verify]
# suites = [\"tests\", \"mutants\"]
";

const GITIGNORE_LINE: &str = "/.panoptest/";

/// The project-scoped MCP registration Claude Code reads (README, "MCP
/// setup").
const MCP_JSON: &str = "\
{
  \"mcpServers\": {
    \"panoptest\": { \"command\": \"panoptest\", \"args\": [\"mcp\"] }
  }
}
";

fn cmd_init(args: InitArgs, selection: RootSelection<'_>) -> Result<(), String> {
    let cwd = match selection.root {
        Some(dir) => dir.to_path_buf(),
        None => current_dir()?,
    };
    let manifest = cwd.join("panoptest.toml");
    if !manifest.exists() {
        std::fs::write(&manifest, INIT_TEMPLATE)
            .map_err(|e| format!("cannot write panoptest.toml: {e}"))?;
        println!("created panoptest.toml");
    } else if args.mcp {
        // An initialised repo adding MCP later: the registry is theirs.
        println!("panoptest.toml already exists; left unchanged");
    } else {
        return Err("panoptest.toml already exists here; not overwriting".to_string());
    }
    if append_gitignore_line(&cwd.join(".gitignore"))
        .map_err(|e| format!("cannot update .gitignore: {e}"))?
    {
        println!("added {GITIGNORE_LINE} to .gitignore");
    }
    if args.mcp {
        if write_mcp_json(&cwd.join(".mcp.json"))? {
            println!("created .mcp.json");
        } else {
            println!(
                ".mcp.json already exists; left unchanged. Add this under \"mcpServers\":\n  \
                 \"panoptest\": {{ \"command\": \"panoptest\", \"args\": [\"mcp\"] }}"
            );
        }
    }
    Ok(())
}

/// Write the MCP registration unless the file exists. Returns whether it
/// was created. `create_new` never rewrites a client config someone else
/// owns — nor follows a dangling symlink in its place.
fn write_mcp_json(path: &Path) -> Result<bool, String> {
    let created = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .and_then(|mut file| file.write_all(MCP_JSON.as_bytes()));
    match created {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(format!("cannot write .mcp.json: {e}")),
    }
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

fn cmd_runs(selection: RootSelection<'_>) -> Result<(), String> {
    let registry = load_registry(selection)?;
    let store = Store::open(&registry.root);
    let ids = store.list_roots().map_err(|e| e.to_string())?;
    if ids.is_empty() {
        println!("no stored runs");
        return Ok(());
    }
    let clock = store.clock();
    for id in ids {
        match store.read_record(&id) {
            Ok(record) => {
                let state = match store.run_state(&record, &clock) {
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
                println!(
                    "{id}  {} {}  {state}{duration}",
                    record.target_kind(),
                    record.target_name()
                );
                if let RunTarget::Gate { members, .. } = &record.target {
                    for member in members {
                        println!(
                            "  {:11} {}{}",
                            format!("{:?}", member.state).to_lowercase(),
                            member.suite,
                            member
                                .run_id
                                .as_deref()
                                .map(|id| format!("  {id}"))
                                .unwrap_or_default()
                        );
                    }
                }
            }
            Err(_) => println!("{id}  (unreadable meta.json)"),
        }
    }
    Ok(())
}

fn parse_params(
    pairs: &[String],
    owner_kind: &str,
    owner_name: &str,
    declared: &[String],
) -> Result<BTreeMap<String, String>, String> {
    let mut given = BTreeMap::new();
    for pair in pairs {
        let Some((key, value)) = pair.split_once('=') else {
            return Err(format!("--param `{pair}` must be NAME=VALUE"));
        };
        if !declared.iter().any(|p| p == key) {
            return Err(format!(
                "{owner_kind} `{owner_name}` declares no param `{key}`"
            ));
        }
        if given.insert(key.to_string(), value.to_string()).is_some() {
            return Err(format!("--param `{key}` was provided more than once"));
        }
    }
    for name in declared {
        if !given.contains_key(name) {
            return Err(format!(
                "{owner_kind} `{owner_name}` needs --param {name}=VALUE"
            ));
        }
    }
    Ok(given)
}

fn execute_suite(
    registry: &config::Registry,
    suite_name: &str,
    given: &BTreeMap<String, String>,
    parent_run_id: Option<String>,
    pid_mirror: Option<&Path>,
    print_run_id: bool,
) -> Result<RunRecord, String> {
    let suite = registry.suite(suite_name).map_err(|e| e.to_string())?;
    let mut argv =
        template::render_argv(&suite.cmd, &suite.params, given).map_err(|e| e.to_string())?;
    let cwd = registry.root.join(&suite.cwd);
    if !cwd.is_dir() {
        return Err(format!(
            "suite `{}`: cwd `{}` does not exist under the repo root",
            suite.name, suite.cwd
        ));
    }

    let store = Store::open(&registry.root);
    let (run_id, run_dir) = store.allocate_run_dir().map_err(|e| e.to_string())?;
    // Beats from before the first record until this function returns —
    // after the verdict write, or on any early exit — so a reader that did
    // not spawn this run can tell it is alive by more than its age.
    let _heartbeat = Heartbeat::start(&run_dir);
    if parent_run_id.is_none() {
        store.prune(registry.retention_runs, &run_id);
    }

    let mut env = suite.env.clone();
    let prepared = parsers::prepare(suite.parser, &run_dir, &cwd, &mut argv, &mut env)?;

    // The started record lands before the spawn: a crash mid-run still
    // leaves an inspectable dir that reads as running/interrupted.
    let mut record = RunRecord {
        schema: 1,
        run_id: run_id.clone(),
        parent_run_id,
        target: RunTarget::Suite {
            name: suite.name.clone(),
            argv: argv.clone(),
            cwd: suite.cwd.clone(),
            env_names: env_names(&env),
        },
        context: Some(provenance::capture(&registry.root, registry.root_source)),
        started: now_rfc3339(),
        finished: None,
        duration_secs: None,
        tool_exit: None,
        verdict: None,
    };
    store.write_record(&record).map_err(|e| e.to_string())?;

    // Released only now, after the started record landed: every id a
    // supervisor ever sees resolves to a readable meta.json, and every
    // failure before this point exits without releasing an id. From here
    // on, every path writes a finished record. Stderr is unbuffered, so
    // the line is flushed by construction; stdout stays pure verdict data.
    if print_run_id {
        eprintln!("{run_id}");
    }

    // Metrics settings resolve only now, after the id is released: a
    // warning printed earlier would be the first stderr line an MCP
    // supervisor reads, and would read as a refusal. A mutation sweep's
    // workspace prefix and tree fingerprint are taken before the tool
    // starts, so they describe the tree it measures.
    let mut metrics_dir = metrics_dir_for(registry, record.context.as_ref());
    let sweep_prep = match (metrics_dir.is_some(), suite.parser) {
        (true, config::ParserKind::Mutants) => {
            let tree = record
                .context
                .as_ref()
                .and_then(|context| context.git.as_ref())
                .map_or_else(
                    || registry.root.clone(),
                    |git| PathBuf::from(&git.worktree_root),
                );
            let prep = metrics::prepare_sweep(
                &cwd,
                &argv,
                &env,
                &tree,
                &registry.root,
                metrics::prep_budget(std::env::var(metrics::TEST_PREP_BUDGET_ENV).ok().as_deref()),
            );
            match prep {
                Ok(prep) => Some(prep),
                // The sweep runs as usual; only its metrics are dropped.
                Err(why) => {
                    eprintln!("panoptest: metrics not recorded: {why}");
                    metrics_dir = None;
                    None
                }
            }
        }
        _ => None,
    };

    let spec = RunSpec {
        argv,
        cwd,
        env,
        timeout: suite.timeout,
        artifact_budget: suite.artifact_budget,
    };
    let (raw, outcome) = match runner::execute_with_pid_mirror(&spec, &run_dir, pid_mirror) {
        // A timed-out run's artifacts may be half-written: the parser never
        // sees them.
        Ok(raw) if raw.timed_out => (raw, ParseOutcome::Broken(Reason::Timeout)),
        Ok(raw) if raw.budget_exceeded => {
            (raw, ParseOutcome::Broken(Reason::ArtifactBudgetExceeded))
        }
        Ok(raw) => {
            let outcome = parsers::parse(&prepared, &run_dir, raw.tool_exit);
            (raw, outcome)
        }
        Err(err) => {
            let reason = match err {
                runner::RunnerError::Spawn { .. } => Reason::SpawnFailed,
                _ => Reason::ToolError,
            };
            eprintln!("panoptest: {err}");
            let raw = RawResult {
                tool_exit: None,
                timed_out: false,
                budget_exceeded: false,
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
    if let Some(dir) = &metrics_dir {
        let parser = suite.parser.as_str();
        if let Err(e) = metrics::record(dir, &record, parser, &outcome, sweep_prep.as_ref()) {
            eprintln!("panoptest: {e}");
        }
    }
    Ok(record)
}

/// This run's metrics directory, or `None`: switched off, or refused with
/// a warning on stderr. The environment is read here, once.
fn metrics_dir_for(registry: &config::Registry, context: Option<&RunContext>) -> Option<PathBuf> {
    let context = context?;
    let read = |name| metrics::env_text(name, std::env::var_os(name));
    // The switch first: metrics off means no other setting is read, and so
    // nothing about it is ever reported.
    let on = read(metrics::ENV_SWITCH)
        .and_then(|switch| metrics::switched_on(&registry.metrics, switch.as_deref()));
    let located = match on {
        Ok(false) => return None,
        Ok(true) => read(metrics::ENV_DIR).and_then(|dir| {
            let metrics_dir = metrics::locate_dir(&registry.metrics, dir.as_deref(), context)?;
            if let Some(warning) =
                metrics::fallback_warning(&registry.metrics, dir.as_deref(), context)
            {
                eprintln!("panoptest: warning: {warning}");
            }
            Ok(metrics_dir)
        }),
        Err(why) => Err(why),
    };
    match located {
        Ok(dir) => Some(dir),
        Err(why) => {
            eprintln!("panoptest: metrics not recorded: {why}");
            None
        }
    }
}

fn cmd_metrics(args: MetricsArgs, selection: RootSelection<'_>) -> Result<u8, String> {
    let registry = load_registry(selection)?;
    let since = args
        .since
        .as_deref()
        .map(metrics::parse_since)
        .transpose()?;
    let summary = metrics::summary_for(&registry, since)?;
    if let Some(warning) = &summary.warning {
        eprintln!("panoptest: warning: {warning}");
    }
    if args.json {
        let json = serde_json::to_string_pretty(&summary).map_err(|e| e.to_string())?;
        println!("{json}");
    } else {
        print!("{}", metrics::render_compact(&summary));
    }
    Ok(exit::EXPECTATION_MET)
}

fn cmd_run(args: RunArgs, selection: RootSelection<'_>) -> Result<u8, String> {
    let registry = load_registry(selection)?;
    let suite = registry.suite(&args.suite).map_err(|e| e.to_string())?;
    let given = parse_params(&args.params, "suite", &suite.name, &suite.params)?;
    let record = execute_suite(
        &registry,
        &suite.name,
        &given,
        None,
        None,
        args.print_run_id,
    )?;

    if args.json {
        println!("{}", report::render_json(&record, RunState::Finished));
    } else {
        print!("{}", report::render_compact(&record));
    }
    Ok(record.verdict.as_ref().expect("just set").exit_code())
}

fn cmd_check(args: CheckArgs, selection: RootSelection<'_>) -> Result<u8, String> {
    let registry = load_registry(selection)?;
    let gate = registry
        .gate(&args.gate)
        .map_err(|e| e.to_string())?
        .clone();
    let given = parse_params(&args.params, "gate", &gate.name, &gate.params)?;
    for suite_name in &gate.suites {
        let suite = registry.suite(suite_name).map_err(|e| e.to_string())?;
        let cwd = registry.root.join(&suite.cwd);
        if !cwd.is_dir() {
            return Err(format!(
                "suite `{}`: cwd `{}` does not exist under the repo root",
                suite.name, suite.cwd
            ));
        }
    }

    let store = Store::open(&registry.root);
    let (run_id, run_dir) = store.allocate_run_dir().map_err(|e| e.to_string())?;
    // The gate record's own heartbeat, for its whole life: each member run
    // beats for itself as well.
    let _heartbeat = Heartbeat::start(&run_dir);
    store.prune(registry.retention_runs, &run_id);
    let started_at = Instant::now();
    let members = gate
        .suites
        .iter()
        .map(|suite| GateMemberRecord {
            suite: suite.clone(),
            run_id: None,
            state: GateMemberState::Pending,
            duration_secs: None,
            tool_exit: None,
            verdict: None,
        })
        .collect();
    let mut record = RunRecord {
        schema: 1,
        run_id: run_id.clone(),
        parent_run_id: None,
        target: RunTarget::Gate {
            name: gate.name.clone(),
            members,
        },
        context: Some(provenance::capture(&registry.root, registry.root_source)),
        started: now_rfc3339(),
        finished: None,
        duration_secs: None,
        tool_exit: None,
        verdict: None,
    };
    store.write_record(&record).map_err(|e| e.to_string())?;
    if args.print_run_id {
        eprintln!("{run_id}");
    }

    for index in 0..gate.suites.len() {
        if let RunTarget::Gate { members, .. } = &mut record.target {
            members[index].state = GateMemberState::Running;
        }
        store.write_record(&record).map_err(|e| e.to_string())?;

        let suite = registry
            .suite(&gate.suites[index])
            .map_err(|e| e.to_string())?;
        let suite_params = suite
            .params
            .iter()
            .map(|key| (key.clone(), given[key].clone()))
            .collect();
        let child = execute_suite(
            &registry,
            &suite.name,
            &suite_params,
            Some(run_id.clone()),
            Some(&store.tool_pid_path(&run_id)),
            false,
        )?;
        let failed = child
            .verdict
            .as_ref()
            .is_some_and(|verdict| verdict.kind != VerdictKind::Met);
        if let RunTarget::Gate { members, .. } = &mut record.target {
            let member = &mut members[index];
            member.run_id = Some(child.run_id.clone());
            member.state = GateMemberState::Finished;
            member.duration_secs = child.duration_secs;
            member.tool_exit = child.tool_exit;
            member.verdict = child.verdict.clone();
        }
        store.write_record(&record).map_err(|e| e.to_string())?;
        if failed {
            break;
        }
    }

    let RunTarget::Gate { members, .. } = &record.target else {
        unreachable!("gate record has a gate target")
    };
    let evidence = if members
        .iter()
        .filter_map(|member| member.verdict.as_ref())
        .any(|verdict| verdict.evidence == Evidence::Weak)
    {
        Evidence::Weak
    } else {
        Evidence::Strong
    };
    let failed_member = members.iter().find_map(|member| {
        member
            .verdict
            .as_ref()
            .filter(|verdict| verdict.kind != VerdictKind::Met)
            .map(|verdict| (member.suite.clone(), verdict.kind))
    });
    let (kind, reason, violations) = match failed_member {
        Some((suite, VerdictKind::Violated)) => (VerdictKind::Violated, None, vec![suite]),
        Some((_, VerdictKind::InstrumentError)) => (
            VerdictKind::InstrumentError,
            Some(Reason::MemberInstrumentError),
            Vec::new(),
        ),
        Some((_, VerdictKind::Met)) => unreachable!(),
        None => (VerdictKind::Met, None, Vec::new()),
    };
    record.verdict = Some(Verdict {
        kind,
        reason,
        evidence,
        counts: Counts::default(),
        violations_total: violations.len() as u64,
        violations,
    });
    record.finished = Some(now_rfc3339());
    record.duration_secs = Some(started_at.elapsed().as_secs_f64());
    store.write_record(&record).map_err(|e| e.to_string())?;

    if args.json {
        println!("{}", report::render_json(&record, RunState::Finished));
    } else {
        print!("{}", report::render_compact(&record));
    }
    Ok(record.verdict.as_ref().expect("just set").exit_code())
}

fn cmd_show(args: ShowArgs, selection: RootSelection<'_>) -> Result<u8, String> {
    let registry = load_registry(selection)?;
    let store = Store::open(&registry.root);
    let record = store
        .read_record_full(&args.run_id)
        .map_err(|e| e.to_string())?;
    let state = store.run_state(&record, &store.clock());
    match state {
        RunState::Finished => {
            if args.json {
                println!("{}", report::render_json(&record, state));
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
            if args.json {
                println!("{}", report::render_json(&record, state));
            } else {
                eprintln!(
                    "panoptest: run {} is still running (started {}); no verdict yet",
                    record.run_id, record.started
                );
            }
            Ok(exit::USAGE_ERROR)
        }
        RunState::Interrupted => {
            if args.json {
                println!("{}", report::render_json(&record, state));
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

fn cmd_output(args: OutputArgs, selection: RootSelection<'_>) -> Result<(), String> {
    let registry = load_registry(selection)?;
    let store = Store::open(&registry.root);
    let selection = crate::output::Selection {
        grep: args
            .grep
            .as_deref()
            .map(regex::Regex::new)
            .transpose()
            .map_err(|e| format!("bad --grep regex: {e}"))?,
        head: args
            .head
            .map(|value| usize::try_from(value).unwrap_or(usize::MAX)),
        tail: args
            .tail
            .map(|value| usize::try_from(value).unwrap_or(usize::MAX)),
        max_bytes: args
            .max_bytes
            .map(|value| usize::try_from(value).unwrap_or(usize::MAX)),
        offset: 0,
    };
    let excerpt = crate::output::read_excerpt(
        &store,
        &args.run_id,
        args.stream.into(),
        args.path.as_deref(),
        &selection,
    )?;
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

fn cmd_list(selection: RootSelection<'_>) -> Result<(), String> {
    let registry = load_registry(selection)?;
    if registry.suites.is_empty() && registry.gates.is_empty() {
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
    let gate_width = registry
        .gates
        .keys()
        .map(|name| name.len())
        .max()
        .unwrap_or(0);
    for gate in registry.gates.values() {
        let mut line = format!(
            "{:gate_width$}  gate  suites: {}",
            gate.name,
            gate.suites.join(", ")
        );
        if !gate.params.is_empty() {
            let _ = write!(line, "  params: {}", gate.params.join(", "));
        }
        if let Some(desc) = &gate.description {
            let _ = write!(line, "  — {desc}");
        }
        println!("{line}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::scratch::Scratch;

    /// The run-store line is appended once, on its own line, and a file
    /// that is not UTF-8 is refused and left byte-for-byte alone.
    #[test]
    fn gitignore_line_is_appended_exactly_once() {
        let scratch = Scratch::outside_repo("cli-gitignore");
        let path = scratch.path().join(".gitignore");
        let run = |initial: Option<&[u8]>| {
            let _ = std::fs::remove_file(&path);
            if let Some(bytes) = initial {
                std::fs::write(&path, bytes).unwrap();
            }
            let result = append_gitignore_line(&path);
            (result, std::fs::read(&path).unwrap_or_default())
        };
        let (result, bytes) = run(None);
        assert!(result.unwrap());
        assert_eq!(bytes, b"/.panoptest/\n");
        let (result, bytes) = run(Some(b"target/"));
        assert!(result.unwrap());
        assert_eq!(bytes, b"target/\n/.panoptest/\n");
        let (result, bytes) = run(Some(b"target/\n"));
        assert!(result.unwrap());
        assert_eq!(bytes, b"target/\n/.panoptest/\n");
        let (result, bytes) = run(Some(b"/.panoptest/\n"));
        assert!(!result.unwrap());
        assert_eq!(bytes, b"/.panoptest/\n");
        let (result, bytes) = run(Some(b"target/\n\xff\n"));
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::InvalidData);
        assert_eq!(bytes, b"target/\n\xff\n");
    }

    /// Created once, then left alone; any other failure is an error, never
    /// reported as "left unchanged".
    #[test]
    fn mcp_json_is_created_once_and_failures_are_errors() {
        let scratch = Scratch::outside_repo("cli-mcp-json");
        let path = scratch.path().join(".mcp.json");
        assert_eq!(write_mcp_json(&path), Ok(true));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), MCP_JSON);
        assert_eq!(write_mcp_json(&path), Ok(false));
        let err = write_mcp_json(&scratch.path().join("missing/.mcp.json")).unwrap_err();
        assert!(err.contains("cannot write .mcp.json"), "{err}");
    }
}
