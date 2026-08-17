// SPDX-License-Identifier: MIT OR Apache-2.0
//! The clap surface for the frozen v0 CLI, and per-command dispatch.
//!
//! Commands land across M2; anything not yet implemented exits with a usage
//! error (1), never a fake verdict. `mcp` stays a stub until M3.

use std::fmt::Write as _;
use std::path::Path;

use clap::{Args, Parser, Subcommand, ValueEnum};
use time::OffsetDateTime;

use crate::store::{RunState, Store};
use crate::verdict::{Verdict, VerdictKind};
use crate::{config, exit};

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
        Cmd::Run(_) => unimplemented("run"),
        Cmd::Runs => cmd_runs().map(|()| exit::EXPECTATION_MET),
        Cmd::Show(_) => unimplemented("show"),
        Cmd::Output(_) => unimplemented("output"),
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
                        .map(verdict_label)
                        .unwrap_or_else(|| "interrupted".to_string()),
                    RunState::Running => "running".to_string(),
                    RunState::Interrupted => "interrupted".to_string(),
                };
                let duration = record
                    .duration_secs
                    .map(|s| format!("  {}", format_duration(s)))
                    .unwrap_or_default();
                println!("{id}  {}  {state}{duration}", record.suite);
            }
            Err(_) => println!("{id}  (unreadable meta.json)"),
        }
    }
    Ok(())
}

fn verdict_label(verdict: &Verdict) -> String {
    match verdict.kind {
        VerdictKind::Met => "MET".to_string(),
        VerdictKind::Violated => "VIOLATED".to_string(),
        VerdictKind::InstrumentError => match verdict.reason {
            Some(reason) => format!("INSTRUMENT ERROR({})", reason.as_str()),
            None => "INSTRUMENT ERROR".to_string(),
        },
    }
}

fn format_duration(secs: f64) -> String {
    if secs >= 60.0 {
        format!("{}m{:02}s", (secs / 60.0) as u64, (secs % 60.0) as u64)
    } else {
        format!("{secs:.1}s")
    }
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
