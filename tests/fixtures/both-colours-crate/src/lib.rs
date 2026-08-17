// SPDX-License-Identifier: MIT OR Apache-2.0
//! The both-colours fixture: two tiny pure functions whose generated
//! mutants are all killed by `tests/kill.rs` — unless the weakening env var
//! disarms the assertions. Every mutation point here must be killable ONLY
//! by those guarded assertions; keep the functions trivial and loop-free so
//! the sweep stays fast on every platform.

pub fn is_even(n: u64) -> bool {
    n % 2 == 0
}

pub fn describe(n: u64) -> String {
    if is_even(n) {
        format!("{n} is even")
    } else {
        format!("{n} is odd")
    }
}
