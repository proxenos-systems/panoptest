// SPDX-License-Identifier: MIT OR Apache-2.0
//! cargo-mutants' own command line, read the way the tool reads it, and
//! what each option does to a sweep's scope.
//!
//! A sweep is *complete* for a file it tested when it tested every mutant
//! the suite's definition generates there, and *partial* when an option or
//! a config key narrowed that set (`docs/design/assess.md`, "Complete vs
//! partial sweeps"). Every option, alias and config key the pinned
//! cargo-mutants (27.1.0) declares is classified here: the options and the
//! one visible alias its `--help` lists, and the hidden option and aliases
//! only its source declares (read from the 27.1.0 crate's `src/main.rs`).
//! One this module
//! does not know makes the sweep partial, so a narrowing option added by a
//! later release is never mistaken for a full sweep.
//! `e2e_mutants_option_tables_cover_the_pinned_tool` (tests/e2e.rs) fails
//! when the installed tool's `--help` (its option lines and its visible
//! `[aliases: …]`) or config schema and these tables differ, or when the
//! tool refuses a hidden option or alias listed here; a hidden option or
//! alias the source adds is found only by reading it again.
//!
//! Experimental, like the metrics ledger that records what it reads.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::regular_file::Links;

/// What an option or config key does to a sweep's scope.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Class {
    /// Chooses whole files or packages, or says where the workspace is. A
    /// file is swept whole or not at all, so the sweep stays complete for
    /// every file it tested; the comparison key ignores it.
    Selects,
    /// Tests fewer of a file's mutants: the sweep is partial.
    Narrows,
    /// Changes which tests run or which mutants exist: part of the
    /// suite's definition, kept in the comparison key.
    Defines,
    /// How the sweep runs or reports; the comparison key ignores it.
    Runs,
}

/// One option of the pinned tool.
#[derive(Copy, Clone, Debug)]
pub struct Opt {
    /// With its leading `--`.
    pub long: &'static str,
    pub short: Option<char>,
    pub takes_value: bool,
    pub class: Class,
    /// Accepted, but not listed by `--help`.
    pub hidden: bool,
}

const fn opt(long: &'static str, short: Option<char>, takes_value: bool, class: Class) -> Opt {
    Opt {
        long,
        short,
        takes_value,
        class,
        hidden: false,
    }
}

const fn hidden_opt(long: &'static str, takes_value: bool, class: Class) -> Opt {
    Opt {
        hidden: true,
        ..opt(long, None, takes_value, class)
    }
}

use Class::{Defines, Narrows, Runs, Selects};

