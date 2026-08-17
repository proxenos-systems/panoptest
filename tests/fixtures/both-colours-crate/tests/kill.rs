// SPDX-License-Identifier: MIT OR Apache-2.0
//! The killing test, with two env-var switches that make the whole crate a
//! two-colour instrument:
//! - PANOPTEST_FIXTURE_BASELINE_RED: panic on the UNMUTATED tree, so
//!   cargo-mutants exits 4 (baseline failed) for real.
//! - PANOPTEST_FIXTURE_WEAKEN: pass without asserting anything, so real
//!   mutants really survive.
//! cargo-mutants inherits the environment into its scratch-tree test runs,
//! which is exactly what lets a panoptest suite-level `env` table flip the
//! colours.

use both_colours::{describe, is_even};

#[test]
fn kills_all_mutants() {
    if std::env::var_os("PANOPTEST_FIXTURE_BASELINE_RED").is_some() {
        panic!("forced red baseline (PANOPTEST_FIXTURE_BASELINE_RED)");
    }
    if std::env::var_os("PANOPTEST_FIXTURE_WEAKEN").is_some() {
        return; // assertion-free pass: mutants survive
    }
    assert!(is_even(0));
    assert!(!is_even(1));
    assert!(is_even(2));
    assert!(!is_even(3));
    assert_eq!(describe(2), "2 is even");
    assert_eq!(describe(3), "3 is odd");
}

/// Deliberately assertion-free: exists so summary lines read "2 tests run"
/// (the plural form) and so a second junit testcase is always present.
#[test]
fn second_test_for_plural_summary() {}
