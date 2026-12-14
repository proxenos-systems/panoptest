// SPDX-License-Identifier: MIT OR Apache-2.0
//! panoptest core — evidence-grade test orchestration for agent-driven
//! development.
//!
//! The library holds everything testable; the binary (`src/main.rs`) is a
//! thin argv shell. Every run resolves to a three-valued verdict
//! (`Met | Violated | InstrumentError`) backed by structural evidence; "the
//! instrument did not actually measure anything" is a first-class outcome
//! that can never masquerade as success — or as failure. The frozen design
//! lives in `docs/design/kickoff-v0.md`.

pub mod cli;
pub mod config;
pub mod exit;
pub mod mcp;
pub mod metrics;
pub mod mutants_args;
pub mod output;
pub mod parsers;
pub mod provenance;
pub mod regular_file;
pub mod report;
pub mod runner;
pub mod store;
pub mod template;
pub mod verdict;

/// Fixture helpers shared with the integration tests — one definition each
/// of a drop-guarded scratch directory and of a `git` isolated from the
/// machine's configuration, rather than a copy per test module.
#[cfg(test)]
#[path = "../tests/common"]
mod test_support {
    pub mod git;
    pub mod scratch;
}
