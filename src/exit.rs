// SPDX-License-Identifier: MIT OR Apache-2.0
//! The frozen exit-code contract. Agents branch on these values, so a value
//! is never repurposed; see `docs/design/kickoff-v0.md` "FROZEN — verdicts
//! and exit codes". Note the deliberate mirroring of the wrapped tools:
//! cargo-mutants exits 1 on usage, 2 on missed mutants, 4 on a failed
//! baseline; nextest exits 4 when no tests ran — so inner and outer exits
//! agree in the common cases.

/// Expectation met, with structural evidence (the Greek *telos* — the
/// contract reached its proper end).
pub const EXPECTATION_MET: u8 = 0;
/// Usage error: bad arguments, unknown suite, undeclared param,
/// unimplemented command (*hamartia* — the caller missed the mark).
pub const USAGE_ERROR: u8 = 1;
/// Expectation violated: missed mutants, unexpected pass/fail (*parabasis* —
/// a transgression of the contract).
pub const EXPECTATION_VIOLATED: u8 = 2;
/// No trustworthy verdict was produced: zero tests selected, zero mutants
/// generated, baseline already failing, or the tool itself failed. Never
/// conflated with met or violated (*aporia* — the reading ended without a
/// conclusion).
pub const INSTRUMENT_ERROR: u8 = 4;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes_are_frozen() {
        // The public contract, pinned: 0 met, 1 usage, 2 violated,
        // 4 instrument error. A failure here means the contract moved.
        assert_eq!(EXPECTATION_MET, 0);
        assert_eq!(USAGE_ERROR, 1);
        assert_eq!(EXPECTATION_VIOLATED, 2);
        assert_eq!(INSTRUMENT_ERROR, 4);
    }
}