/// Every option of cargo-mutants 27.1.0, in its `--help` order, with the
/// hidden one beside the option it negates.
/// `--baseline` is `Runs` here; its value `skip` narrows (see
/// [`effective_class`]).
pub const OPTIONS: &[Opt] = &[
    opt("--help", Some('h'), false, Runs),
    // Build
    opt("--cap-lints", None, true, Defines),
    opt("--profile", None, true, Defines),
    // Config
    opt("--config", None, true, Runs),
    opt("--no-config", None, false, Runs),
    // Copying
    opt("--copy-target", None, true, Runs),
    hidden_opt("--no-copy-target", false, Runs),
    opt("--copy-vcs", None, true, Defines),
    opt("--gitignore", None, true, Defines),
    opt("--in-place", None, false, Runs),
    // Debug
    opt("--leak-dirs", None, false, Runs),
    opt("--level", Some('L'), true, Runs),
    // Lists one file's mutants and tests none: never a complete sweep.
    opt("--Zmutate-file", None, true, Narrows),
    // Execution
    opt("--baseline", None, true, Runs),
    opt("--build-timeout-multiplier", None, true, Runs),
    opt("--build-timeout", None, true, Runs),
    opt("--cargo-arg", Some('C'), true, Defines),
    opt("--cargo-test-arg", None, true, Defines),
    opt("--check", None, false, Narrows),
    opt("--jobs", Some('j'), true, Runs),
    opt("--jobserver", None, true, Runs),
    opt("--jobserver-tasks", None, true, Runs),
    opt("--list", None, false, Runs),
    opt("--list-files", None, false, Runs),
    opt("--minimum-test-timeout", None, true, Runs),
    opt("--no-shuffle", None, false, Runs),
    opt("--shard", None, true, Narrows),
    opt("--shuffle", None, false, Runs),
    opt("--timeout", Some('t'), true, Runs),
    opt("--timeout-multiplier", None, true, Runs),
    // nextest runs no doctests: the two tools run different tests.
    opt("--test-tool", None, true, Defines),
    opt("--sharding", None, true, Runs),
    // Feature Selection
    opt("--features", None, true, Defines),
    opt("--no-default-features", None, false, Defines),
    opt("--all-features", None, false, Defines),
    // Filters
    opt("--re", Some('F'), true, Narrows),
    opt("--exclude", Some('e'), true, Selects),
    opt("--exclude-re", Some('E'), true, Narrows),
    opt("--file", Some('f'), true, Selects),
    opt("--in-diff", Some('D'), true, Narrows),
    opt("--iterate", None, false, Narrows),
    opt("--package", Some('p'), true, Selects),
    opt("--skip-calls", None, true, Defines),
    opt("--skip-calls-defaults", None, true, Defines),
    opt("--workspace", None, false, Selects),
    // Generate
    opt("--error", None, true, Defines),
    // Input
    opt("--dir", Some('d'), true, Selects),
    opt("--manifest-path", None, true, Selects),
    // Meta
    opt("--completions", None, true, Runs),
    opt("--version", None, false, Runs),
    // Output
    opt("--all-logs", None, false, Runs),
    opt("--annotations", None, true, Runs),
    opt("--caught", Some('v'), false, Runs),
    opt("--colors", None, true, Runs),
    opt("--json", None, false, Runs),
    opt("--line-col", None, true, Runs),
    opt("--no-times", None, false, Runs),
    opt("--output", Some('o'), true, Runs),
    opt("--unviable", Some('V'), false, Runs),
    opt("--diff", None, false, Runs),
    // Tests
    opt("--test-package", None, true, Defines),
    opt("--test-workspace", None, true, Defines),
    // Hidden from the summary, listed in --help
    opt("--emit-schema", None, true, Runs),
];

/// Every key of cargo-mutants 27.1.0's config file
/// (`cargo mutants --emit-schema config`). The file's content id joins the
/// comparison key, so only `Narrows` changes what is read from it.
pub const CONFIG_KEYS: &[(&str, Class)] = &[
    ("additional_cargo_args", Defines),
    ("additional_cargo_test_args", Defines),
    ("all_features", Defines),
    ("build_timeout_multiplier", Runs),
    ("cap_lints", Defines),
    ("copy_target", Runs),
    ("copy_vcs", Defines),
    ("error_values", Defines),
    ("examine_globs", Selects),
    ("examine_re", Narrows),
    ("exclude_globs", Selects),
    // The repository's standing exclusions: part of what "every mutant"
    // means for it, not a narrowing of one sweep.
    ("exclude_re", Defines),
    ("features", Defines),
    ("gitignore", Defines),
    ("minimum_test_timeout", Runs),
    ("no_default_features", Defines),
    ("output", Runs),
    ("profile", Defines),
    ("sharding", Runs),
    ("skip_calls", Defines),
    ("skip_calls_defaults", Defines),
    ("test_package", Defines),
    ("test_tool", Defines),
    ("test_workspace", Defines),
    ("timeout_multiplier", Runs),
];

/// Other long names cargo-mutants 27.1.0 accepts, each with the option it
/// names. `--help` shows `--copy_git` as `[aliases: copy_git]` under
/// `--copy-vcs`; the rest are hidden.
pub const ALIASES: &[(&str, &str)] = &[
    ("--copy_git", "--copy-vcs"),
    ("--regex", "--re"),
    ("--examine-regex", "--re"),
    ("--examine-re", "--re"),
    ("--exclude-regex", "--exclude-re"),
];

/// The option `name` names, an alias read as the option it stands for.
fn long_option(name: &str) -> Option<&'static Opt> {
    let name = ALIASES
        .iter()
        .find(|(alias, _)| *alias == name)
        .map_or(name, |(_, long)| *long);
    OPTIONS.iter().find(|o| o.long == name)
}

fn short_option(c: char) -> Option<&'static Opt> {
    OPTIONS.iter().find(|o| o.short == Some(c))
}

fn config_class(key: &str) -> Option<Class> {
    CONFIG_KEYS.iter().find(|(k, _)| *k == key).map(|(_, c)| *c)
}

