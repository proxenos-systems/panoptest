// SPDX-License-Identifier: MIT OR Apache-2.0
//! panoptest — evidence-grade test orchestration for agent-driven development.
//!
//! v0 skeleton: the subcommand surface and the exit-code contract are reserved
//! here; implementations land in M2 (core engine) and M3 (MCP facade).
//! The frozen design lives in `docs/kickoff-v0.md`.

use std::env;
use std::process::ExitCode;

/// Exit codes are panoptest's public contract — agents branch on them, so a
/// value is never repurposed. `VIOLATED` and `INSTRUMENT_ERROR` are reserved
/// until M2 wires the verdict engine.
#[allow(dead_code)]
mod exit {
    /// Expectation met, with structural evidence.
    pub const MET: u8 = 0;
    /// Usage error (bad arguments, unknown suite, unimplemented command).
    pub const USAGE: u8 = 1;
    /// Expectation violated (missed mutants, unexpected pass/fail).
    pub const VIOLATED: u8 = 2;
    /// No trustworthy verdict was produced: zero tests selected, zero mutants
    /// generated, baseline already failing, or the tool itself failed. Never
    /// conflated with MET or VIOLATED.
    pub const INSTRUMENT_ERROR: u8 = 4;
}

const USAGE: &str = "\
panoptest — evidence-grade test orchestration for agent-driven development

Usage: panoptest <command> [args]

Commands (v0 surface; unimplemented commands exit 1):
  init      scaffold panoptest.toml and the run-store gitignore entry
  list      list registered suites
  run       run a suite and print a compact verdict
  runs      list recent runs
  show      show a stored run's verdict
  output    bounded retrieval from a stored run (--grep/--head/--tail)
  mcp       serve the MCP stdio facade
";

fn main() -> ExitCode {
    let arg = env::args().nth(1);
    match arg.as_deref() {
        Some("--version" | "-V") => {
            println!("panoptest {}", env!("CARGO_PKG_VERSION"));
            ExitCode::from(exit::MET)
        }
        Some("--help" | "-h") => {
            print!("{USAGE}");
            ExitCode::from(exit::MET)
        }
        Some(cmd @ ("init" | "list" | "run" | "runs" | "show" | "output" | "mcp")) => {
            eprintln!("panoptest: `{cmd}` is not implemented yet (M2/M3 — see docs/kickoff-v0.md)");
            ExitCode::from(exit::USAGE)
        }
        Some(other) => {
            eprintln!("panoptest: unknown command `{other}`\n");
            eprint!("{USAGE}");
            ExitCode::from(exit::USAGE)
        }
        None => {
            eprint!("{USAGE}");
            ExitCode::from(exit::USAGE)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::exit;

    #[test]
    fn exit_codes_are_frozen() {
        // The public contract, pinned: 0 met, 1 usage, 2 violated,
        // 4 instrument error. A failure here means the contract moved.
        assert_eq!(exit::MET, 0);
        assert_eq!(exit::USAGE, 1);
        assert_eq!(exit::VIOLATED, 2);
        assert_eq!(exit::INSTRUMENT_ERROR, 4);
    }
}
