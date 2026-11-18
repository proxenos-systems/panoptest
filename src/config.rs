// SPDX-License-Identifier: MIT OR Apache-2.0
//! The suite registry: `panoptest.toml` (schema 1), loaded and validated.
//!
//! Validation is deliberately strict — unknown fields, undeclared or unused
//! params, and expectation/parser combinations without defined semantics are
//! refused at load, never defaulted around: a config typo that silently
//! changes what a suite measures is an instrument lie waiting to happen.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use thiserror::Error;

use crate::metrics::MetricsConfig;
use crate::provenance::RootSource;
use crate::template;

pub const DEFAULT_RETENTION_RUNS: u32 = 20;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error(
        "no panoptest.toml found in `{0}` or any parent directory; run `panoptest init` at the repo root"
    )]
    NotFound(PathBuf),
    #[error("failed to read `{0}`: {1}")]
    Io(PathBuf, std::io::Error),
    #[error("panoptest.toml: {0}")]
    Parse(String),
    #[error("panoptest.toml: unsupported schema {0} (this panoptest understands schema 1)")]
    Schema(i64),
    #[error(
        "panoptest.toml found at `{found}`, outside this git worktree (`{worktree}`); run `panoptest init` here, or pass --root to bind deliberately"
    )]
    OutsideWorktree { found: PathBuf, worktree: PathBuf },
    #[error("suite `{suite}`: {msg}")]
    Suite { suite: String, msg: String },
    #[error("gate `{gate}`: {msg}")]
    Gate { gate: String, msg: String },
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ParserKind {
    Mutants,
    Nextest,
    Generic,
    /// Counts the suite's own command writes to a file panoptest names
    /// ([`crate::parsers::declared`]).
    Declared,
}

impl ParserKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ParserKind::Mutants => "mutants",
            ParserKind::Nextest => "nextest",
            ParserKind::Generic => "generic",
            ParserKind::Declared => "declared",
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Expect {
    Pass,
    Fail,
    AllCaught,
}

impl Expect {
    pub fn as_str(self) -> &'static str {
        match self {
            Expect::Pass => "pass",
            Expect::Fail => "fail",
            Expect::AllCaught => "all-caught",
        }
    }
}

/// A validated suite, ready to template and run.
#[derive(Clone, Debug)]
pub struct Suite {
    pub name: String,
    pub cmd: Vec<String>,
    pub params: Vec<String>,
    pub parser: ParserKind,
    pub expect: Expect,
    pub timeout: Option<Duration>,
    pub env: BTreeMap<String, String>,
    /// Repo-root-relative working directory (default `.`).
    pub cwd: String,
    pub description: Option<String>,
    /// Opt-in cap, in bytes, on what one run of this suite may write into
    /// its run directory (logs and artifacts): the suite's own
    /// `artifact_budget`, else the registry's `[limits] artifact_budget`,
    /// else none — there is no default.
    pub artifact_budget: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct Gate {
    pub name: String,
    pub suites: Vec<String>,
    /// Stable first-use union of member-suite parameters.
    pub params: Vec<String>,
    pub description: Option<String>,
}

/// The validated registry for one consuming repo.
#[derive(Debug)]
pub struct Registry {
    /// The directory containing `panoptest.toml`.
    pub root: PathBuf,
    /// How `root` was chosen. Travels into every run this registry
    /// produces: a record that cannot say how it found its tree cannot be
    /// audited when it turns out to have found the wrong one.
    pub root_source: RootSource,
    pub retention_runs: u32,
    pub suites: BTreeMap<String, Suite>,
    pub gates: BTreeMap<String, Gate>,
    /// `[metrics]`: whether and where finished runs are tallied
    /// ([`crate::metrics`]).
    pub metrics: MetricsConfig,
}

impl Registry {
    pub fn suite(&self, name: &str) -> Result<&Suite, ConfigError> {
        self.suites.get(name).ok_or_else(|| ConfigError::Suite {
            suite: name.to_string(),
            msg: "not registered in panoptest.toml (see `panoptest list`)".to_string(),
        })
    }

