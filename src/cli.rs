// SPDX-License-Identifier: MIT OR Apache-2.0
//! The clap surface for the frozen v0 CLI, and per-command dispatch.
//!
//! Commands land across M2; anything not yet implemented exits with a usage
//! error (1), never a fake verdict. `mcp` stays a stub until M3.

use clap::{Args, Parser, Subcommand, ValueEnum};

use crate::exit;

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
    let name = match cli.cmd {
        Cmd::Init => "init",
        Cmd::List => "list",
        Cmd::Run(_) => "run",
        Cmd::Runs => "runs",
        Cmd::Show(_) => "show",
        Cmd::Output(_) => "output",
        Cmd::Mcp => "mcp",
    };
    eprintln!("panoptest: `{name}` is not implemented yet (M2/M3 — see docs/kickoff-v0.md)");
    exit::USAGE_ERROR
}