/// An option's class with its value: `--baseline skip` scores every
/// mutant caught, so it narrows; any other baseline setting only runs.
pub fn effective_class(long: &str, value: Option<&str>) -> Option<Class> {
    let opt = long_option(long)?;
    if opt.long == "--baseline" && value == Some("skip") {
        return Some(Narrows);
    }
    Some(opt.class)
}

/// A suite's argv as cargo-mutants reads it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Args {
    /// Each known option, by its long name (an alias's option's), with its
    /// value, in argv order.
    pub options: Vec<(&'static str, Option<String>)>,
    /// What follows `--`: the test tool's own arguments, in order.
    pub test_args: Vec<String>,
    /// Anything not read as a known option, verbatim. A whole argv that is
    /// not a `cargo mutants` command lands here.
    pub unknown: Vec<String>,
}

impl Args {
    /// The last value given for `long` (the one cargo-mutants uses).
    pub fn value(&self, long: &str) -> Option<&str> {
        self.options
            .iter()
            .rev()
            .find(|(name, _)| *name == long)
            .and_then(|(_, value)| value.as_deref())
    }

    pub fn has(&self, long: &str) -> bool {
        self.options.iter().any(|(name, _)| *name == long)
    }
}

/// Read a suite's argv. The command is `… mutants <options> [-- <test
/// args>]`: everything up to the first `mutants` is the launcher (`cargo`,
/// `cargo +stable`, `cargo-mutants`). Spellings accepted: `--opt v`,
/// `--opt=v`, `-j8`, `-j=8`, `-j 8`, and clustered flags (`-vV`).
pub fn parse(argv: &[String]) -> Args {
    let mut args = Args::default();
    let Some(start) = argv.iter().position(|a| a == "mutants") else {
        args.unknown = argv.to_vec();
        return args;
    };
    let mut rest = argv[start + 1..].iter();
    while let Some(arg) = rest.next() {
        if arg == "--" {
            args.test_args = rest.cloned().collect();
            break;
        }
        if let Some(body) = arg.strip_prefix("--") {
            let (name, inline) = match body.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (body, None),
            };
            match long_option(&format!("--{name}")) {
                Some(opt) if opt.takes_value => {
                    match inline.map(str::to_string).or_else(|| rest.next().cloned()) {
                        Some(value) => args.options.push((opt.long, Some(value))),
                        None => args.unknown.push(arg.clone()),
                    }
                }
                Some(opt) if inline.is_none() => args.options.push((opt.long, None)),
                // An unknown name, or a value given to a flag.
                _ => args.unknown.push(arg.clone()),
            }
        } else if let Some(cluster) = arg.strip_prefix('-').filter(|c| !c.is_empty()) {
            for (at, c) in cluster.char_indices() {
                match short_option(c) {
                    Some(opt) if opt.takes_value => {
                        let attached = &cluster[at + c.len_utf8()..];
                        let attached = attached.strip_prefix('=').unwrap_or(attached);
                        let value = if attached.is_empty() {
                            rest.next().cloned()
                        } else {
                            Some(attached.to_string())
                        };
                        match value {
                            Some(value) => args.options.push((opt.long, Some(value))),
                            None => args.unknown.push(arg.clone()),
                        }
                        break;
                    }
                    Some(opt) => args.options.push((opt.long, None)),
                    None => {
                        args.unknown.push(arg.clone());
                        break;
                    }
                }
            }
        } else {
            // cargo-mutants takes no positional argument.
            args.unknown.push(arg.clone());
        }
    }
    args
}

/// Whether a sweep tested every mutant its definition generates in each
/// file it tested.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Completeness {
    Complete,
    /// Partial, and the first cause found: an option, a config key, or
    /// why the command could not be read.
    Partial(String),
}

/// The effective mutants config file, as read before the tool starts.
#[derive(Clone, Debug, PartialEq)]
pub enum Config {
    /// `--no-config`, or no file where cargo-mutants looks.
    Absent,
    Table(toml::Table),
    /// Present but not readable as TOML (or not readable at all).
    Unreadable,
}

/// The most of a config file panoptest reads (1 MiB; cargo-mutants'
/// own are a few lines). A larger one is [`Config::Unreadable`].
pub const MAX_CONFIG_BYTES: u64 = 1 << 20;