    pub fn gate(&self, name: &str) -> Result<&Gate, ConfigError> {
        self.gates.get(name).ok_or_else(|| ConfigError::Gate {
            gate: name.to_string(),
            msg: "gate is not registered in panoptest.toml (see `panoptest list`)".to_string(),
        })
    }
}

// ---- raw (serde) layer -----------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRegistry {
    schema: i64,
    #[serde(default)]
    retention: RawRetention,
    #[serde(default)]
    limits: RawLimits,
    #[serde(default)]
    metrics: RawMetrics,
    #[serde(default)]
    suite: BTreeMap<String, RawSuite>,
    #[serde(default)]
    gate: BTreeMap<String, RawGate>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawGate {
    suites: Vec<String>,
    description: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawRetention {
    runs: Option<u32>,
}

/// `[metrics]`: two frozen keys (schema 1, additive). Everything else
/// about metrics is experimental (README, "Stability").
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawMetrics {
    enabled: Option<bool>,
    dir: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RawLimits {
    artifact_budget: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSuite {
    cmd: Vec<String>,
    #[serde(default)]
    params: Vec<String>,
    parser: String,
    expect: Option<String>,
    timeout: Option<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    cwd: Option<String>,
    description: Option<String>,
    artifact_budget: Option<String>,
}

// ---- loading ---------------------------------------------------------------

/// Walk upward from `start` to the nearest directory holding
/// `panoptest.toml`, without leaving the git worktree `start` sits in.
///
/// The boundary is the whole point. Worktrees commonly live *inside* the
/// checkout they branch from (Claude Code puts them under
/// `.claude/worktrees/`), so an unbounded walk from a worktree that has no
/// registry of its own climbs out and binds to the parent checkout's — and
/// then reports a confident verdict about a tree the caller never named.
/// Refusing is the honest answer; the error names the fix.
///
/// Outside a repository, or with git unavailable, there is no boundary to
/// enforce and the walk is unbounded as before: this may not make panoptest
/// harder to use than it was.
pub fn discover_root(start: &Path) -> Result<PathBuf, ConfigError> {
    let boundary = crate::provenance::worktree_root(start).map(|root| resolve(&root));
    let mut dir = start;
    loop {
        if dir.join("panoptest.toml").is_file() {
            return Ok(dir.to_path_buf());
        }
        if boundary.as_deref() == Some(resolve(dir).as_path()) {
            return Err(match nearest_above(dir) {
                Some(found) => ConfigError::OutsideWorktree {
                    found,
                    worktree: dir.to_path_buf(),
                },
                None => ConfigError::NotFound(start.to_path_buf()),
            });
        }
        match dir.parent() {
            Some(parent) => dir = parent,
            None => return Err(ConfigError::NotFound(start.to_path_buf())),
        }
    }
}

/// Symlink-resolved form for comparison only. `--show-toplevel` resolves
/// symlinks and the caller's path generally has not (`/var` vs
/// `/private/var` on macOS), so comparing the two verbatim would never
/// match and the boundary would silently never apply.
fn resolve(dir: &Path) -> PathBuf {
    std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf())
}

/// The nearest `panoptest.toml` strictly above `dir` — used only to say
/// which registry was refused, so the error can name it.
fn nearest_above(dir: &Path) -> Option<PathBuf> {
    let mut cursor = dir.parent()?;
    loop {
        if cursor.join("panoptest.toml").is_file() {
            return Some(cursor.to_path_buf());
        }
        cursor = cursor.parent()?;
    }
}

/// Load and validate `<root>/panoptest.toml`.
pub fn load(root: &Path, root_source: RootSource) -> Result<Registry, ConfigError> {
    let path = root.join("panoptest.toml");
    let text = std::fs::read_to_string(&path).map_err(|e| ConfigError::Io(path.clone(), e))?;
    let (retention_runs, suites, gates, metrics) = parse_registry(&text)?;
    Ok(Registry {
        root: root.to_path_buf(),
        root_source,
        retention_runs,
        suites,
        gates,
        metrics,
    })
}

type ParsedRegistry = (
    u32,
    BTreeMap<String, Suite>,
    BTreeMap<String, Gate>,
    MetricsConfig,
);

/// Parse and validate registry text (the pure core of [`load`]).
pub fn parse_registry(text: &str) -> Result<ParsedRegistry, ConfigError> {
    let raw: RawRegistry = toml::from_str(text).map_err(|e| ConfigError::Parse(e.to_string()))?;
    if raw.schema != 1 {
        return Err(ConfigError::Schema(raw.schema));
    }
    let retention_runs = match raw.retention.runs {
        Some(0) => {
            return Err(ConfigError::Parse(
                "retention.runs must be at least 1".to_string(),
            ));
        }
        Some(n) => n,
        None => DEFAULT_RETENTION_RUNS,
    };
    let default_budget = raw
        .limits
        .artifact_budget
        .as_deref()
        .map(parse_bytes)
        .transpose()
        .map_err(|msg| ConfigError::Parse(format!("limits.artifact_budget: {msg}")))?;
    let mut suites = BTreeMap::new();
    for (name, raw_suite) in raw.suite {
        let mut suite = validate_suite(&name, raw_suite)?;
        suite.artifact_budget = suite.artifact_budget.or(default_budget);
        suites.insert(name, suite);
    }
    let mut gates = BTreeMap::new();
    for (name, raw_gate) in raw.gate {
        if raw_gate.suites.is_empty() {
            return Err(gate_err(&name, "suites must not be empty"));
        }
        let mut members = Vec::new();
        let mut params = Vec::new();
        for member in raw_gate.suites {
            if members.contains(&member) {
                return Err(gate_err(
                    &name,
                    format!("suite `{member}` appears twice in gate"),
                ));
            }
            let suite = suites
                .get(&member)
                .ok_or_else(|| gate_err(&name, format!("names unknown suite `{member}`")))?;
            for param in &suite.params {
                if !params.contains(param) {
                    params.push(param.clone());
                }
            }
            members.push(member);
        }
        gates.insert(
            name.clone(),
            Gate {
                name,
                suites: members,
                params,
                description: raw_gate.description,
            },
        );
    }
    if raw
        .metrics
        .dir
        .as_deref()
        .is_some_and(|dir| dir.trim().is_empty())
    {
        return Err(ConfigError::Parse(
            "metrics.dir must name a directory".to_string(),
        ));
    }
    let metrics = MetricsConfig {
        enabled: raw.metrics.enabled,
        dir: raw.metrics.dir.map(PathBuf::from),
    };
    Ok((retention_runs, suites, gates, metrics))
}

fn suite_err(suite: &str, msg: impl Into<String>) -> ConfigError {
    ConfigError::Suite {
        suite: suite.to_string(),
        msg: msg.into(),
    }
}

fn gate_err(gate: &str, msg: impl Into<String>) -> ConfigError {
    ConfigError::Gate {
        gate: gate.to_string(),
        msg: msg.into(),
    }
}

fn validate_suite(name: &str, raw: RawSuite) -> Result<Suite, ConfigError> {
    if raw.cmd.is_empty() || raw.cmd[0].is_empty() {
        return Err(suite_err(name, "cmd must name a program to run"));
    }
    let parser = match raw.parser.as_str() {
        "mutants" => ParserKind::Mutants,
        "nextest" => ParserKind::Nextest,
        "generic" => ParserKind::Generic,
        "declared" => ParserKind::Declared,
        other => {
            return Err(suite_err(
                name,
                format!("unknown parser `{other}` (mutants | nextest | generic | declared)"),
            ));
        }
    };
    let expect = match raw.expect.as_deref() {
        None | Some("pass") => Expect::Pass,
        Some("fail") => Expect::Fail,
        Some("all-caught") => Expect::AllCaught,
        Some(other) => {
            return Err(suite_err(
                name,
                format!("unknown expect `{other}` (pass | fail | all-caught)"),
            ));
        }
    };
    // Expectation/parser combinations without defined verdict semantics are
    // refused here, before anything runs (docs/design/kickoff-v0.md,
    // "FROZEN — verdicts and exit codes").
    if expect == Expect::Fail && parser == ParserKind::Generic {
        return Err(suite_err(
            name,
            "expect = \"fail\" needs proof of test selection, which the generic \
             parser cannot provide; use the nextest or declared parser",
        ));
    }
    if expect == Expect::AllCaught && parser != ParserKind::Mutants {
        return Err(suite_err(
            name,
            "expect = \"all-caught\" is only defined for parser = \"mutants\"",
        ));
    }
    if parser == ParserKind::Mutants && expect != Expect::AllCaught {
        return Err(suite_err(
            name,
            "the mutants parser serves only expect = \"all-caught\" in schema 1",
        ));
    }
    let timeout = raw
        .timeout
        .as_deref()
        .map(parse_timeout)
        .transpose()
        .map_err(|msg| suite_err(name, msg))?;
    let artifact_budget = raw
        .artifact_budget
        .as_deref()
        .map(parse_bytes)
        .transpose()
        .map_err(|msg| suite_err(name, format!("artifact_budget: {msg}")))?;
    let cwd = raw.cwd.unwrap_or_else(|| ".".to_string());
    // Refuse by component kind, not `is_absolute()`: on Windows a rooted
    // path like `/tmp` is NOT absolute (only drive-relative), yet still
    // escapes the repo root — as would a drive prefix or a `..`.
    let escapes = Path::new(&cwd).components().any(|c| {
        matches!(
            c,
            std::path::Component::Prefix(_)
                | std::path::Component::RootDir
                | std::path::Component::ParentDir
        )
    });
    if escapes {
        return Err(suite_err(
            name,
            "cwd must be repo-root-relative (no absolute or rooted paths, drive prefixes, or ..)",
        ));
    }
    // Param declarations and uses must match exactly, both directions.
    let mut declared: Vec<String> = Vec::new();
    for p in &raw.params {
        if p.is_empty() {
            return Err(suite_err(name, "params entries must be non-empty"));
        }
        if declared.contains(p) {
            return Err(suite_err(name, format!("param `{p}` declared twice")));
        }
        declared.push(p.clone());
    }
    let mut used: Vec<String> = Vec::new();
    for element in &raw.cmd {
        let names = template::placeholders(element).map_err(|e| suite_err(name, e.to_string()))?;
        used.extend(names);
    }
    for u in &used {
        if !declared.contains(u) {
            return Err(suite_err(
                name,
                format!("param `{u}` is used in cmd but not declared in `params`"),
            ));
        }
    }
    for d in &declared {
        if !used.contains(d) {
            return Err(suite_err(
                name,
                format!("param `{d}` is declared but never used in cmd"),
            ));
        }
    }
    Ok(Suite {
        name: name.to_string(),
        cmd: raw.cmd,
        params: declared,
        parser,
        expect,
        timeout,
        env: raw.env,
        cwd,
        description: raw.description,
        artifact_budget,
    })
}

/// Parse a wall-clock cap: `<positive integer><s|m|h>`, e.g. `"45m"`. Bare
/// numbers are refused rather than guessed at.
pub fn parse_timeout(s: &str) -> Result<Duration, String> {
    let (digits, suffix) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()));
    let unit = match suffix {
        "s" => 1u64,
        "m" => 60,
        "h" => 3600,
        "" => return Err(format!("timeout `{s}` needs a unit suffix (s | m | h)")),
        _ => return Err(format!("timeout `{s}` has an unknown unit (s | m | h)")),
    };
    let n: u64 = digits
        .parse()
        .map_err(|_| format!("timeout `{s}` must start with a positive integer"))?;
    if n == 0 {
        return Err(format!("timeout `{s}` must be positive"));
    }
    n.checked_mul(unit)
        .map(Duration::from_secs)
        .ok_or_else(|| format!("timeout `{s}` overflows"))
}

/// Parse a byte budget: `<positive integer><K|M|G>`, binary multiples
/// (`"20G"` is 20 GiB). Like a timeout, a bare number is refused rather
/// than guessed at.
pub fn parse_bytes(s: &str) -> Result<u64, String> {
    let (digits, suffix) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()));
    let unit: u64 = match suffix {
        "K" => 1 << 10,
        "M" => 1 << 20,
        "G" => 1 << 30,
        "" => return Err(format!("`{s}` needs a unit suffix (K | M | G)")),
        _ => return Err(format!("`{s}` has an unknown unit (K | M | G)")),
    };
    let n: u64 = digits
        .parse()
        .map_err(|_| format!("`{s}` must start with a positive integer"))?;
    if n == 0 {
        return Err(format!("`{s}` must be positive"));
    }
    n.checked_mul(unit)
        .ok_or_else(|| format!("`{s}` overflows"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::git as fixture_git;
    use crate::test_support::scratch::Scratch;

    fn one_suite(body: &str) -> Result<Suite, ConfigError> {
        let text = format!("schema = 1\n\n[suite.t]\n{body}\n");
        parse_registry(&text).map(|(_, mut suites, _, _)| suites.remove("t").unwrap())
    }

    #[test]
    fn minimal_suite_defaults() {
        let s = one_suite("cmd = [\"cargo\", \"test\"]\nparser = \"generic\"").unwrap();
        assert_eq!(s.expect, Expect::Pass);
        assert_eq!(s.cwd, ".");
        assert_eq!(s.timeout, None);
        assert!(s.env.is_empty());
    }

    #[test]
    fn schema_other_than_1_is_refused() {
        let err = parse_registry("schema = 2\n").unwrap_err();
        assert!(matches!(err, ConfigError::Schema(2)));
    }

    #[test]
    fn unknown_fields_are_refused_not_defaulted() {
        // A typo like `exect` silently falling back to the default would
        // change what the suite measures — refuse instead.
        let err = one_suite("cmd = [\"x\"]\nparser = \"generic\"\nexect = \"fail\"").unwrap_err();
        assert!(matches!(err, ConfigError::Parse(_)), "{err}");
    }

    /// A dotted key may extend a table a deeper header created implicitly,
    /// as the TOML spec allows. Accepted since the toml 1.x update; 0.9
    /// refused it as a duplicate key (an additive change, see CHANGELOG).
    #[test]
    fn a_dotted_key_extends_an_implicitly_created_suite() {
        let text = "schema = 1\n\n[suite.a.env]\nK = \"v\"\n\n[suite]\n\
                    a.cmd = [\"x\"]\na.parser = \"generic\"\n";
        let (_, suites, _, _) = parse_registry(text).unwrap();
        let a = &suites["a"];
        assert_eq!(a.cmd, ["x"]);
        assert_eq!(a.env.get("K").map(String::as_str), Some("v"));
    }

    // Honesty test 6 (config half): the discriminate contract needs proof of
    // selection, which a generic parser cannot give.
    #[test]
    fn expect_fail_on_generic_is_refused_at_load() {
        let err = one_suite("cmd = [\"x\"]\nparser = \"generic\"\nexpect = \"fail\"").unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("cannot provide"), "{msg}");
    }

    /// A declared suite hands over counts, which prove selection, so it
    /// serves both test expectations; all-caught stays mutants-only.
    #[test]
    fn declared_serves_pass_and_fail_but_not_all_caught() {
        for (expect, want) in [
            ("", Expect::Pass),
            ("expect = \"pass\"", Expect::Pass),
            ("expect = \"fail\"", Expect::Fail),
        ] {
            let s = one_suite(&format!("cmd = [\"x\"]\nparser = \"declared\"\n{expect}")).unwrap();
            assert_eq!(
                (s.parser, s.expect),
                (ParserKind::Declared, want),
                "{expect}"
            );
        }
        let err = one_suite("cmd = [\"x\"]\nparser = \"declared\"\nexpect = \"all-caught\"")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("only defined for parser = \"mutants\""),
            "{err}"
        );
        // The unknown-parser error lists every parser this binary knows.
        let err = one_suite("cmd = [\"x\"]\nparser = \"script\"")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("(mutants | nextest | generic | declared)"),
            "{err}"
        );
    }

    #[test]
    fn all_caught_requires_the_mutants_parser_and_vice_versa() {
        assert!(one_suite("cmd = [\"x\"]\nparser = \"nextest\"\nexpect = \"all-caught\"").is_err());
        assert!(one_suite("cmd = [\"x\"]\nparser = \"mutants\"\nexpect = \"pass\"").is_err());
        assert!(one_suite("cmd = [\"x\"]\nparser = \"mutants\"\nexpect = \"all-caught\"").is_ok());
    }

    #[test]
    fn params_must_match_uses_both_directions() {
        // Used but undeclared: refused.
        assert!(one_suite("cmd = [\"x\", \"{p}\"]\nparser = \"generic\"").is_err());
        // Declared but unused: refused.
        assert!(one_suite("cmd = [\"x\"]\nparams = [\"p\"]\nparser = \"generic\"").is_err());
        // Matching: fine.
        assert!(
            one_suite("cmd = [\"x\", \"{p}\"]\nparams = [\"p\"]\nparser = \"generic\"").is_ok()
        );
    }

    #[test]
    fn escaping_cwd_is_refused() {
        // `/tmp` is rooted-but-not-absolute on Windows and absolute on
        // Unix; both must refuse (the Windows CI matrix caught exactly
        // this gap in an `is_absolute()`-based check).
        for bad in ["/tmp", "..", "../sibling", "a/../.."] {
            let err = one_suite(&format!(
                "cmd = [\"x\"]\nparser = \"generic\"\ncwd = \"{bad}\""
            ))
            .unwrap_err();
            assert!(err.to_string().contains("repo-root-relative"), "{bad}");
        }
        #[cfg(windows)]
        {
            let err =
                one_suite("cmd = [\"x\"]\nparser = \"generic\"\ncwd = \"C:\\\\tmp\"").unwrap_err();
            assert!(err.to_string().contains("repo-root-relative"));
        }
        // Plain relative dirs (including the default `.`) stay allowed.
        for ok in [".", "crate", "sub/dir", "./crate"] {
            assert!(
                one_suite(&format!(
                    "cmd = [\"x\"]\nparser = \"generic\"\ncwd = \"{ok}\""
                ))
                .is_ok(),
                "{ok}"
            );
        }
    }

    #[test]
    fn timeout_grammar() {
        assert_eq!(parse_timeout("90s").unwrap(), Duration::from_secs(90));
        assert_eq!(parse_timeout("45m").unwrap(), Duration::from_secs(2700));
        assert_eq!(parse_timeout("2h").unwrap(), Duration::from_secs(7200));
        for bad in ["", "45", "0m", "-1s", "1d", "m", "1 m"] {
            assert!(parse_timeout(bad).is_err(), "{bad}");
        }
        // A bare number is told what is missing, not that its unit is odd.
        let err = parse_timeout("45").unwrap_err();
        assert!(err.contains("needs a unit suffix"), "{err}");
    }

    /// Each unit's multiplier, and a bare number told what is missing.
    #[test]
    fn bytes_grammar() {
        assert_eq!(parse_bytes("64K"), Ok(64 << 10));
        assert_eq!(parse_bytes("512M"), Ok(512 << 20));
        assert_eq!(parse_bytes("2G"), Ok(2 << 30));
        let err = parse_bytes("20").unwrap_err();
        assert!(err.contains("needs a unit suffix"), "{err}");
    }

    /// No program, or an empty one, is a config error naming the suite —
    /// never a spawn of `""` (or a panic indexing an empty argv).
    #[test]
    fn empty_cmd_is_refused() {
        for cmd in ["[]", "[\"\"]"] {
            let err = one_suite(&format!("cmd = {cmd}\nparser = \"generic\"")).unwrap_err();
            assert!(
                err.to_string().contains("cmd must name a program"),
                "{cmd}: {err}"
            );
        }
    }

    /// The budget is opt-in: absent unless a suite or `[limits]` sets it,
    /// and a suite's own value beats the registry's.
    #[test]
    fn artifact_budget_is_off_by_default_and_suite_beats_registry() {
        let s = one_suite("cmd = [\"x\"]\nparser = \"generic\"").unwrap();
        assert_eq!(s.artifact_budget, None, "no default budget");
        let s = one_suite("cmd = [\"x\"]\nparser = \"generic\"\nartifact_budget = \"2G\"").unwrap();
        assert_eq!(s.artifact_budget, Some(2 << 30));
        let text = "schema = 1\n[limits]\nartifact_budget = \"20G\"\n\
                    [suite.a]\ncmd = [\"x\"]\nparser = \"generic\"\n\
                    [suite.b]\ncmd = [\"x\"]\nparser = \"generic\"\nartifact_budget = \"512M\"\n";
        let (_, suites, _, _) = parse_registry(text).unwrap();
        assert_eq!(suites["a"].artifact_budget, Some(20 << 30));
        assert_eq!(suites["b"].artifact_budget, Some(512 << 20));
        for bad in ["0G", "20", "20GB", "G", "-1K"] {
            assert!(
                one_suite(&format!(
                    "cmd = [\"x\"]\nparser = \"generic\"\nartifact_budget = \"{bad}\""
                ))
                .is_err(),
                "{bad}"
            );
        }
        assert!(parse_registry("schema = 1\n[limits]\nartifact_budget = \"0K\"\n").is_err());
    }

    #[test]
    fn retention_default_and_floor() {
        let (n, _, _, _) = parse_registry("schema = 1\n").unwrap();
        assert_eq!(n, DEFAULT_RETENTION_RUNS);
        let (n, _, _, _) = parse_registry("schema = 1\n[retention]\nruns = 5\n").unwrap();
        assert_eq!(n, 5);
        assert!(parse_registry("schema = 1\n[retention]\nruns = 0\n").is_err());
    }

    /// `[metrics] enabled` and `dir` are frozen registry keys (schema 1):
    /// this pins their names and meanings. Absent, both read as unset, so
    /// the default location applies.
    #[test]
    fn metrics_keys_are_the_frozen_pair() {
        let (_, _, _, metrics) = parse_registry("schema = 1\n").unwrap();
        assert_eq!(metrics, MetricsConfig::default());
        let (_, _, _, metrics) =
            parse_registry("schema = 1\n[metrics]\nenabled = false\ndir = \"m\"\n").unwrap();
        assert_eq!(
            metrics,
            MetricsConfig {
                enabled: Some(false),
                dir: Some(PathBuf::from("m")),
            }
        );
        let (_, _, _, metrics) = parse_registry("schema = 1\n[metrics]\nenabled = true\n").unwrap();
        assert_eq!(metrics.enabled, Some(true));
    }

    #[test]
    fn metrics_refuses_unknown_keys_and_an_empty_dir() {
        let err = parse_registry("schema = 1\n[metrics]\nledger = \"x\"\n").unwrap_err();
        assert!(err.to_string().contains("ledger"), "{err}");
        for empty in ["\"\"", "\"  \""] {
            let err =
                parse_registry(&format!("schema = 1\n[metrics]\ndir = {empty}\n")).unwrap_err();
            assert!(err.to_string().contains("metrics.dir"), "{err}");
        }
        assert!(parse_registry("schema = 1\n[metrics]\nenabled = \"yes\"\n").is_err());
    }

    #[test]
    fn gates_validate_members_and_derive_parameter_union() {
        let text = r#"
schema = 1
[suite.a]
cmd = ["x", "{package}"]
params = ["package"]
parser = "generic"
[suite.b]
cmd = ["x", "{feature}", "{package}"]
params = ["feature", "package"]
parser = "generic"
[gate.verify]
suites = ["a", "b"]
"#;
        let (_, _, gates, _) = parse_registry(text).unwrap();
        let gate = &gates["verify"];
        assert_eq!(gate.suites, ["a", "b"]);
        assert_eq!(gate.params, ["package", "feature"]);

        for bad in [
            "[gate.bad]\nsuites = []\n",
            "[gate.bad]\nsuites = [\"missing\"]\n",
            "[gate.bad]\nsuites = [\"a\", \"a\"]\n",
        ] {
            let source =
                format!("schema = 1\n[suite.a]\ncmd = [\"x\"]\nparser = \"generic\"\n{bad}");
            assert!(parse_registry(&source).is_err(), "{bad}");
        }
    }

    #[test]
    fn discover_root_walks_upward() {
        let scratch = Scratch::outside_repo("cfg");
        let base = scratch.path();
        let nested = base.join("a/b");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(base.join("panoptest.toml"), "schema = 1\n").unwrap();
        assert_eq!(discover_root(&nested).unwrap(), base);
    }

    /// A scratch repository holding a registry, plus a linked worktree that
    /// does not — the shape Claude Code creates under `.claude/worktrees/`.
    /// The guard owns both: the worktree sits inside the checkout.
    fn repo_with_worktree(name: &str) -> (Scratch, PathBuf) {
        let scratch = Scratch::outside_repo(&format!("cfg-wt-{name}"));
        let main = scratch.path();
        std::fs::write(main.join("panoptest.toml"), "schema = 1\n").unwrap();
        fixture_git::init_committed(main);
        // Nested inside the checkout, exactly as Claude Code arranges them.
        let linked = main.join(".claude/worktrees/side");
        fixture_git::run(
            main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "side",
                linked.to_str().unwrap(),
            ],
        );
        std::fs::remove_file(linked.join("panoptest.toml")).unwrap();
        (scratch, linked)
    }

    /// The founding case for the boundary. Discriminates against the
    /// unbounded walk, which climbs out of the worktree and happily returns
    /// the parent checkout's registry — a green verdict about a tree the
    /// caller never named.
    #[test]
    fn discover_root_refuses_to_leave_the_worktree() {
        let (repo, linked) = repo_with_worktree("escape");
        let main = repo.path();
        match discover_root(&linked) {
            Err(ConfigError::OutsideWorktree { found, worktree }) => {
                assert_eq!(resolve(&found), resolve(main));
                assert_eq!(resolve(&worktree), resolve(&linked));
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        let message = discover_root(&linked).unwrap_err().to_string();
        assert!(message.contains("panoptest init"), "{message}");
    }

    /// The boundary bounds the walk; it does not break it. A worktree with
    /// its own registry resolves to itself, from any depth inside it.
    #[test]
    fn discover_root_resolves_within_the_worktree() {
        let (_main, linked) = repo_with_worktree("inside");
        std::fs::write(linked.join("panoptest.toml"), "schema = 1\n").unwrap();
        assert_eq!(discover_root(&linked).unwrap(), linked);

        let deep = linked.join("crates/inner/src");
        std::fs::create_dir_all(&deep).unwrap();
        assert_eq!(
            resolve(&discover_root(&deep).unwrap()),
            resolve(&linked),
            "walking up inside one worktree is normal and must still work"
        );
    }
}
