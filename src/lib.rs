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
//!
//! # This library is internal
//!
//! The crate is published for its `panoptest` binary. This Rust API is
//! internal and unstable: any of it may change or go away in any 0.x
//! release, without a deprecation period. Do not depend on it. The frozen
//! surfaces are the binary's: its exit codes, the registry format, the
//! verdict and `reason` strings, and the MCP tool names, parameters and
//! response shapes, with the exceptions the README's "Stability" section
//! lists.

pub mod cli;
pub mod config;
pub mod exit;
pub mod mcp;
pub mod metrics;
pub mod output;
pub mod parsers;
pub mod provenance;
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