impl Config {
    /// Read the file at `path`, and return its bytes for its content id.
    /// `None` (`--no-config`) and a missing file are both
    /// [`Config::Absent`]. Anything but a regular file of at most
    /// [`MAX_CONFIG_BYTES`] is [`Config::Unreadable`], without waiting on
    /// it: the read happens before the suite's timeout starts.
    pub fn load(path: Option<&Path>) -> (Config, Option<Vec<u8>>) {
        let Some(path) = path else {
            return (Config::Absent, None);
        };
        if matches!(path.try_exists(), Ok(false)) {
            return (Config::Absent, None);
        }
        let Some(bytes) = crate::regular_file::read(path, MAX_CONFIG_BYTES, Links::Follow) else {
            return (Config::Unreadable, None);
        };
        let config = std::str::from_utf8(&bytes)
            .ok()
            .and_then(|text| text.parse::<toml::Table>().ok())
            .map_or(Config::Unreadable, Config::Table);
        (config, Some(bytes))
    }
}

/// Where cargo-mutants reads its config: nowhere under `--no-config`;
/// `--config FILE`, relative to the suite's directory; otherwise
/// `.cargo/mutants.toml` in the workspace root.
pub fn config_path(args: &Args, cwd: &Path, workspace_root: &Path) -> Option<PathBuf> {
    if args.has("--no-config") {
        return None;
    }
    match args.value("--config") {
        Some(file) => Some(cwd.join(file)),
        None => Some(workspace_root.join(".cargo").join("mutants.toml")),
    }
}

/// Whether a list-valued config key is empty (`[]`): every key that can
/// narrow is a list in the pinned tool's schema, so any other value is
/// taken as narrowing.
fn is_empty_value(value: &toml::Value) -> bool {
    value.as_array().is_some_and(Vec::is_empty)
}

/// Complete, or partial with the first cause: an unread argument, then a
/// narrowing option in argv order, then the config file.
pub fn completeness(args: &Args, config: &Config) -> Completeness {
    if let Some(first) = args.unknown.first() {
        return Completeness::Partial(format!("unknown argument `{first}`"));
    }
    for (name, value) in &args.options {
        if effective_class(name, value.as_deref()) == Some(Narrows) {
            return Completeness::Partial((*name).to_string());
        }
    }
    match config {
        Config::Absent => {}
        Config::Unreadable => return Completeness::Partial("unreadable mutants config".into()),
        Config::Table(table) => {
            for (key, value) in table {
                match config_class(key) {
                    None => {
                        return Completeness::Partial(format!("unknown config key `{key}`"));
                    }
                    Some(Narrows) if !is_empty_value(value) => {
                        return Completeness::Partial(format!("config `{key}`"));
                    }
                    Some(_) => {}
                }
            }
        }
    }
    Completeness::Complete
}

/// The argv part of a sweep's comparison key: the options that define the
/// suite or narrow the sweep, ordered by name (an option given more than
/// once keeps its values' order, which can matter), then anything unread
/// and the test tool's arguments as written, then the config file's
/// content id. Two sweeps with the same suite and key tested the same
/// mutants against the same tests (`docs/design/assess.md`, "The
/// comparison key") — once Phase 2, where the key is first used, adds
/// nextest's config id (`.config/nextest.toml` can filter tests) and
/// encodes the parts as a list, so no two argvs join to one string.
pub fn comparison_key(args: &Args, config_id: Option<&str>) -> String {
    let mut options: Vec<_> = args
        .options
        .iter()
        .filter(|(name, value)| {
            effective_class(name, value.as_deref()).is_some_and(|c| matches!(c, Defines | Narrows))
        })
        .collect();
    options.sort_by_key(|(name, _)| *name);
    let mut parts: Vec<String> = options
        .into_iter()
        .map(|(name, value)| match value {
            Some(value) => format!("{name}={value}"),
            None => (*name).to_string(),
        })
        .chain(args.unknown.iter().cloned())
        .collect();
    if !args.test_args.is_empty() {
        parts.push("--".to_string());
        parts.extend(args.test_args.iter().cloned());
    }
    parts.push(format!("config:{}", config_id.unwrap_or("unknown")));
    parts.join(" ")
}

/// The environment variable `--jobs` falls back to.
pub const JOBS_ENV: &str = "CARGO_MUTANTS_JOBS";

