// SPDX-License-Identifier: MIT OR Apache-2.0
//! panoptest binary — argv in, frozen exit code out. All behaviour lives in
//! the library; this file only maps clap's parse outcome onto the contract.

use std::process::ExitCode;

use clap::Parser;
use clap::error::ErrorKind;

use panoptest::cli::{self, Cli};
use panoptest::exit;

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) => {
            // clap's own `Error::exit` uses code 2, which the frozen contract
            // reserves for a violated expectation. Help and version are
            // successes; every other parse outcome (including a bare
            // `panoptest`) is a usage error.
            let code = match err.kind() {
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion => exit::EXPECTATION_MET,
                _ => exit::USAGE_ERROR,
            };
            let _ = err.print();
            return ExitCode::from(code);
        }
    };
    ExitCode::from(cli::dispatch(cli))
}