/// The jobs setting cargo-mutants will use: `--jobs` in argv wins, then
/// [`JOBS_ENV`] in the suite's env, then in the environment panoptest
/// inherited (the runner passes it on), else 1. `None` when the value in
/// force cannot be read as a number.
pub fn jobs(
    args: &Args,
    suite_env: &BTreeMap<String, String>,
    inherited: Option<&str>,
) -> Option<u32> {
    let text = args
        .value("--jobs")
        .or_else(|| suite_env.get(JOBS_ENV).map(String::as_str))
        .or(inherited);
    match text {
        None => Some(1),
        Some(text) => text.trim().parse().ok(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(words: &str) -> Vec<String> {
        words.split_whitespace().map(str::to_string).collect()
    }

    fn read(words: &str) -> Args {
        parse(&argv(words))
    }

    fn partial(cause: &str) -> Completeness {
        Completeness::Partial(cause.to_string())
    }

    fn config(text: &str) -> Config {
        Config::Table(text.parse().unwrap())
    }

    #[test]
    fn every_spelling_reads_the_same_option_and_value() {
        for words in [
            "cargo mutants --jobs 8",
            "cargo mutants --jobs=8",
            "cargo mutants -j 8",
            "cargo mutants -j8",
            "cargo mutants -j=8",
        ] {
            let args = read(words);
            assert_eq!(args.options, [("--jobs", Some("8".to_string()))], "{words}");
            assert!(args.unknown.is_empty(), "{words}");
        }
        let args = read("cargo mutants -fsrc/x.rs -f src/y.rs --file=src/z.rs");
        let files: Vec<_> = args.options.iter().map(|(_, v)| v.as_deref()).collect();
        assert_eq!(
            files,
            [Some("src/x.rs"), Some("src/y.rs"), Some("src/z.rs")]
        );
        assert_eq!(args.value("--file"), Some("src/z.rs"), "the last one wins");
    }

    #[test]
    fn a_value_is_never_read_as_an_option() {
        // `-e` as a value, and a value that looks like a short cluster.
        let args = read("cargo mutants --file -e --re -vV");
        assert_eq!(
            args.options,
            [
                ("--file", Some("-e".to_string())),
                ("--re", Some("-vV".to_string()))
            ]
        );
        let args = read("cargo mutants --file src/x.rs --test-tool=nextest");
        assert_eq!(args.value("--file"), Some("src/x.rs"));
        assert_eq!(args.value("--test-tool"), Some("nextest"));
        assert!(args.unknown.is_empty());
    }

    #[test]
    fn clustered_flags_end_at_the_first_option_with_a_value() {
        let args = read("cargo mutants -vVj4");
        assert_eq!(
            args.options,
            [
                ("--caught", None),
                ("--unviable", None),
                ("--jobs", Some("4".to_string()))
            ]
        );
    }

    #[test]
    fn the_launcher_and_the_test_args_are_kept_apart() {
        let args = read("cargo +stable mutants -p core -- -E binary(core) --no-capture");
        assert_eq!(args.options, [("--package", Some("core".to_string()))]);
        assert_eq!(args.test_args, ["-E", "binary(core)", "--no-capture"]);
        // Options after `--` belong to the test tool, not to cargo-mutants.
        assert!(!read("cargo mutants -- --in-diff x").has("--in-diff"));
    }

    #[test]
    fn what_cannot_be_read_is_kept_verbatim() {
        let args = read("cargo mutants --frobnicate -Z src/x.rs --check=yes --file");
        assert_eq!(
            args.unknown,
            ["--frobnicate", "-Z", "src/x.rs", "--check=yes", "--file"]
        );
        // Not a cargo-mutants command at all: the whole argv.
        let wrapper = argv("scripts/sweep.sh --fast");
        assert_eq!(parse(&wrapper).unknown, wrapper);
    }

    #[test]
    fn each_narrowing_option_makes_the_sweep_partial_and_names_itself() {
        for (words, cause) in [
            ("cargo mutants --re foo", "--re"),
            ("cargo mutants -F foo", "--re"),
            ("cargo mutants -E foo", "--exclude-re"),
            ("cargo mutants --shard 0/4", "--shard"),
            ("cargo mutants --in-diff d.diff", "--in-diff"),
            ("cargo mutants -D d.diff", "--in-diff"),
            ("cargo mutants --iterate", "--iterate"),
            ("cargo mutants --check", "--check"),
            ("cargo mutants --baseline skip", "--baseline"),
            ("cargo mutants --baseline=skip", "--baseline"),
        ] {
            assert_eq!(
                completeness(&read(words), &Config::Absent),
                partial(cause),
                "{words}"
            );
        }
        assert_eq!(
            completeness(&read("cargo mutants --baseline run"), &Config::Absent),
            Completeness::Complete
        );
    }

    #[test]
    fn an_unknown_argument_or_config_key_makes_the_sweep_partial() {
        assert_eq!(
            completeness(&read("cargo mutants --frobnicate"), &Config::Absent),
            partial("unknown argument `--frobnicate`")
        );
        assert_eq!(
            completeness(&read("cargo mutants"), &config("frobnicate = true")),
            partial("unknown config key `frobnicate`")
        );
        assert_eq!(
            completeness(&read("cargo mutants"), &Config::Unreadable),
            partial("unreadable mutants config")
        );
        assert_eq!(
            completeness(&parse(&argv("scripts/sweep.sh")), &Config::Absent),
            partial("unknown argument `scripts/sweep.sh`")
        );
    }

    #[test]
    fn the_config_narrows_only_through_examine_re() {
        assert_eq!(
            completeness(&read("cargo mutants"), &config("examine_re = [\"foo\"]")),
            partial("config `examine_re`")
        );
        assert_eq!(
            completeness(&read("cargo mutants"), &config("examine_re = []")),
            Completeness::Complete,
            "an empty list examines everything"
        );
        let standing = config(
            "test_tool = \"nextest\"\nexclude_re = [\"impl Debug\"]\n\
             examine_globs = [\"src/**\"]\nexclude_globs = [\"src/gen.rs\"]\n",
        );
        assert_eq!(
            completeness(&read("cargo mutants"), &standing),
            Completeness::Complete
        );
    }

    #[test]
    fn file_selectors_and_definitions_keep_the_sweep_complete() {
        for words in [
            "cargo mutants -f src/x.rs -e src/gen.rs",
            "cargo mutants -p core --workspace",
            "cargo mutants -d sub --manifest-path sub/Cargo.toml",
            "cargo mutants --features x --all-features --no-default-features",
            "cargo mutants -C=--lib --cargo-test-arg=--release --error E",
            "cargo mutants --skip-calls f --skip-calls-defaults false --profile p",
            "cargo mutants --cap-lints true --copy-vcs true --gitignore false",
            "cargo mutants --test-package core --test-workspace=true -- -E all()",
        ] {
            assert_eq!(
                completeness(&read(words), &Config::Absent),
                Completeness::Complete,
                "{words}"
            );
        }
    }

    /// The registered shapes a sweep is run through, written for this
    /// test: each reads complete or partial as its definition says.
    #[test]
    fn real_suite_shapes_read_as_their_definitions_say() {
        for words in [
            // this repository's own `self-mutants`
            "cargo mutants --file src/x.rs --test-tool=nextest",
            "cargo mutants -p core --test-tool=nextest",
            "cargo mutants --file src/x.rs --features extra --test-tool=nextest",
            "cargo mutants -p core --test-tool=nextest -- -E binary(core)",
            "cargo mutants --file src/x.rs --test-tool=nextest --test-workspace=true",
            "cargo mutants -p core --test-tool=nextest --jobs 4",
            "cargo mutants -p core --test-tool=nextest --jobs 4 -- -E test(/slow/)",
        ] {
            assert_eq!(
                completeness(&read(words), &Config::Absent),
                Completeness::Complete,
                "{words}"
            );
        }
        for (words, cause) in [
            // this repository's own `self-mutants-diff`
            (
                "cargo mutants --in-diff t/m.diff --test-tool=nextest",
                "--in-diff",
            ),
            (
                "cargo mutants --file src/x.rs --re ^x$ --test-workspace=true --test-tool=nextest",
                "--re",
            ),
        ] {
            assert_eq!(
                completeness(&read(words), &Config::Absent),
                partial(cause),
                "{words}"
            );
        }
    }

    #[test]
    fn the_comparison_key_keeps_definitions_and_narrowing_only() {
        let key = |words: &str| comparison_key(&read(words), Some("c1"));
        let base = key("cargo mutants --file src/x.rs");
        assert_eq!(base, "config:c1");
        // Selectors and execution options never split the key.
        assert_eq!(key("cargo mutants -p core -j8 --timeout 60 -o out"), base);
        assert_eq!(key("cargo mutants --baseline run --colors=never"), base);
        // Definitions and narrowing do, in a fixed order.
        assert_eq!(
            key("cargo mutants --test-workspace=true --features b -- -E all()"),
            "--features=b --test-workspace=true -- -E all() config:c1"
        );
        assert_eq!(
            key("cargo mutants --features b --test-workspace=true -- -E all()"),
            key("cargo mutants --test-workspace=true --features b -- -E all()"),
            "the order options were written in does not matter"
        );
        assert_eq!(
            key("cargo mutants --in-diff d --baseline skip"),
            "--baseline=skip --in-diff=d config:c1"
        );
        // The test tool does: nextest runs no doctests.
        assert_eq!(
            key("cargo mutants --test-tool=nextest"),
            "--test-tool=nextest config:c1"
        );
        // A repeated option keeps its values' order; an alias reads as its
        // option.
        assert_eq!(
            key("cargo mutants --cargo-arg=-Z --cargo-arg=x"),
            "--cargo-arg=-Z --cargo-arg=x config:c1"
        );
        assert_ne!(
            key("cargo mutants --cargo-arg=x --cargo-arg=-Z"),
            key("cargo mutants --cargo-arg=-Z --cargo-arg=x")
        );
        assert_eq!(key("cargo mutants --regex f"), key("cargo mutants -F f"));
        // So does anything unread, as written, and the config file's
        // content.
        assert_eq!(key("cargo mutants --frobnicate"), "--frobnicate config:c1");
        assert_eq!(
            key("cargo mutants --zz --aa --features b"),
            "--features=b --zz --aa config:c1"
        );
        assert_eq!(
            comparison_key(&read("cargo mutants"), None),
            "config:unknown"
        );
    }

    /// The aliases and the hidden option the 27.1.0 source declares read
    /// as the options they are, never as unknown arguments.
    #[test]
    fn aliases_and_hidden_options_read_as_their_options() {
        for (words, cause) in [
            ("cargo mutants --regex f", "--re"),
            ("cargo mutants --examine-regex=f", "--re"),
            ("cargo mutants --examine-re f", "--re"),
            ("cargo mutants --exclude-regex f", "--exclude-re"),
        ] {
            assert_eq!(
                completeness(&read(words), &Config::Absent),
                partial(cause),
                "{words}"
            );
        }
        let args = read("cargo mutants --copy_git true --no-copy-target");
        assert_eq!(
            args.options,
            [
                ("--copy-vcs", Some("true".to_string())),
                ("--no-copy-target", None)
            ]
        );
        assert_eq!(completeness(&args, &Config::Absent), Completeness::Complete);
    }

    #[test]
    fn jobs_come_from_argv_then_the_suite_then_the_inherited_env() {
        let none = BTreeMap::new();
        let suite = BTreeMap::from([(JOBS_ENV.to_string(), "6".to_string())]);
        assert_eq!(jobs(&read("cargo mutants"), &none, None), Some(1));
        assert_eq!(jobs(&read("cargo mutants"), &none, Some("8")), Some(8));
        assert_eq!(jobs(&read("cargo mutants"), &suite, Some("8")), Some(6));
        assert_eq!(
            jobs(&read("cargo mutants -j 2"), &suite, Some("8")),
            Some(2)
        );
        assert_eq!(jobs(&read("cargo mutants --jobs=lots"), &none, None), None);
        assert_eq!(jobs(&read("cargo mutants"), &none, Some("")), None);
        // `--jobs 8` and `CARGO_MUTANTS_JOBS=8` are one setting: same key,
        // same jobs.
        assert_eq!(
            comparison_key(&read("cargo mutants --jobs 8"), None),
            comparison_key(&read("cargo mutants"), None)
        );
        assert_eq!(
            jobs(&read("cargo mutants --jobs 8"), &none, None),
            jobs(&read("cargo mutants"), &none, Some("8"))
        );
    }

    #[test]
    fn the_config_is_found_where_cargo_mutants_looks() {
        let cwd = Path::new("/w/crate");
        let root = Path::new("/w");
        assert_eq!(
            config_path(&read("cargo mutants"), cwd, root),
            Some(PathBuf::from("/w/.cargo/mutants.toml"))
        );
        assert_eq!(
            config_path(&read("cargo mutants --config my.toml"), cwd, root),
            Some(PathBuf::from("/w/crate/my.toml"))
        );
        assert_eq!(
            config_path(
                &read("cargo mutants --no-config --config my.toml"),
                cwd,
                root
            ),
            None
        );
    }

    #[test]
    fn a_missing_config_is_absent_and_a_broken_one_unreadable() {
        let scratch = crate::test_support::scratch::Scratch::outside_repo("mutants-args-config");
        let path = scratch.path().join("mutants.toml");
        let load = |path: Option<&Path>| Config::load(path).0;
        assert_eq!(Config::load(Some(&path)), (Config::Absent, None));
        assert_eq!(Config::load(None), (Config::Absent, None));
        std::fs::write(&path, "examine_re = [").unwrap();
        assert_eq!(
            Config::load(Some(&path)),
            (Config::Unreadable, Some(b"examine_re = [".to_vec())),
            "a file that is not TOML still has a content id"
        );
        // A file that exists but cannot be read as text is unreadable, not
        // absent: only a missing file means there is no config.
        std::fs::write(&path, b"test_tool = \"\xff\"\n").unwrap();
        assert_eq!(load(Some(&path)), Config::Unreadable);
        std::fs::write(&path, "test_tool = \"nextest\"\n").unwrap();
        assert_eq!(
            Config::load(Some(&path)),
            (
                config("test_tool = \"nextest\""),
                Some(b"test_tool = \"nextest\"\n".to_vec())
            )
        );
        // Up to the cap, and not a byte more.
        let mut big = "test_tool = \"nextest\"\n#".to_string();
        big.push_str(&"x".repeat(MAX_CONFIG_BYTES as usize - big.len()));
        std::fs::write(&path, &big).unwrap();
        assert_eq!(load(Some(&path)), config("test_tool = \"nextest\""));
        big.push('x');
        std::fs::write(&path, &big).unwrap();
        assert_eq!(load(Some(&path)), Config::Unreadable);
        // A directory where the file should be.
        assert_eq!(load(Some(scratch.path())), Config::Unreadable);
    }

    /// A config shared by a link reads as its target, as cargo-mutants
    /// reads it. A reader that refused links would make every sweep in
    /// such a repository partial (`unreadable mutants config`).
    #[cfg(unix)]
    #[test]
    fn a_symlinked_config_reads_as_its_target() {
        let scratch = crate::test_support::scratch::Scratch::outside_repo("mutants-args-link");
        let target = scratch.path().join("shared.toml");
        std::fs::write(&target, "test_tool = \"nextest\"\n").unwrap();
        let link = scratch.path().join("mutants.toml");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert_eq!(
            Config::load(Some(&link)),
            (
                config("test_tool = \"nextest\""),
                Some(b"test_tool = \"nextest\"\n".to_vec())
            )
        );
        // A dangling link: no file, as cargo-mutants finds none.
        std::fs::remove_file(&target).unwrap();
        assert_eq!(Config::load(Some(&link)), (Config::Absent, None));
    }

    /// A named pipe at the config's path is unreadable at once: the read
    /// comes before the suite's timeout starts, so waiting on a writer
    /// would hang the run.
    #[cfg(unix)]
    #[test]
    fn a_named_pipe_config_is_unreadable_without_blocking() {
        let scratch = crate::test_support::scratch::Scratch::outside_repo("mutants-args-fifo");
        let path = scratch.path().join("mutants.toml");
        let c_path = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        // SAFETY: mkfifo only creates a filesystem entry at a valid C path.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        assert_eq!(Config::load(Some(&path)), (Config::Unreadable, None));
    }

    #[test]
    fn every_short_and_long_name_is_unique() {
        let mut longs: Vec<_> = OPTIONS.iter().map(|o| o.long).collect();
        longs.sort_unstable();
        longs.dedup();
        assert_eq!(longs.len(), OPTIONS.len());
        let mut shorts: Vec<_> = OPTIONS.iter().filter_map(|o| o.short).collect();
        let n = shorts.len();
        shorts.sort_unstable();
        shorts.dedup();
        assert_eq!(shorts.len(), n);
    }
}
