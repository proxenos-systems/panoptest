// SPDX-License-Identifier: MIT OR Apache-2.0
//! Metrics: what panoptest has caught, kept where it outlives the runs it
//! came from.
//!
//! Every finished suite run appends one JSON line ([`Entry`]) to a daily
//! file. The files live outside the run store — by default in the
//! repository's shared git directory — because retention prunes the store
//! and a deleted worktree takes its store with it, and those are exactly
//! the runs a "has this helped?" question needs. Every worktree of one
//! repository writes to the same place.
//!
//! A *gap* is a missed mutant, named without its line and column
//! ([`gap_id`]) so the name survives the code around it moving. A gap
//! *closes* when a later sweep catches it; strictly (`closed`) only when
//! the same scope catches it at the same `line:col` after the content
//! changed. The rules lean toward undercounting: a gap that is never
//! generated again (its code deleted, or excluded) stays open; a catch by
//! a different scope, at another position, or on unchanged content is
//! reported apart from `closed`.
//!
//! What `closed` cannot rule out: it compares the whole tree's content
//! against the sweep that last missed the gap, so a flaky test that
//! happens to pass after an unrelated edit counts too, as does a catch
//! whose intervening evidence was lost (a sweep that timed out, a damaged
//! or deleted day), and so does a test that fails for no good reason — a
//! catch is a failure, and a parallel sweep's load can produce one
//! (`CARGO_MUTANTS_JOBS` is not part of a suite's argv, so it shares the
//! serial sweep's scope). Deleting history changes what can be matched in both
//! directions: closures whose miss is gone are lost, and a gap open since
//! before the cut is found again on its next miss.
//!
//! Experimental: the files, the summary shape, `panoptest metrics` and the
//! `get_metrics` MCP tool may change in any 0.x release (README,
//! "Stability"). The `[metrics]` registry keys are frozen.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use flate2::Compression;
use flate2::write::GzEncoder;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use time::format_description::well_known::Rfc3339;
use time::{Date, Duration, OffsetDateTime};

use crate::parsers::ParseOutcome;
use crate::provenance::{self, RunContext};
use crate::store::{RunRecord, RunTarget};
use crate::verdict::{Reason, VerdictKind};

/// `on` or `off`: a per-person override of `[metrics] enabled`.
pub const ENV_SWITCH: &str = "PANOPTEST_METRICS";
/// An absolute directory: a per-person override of `[metrics] dir`.
pub const ENV_DIR: &str = "PANOPTEST_METRICS_DIR";

/// The one entry format this binary writes and reads.
const ENTRY_VERSION: u32 = 1;
/// A day file this many days old or more is recompressed. Two, not one, so
/// no write that straddles midnight can land in a file being rewritten.
const COMPRESS_AFTER_DAYS: i64 = 2;
/// A leftover compression temp file this old is abandoned, not in flight.
const STALE_TMP_SECS: u64 = 3600;

// ---- configuration ---------------------------------------------------------

/// The registry's `[metrics]` table (frozen keys; `None` = not set).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MetricsConfig {
    pub enabled: Option<bool>,
    /// Relative to the config root, or absolute.
    pub dir: Option<PathBuf>,
}

/// Whether runs are recorded. Off unless switched on: the environment's
/// `on`/`off` wins over the registry's `enabled`, and with neither set
/// nothing is written (`panoptest init` writes `enabled = true`).
pub fn switched_on(config: &MetricsConfig, env_switch: Option<&str>) -> Result<bool, String> {
    match env_switch {
        None => Ok(config.enabled.unwrap_or(false)),
        Some("on") => Ok(true),
        Some("off") => Ok(false),
        Some(other) => Err(format!("{ENV_SWITCH}=`{other}` is neither `on` nor `off`")),
    }
}

/// Where a tree's metrics live, whether or not recording is on: reading
/// history does not depend on the switch.
pub fn locate_dir(
    config: &MetricsConfig,
    env_dir: Option<&str>,
    context: &RunContext,
) -> Result<PathBuf, String> {
    let config_root = Path::new(&context.config_root);
    let dir = match (env_dir, &config.dir) {
        (Some(dir), _) if !Path::new(dir).is_absolute() => {
            return Err(format!(
                "{ENV_DIR}=`{dir}` is relative; it must be an absolute path"
            ));
        }
        (Some(dir), _) => PathBuf::from(dir),
        (None, Some(dir)) => config_root.join(dir),
        (None, None) => default_dir(context),
    };
    let dir = resolve_partial(&dir);
    if let Some(git) = &context.git {
        let in_tree = dir.starts_with(&git.worktree_root);
        let in_git_dir = dir.starts_with(&git.common_dir);
        let in_store = dir.starts_with(config_root.join(".panoptest"));
        if in_tree && !in_git_dir && !in_store {
            return Err(format!(
                "metrics dir `{}` is inside the worktree but outside `.panoptest/`: every \
                 later run would read its own metrics as a dirty tree",
                dir.display()
            ));
        }
    }
    Ok(dir)
}

/// `<git common dir>/panoptest/metrics`, shared by every worktree; outside
/// git, the config root's run store.
fn default_dir(context: &RunContext) -> PathBuf {
    match &context.git {
        Some(git) => Path::new(&git.common_dir).join("panoptest").join("metrics"),
        None => Path::new(&context.config_root)
            .join(".panoptest")
            .join("metrics"),
    }
}

/// Why this tree's metrics are not going where its repository's other
/// worktrees send theirs, when that is so: the location is the default,
/// git gave no answer about the tree, and yet a `.git` sits at or above
/// its root. A repository with no commit yet, git missing from `PATH`, a
/// configuration file it cannot read and an ownership refusal all leave
/// provenance without a git block (the list is not exhaustive), and the
/// default then falls back to the run store beside the registry:
/// runs are counted in a ledger of their own, and a read reports none of
/// the shared one. `None` when a location is configured, when git
/// answered, and when no `.git` is found (a tree copied without one, whose
/// only home is the fallback).
pub fn fallback_warning(
    config: &MetricsConfig,
    env_dir: Option<&str>,
    context: &RunContext,
) -> Option<String> {
    if env_dir.is_some() || config.dir.is_some() || context.git.is_some() {
        return None;
    }
    let dot_git = dot_git_at_or_above(Path::new(&context.config_root))?;
    Some(format!(
        "`{}` exists, but git gave no answer about this tree (for example: no commit \
         yet, git missing, a configuration it cannot read, an ownership refusal): \
         metrics go to `{}`, apart from the repository's shared ledger",
        dot_git.display(),
        resolve_partial(&default_dir(context)).display()
    ))
}

/// The nearest `.git` at or above `start` (a directory, or a linked
/// worktree's file), found by the filesystem alone: git is what failed.
/// This is not git's discovery: `GIT_CEILING_DIRECTORIES` and filesystem
/// boundaries do not stop it, so it can find an outer `.git` that git
/// would not use for this tree.
fn dot_git_at_or_above(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .map(|dir| dir.join(".git"))
        .find(|candidate| candidate.symlink_metadata().is_ok())
}

/// [`provenance::resolve`] for a path that may not exist yet, one component
/// at a time: a name that exists is resolved (links followed), one that
/// does not is appended as it is, and a `..` drops the last resolved
/// component. A missing name is no link, so the `..` after it is exact, and
/// a name reached again after that is resolved anew. The in-tree check
/// then judges where the path lands, not how it is spelled.
fn resolve_partial(path: &Path) -> PathBuf {
    let mut resolved = PathBuf::new();
    for part in path.components() {
        match part {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                resolved.pop();
            }
            name @ std::path::Component::Normal(_) => {
                resolved.push(name);
                if resolved.exists() {
                    resolved = provenance::resolve(&resolved);
                }
            }
            // Never resolved alone: on Windows a bare `C:` canonicalizes to
            // that drive's current directory, not its root.
            root => resolved.push(root),
        }
    }
    resolved
}

/// An environment value as text: `Ok(None)` when unset, and an error
/// naming the variable when it is set but not valid UTF-8 — never silently
/// treated as unset, which would steer metrics back to the very place the
/// setting was meant to steer them away from.
pub fn env_text(name: &str, value: Option<std::ffi::OsString>) -> Result<Option<String>, String> {
    match value {
        None => Ok(None),
        Some(value) => value
            .into_string()
            .map(Some)
            .map_err(|_| format!("{name} is not valid UTF-8")),
    }
}

/// Whose entries a read counts. In the repository's own metrics directory
/// (its git directory, or its run store) every entry is its own, whatever
/// path it was recorded under, so a moved or renamed repository keeps its
/// history. In a directory shared with other repositories, only entries
/// keyed to this one count.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Owner {
    /// [`repo_key`] of the repository asking.
    pub repo: String,
    /// The directory is the repository's own.
    pub exclusive: bool,
}

impl Owner {
    pub fn owns(&self, entry: &Entry) -> bool {
        self.exclusive || entry.repo == self.repo
    }
}

/// The [`Owner`] reading `dir` (a resolved path, as [`locate_dir`] gives).
pub fn owner_for(dir: &Path, context: &RunContext) -> Owner {
    let in_git_dir = context
        .git
        .as_ref()
        .is_some_and(|git| dir.starts_with(&git.common_dir));
    let in_store = dir.starts_with(Path::new(&context.config_root).join(".panoptest"));
    Owner {
        repo: repo_key(context),
        exclusive: in_git_dir || in_store,
    }
}

/// The key gaps are kept under: one repository, all its worktrees.
pub fn repo_key(context: &RunContext) -> String {
    match &context.git {
        Some(git) => git.common_dir.clone(),
        None => context.config_root.clone(),
    }
}

// ---- gap names -------------------------------------------------------------

/// Split a cargo-mutants line `path:line:col: description` at its leftmost
/// `:<digits>:<digits>: `. Descriptions may themselves contain `: `, so the
/// leftmost match is the only safe one.
pub fn split_mutant(line: &str) -> Option<(&str, &str, &str)> {
    let bytes = line.as_bytes();
    line.match_indices(':').find_map(|(i, _)| {
        let column = digits_then_colon(bytes, i + 1)?;
        let rest = digits_then_colon(bytes, column)?;
        (bytes.get(rest) == Some(&b' '))
            .then(|| (&line[..i], &line[i + 1..rest - 1], &line[rest + 1..]))
    })
}

/// The index just past `<digits>:` starting at `from`, if that is what
/// is there (at least one digit).
fn digits_then_colon(bytes: &[u8], from: usize) -> Option<usize> {
    let digits = bytes
        .get(from..)?
        .iter()
        .take_while(|b| b.is_ascii_digit())
        .count();
    let colon = from + digits;
    (digits != 0 && bytes.get(colon) == Some(&b':')).then_some(colon + 1)
}

/// A gap's name: the mutant's file relative to the worktree (via the
/// workspace `prefix`), forward-slashed, and its description, without line
/// or column. A line in no recognised shape is kept verbatim.
pub fn gap_id(prefix: &str, line: &str) -> String {
    match split_mutant(line) {
        Some((file, _, description)) => {
            let file = file.replace('\\', "/");
            if prefix.is_empty() {
                format!("{file}: {description}")
            } else {
                format!("{prefix}/{file}: {description}")
            }
        }
        None => line.to_string(),
    }
}

/// Where cargo-mutants will look for the workspace: its `-d`/`--dir` and
/// `--manifest-path` options, up to the `--` that starts the test tool's
/// own arguments.
fn locate_args(argv: &[String]) -> (Option<&str>, Option<&str>) {
    let mut dir = None;
    let mut manifest = None;
    let mut args = argv.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        match arg {
            "--" => break,
            "-d" | "--dir" => dir = args.next(),
            "--manifest-path" => manifest = args.next(),
            _ => {
                if let Some(value) = arg.strip_prefix("--dir=") {
                    dir = Some(value);
                } else if let Some(value) = arg.strip_prefix("--manifest-path=") {
                    manifest = Some(value);
                }
            }
        }
    }
    (dir, manifest)
}

/// `root` relative to `tree`, forward-slashed; `""` when they are the
/// same directory, `None` when `root` lies outside `tree`.
fn relative_prefix(root: &Path, tree: &Path) -> Option<String> {
    let rest = root.strip_prefix(tree).ok()?;
    let parts: Vec<String> = rest
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    Some(parts.join("/"))
}

/// The cargo workspace root a mutants sweep will report paths against,
/// relative to `tree` — what cargo-mutants itself finds, by asking cargo
/// the same question from the same place. `None` (no observations are
/// recorded) when cargo cannot say, or the workspace is outside `tree`.
pub fn workspace_prefix(
    cwd: &Path,
    argv: &[String],
    env: &BTreeMap<String, String>,
    tree: &Path,
    deadline: Instant,
) -> Option<String> {
    let (dir, manifest) = locate_args(argv);
    let from = match dir {
        Some(dir) => cwd.join(dir),
        None => cwd.to_path_buf(),
    };
    let mut cmd = Command::new("cargo");
    cmd.args(["locate-project", "--workspace", "--message-format", "plain"]);
    if let Some(manifest) = manifest {
        cmd.arg("--manifest-path").arg(from.join(manifest));
    }
    cmd.current_dir(&from).envs(env);
    let text = String::from_utf8(run_bounded(&mut cmd, None, deadline)?).ok()?;
    let manifest_path = Path::new(text.trim_end());
    let root = provenance::resolve(manifest_path.parent()?);
    relative_prefix(&root, &provenance::resolve(tree))
}

// ---- tree fingerprint ------------------------------------------------------

/// Run `git --no-optional-locks -C <root> <args>` and return raw stdout;
/// stderr is captured, never inherited (a stray `fatal:` must never reach
/// the stderr an MCP supervisor reads a run id from).
fn git_raw(
    root: &Path,
    args: &[&str],
    stdin: Option<Vec<u8>>,
    deadline: Instant,
) -> Option<Vec<u8>> {
    let mut cmd = Command::new("git");
    cmd.arg("--no-optional-locks")
        .arg("-C")
        .arg(root)
        .args(args);
    run_bounded(&mut cmd, stdin, deadline)
}

/// How long the git and cargo queries before a mutation sweep may take, all
/// of them together. They run outside the suite's own timeout, so they must
/// not be able to hold a run back by more than this.
pub const PREP_BUDGET: std::time::Duration = std::time::Duration::from_secs(30);

/// Test-only: milliseconds to cut [`PREP_BUDGET`] to, so a test can see the
/// budget run out without waiting for it. Not a contract surface and
/// documented nowhere: it can only shorten the budget, and a value that is
/// not a whole number of milliseconds is ignored.
pub const TEST_PREP_BUDGET_ENV: &str = "PANOPTEST_TEST_PREP_BUDGET_MS";

/// [`PREP_BUDGET`], or less when [`TEST_PREP_BUDGET_ENV`] asks for less.
pub fn prep_budget(test_ms: Option<&str>) -> std::time::Duration {
    test_ms
        .and_then(|ms| ms.parse::<u64>().ok())
        .map(std::time::Duration::from_millis)
        .map_or(PREP_BUDGET, |shorter| shorter.min(PREP_BUDGET))
}

/// A mutation sweep's workspace prefix and tree fingerprint, asked of cargo
/// and git at once, under one `budget`. `Err` when the budget ran out: the
/// sweep is then not recorded at all, rather than recorded from a partial
/// answer.
pub fn prepare_sweep(
    cwd: &Path,
    argv: &[String],
    env: &BTreeMap<String, String>,
    tree: &Path,
    root: &Path,
    budget: std::time::Duration,
) -> Result<SweepPrep, String> {
    let deadline = Instant::now() + budget;
    let (prefix, tree_id) = std::thread::scope(|scope| {
        let prefix = scope.spawn(|| workspace_prefix(cwd, argv, env, tree, deadline));
        let tree_id = fingerprint(root, deadline);
        (prefix.join().unwrap_or(None), tree_id)
    });
    if deadline.saturating_duration_since(Instant::now()).is_zero() {
        return Err(format!(
            "the cargo and git queries before the sweep took {} s or more",
            budget.as_secs()
        ));
    }
    Ok(SweepPrep {
        prefix,
        tree: tree_id,
    })
}

/// Run `cmd`, feeding it `stdin`, and return its stdout if it exits 0
/// by `deadline`; otherwise kill it and return `None`. stderr is captured
/// and dropped. Pipes are fed and drained from threads, so a large input
/// and a large output cannot deadlock.
fn run_bounded(cmd: &mut Command, stdin: Option<Vec<u8>>, deadline: Instant) -> Option<Vec<u8>> {
    let mut child = cmd
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    // Fed from a thread, its result back over a channel: the write is
    // bounded by the same deadline as everything else.
    let fed = stdin.map(|input| {
        let mut pipe = child.stdin.take().expect("stdin was piped");
        let (sender, written) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(pipe.write_all(&input));
        });
        written
    });
    let mut stdout = child.stdout.take().expect("stdout was piped");
    let mut stderr = child.stderr.take().expect("stderr was piped");
    // The output arrives over a channel, so the read is bounded too: a
    // grandchild can inherit the pipe and hold it open after the child
    // itself has exited.
    let (sender, output) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = sender.send(stdout.read_to_end(&mut out).map(|_| out));
    });
    std::thread::spawn(move || std::io::copy(&mut stderr, &mut std::io::sink()));
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None)
                if deadline
                    .saturating_duration_since(std::time::Instant::now())
                    .is_zero() =>
            {
                // Abandoned: the reader threads end when the pipes close.
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(5)),
            Err(_) => return None,
        }
    };
    let out = output
        .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
        .ok()?
        .ok()?;
    if let Some(written) = fed {
        written
            .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
            .ok()?
            .ok()?;
    }
    status.success().then_some(out)
}

/// A symbolic link's text, as bytes: on Unix the OS's own, unconverted.
fn link_text(path: &Path) -> Option<Vec<u8>> {
    let target = std::fs::read_link(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Some(target.as_os_str().as_bytes().to_vec())
    }
    #[cfg(not(unix))]
    {
        Some(target.to_string_lossy().into_owned().into_bytes())
    }
}

/// NUL-separated output as UTF-8 strings; `None` if any is not UTF-8.
fn nul_split(bytes: &[u8]) -> Option<Vec<String>> {
    bytes
        .split(|b| *b == 0)
        .filter(|part| !part.is_empty())
        .map(|part| String::from_utf8(part.to_vec()).ok())
        .collect()
}

/// The pathspec every fingerprint call shares: the config root's subtree,
/// minus the run store — the same scope `provenance` judges dirtiness by.
const SCOPE: [&str; 3] = ["--", ".", ":(exclude).panoptest"];

/// A digest of the *content* of the tree a run measures: the config root's
/// subtree, tracked and untracked (not ignored) files, excluding the run
/// store. Committing a change does not change it; editing, adding or
/// deleting a file does. Plumbing only: the index is never refreshed or
/// locked, and no git object is written. Clean filters run as they do for
/// `git status` (which panoptest already runs for `dirty`), so a filter
/// that caches content — git-lfs, for a changed LFS file — may write to
/// its own store. Every query ends by `deadline`.
/// `None` when any step fails — the closure it would have judged then
/// reads `unverified`, never a guess. A symbolic link counts as its text,
/// the blob git itself stores for one, so a dangling link or one to a
/// directory is no failure. On Windows that text can differ from git's
/// (`\` where git keeps `/`): a stated limit, under which committing such
/// a link changes the fingerprint.
pub fn fingerprint(root: &Path, deadline: Instant) -> Option<String> {
    let mut ids: BTreeMap<String, String> = BTreeMap::new();
    let staged = git_raw(
        root,
        &[&["ls-files", "-s", "-z"][..], &SCOPE].concat(),
        None,
        deadline,
    )?;
    for entry in nul_split(&staged)? {
        // `<mode> <id> <stage>\t<path>`
        let (meta, path) = entry.split_once('\t')?;
        let id = meta.split(' ').nth(1)?;
        ids.insert(path.to_string(), id.to_string());
    }
    let changed = git_raw(
        root,
        &[
            &["diff-files", "--name-only", "-z", "--relative"][..],
            &SCOPE,
        ]
        .concat(),
        None,
        deadline,
    )?;
    let untracked = git_raw(
        root,
        &[&["ls-files", "-o", "-z", "--exclude-standard"][..], &SCOPE].concat(),
        None,
        deadline,
    )?;
    let mut to_hash = Vec::new();
    for path in nul_split(&changed)?
        .into_iter()
        .chain(nul_split(&untracked)?)
    {
        if path.contains('\n') {
            return None;
        }
        match std::fs::symlink_metadata(root.join(&path)) {
            Err(_) => {
                ids.insert(path, "deleted".to_string());
            }
            // `hash-object` on the path would follow the link, and die on a
            // dangling one or one to a directory.
            Ok(meta) if meta.file_type().is_symlink() => {
                let text = link_text(&root.join(&path))?;
                let id = git_raw(root, &["hash-object", "--stdin"], Some(text), deadline)?;
                ids.insert(path, String::from_utf8(id).ok()?.trim_end().to_string());
            }
            // A nested repository or submodule: its content is its own.
            Ok(meta) if meta.is_dir() => {
                ids.insert(path, "dir".to_string());
            }
            Ok(_) => to_hash.push(path),
        }
    }
    if !to_hash.is_empty() {
        let input: Vec<u8> = to_hash
            .iter()
            .flat_map(|p| format!("{p}\n").into_bytes())
            .collect();
        let out = git_raw(
            root,
            &["hash-object", "--stdin-paths"],
            Some(input),
            deadline,
        )?;
        let hashed = String::from_utf8(out).ok()?;
        let hashed: Vec<&str> = hashed.lines().collect();
        if hashed.len() != to_hash.len() {
            return None;
        }
        for (path, id) in to_hash.into_iter().zip(hashed) {
            ids.insert(path, id.to_string());
        }
    }
    let listing: Vec<u8> = ids
        .iter()
        .flat_map(|(path, id)| format!("{path}\0{id}\n").into_bytes())
        .collect();
    let digest = git_raw(root, &["hash-object", "--stdin"], Some(listing), deadline)?;
    Some(String::from_utf8(digest).ok()?.trim_end().to_string())
}

// ---- entries ---------------------------------------------------------------

/// One finished suite run, as one JSON line.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub v: u32,
    /// [`repo_key`]: the git common dir, or the config root outside git.
    pub repo: String,
    pub run_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_run_id: Option<String>,
    pub suite: String,
    /// `mutants` | `nextest` | `generic` | `declared`.
    pub parser: String,
    pub started: String,
    pub finished: String,
    /// The verdict and reason strings, kept as strings so an entry written
    /// by a later release (new reasons are additive) still reads.
    pub verdict: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<EntryGit>,
    /// A mutation sweep's observations — present only when they count
    /// (see [`observations_count`]) and its gaps could be named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mutants: Option<Sweep>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EntryGit {
    pub head: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub dirty: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sweep {
    /// The templated argv: with the suite name, the sweep's *scope*.
    pub argv: Vec<String>,
    /// [`fingerprint`] of the tree, taken before the tool started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree: Option<String>,
    /// `--baseline skip`: with a red test every mutant reads caught, so
    /// this sweep may open gaps but never close one.
    #[serde(default, skip_serializing_if = "is_false")]
    pub baseline_skipped: bool,
    #[serde(default)]
    pub missed: BTreeMap<String, u64>,
    /// Caught mutants, only those the repository has ever missed (the full
    /// list runs to thousands per sweep).
    #[serde(default)]
    pub caught: BTreeMap<String, u64>,
    /// Where each missed gap was missed, as `line:col`, one per occurrence.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub missed_at: BTreeMap<String, Vec<String>>,
    /// Where each kept caught gap was caught. A strict closure needs a
    /// catch where the gap was last missed (see [`ClosureKind::Closed`]).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub caught_at: BTreeMap<String, Vec<String>>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

/// What a mutants run measured before its tool started.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SweepPrep {
    /// [`workspace_prefix`]; `None` = gaps cannot be named.
    pub prefix: Option<String>,
    pub tree: Option<String>,
}

/// Whether a sweep's missed and caught lists are complete enough to count:
/// a met or violated verdict, or a `mutant_timeout` reading, whose missed
/// list the verdict itself treats as complete.
pub fn observations_count(kind: VerdictKind, reason: Option<Reason>) -> bool {
    matches!(
        (kind, reason),
        (VerdictKind::Met | VerdictKind::Violated, _)
            | (VerdictKind::InstrumentError, Some(Reason::MutantTimeout))
    )
}

/// cargo-mutants' own options: everything before the `--` that starts the
/// test tool's arguments.
fn mutants_options(argv: &[String]) -> Vec<&str> {
    argv.iter()
        .map(String::as_str)
        .take_while(|arg| *arg != "--")
        .collect()
}

fn baseline_skipped(argv: &[String]) -> bool {
    let args = mutants_options(argv);
    args.contains(&"--baseline=skip") || args.windows(2).any(|w| w == ["--baseline", "skip"])
}

/// Count mutant lines by gap, and note where each occurrence sits.
type Places = BTreeMap<String, Vec<String>>;

fn tally<'a>(
    prefix: &str,
    lines: impl Iterator<Item = &'a String>,
) -> (BTreeMap<String, u64>, Places) {
    let mut counts = BTreeMap::new();
    let mut places = Places::new();
    for line in lines {
        let gap = gap_id(prefix, line);
        *counts.entry(gap.clone()).or_insert(0) += 1;
        if let Some((_, at, _)) = split_mutant(line) {
            places.entry(gap).or_default().push(at.to_string());
        }
    }
    (counts, places)
}

/// The ledger entry for a finished suite run, or `None` when the record
/// has no verdict yet or no provenance to key it by. `ever_missed` filters
/// the caught list (see [`Sweep::caught`]).
pub fn entry_for(
    record: &RunRecord,
    parser: &str,
    outcome: &ParseOutcome,
    prep: Option<&SweepPrep>,
    ever_missed: &BTreeSet<String>,
) -> Option<Entry> {
    let verdict = record.verdict.as_ref()?;
    let finished = record.finished.clone()?;
    let context = record.context.as_ref()?;
    let RunTarget::Suite { name, argv, .. } = &record.target else {
        return None;
    };
    let mutants = match (outcome, prep) {
        (
            ParseOutcome::Mutants { caught, missed, .. },
            Some(SweepPrep {
                prefix: Some(prefix),
                tree,
            }),
        ) if observations_count(verdict.kind, verdict.reason) => {
            let (missed, missed_at) = tally(prefix, missed.iter());
            let (caught, caught_at) = tally(prefix, caught.iter());
            let keep = |gap: &String| ever_missed.contains(gap) || missed.contains_key(gap);
            Some(Sweep {
                argv: argv.clone(),
                tree: tree.clone(),
                baseline_skipped: baseline_skipped(argv),
                caught: caught.into_iter().filter(|(gap, _)| keep(gap)).collect(),
                caught_at: caught_at.into_iter().filter(|(gap, _)| keep(gap)).collect(),
                missed,
                missed_at,
            })
        }
        _ => None,
    };
    Some(Entry {
        v: ENTRY_VERSION,
        repo: repo_key(context),
        run_id: record.run_id.clone(),
        parent_run_id: record.parent_run_id.clone(),
        suite: name.clone(),
        parser: parser.to_string(),
        started: record.started.clone(),
        finished,
        verdict: serde_name(verdict.kind),
        reason: verdict.reason.map(|reason| reason.as_str().to_string()),
        git: context.git.as_ref().map(|git| EntryGit {
            head: git.head.clone(),
            branch: git.branch.clone(),
            dirty: git.dirty,
        }),
        mutants,
    })
}

/// A unit variant's serde name: the one spelling the JSON, the ledger and
/// the compact text share.
fn serde_name(value: impl Serialize) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(name)) => name,
        _ => String::new(),
    }
}

// ---- replay ----------------------------------------------------------------

/// How a gap left the open set.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ClosureKind {
    /// The scope that last missed it caught it, at the same `line:col`, on
    /// different content: the tree changed, and the same mutant is now
    /// caught.
    Closed,
    /// A different suite or argv caught it — a broader or narrower set of
    /// tests. Not evidence of a fix on its own; counted in
    /// `closed_any_scope` when the content changed.
    CaughtOtherScope,
    /// The same scope caught it after the content changed, but not where it
    /// was last missed: the code moved, or this is another occurrence of
    /// the same name (a diff-scoped sweep covers different mutants each
    /// run). Counted in `closed_any_scope`, never in `closed`.
    CaughtElsewhere,
    /// Same scope, but a fingerprint, or the mutant's position, is missing
    /// on one side.
    Unverified,
    /// Same scope, same content: a flaky test, never a fix.
    CaughtUnchanged,
}

/// One gap leaving the open set.
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
pub struct Closure {
    pub gap: String,
    pub kind: ClosureKind,
    /// How many identical occurrences closed together.
    pub count: u64,
    /// Whether the content changed since the gap was last missed; `None`
    /// when a fingerprint is missing.
    pub tree_changed: Option<bool>,
    /// When the sweep that opened it finished.
    pub opened: String,
    pub closed: String,
    /// From the start of the sweep that found it to the end of the one
    /// that closed it: never negative, however the two overlapped.
    pub secs_to_close: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opened_head: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closed_head: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closed_branch: Option<String>,
    /// The suite that closed it, and its run.
    pub suite: String,
    pub run_id: String,
    /// An earlier closure of the same gap is in the same summary — counted
    /// once in the distinct totals.
    pub repeat: bool,
}

#[derive(Clone, Debug)]
struct Open {
    count: u64,
    /// When the sweep that found it started (time to close runs from
    /// here) and finished (when it was reported).
    started: String,
    opened: String,
    opened_head: Option<String>,
    /// The scope and tree of the sweep that last missed it.
    suite: String,
    argv: Vec<String>,
    tree: Option<String>,
    /// Where the last miss found it (`line:col`, one per occurrence).
    places: Vec<String>,
    /// How many occurrences of the name the last missing sweep generated,
    /// missed or caught. Fewer later means one was deleted, and a sibling
    /// may now sit where it was.
    generated: u64,
}

/// What one entry did to the open set.
#[derive(Debug, Default, PartialEq)]
pub struct Applied {
    /// Gaps that opened (or grew), with how many occurrences.
    pub opened: Vec<(String, u64)>,
    pub closures: Vec<Closure>,
}

/// The open gaps of one repository, built by replaying its entries in
/// `started` order.
#[derive(Debug, Default)]
pub struct Gaps {
    open: BTreeMap<String, Open>,
}

impl Gaps {
    /// Open occurrences of `gap` right now.
    pub fn open_count(&self, gap: &str) -> u64 {
        self.open.get(gap).map_or(0, |open| open.count)
    }

    /// Apply one entry. For each gap it observes, with `old` open:
    /// `open' = max(missed_now, old - caught_now)` — so a diff-scoped sweep
    /// that never generated a mutant leaves it open, and one that catches
    /// one of two identical occurrences closes exactly one.
    pub fn apply(&mut self, entry: &Entry) -> Applied {
        let mut applied = Applied::default();
        let Some(sweep) = &entry.mutants else {
            return applied;
        };
        let mut seen: BTreeSet<&String> = sweep.missed.keys().collect();
        if !sweep.baseline_skipped {
            seen.extend(sweep.caught.keys());
        }
        for gap in seen {
            let old = self.open_count(gap);
            let missed_now = sweep.missed.get(gap).copied().unwrap_or(0);
            let caught_now = match sweep.baseline_skipped {
                true => 0,
                false => sweep.caught.get(gap).copied().unwrap_or(0),
            };
            let now = missed_now.max(old.saturating_sub(caught_now));
            let opened = now.saturating_sub(old);
            let closed = old.saturating_sub(now);
            if opened > 0 {
                applied.opened.push((gap.clone(), opened));
            }
            if closed > 0 {
                let open = &self.open[gap];
                // Occurrences this sweep generated: missed or caught.
                let generated = missed_now + sweep.caught.get(gap).copied().unwrap_or(0);
                applied
                    .closures
                    .extend(closures(gap, open, closed, generated, entry, sweep));
            }
            self.set(gap, now, missed_now, entry, sweep);
        }
        applied
    }

    fn set(&mut self, gap: &str, now: u64, missed_now: u64, entry: &Entry, sweep: &Sweep) {
        if now == 0 {
            self.open.remove(gap);
            return;
        }
        let open = self.open.entry(gap.to_string()).or_insert_with(|| Open {
            count: 0,
            started: entry.started.clone(),
            opened: entry.finished.clone(),
            opened_head: entry.git.as_ref().map(|git| git.head.clone()),
            suite: entry.suite.clone(),
            argv: sweep.argv.clone(),
            tree: sweep.tree.clone(),
            places: Vec::new(),
            generated: 0,
        });
        open.count = now;
        if missed_now > 0 {
            open.suite = entry.suite.clone();
            open.argv = sweep.argv.clone();
            open.tree = sweep.tree.clone();
            open.places = sweep.missed_at.get(gap).cloned().unwrap_or_default();
            open.generated = missed_now + sweep.caught.get(gap).copied().unwrap_or(0);
        } else if let Some(caught) = sweep.caught_at.get(gap) {
            // A partial close: what it caught is spent. A later catch at one
            // of those places says nothing of the occurrences still open.
            open.places.retain(|place| !caught.contains(place));
        }
    }
}

/// The closure events for `count` occurrences of `gap` leaving the open
/// set. Strict `closed` takes only the occurrences caught where the last
/// miss found them, and none at all if an occurrence has vanished since
/// (a deleted mutant's sibling can slide into its place); the rest of the
/// count gets the kind that explains it.
fn closures(
    gap: &str,
    open: &Open,
    count: u64,
    generated: u64,
    entry: &Entry,
    sweep: &Sweep,
) -> Vec<Closure> {
    let tree_changed = match (&open.tree, &sweep.tree) {
        (Some(before), Some(after)) => Some(before != after),
        _ => None,
    };
    let same_scope = open.suite == entry.suite && open.argv == sweep.argv;
    // Occurrences caught where the last miss found them; unknown when
    // either side recorded no positions.
    let caught_at = sweep.caught_at.get(gap).map_or(&[][..], Vec::as_slice);
    let at_last_miss = (!open.places.is_empty() && !caught_at.is_empty()).then(|| {
        caught_at
            .iter()
            .filter(|at| open.places.contains(at))
            .count() as u64
    });
    let none_vanished = generated >= open.generated;
    let (kind, strict) = match (same_scope, tree_changed, at_last_miss) {
        (false, _, _) => (ClosureKind::CaughtOtherScope, 0),
        (true, None, _) | (true, Some(true), None) => (ClosureKind::Unverified, 0),
        (true, Some(false), _) => (ClosureKind::CaughtUnchanged, 0),
        (true, Some(true), Some(matched)) => (
            ClosureKind::CaughtElsewhere,
            match none_vanished {
                true => matched.min(count),
                false => 0,
            },
        ),
    };
    let event = |kind, count| Closure {
        gap: gap.to_string(),
        kind,
        count,
        tree_changed,
        opened: open.opened.clone(),
        closed: entry.finished.clone(),
        secs_to_close: secs_between(&open.started, &entry.finished),
        opened_head: open.opened_head.clone(),
        closed_head: entry.git.as_ref().map(|git| git.head.clone()),
        closed_branch: entry.git.as_ref().and_then(|git| git.branch.clone()),
        suite: entry.suite.clone(),
        run_id: entry.run_id.clone(),
        repeat: false,
    };
    let mut events = Vec::new();
    if strict > 0 {
        events.push(event(ClosureKind::Closed, strict));
    }
    let rest = count - strict;
    if rest > 0 {
        events.push(event(kind, rest));
    }
    events
}

/// An RFC 3339 stamp as a time; `None` (sorting first) when it is not one.
fn moment(stamp: &str) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(stamp, &Rfc3339).ok()
}

fn secs_between(from: &str, to: &str) -> Option<i64> {
    let from = OffsetDateTime::parse(from, &Rfc3339).ok()?;
    let to = OffsetDateTime::parse(to, &Rfc3339).ok()?;
    Some((to - from).whole_seconds())
}

/// Every gap name `repo` has ever missed (filters [`Sweep::caught`]).
pub fn ever_missed(entries: &[Entry], owner: &Owner) -> BTreeSet<String> {
    entries
        .iter()
        .filter(|entry| owner.owns(entry))
        .filter_map(|entry| entry.mutants.as_ref())
        .flat_map(|sweep| sweep.missed.keys().cloned())
        .collect()
}

// ---- files -----------------------------------------------------------------
//
// Every file is `YYYY-MM-DD.jsonl.gz`, one format throughout, so `zgrep`,
// `zcat` and `jq` read any of them. The live day grows one gzip member per
// entry (concatenated members are valid gzip); a closed day is
// recompressed in place as one stream, about 12x smaller than plain JSON,
// and marked [`CLOSED_DAY_COMMENT`] in its gzip header so no later pass
// redoes it. A day holding damage is left as written.

/// The gzip header comment that marks a recompressed, closed day.
const CLOSED_DAY_COMMENT: &[u8] = b"panoptest metrics: closed day";

/// A day file's date, if `name` is `YYYY-MM-DD.jsonl.gz`.
fn day_file(name: &str) -> Option<Date> {
    let stem = name.strip_suffix(".jsonl.gz")?;
    // Exactly the name this date is written under: `time` would also take
    // `+2026-11-03`, whose path the reader would then rebuild wrongly.
    parse_date(stem).filter(|date| date_name(*date) == stem)
}

/// `YYYY-MM-DD`, exactly, and a real date.
fn parse_date(text: &str) -> Option<Date> {
    // Version 1, which the deprecated `parse` was: the same syntax, unchanged.
    let format = time::format_description::parse_borrowed::<1>("[year]-[month]-[day]").ok()?;
    Date::parse(text, &format).ok()
}

fn date_name(date: Date) -> String {
    format!(
        "{:04}-{:02}-{:02}",
        date.year(),
        u8::from(date.month()),
        date.day()
    )
}

fn day_path(dir: &Path, date: Date) -> PathBuf {
    dir.join(format!("{}.jsonl.gz", date_name(date)))
}

/// What a read of the metrics directory found.
#[derive(Debug, Default)]
pub struct Ledger {
    /// In `started` order (replay order), ties in file order.
    pub entries: Vec<Entry>,
    /// Unparseable or later-version lines.
    pub skipped_lines: u64,
    /// Gzip members that would not decode — a write torn by a crash or a
    /// full disk — and day files that could not be read at all. The reader
    /// resyncs past each one.
    pub damaged_segments: u64,
}

/// Decode concatenated gzip members one at a time. A member that fails to
/// decode is counted and skipped: the reader resyncs at the next gzip
/// header, so one torn write costs only itself.
fn decode_members(mut bytes: &[u8]) -> (Vec<u8>, u64) {
    const MAGIC: [u8; 3] = [0x1f, 0x8b, 0x08];
    let mut text = Vec::new();
    let mut damaged = 0;
    while !bytes.is_empty() {
        let mut decoder = flate2::bufread::GzDecoder::new(bytes);
        let mut member = Vec::new();
        match decoder.read_to_end(&mut member) {
            Ok(_) => {
                text.extend_from_slice(&member);
                bytes = decoder.into_inner();
            }
            Err(_) => {
                damaged += 1;
                // Search past the failed member's first byte, and slice that
                // same remainder: no index arithmetic to get wrong, and the
                // read always moves forward.
                let rest = &bytes[1..];
                bytes = match rest.windows(3).position(|w| w == MAGIC) {
                    Some(at) => &rest[at..],
                    None => &[],
                };
            }
        }
    }
    (text, damaged)
}

/// Read every day file in `dir`, oldest first. A missing directory is an
/// empty ledger.
pub fn read_dir(dir: &Path) -> std::io::Result<Ledger> {
    let mut ledger = Ledger::default();
    let listing = match std::fs::read_dir(dir) {
        Ok(listing) => listing,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(ledger),
        Err(e) => return Err(e),
    };
    let mut days = BTreeSet::new();
    for item in listing {
        if let Some(date) = item?.file_name().to_str().and_then(day_file) {
            days.insert(date);
        }
    }
    for date in days {
        // A day removed since the listing (pruned by hand, say) or one that
        // cannot be read costs only itself, as a torn write does: failing
        // the whole read would also stop every later sweep being recorded.
        let Ok(bytes) = std::fs::read(day_path(dir, date)) else {
            ledger.damaged_segments += 1;
            continue;
        };
        let (text, damaged) = decode_members(&bytes);
        ledger.damaged_segments += damaged;
        read_lines(&text, &mut ledger);
    }
    // Replay order: a long sweep that started on an old tree and finished
    // late must not overrule a newer one. By time, not text (`time` trims
    // trailing fractional zeros); stable, so ties keep file order.
    ledger
        .entries
        .sort_by_cached_key(|entry| moment(&entry.started));
    Ok(ledger)
}

fn read_lines(text: &[u8], ledger: &mut Ledger) {
    for line in text.split(|b| *b == b'\n') {
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        match serde_json::from_slice::<Entry>(line) {
            Ok(entry) if entry.v == ENTRY_VERSION => ledger.entries.push(entry),
            _ => ledger.skipped_lines += 1,
        }
    }
}

/// Append one entry, as one gzip member, to the day file for `now` (UTC):
/// one open, one write, one close. Returns whether this write created the
/// file — the first write of a new day, which triggers recompression.
pub fn append(dir: &Path, entry: &Entry, now: OffsetDateTime) -> std::io::Result<bool> {
    std::fs::create_dir_all(dir)?;
    let mut line = serde_json::to_vec(entry)?;
    line.push(b'\n');
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&line)?;
    let member = encoder.finish()?;
    let path = day_path(dir, now.date());
    let created = !path.exists();
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?
        .write_all(&member)?;
    Ok(created)
}

/// Whether a day file is already recompressed (its first member carries
/// `CLOSED_DAY_COMMENT`). Reads only the header.
fn is_closed_day(path: &Path) -> std::io::Result<bool> {
    let decoder = flate2::read::GzDecoder::new(std::fs::File::open(path)?);
    Ok(decoder
        .header()
        .is_some_and(|header| header.comment() == Some(CLOSED_DAY_COMMENT)))
}

/// Recompress every day file at least two days (`COMPRESS_AFTER_DAYS`) before
/// `today` that is not already a closed day: decode its members (dropping
/// any damaged one), write one marked stream to a temp file, and rename it
/// over the original. Also clears temp files abandoned by an interrupted
/// pass. Readers see the old file or the new one, both complete.
pub fn recompress_closed_days(dir: &Path, today: Date) -> std::io::Result<()> {
    let cutoff = today - Duration::days(COMPRESS_AFTER_DAYS);
    for item in std::fs::read_dir(dir)? {
        let item = item?;
        let name = item.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.contains(".jsonl.gz.tmp-") {
            // Best effort: another process may have just renamed this
            // file into place, and a temp file left behind costs nothing.
            let age = item
                .metadata()
                .and_then(|meta| meta.modified())
                .map_or(0, |at| at.elapsed().unwrap_or_default().as_secs());
            if age >= STALE_TMP_SECS {
                let _ = std::fs::remove_file(item.path());
            }
            continue;
        }
        let Some(date) = day_file(name) else { continue };
        // A day that cannot be read is left as it is: the reader counts it
        // as damaged, and it must not stop the days after it.
        if date > cutoff || is_closed_day(&item.path()).unwrap_or(true) {
            continue;
        }
        let Ok(bytes) = std::fs::read(item.path()) else {
            continue;
        };
        // A damaged day keeps its bytes: what does not decode is evidence,
        // and re-encoding only what does would lose it and its count.
        let (text, damaged) = decode_members(&bytes);
        if damaged > 0 {
            continue;
        }
        let tmp = dir.join(format!("{name}.tmp-{}", std::process::id()));
        let mut encoder = flate2::GzBuilder::new()
            .comment(CLOSED_DAY_COMMENT)
            .write(std::fs::File::create(&tmp)?, Compression::best());
        encoder.write_all(&text)?;
        encoder.finish()?.sync_all()?;
        std::fs::rename(&tmp, item.path())?;
    }
    Ok(())
}

/// Record one finished run: read history (mutants sweeps only — it names
/// the gaps worth keeping caught counts for), append the entry, and on a
/// new day's first write recompress the closed days. Called after the
/// run's record is written; a failure here is reported, never allowed to
/// change the run's verdict. The error is the whole message, and says
/// whether the entry was recorded.
pub fn record(
    dir: &Path,
    record: &RunRecord,
    parser: &str,
    outcome: &ParseOutcome,
    prep: Option<&SweepPrep>,
) -> Result<(), String> {
    let ever = match (outcome, record.context.as_ref()) {
        (ParseOutcome::Mutants { .. }, Some(context)) => {
            let ledger = read_dir(dir)
                .map_err(|e| not_recorded(format!("cannot read `{}`: {e}", dir.display())))?;
            ever_missed(&ledger.entries, &owner_for(dir, context))
        }
        _ => BTreeSet::new(),
    };
    let Some(entry) = entry_for(record, parser, outcome, prep, &ever) else {
        return Ok(());
    };
    let now = OffsetDateTime::now_utc();
    let new_day = append(dir, &entry, now)
        .map_err(|e| not_recorded(format!("cannot write to `{}`: {e}", dir.display())))?;
    if new_day {
        recompress_closed_days(dir, now.date()).map_err(|e| {
            format!(
                "metrics recorded, but older days in `{}` were not recompressed: {e}",
                dir.display()
            )
        })?;
    }
    Ok(())
}

fn not_recorded(why: String) -> String {
    format!("metrics not recorded: {why}")
}

/// The first 8 characters of a head for the compact text — characters, not
/// bytes: a head read back from a ledger line may be anything.
fn short_head(head: &str) -> &str {
    head.char_indices()
        .nth(8)
        .map_or(head, |(at, _)| &head[..at])
}

// ---- summary ---------------------------------------------------------------

/// Parse `--since` / `since`: RFC 3339, or `YYYY-MM-DD` for midnight UTC.
pub fn parse_since(text: &str) -> Result<OffsetDateTime, String> {
    if let Ok(at) = OffsetDateTime::parse(text, &Rfc3339) {
        return Ok(at);
    }
    match parse_date(text) {
        Some(date) => Ok(date.midnight().assume_utc()),
        None => Err(format!("since `{text}` is neither RFC 3339 nor YYYY-MM-DD")),
    }
}

/// Run counts by verdict.
#[derive(Clone, Debug, Default, PartialEq, Serialize, JsonSchema)]
pub struct Tally {
    pub total: u64,
    pub met: u64,
    pub violated: u64,
    pub instrument_error: u64,
    /// Verdicts this build does not know (a later panoptest wrote them):
    /// in `total` and here, never folded away unseen. `default` makes the
    /// advertised output schema optional too, so an answer without it
    /// still validates.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub other: u64,
}

impl Tally {
    fn add(&mut self, verdict: &str) {
        self.total += 1;
        // Read by the serde names the ledger is written with, so a new
        // verdict kind fails to compile here instead of going uncounted.
        match serde_json::from_value(serde_json::Value::from(verdict)) {
            Ok(VerdictKind::Met) => self.met += 1,
            Ok(VerdictKind::Violated) => self.violated += 1,
            Ok(VerdictKind::InstrumentError) => self.instrument_error += 1,
            Err(_) => self.other += 1,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
pub struct SuiteTally {
    pub suite: String,
    #[serde(flatten)]
    pub runs: Tally,
}

/// Gap counts are of *distinct gap names* in the window; `closures` lists
/// the events, newest first.
#[derive(Clone, Debug, Default, PartialEq, Serialize, JsonSchema)]
pub struct GapSummary {
    /// Mutation sweeps in the window (observations or not).
    pub sweeps: u64,
    /// Gaps that opened in the window.
    pub found: u64,
    /// Closed by a change: the scope that missed it caught it at the same
    /// position after the tree's content changed. The strict count — quote
    /// it with `closed_any_scope`, never alone.
    pub closed: u64,
    /// `closed`, plus catches after the content changed by another scope,
    /// or by the same scope at another position.
    pub closed_any_scope: u64,
    /// Found in the window and not closed (any scope) in it.
    pub not_closed: u64,
    pub caught_other_scope: u64,
    /// Same scope, after a change, but not where it was last missed.
    pub caught_elsewhere: u64,
    pub caught_unchanged: u64,
    pub unverified: u64,
    /// Lower median over `closed` events.
    pub median_secs_to_close: Option<i64>,
    pub closures: Vec<Closure>,
    pub closures_total: u64,
}

/// The answer to "has panoptest helped here, and how?".
#[derive(Clone, Debug, PartialEq, Serialize, JsonSchema)]
pub struct Summary {
    /// Always true until the shape is frozen (README, "Stability").
    pub experimental: bool,
    pub metrics_dir: String,
    /// Set when `metrics_dir` is the fallback beside the registry although
    /// a `.git` sits at or above it ([`fallback_warning`]): the shared
    /// ledger, wherever it is, is not what this summary read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    pub repo: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since: Option<String>,
    /// Earliest and latest finish in the window.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last: Option<String>,
    pub runs: Tally,
    /// `instrument_error` runs by reason — e.g. `zero_selected`: a run that
    /// would have read green while testing nothing.
    pub instrument_errors: BTreeMap<String, u64>,
    /// Largest first; cut last when the summary must fit a cap.
    pub suites: Vec<SuiteTally>,
    pub suites_total: u64,
    pub gaps: GapSummary,
    pub skipped_lines: u64,
    pub damaged_segments: u64,
    /// Entries in a shared metrics directory keyed to another repository
    /// path — other repositories, or this one before a move — and so not
    /// counted. Always 0 in a repository's own directory.
    pub other_repos: u64,
}

fn finished_in(entry: &Entry, since: Option<OffsetDateTime>) -> bool {
    let Some(since) = since else { return true };
    OffsetDateTime::parse(&entry.finished, &Rfc3339).is_ok_and(|at| at >= since)
}

/// The lower median: the middle element, or the lower of the two middles.
fn lower_median(mut values: Vec<i64>) -> Option<i64> {
    values.sort_unstable();
    let middle = values.len().checked_sub(1)? / 2;
    values.get(middle).copied()
}

/// Summarize `repo`'s entries. Replay covers all history (a gap may have
/// opened before the window); counts cover entries that finished at or
/// after `since`.
pub fn summarize(
    ledger: &Ledger,
    metrics_dir: &Path,
    owner: &Owner,
    since: Option<OffsetDateTime>,
) -> Summary {
    let mut gaps = Gaps::default();
    let mut runs = Tally::default();
    let mut suites: BTreeMap<String, Tally> = BTreeMap::new();
    let mut instrument_errors: BTreeMap<String, u64> = BTreeMap::new();
    let mut gap_summary = GapSummary::default();
    let mut found: BTreeSet<String> = BTreeSet::new();
    let mut closures = ClosureTally::default();
    type Stamp<'a> = (OffsetDateTime, &'a str);
    let (mut first, mut last): (Option<Stamp>, Option<Stamp>) = (None, None);
    let other_repos = ledger
        .entries
        .iter()
        .filter(|entry| !owner.owns(entry))
        .count();
    for entry in ledger.entries.iter().filter(|entry| owner.owns(entry)) {
        let applied = gaps.apply(entry);
        if !finished_in(entry, since) {
            continue;
        }
        runs.add(&entry.verdict);
        suites
            .entry(entry.suite.clone())
            .or_default()
            .add(&entry.verdict);
        if let Some(reason) = &entry.reason {
            *instrument_errors.entry(reason.clone()).or_insert(0) += 1;
        }
        if entry.parser == "mutants" {
            gap_summary.sweeps += 1;
        }
        found.extend(applied.opened.into_iter().map(|(gap, _)| gap));
        for closure in applied.closures {
            closures.add(closure);
        }
        // A finish that is not a time still counts as a run, but never
        // names an end of the window: `None` would sort before any time.
        if let Some(at) = moment(&entry.finished) {
            let finished = (at, entry.finished.as_str());
            first = Some(first.map_or(finished, |at| at.min(finished)));
            last = last.max(Some(finished));
        }
    }

    gap_summary.found = found.len() as u64;
    gap_summary.closed = closures.closed.len() as u64;
    gap_summary.closed_any_scope = closures.any_scope.len() as u64;
    gap_summary.not_closed = found.difference(&closures.any_scope).count() as u64;
    gap_summary.caught_other_scope = closures.other_scope.len() as u64;
    gap_summary.caught_elsewhere = closures.elsewhere.len() as u64;
    gap_summary.caught_unchanged = closures.unchanged.len() as u64;
    gap_summary.unverified = closures.unverified.len() as u64;
    gap_summary.median_secs_to_close = lower_median(closures.secs);
    gap_summary.closures_total = closures.total;
    gap_summary.closures = closures.recent.into_iter().rev().collect();

    let mut suites: Vec<SuiteTally> = suites
        .into_iter()
        .map(|(suite, runs)| SuiteTally { suite, runs })
        .collect();
    // Largest first (ties by name, from the BTreeMap): `fit` cuts the tail.
    suites.sort_by_key(|suite| std::cmp::Reverse(suite.runs.total));
    Summary {
        experimental: true,
        metrics_dir: metrics_dir.display().to_string(),
        warning: None,
        repo: owner.repo.clone(),
        since: since.and_then(|at| at.format(&Rfc3339).ok()),
        first: first.map(|(_, at)| at.to_string()),
        last: last.map(|(_, at)| at.to_string()),
        runs,
        instrument_errors,
        suites_total: suites.len() as u64,
        suites,
        gaps: gap_summary,
        skipped_lines: ledger.skipped_lines,
        damaged_segments: ledger.damaged_segments,
        other_repos: other_repos as u64,
    }
}

/// The most recent closure events a summary lists, newest first. Every
/// count stays exact; a year of history can hold tens of thousands of
/// events, and the files themselves keep them all.
pub const LISTED_CLOSURES: usize = 100;

/// Closure events as they stream past: distinct gaps per kind, the
/// `closed` times for the median, and only the most recent events.
#[derive(Default)]
struct ClosureTally {
    closed: BTreeSet<String>,
    any_scope: BTreeSet<String>,
    other_scope: BTreeSet<String>,
    elsewhere: BTreeSet<String>,
    unchanged: BTreeSet<String>,
    unverified: BTreeSet<String>,
    seen: BTreeSet<String>,
    secs: Vec<i64>,
    total: u64,
    recent: std::collections::VecDeque<Closure>,
}

fn note(set: &mut BTreeSet<String>, gap: &str) {
    if !set.contains(gap) {
        set.insert(gap.to_string());
    }
}

impl ClosureTally {
    fn add(&mut self, mut closure: Closure) {
        let gap = closure.gap.as_str();
        match closure.kind {
            ClosureKind::Closed => {
                note(&mut self.closed, gap);
                note(&mut self.any_scope, gap);
                self.secs.extend(closure.secs_to_close);
            }
            ClosureKind::CaughtOtherScope => {
                note(&mut self.other_scope, gap);
                if closure.tree_changed == Some(true) {
                    note(&mut self.any_scope, gap);
                }
            }
            ClosureKind::CaughtElsewhere => {
                note(&mut self.elsewhere, gap);
                note(&mut self.any_scope, gap);
            }
            ClosureKind::CaughtUnchanged => note(&mut self.unchanged, gap),
            ClosureKind::Unverified => note(&mut self.unverified, gap),
        }
        closure.repeat = self.seen.contains(gap);
        note(&mut self.seen, gap);
        self.total += 1;
        self.recent.push_back(closure);
        if self.recent.len() > LISTED_CLOSURES {
            self.recent.pop_front();
        }
    }
}

/// Serialized size, as the MCP facade would send it.
fn json_len(summary: &Summary) -> usize {
    serde_json::to_vec(summary).map_or(usize::MAX, |bytes| bytes.len())
}

/// Shrink `summary` until its JSON fits `cap` bytes: the oldest closures
/// go first, then the smallest suites. `closures_total` and `suites_total`
/// keep every cut visible.
///
/// Closures are kept newest-first, one serialization each, until the next
/// would overflow — linear, and it stops after the few dozen a cap can
/// hold, however many thousands a year of history produced.
pub fn fit(summary: &mut Summary, cap: usize) {
    let mut closures = std::mem::take(&mut summary.gaps.closures);
    // With an empty list the array is `[]`; each closure adds its own
    // bytes, plus a comma after the first.
    let mut size = json_len(summary);
    let mut kept = 0;
    for closure in &closures {
        let add = serde_json::to_vec(closure).map_or(usize::MAX, |bytes| bytes.len())
            + usize::from(kept > 0);
        if size.saturating_add(add) > cap {
            break;
        }
        size += add;
        kept += 1;
    }
    closures.truncate(kept);
    summary.gaps.closures = closures;
    while json_len(summary) > cap && summary.suites.pop().is_some() {}
    // What is left can only overflow on pathological ledger contents —
    // very long paths, or strings read from a damaged line. Shorten the
    // paths, and the warning to its start, which names the `.git` and the
    // cause; then drop what the ledger alone supplied.
    if json_len(summary) > cap {
        summary.metrics_dir = tail(&summary.metrics_dir, KEPT_PATH_CHARS);
        summary.repo = tail(&summary.repo, KEPT_PATH_CHARS);
        summary.warning = summary
            .warning
            .as_deref()
            .map(|warning| head(warning, KEPT_PATH_CHARS));
    }
    if json_len(summary) > cap {
        summary.instrument_errors.clear();
        summary.first = None;
        summary.last = None;
    }
}

/// How much of a path a capped summary keeps: its end, which names it.
const KEPT_PATH_CHARS: usize = 256;

/// The last `keep` characters of `text`, marked `…` when anything was cut.
fn tail(text: &str, keep: usize) -> String {
    match text.char_indices().rev().nth(keep) {
        Some((at, cut)) => format!("…{}", &text[at + cut.len_utf8()..]),
        None => text.to_string(),
    }
}

/// The first `keep` characters of `text`, with `…` marking a cut.
fn head(text: &str, keep: usize) -> String {
    match text.char_indices().nth(keep) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_string(),
    }
}

/// The summary for a registry's tree, as `panoptest metrics` and
/// `get_metrics` report it: locate the directory (the environment is read
/// here), read it, and summarize this repository's entries.
pub fn summary_for(
    registry: &crate::config::Registry,
    since: Option<OffsetDateTime>,
) -> Result<Summary, String> {
    let context = provenance::capture(&registry.root, registry.root_source);
    let env_dir = env_text(ENV_DIR, std::env::var_os(ENV_DIR))?;
    let dir = locate_dir(&registry.metrics, env_dir.as_deref(), &context)?;
    let ledger = read_dir(&dir).map_err(|e| format!("cannot read `{}`: {e}", dir.display()))?;
    let mut summary = summarize(&ledger, &dir, &owner_for(&dir, &context), since);
    summary.warning = fallback_warning(&registry.metrics, env_dir.as_deref(), &context);
    Ok(summary)
}

/// The compact text `panoptest metrics` prints.
pub fn render_compact(summary: &Summary) -> String {
    let mut out = String::new();
    out.push_str(&format!("metrics  {}\n", summary.metrics_dir));
    if summary.runs.total == 0 {
        out.push_str("no runs recorded");
        if let Some(since) = &summary.since {
            out.push_str(&format!(" since {since}"));
        }
        out.push('\n');
    } else {
        render_runs(summary, &mut out);
    }
    // Said even with no runs counted: they can be why there are none.
    if summary.other_repos > 0 {
        out.push_str(&format!(
            "others   {} entries from other repository paths not counted (a shared dir)\n",
            summary.other_repos
        ));
    }
    if summary.skipped_lines > 0 || summary.damaged_segments > 0 {
        out.push_str(&format!(
            "skipped  {} unreadable lines, {} damaged segments\n",
            summary.skipped_lines, summary.damaged_segments
        ));
    }
    out
}

/// The window, run counts and gaps of a summary that counted runs.
fn render_runs(summary: &Summary, out: &mut String) {
    // No window when no counted run's finish was a time.
    if let Some(first) = &summary.first {
        let last = summary.last.as_deref().unwrap_or(first);
        out.push_str(&format!("window   {first} .. {last}\n"));
    }
    let runs = &summary.runs;
    out.push_str(&format!(
        "runs     {}: {} met, {} violated, {} instrument_error",
        runs.total, runs.met, runs.violated, runs.instrument_error
    ));
    if runs.other > 0 {
        out.push_str(&format!(", {} not known to this build", runs.other));
    }
    out.push('\n');
    if !summary.instrument_errors.is_empty() {
        let reasons: Vec<String> = summary
            .instrument_errors
            .iter()
            .map(|(reason, n)| format!("{reason} {n}"))
            .collect();
        out.push_str(&format!("errors   {}\n", reasons.join(", ")));
    }
    let gaps = &summary.gaps;
    out.push_str(&format!(
        "gaps     {} sweeps; {} found, {} closed by a change ({} in any scope), {} not closed\n",
        gaps.sweeps, gaps.found, gaps.closed, gaps.closed_any_scope, gaps.not_closed
    ));
    out.push_str(&format!(
        "         also caught: {} by another scope, {} elsewhere after a change, {} on an \
         unchanged tree, {} unverified\n",
        gaps.caught_other_scope, gaps.caught_elsewhere, gaps.caught_unchanged, gaps.unverified
    ));
    if let Some(secs) = gaps.median_secs_to_close {
        out.push_str(&format!(
            "         median time to close: {}\n",
            crate::report::format_duration(secs as f64)
        ));
    }
    for closure in gaps.closures.iter().take(10) {
        let heads = match (&closure.opened_head, &closure.closed_head) {
            (Some(from), Some(to)) => format!("  {}..{}", short_head(from), short_head(to)),
            _ => String::new(),
        };
        out.push_str(&format!(
            "  {} {} {}{heads}\n",
            closure.closed,
            serde_name(closure.kind),
            closure.gap
        ));
    }
    if gaps.closures_total > 10 {
        out.push_str(&format!(
            "  … {} more (--json lists the latest {LISTED_CLOSURES})\n",
            gaps.closures_total - 10
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::config::Expect;
    use crate::provenance::{GitContext, RootSource};
    use crate::runner::RawResult;
    use crate::test_support::git as fixture_git;
    use crate::test_support::scratch::Scratch;
    use crate::verdict::{MutantCounts, decide};

    const REPO: &str = "/w/.git";

    fn at(minute: u32) -> String {
        format!("2026-11-01T00:{minute:02}:00Z")
    }

    fn git_context(worktree: &str, common: &str) -> RunContext {
        RunContext {
            config_root: worktree.to_string(),
            root_source: RootSource::Cwd,
            git: Some(GitContext {
                head: "h".to_string(),
                branch: Some("main".to_string()),
                dirty: false,
                worktree_root: worktree.to_string(),
                common_dir: common.to_string(),
            }),
        }
    }

    /// A violated mutants entry at `minute`, by `suite`, on tree `tree-a`,
    /// observing nothing until a test fills it.
    fn sweep(minute: u32, suite: &str) -> Entry {
        Entry {
            v: ENTRY_VERSION,
            repo: REPO.to_string(),
            run_id: format!("{suite}@{minute}"),
            parent_run_id: None,
            suite: suite.to_string(),
            parser: "mutants".to_string(),
            started: at(minute),
            finished: at(minute),
            verdict: "violated".to_string(),
            reason: None,
            git: Some(EntryGit {
                head: format!("head{minute}"),
                branch: Some("main".to_string()),
                dirty: false,
            }),
            mutants: Some(Sweep {
                argv: vec!["cargo".to_string(), "mutants".to_string()],
                tree: Some("tree-a".to_string()),
                baseline_skipped: false,
                missed: BTreeMap::new(),
                caught: BTreeMap::new(),
                missed_at: BTreeMap::new(),
                caught_at: BTreeMap::new(),
            }),
        }
    }

    /// Occurrence `k` of every gap sits at `k:1`: the same place from one
    /// sweep to the next unless a test moves it.
    fn places(pairs: &[(&str, u64)]) -> BTreeMap<String, Vec<String>> {
        pairs
            .iter()
            .map(|(gap, n)| {
                (
                    gap.to_string(),
                    (1..=*n).map(|k| format!("{k}:1")).collect(),
                )
            })
            .collect()
    }

    /// The test repository reading a shared directory: only its own
    /// entries count.
    fn shared() -> Owner {
        Owner {
            repo: REPO.to_string(),
            exclusive: false,
        }
    }

    fn counts(pairs: &[(&str, u64)]) -> BTreeMap<String, u64> {
        pairs.iter().map(|(gap, n)| (gap.to_string(), *n)).collect()
    }

    /// `entry` with this tree and these observations.
    fn observe(
        mut entry: Entry,
        tree: Option<&str>,
        missed: &[(&str, u64)],
        caught: &[(&str, u64)],
    ) -> Entry {
        let sweep = entry.mutants.as_mut().unwrap();
        sweep.tree = tree.map(str::to_string);
        sweep.missed = counts(missed);
        sweep.caught = counts(caught);
        sweep.missed_at = places(missed);
        sweep.caught_at = places(caught);
        entry
    }

    fn ledger(entries: Vec<Entry>) -> Ledger {
        Ledger {
            entries,
            ..Ledger::default()
        }
    }

    // ---- gap names ----

    #[test]
    fn split_mutant_takes_the_leftmost_line_and_column() {
        assert_eq!(
            split_mutant("src/lib.rs:9:5: replace == with != in is_even"),
            Some(("src/lib.rs", "9:5", "replace == with != in is_even"))
        );
        // A description may itself hold `: ` and digit pairs.
        assert_eq!(
            split_mutant("src/a.rs:12:34: replace guard x: 1:2: y with true"),
            Some(("src/a.rs", "12:34", "replace guard x: 1:2: y with true"))
        );
    }

    #[test]
    fn split_mutant_refuses_every_other_shape() {
        for line in [
            "src/lib.rs:9: one group only",
            "src/lib.rs:9:5:no space",
            "src/lib.rs::5: empty line number",
            "src/lib.rs:9:: empty column",
            "src/lib.rs:9:5",
            "src/lib.rs:9:5:",
            "no colon at all",
            "",
        ] {
            assert_eq!(split_mutant(line), None, "{line}");
        }
    }

    #[test]
    fn gap_id_drops_position_and_prefixes_the_workspace() {
        let line = "src/lib.rs:9:5: replace == with != in is_even";
        assert_eq!(
            gap_id("", line),
            "src/lib.rs: replace == with != in is_even"
        );
        assert_eq!(
            gap_id("crates/x", line),
            "crates/x/src/lib.rs: replace == with != in is_even"
        );
        assert_eq!(gap_id("", r"src\lib.rs:1:2: d"), "src/lib.rs: d");
        assert_eq!(gap_id("p", "not a mutant line"), "not a mutant line");
    }

    #[test]
    fn locate_args_reads_dir_and_manifest_up_to_the_separator() {
        let argv = |args: &[&str]| -> Vec<String> { args.iter().map(|a| a.to_string()).collect() };
        assert_eq!(locate_args(&argv(&["cargo", "mutants"])), (None, None));
        assert_eq!(
            locate_args(&argv(&["cargo", "mutants", "-d", "a"])),
            (Some("a"), None)
        );
        assert_eq!(
            locate_args(&argv(&["cargo", "mutants", "--dir", "b"])),
            (Some("b"), None)
        );
        assert_eq!(
            locate_args(&argv(&["cargo", "mutants", "--dir=c"])),
            (Some("c"), None)
        );
        assert_eq!(
            locate_args(&argv(&[
                "cargo",
                "mutants",
                "--manifest-path",
                "m/Cargo.toml"
            ])),
            (None, Some("m/Cargo.toml"))
        );
        assert_eq!(
            locate_args(&argv(&["cargo", "mutants", "--manifest-path=n/Cargo.toml"])),
            (None, Some("n/Cargo.toml"))
        );
        assert_eq!(
            locate_args(&argv(&["cargo", "mutants", "--", "-d", "q"])),
            (None, None)
        );
    }

    #[test]
    fn relative_prefix_is_forward_slashed_and_refuses_the_outside() {
        let tree = Path::new("/w");
        assert_eq!(relative_prefix(Path::new("/w"), tree).as_deref(), Some(""));
        assert_eq!(
            relative_prefix(Path::new("/w/a/b"), tree).as_deref(),
            Some("a/b")
        );
        assert_eq!(relative_prefix(Path::new("/elsewhere"), tree), None);
    }

    fn write_crate(dir: &Path, name: &str) {
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(
            dir.join("Cargo.toml"),
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
        )
        .unwrap();
        std::fs::write(dir.join("src/lib.rs"), "").unwrap();
    }

    /// cargo-mutants names files relative to the cargo *workspace* root, so
    /// the prefix is that root, whatever directory the suite runs in.
    /// A deadline no test query comes near.
    fn far() -> Instant {
        Instant::now() + PREP_BUDGET
    }

    #[test]
    fn workspace_prefix_is_the_cargo_workspace_relative_to_the_tree() {
        let scratch = Scratch::outside_repo("metrics-ws-prefix");
        let tree = scratch.path();
        write_crate(&tree.join("solo"), "solo");
        std::fs::create_dir_all(tree.join("ws")).unwrap();
        std::fs::write(
            tree.join("ws/Cargo.toml"),
            "[workspace]\nmembers = [\"m\"]\nresolver = \"2\"\n",
        )
        .unwrap();
        write_crate(&tree.join("ws/m"), "m");
        let env = BTreeMap::new();
        let argv = |args: &[&str]| -> Vec<String> { args.iter().map(|a| a.to_string()).collect() };
        let plain = argv(&["cargo", "mutants"]);

        assert_eq!(
            workspace_prefix(&tree.join("solo"), &plain, &env, tree, far()).as_deref(),
            Some("solo")
        );
        assert_eq!(
            workspace_prefix(&tree.join("ws/m"), &plain, &env, tree, far()).as_deref(),
            Some("ws")
        );
        assert_eq!(
            workspace_prefix(
                tree,
                &argv(&["cargo", "mutants", "-d", "solo"]),
                &env,
                tree,
                far()
            )
            .as_deref(),
            Some("solo")
        );
        assert_eq!(
            workspace_prefix(
                tree,
                &argv(&["cargo", "mutants", "--manifest-path", "ws/m/Cargo.toml"]),
                &env,
                tree,
                far()
            )
            .as_deref(),
            Some("ws")
        );
        // A workspace outside the tree names nothing.
        assert_eq!(
            workspace_prefix(&tree.join("solo"), &plain, &env, &tree.join("ws"), far()),
            None
        );
        // No manifest anywhere above: cargo cannot say, so neither can we.
        std::fs::create_dir_all(tree.join("bare")).unwrap();
        assert_eq!(
            workspace_prefix(
                tree,
                &argv(&["cargo", "mutants", "-d", "bare/missing"]),
                &env,
                tree,
                far()
            ),
            None
        );
    }

    // ---- configuration ----

    /// A real, resolved directory to build contexts on. Made-up POSIX
    /// paths would break on Windows, where `/w` is not absolute and `/`
    /// resolves to a drive.
    fn resolved_base(scratch: &Scratch) -> PathBuf {
        provenance::resolve(scratch.path())
    }

    /// Metrics switched on in the registry, default location.
    fn on_default() -> MetricsConfig {
        MetricsConfig {
            enabled: Some(true),
            dir: None,
        }
    }

    fn text(path: &Path) -> String {
        path.display().to_string()
    }

    fn under(base: &Path, parts: &[&str]) -> PathBuf {
        parts
            .iter()
            .fold(base.to_path_buf(), |path, part| path.join(part))
    }

    /// Where a tree's metrics go: the switch, then the place, composed as
    /// the CLI composes them. The environment values are arguments, so the
    /// tests never touch the environment. Precedence, key by key:
    /// environment, then registry, then default.
    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Resolved {
        /// Switched off, by the registry or the environment.
        Off,
        Dir(PathBuf),
        /// A setting that cannot be honoured; nothing is recorded, and the
        /// message says why.
        Refused(String),
    }

    fn resolve_dir(
        config: &MetricsConfig,
        env_switch: Option<&str>,
        env_dir: Option<&str>,
        context: &RunContext,
    ) -> Resolved {
        match switched_on(config, env_switch) {
            Ok(true) => {}
            Ok(false) => return Resolved::Off,
            Err(why) => return Resolved::Refused(why),
        }
        match locate_dir(config, env_dir, context) {
            Ok(dir) => Resolved::Dir(dir),
            Err(why) => Resolved::Refused(why),
        }
    }

    #[test]
    fn resolve_dir_precedence_is_environment_then_registry_then_default() {
        let scratch = Scratch::outside_repo("metrics-resolve");
        let base = resolved_base(&scratch);
        let tree = base.join("w");
        let ctx = git_context(&text(&tree), &text(&tree.join(".git")));
        let none = MetricsConfig::default();
        let on = MetricsConfig {
            enabled: Some(true),
            dir: None,
        };
        let off = MetricsConfig {
            enabled: Some(false),
            dir: None,
        };
        let default = Resolved::Dir(under(&tree, &[".git", "panoptest", "metrics"]));
        assert_eq!(
            resolve_dir(&none, None, None, &ctx),
            Resolved::Off,
            "off by default"
        );
        assert_eq!(resolve_dir(&on, None, None, &ctx), default);
        assert_eq!(resolve_dir(&off, None, None, &ctx), Resolved::Off);
        assert_eq!(resolve_dir(&off, Some("on"), None, &ctx), default);
        assert_eq!(resolve_dir(&none, Some("on"), None, &ctx), default);
        assert_eq!(resolve_dir(&on, Some("off"), None, &ctx), Resolved::Off);
        let Resolved::Refused(why) = resolve_dir(&none, Some("yes"), None, &ctx) else {
            panic!("an unknown switch must be refused");
        };
        assert!(why.contains("neither `on` nor `off`"), "{why}");

        let elsewhere_dir = under(&base, &["elsewhere", "m"]);
        let elsewhere = MetricsConfig {
            enabled: Some(true),
            dir: Some(elsewhere_dir.clone()),
        };
        assert_eq!(
            resolve_dir(&elsewhere, None, None, &ctx),
            Resolved::Dir(elsewhere_dir)
        );
        let env_dir = under(&base, &["env", "m"]);
        assert_eq!(
            resolve_dir(&elsewhere, None, Some(&text(&env_dir)), &ctx),
            Resolved::Dir(env_dir)
        );
        let Resolved::Refused(why) = resolve_dir(&on, None, Some("rel/m"), &ctx) else {
            panic!("a relative env dir must be refused");
        };
        assert!(why.contains("relative"), "{why}");
    }

    /// The in-tree check judges where a dir lands, `..` and links included:
    /// one that starts under `.panoptest/` but climbs into the tree is
    /// refused, one that climbs out of the worktree is not, and one that
    /// comes back in through a link is judged where the link leads.
    #[test]
    fn a_dir_is_judged_where_it_lands_not_by_its_spelling() {
        let scratch = Scratch::outside_repo("metrics-dot-dot");
        let base = resolved_base(&scratch);
        let tree = base.join("w");
        std::fs::create_dir_all(tree.join(".panoptest")).unwrap();
        let ctx = git_context(&text(&tree), &text(&tree.join(".git")));
        let dir = |d: &str| MetricsConfig {
            enabled: Some(true),
            dir: Some(PathBuf::from(d)),
        };
        let Resolved::Refused(why) =
            resolve_dir(&dir(".panoptest/new/../../src/m"), None, None, &ctx)
        else {
            panic!("a dir that climbs from `.panoptest/` into the tree must be refused");
        };
        assert!(why.contains("outside `.panoptest/`"), "{why}");
        assert_eq!(
            resolve_dir(&dir("../elsewhere/m"), None, None, &ctx),
            Resolved::Dir(under(&base, &["elsewhere", "m"]))
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&tree, base.join("into-tree")).unwrap();
            let through = text(&under(&base, &["missing", "..", "into-tree", "m"]));
            let Resolved::Refused(why) = resolve_dir(&on_default(), None, Some(&through), &ctx)
            else {
                panic!("a dir that reaches the tree through a link must be refused");
            };
            assert!(why.contains("outside `.panoptest/`"), "{why}");
        }
    }

    /// The fallback is announced only on the default location, only when
    /// git gave no answer, and only with a `.git` (a directory, or a
    /// linked worktree's file) at or above the root.
    #[test]
    fn fallback_warning_needs_a_dot_git_and_no_answer_from_git() {
        let scratch = Scratch::outside_repo("metrics-fallback-warning");
        let base = resolved_base(&scratch);
        let tree = base.join("w");
        let nested = tree.join("sub");
        std::fs::create_dir_all(&nested).unwrap();
        let silent = RunContext {
            config_root: text(&nested),
            root_source: RootSource::Cwd,
            git: None,
        };
        // Whatever lies above the system temp dir is not this test's to
        // judge; nothing inside the scratch may be found.
        let above = dot_git_at_or_above(base.parent().unwrap());
        assert_eq!(dot_git_at_or_above(&nested), above);
        assert_eq!(
            fallback_warning(&on_default(), None, &silent).is_some(),
            above.is_some(),
            "no .git in the scratch: silent, unless one lies above it"
        );

        std::fs::create_dir(tree.join(".git")).unwrap();
        let warning = fallback_warning(&on_default(), None, &silent)
            .expect("a .git above a tree git said nothing about");
        assert!(warning.contains(&text(&tree.join(".git"))), "{warning}");
        let fallback = under(&nested, &[".panoptest", "metrics"]);
        assert!(warning.contains(&text(&fallback)), "{warning}");

        // git answered: the default is the shared directory.
        let answered = git_context(&text(&tree), &text(&tree.join(".git")));
        assert_eq!(fallback_warning(&on_default(), None, &answered), None);
        // A location someone chose is not a fallback.
        let chosen = MetricsConfig {
            enabled: Some(true),
            dir: Some(PathBuf::from("m")),
        };
        assert_eq!(fallback_warning(&chosen, None, &silent), None);
        assert_eq!(fallback_warning(&on_default(), Some("/m"), &silent), None);

        std::fs::remove_dir(tree.join(".git")).unwrap();
        std::fs::write(tree.join(".git"), "gitdir: /elsewhere\n").unwrap();
        assert!(fallback_warning(&on_default(), None, &silent).is_some());

        // A linked `.panoptest`: the warning names where metrics are written,
        // the directory `locate_dir` returns, not the link's spelling.
        #[cfg(unix)]
        {
            let store = base.join("store");
            std::fs::create_dir(&store).unwrap();
            std::os::unix::fs::symlink(&store, nested.join(".panoptest")).unwrap();
            let located = locate_dir(&on_default(), None, &silent).unwrap();
            assert_eq!(located, store.join("metrics"));
            let warning = fallback_warning(&on_default(), None, &silent).unwrap();
            assert!(
                warning.contains(&format!("`{}`", text(&located))),
                "{warning}"
            );
        }
    }

    #[test]
    fn an_in_tree_dir_must_live_under_the_run_store() {
        let scratch = Scratch::outside_repo("metrics-in-tree");
        let base = resolved_base(&scratch);
        let tree = base.join("w");
        let ctx = git_context(&text(&tree), &text(&tree.join(".git")));
        let dir = |d: &str| MetricsConfig {
            enabled: Some(true),
            dir: Some(PathBuf::from(d)),
        };
        let Resolved::Refused(why) = resolve_dir(&dir("m"), None, None, &ctx) else {
            panic!("an in-tree dir outside .panoptest/ must be refused");
        };
        assert!(why.contains("outside `.panoptest/`"), "{why}");
        assert_eq!(
            resolve_dir(&dir(".panoptest/metrics"), None, None, &ctx),
            Resolved::Dir(under(&tree, &[".panoptest", "metrics"]))
        );
        // A linked worktree: the shared git dir lies outside it.
        let linked = git_context(&text(&base.join("w2")), &text(&tree.join(".git")));
        assert_eq!(
            resolve_dir(&on_default(), None, None, &linked),
            Resolved::Dir(under(&tree, &[".git", "panoptest", "metrics"]))
        );
        // Outside git there is no tree to protect, and the store is home.
        let bare = RunContext {
            config_root: text(&tree),
            root_source: RootSource::Cwd,
            git: None,
        };
        assert_eq!(
            resolve_dir(&on_default(), None, None, &bare),
            Resolved::Dir(under(&tree, &[".panoptest", "metrics"]))
        );
        assert_eq!(
            resolve_dir(&dir("m"), None, None, &bare),
            Resolved::Dir(tree.join("m"))
        );
        assert_eq!(repo_key(&bare), text(&tree));
        assert_eq!(repo_key(&ctx), text(&tree.join(".git")));
    }

    // ---- entries ----

    #[test]
    fn observations_count_only_for_complete_sweeps() {
        assert!(observations_count(VerdictKind::Met, None));
        assert!(observations_count(VerdictKind::Violated, None));
        assert!(observations_count(
            VerdictKind::InstrumentError,
            Some(Reason::MutantTimeout)
        ));
        assert!(!observations_count(
            VerdictKind::InstrumentError,
            Some(Reason::ZeroMutants)
        ));
        assert!(!observations_count(VerdictKind::InstrumentError, None));
    }

    #[test]
    fn baseline_skip_is_read_before_the_separator() {
        let argv = |args: &[&str]| -> Vec<String> { args.iter().map(|a| a.to_string()).collect() };
        assert!(baseline_skipped(&argv(&[
            "cargo",
            "mutants",
            "--baseline=skip"
        ])));
        assert!(baseline_skipped(&argv(&[
            "cargo",
            "mutants",
            "--baseline",
            "skip"
        ])));
        assert!(!baseline_skipped(&argv(&[
            "cargo",
            "mutants",
            "--baseline",
            "run"
        ])));
        assert!(!baseline_skipped(&argv(&[
            "cargo",
            "mutants",
            "--",
            "--baseline=skip"
        ])));
    }

    #[test]
    fn env_text_refuses_what_it_cannot_read() {
        assert_eq!(env_text("V", None), Ok(None));
        assert_eq!(env_text("V", Some("x".into())), Ok(Some("x".to_string())));
        #[cfg(unix)]
        let garbled = {
            use std::os::unix::ffi::OsStringExt;
            std::ffi::OsString::from_vec(vec![0xff])
        };
        #[cfg(windows)]
        let garbled = {
            use std::os::windows::ffi::OsStringExt;
            std::ffi::OsString::from_wide(&[0xd800])
        };
        assert_eq!(
            env_text("V", Some(garbled)),
            Err("V is not valid UTF-8".to_string())
        );
    }

    fn mutants_outcome(caught: &[&str], missed: &[&str]) -> ParseOutcome {
        ParseOutcome::Mutants {
            counts: MutantCounts {
                generated: (caught.len() + missed.len()) as u64,
                caught: caught.len() as u64,
                missed: missed.len() as u64,
                unviable: 0,
                timeout: 0,
            },
            caught: caught.iter().map(|s| s.to_string()).collect(),
            missed: missed.iter().map(|s| s.to_string()).collect(),
            timed_out: Vec::new(),
        }
    }

    fn finished_record(outcome: &ParseOutcome, exit: i32) -> RunRecord {
        let raw = RawResult {
            tool_exit: Some(exit),
            timed_out: false,
            budget_exceeded: false,
            duration_secs: 1.0,
        };
        RunRecord {
            schema: 1,
            run_id: "r1".to_string(),
            parent_run_id: Some("g1".to_string()),
            target: RunTarget::Suite {
                name: "mutants-file".to_string(),
                argv: vec!["cargo".to_string(), "mutants".to_string()],
                cwd: ".".to_string(),
                env_names: Vec::new(),
            },
            context: Some(git_context("/w", REPO)),
            started: at(1),
            finished: Some(at(2)),
            duration_secs: Some(60.0),
            tool_exit: Some(exit),
            verdict: Some(decide(Expect::AllCaught, outcome, &raw)),
        }
    }

    #[test]
    fn entry_for_names_gaps_and_keeps_only_caught_gaps_ever_missed() {
        let outcome = mutants_outcome(
            &[
                "src/a.rs:1:1: caught once missed",
                "src/a.rs:2:1: never missed",
            ],
            &["src/a.rs:3:1: missed now", "src/a.rs:4:1: missed now"],
        );
        let record = finished_record(&outcome, 2);
        let prep = SweepPrep {
            prefix: Some("crate".to_string()),
            tree: Some("t".to_string()),
        };
        let ever = BTreeSet::from(["crate/src/a.rs: caught once missed".to_string()]);
        let entry = entry_for(&record, "mutants", &outcome, Some(&prep), &ever).unwrap();
        assert_eq!(entry.repo, REPO);
        assert_eq!(entry.run_id, "r1");
        assert_eq!(entry.parent_run_id.as_deref(), Some("g1"));
        assert_eq!(entry.suite, "mutants-file");
        assert_eq!(entry.parser, "mutants");
        assert_eq!(entry.started, at(1));
        assert_eq!(entry.finished, at(2));
        assert_eq!(entry.verdict, "violated");
        assert_eq!(entry.reason, None);
        assert_eq!(entry.git.as_ref().unwrap().head, "h");
        let sweep = entry.mutants.unwrap();
        assert_eq!(sweep.tree.as_deref(), Some("t"));
        assert!(!sweep.baseline_skipped);
        assert_eq!(sweep.missed, counts(&[("crate/src/a.rs: missed now", 2)]));
        assert_eq!(
            sweep.caught,
            counts(&[("crate/src/a.rs: caught once missed", 1)])
        );
        let at = |gap: &str, places: &[&str]| {
            (
                gap.to_string(),
                places.iter().map(|p| p.to_string()).collect::<Vec<_>>(),
            )
        };
        assert_eq!(
            sweep.missed_at,
            BTreeMap::from([at("crate/src/a.rs: missed now", &["3:1", "4:1"])])
        );
        assert_eq!(
            sweep.caught_at,
            BTreeMap::from([at("crate/src/a.rs: caught once missed", &["1:1"])])
        );
    }

    #[test]
    fn entry_for_records_no_observations_it_cannot_trust() {
        let outcome = mutants_outcome(&[], &["src/a.rs:3:1: m"]);
        let record = finished_record(&outcome, 2);
        let named = SweepPrep {
            prefix: Some(String::new()),
            tree: None,
        };
        let unnamed = SweepPrep::default();
        let ever = BTreeSet::new();
        // Gaps cannot be named, or no sweep was prepared: the run still
        // counts, its observations do not.
        let entry = entry_for(&record, "mutants", &outcome, Some(&unnamed), &ever).unwrap();
        assert_eq!(entry.mutants, None);
        assert_eq!(
            entry_for(&record, "mutants", &outcome, None, &ever)
                .unwrap()
                .mutants,
            None
        );
        // A sweep that generated nothing is an instrument error: no
        // observations, and its reason is kept.
        let zero = mutants_outcome(&[], &[]);
        let entry = entry_for(
            &finished_record(&zero, 0),
            "mutants",
            &zero,
            Some(&named),
            &ever,
        )
        .unwrap();
        assert_eq!(entry.verdict, "instrument_error");
        assert_eq!(entry.reason.as_deref(), Some("zero_mutants"));
        assert_eq!(entry.mutants, None);
        // Not finished, or a gate: no entry at all.
        let mut running = record.clone();
        running.verdict = None;
        assert_eq!(
            entry_for(&running, "mutants", &outcome, Some(&named), &ever),
            None
        );
        let mut unstamped = record.clone();
        unstamped.finished = None;
        assert_eq!(
            entry_for(&unstamped, "mutants", &outcome, Some(&named), &ever),
            None
        );
        let mut gate = record.clone();
        gate.target = RunTarget::Gate {
            name: "g".to_string(),
            members: Vec::new(),
        };
        assert_eq!(
            entry_for(&gate, "mutants", &outcome, Some(&named), &ever),
            None
        );
    }

    #[test]
    fn entries_round_trip_and_omit_their_defaults() {
        let entry = observe(sweep(1, "s"), None, &[("g", 1)], &[]);
        let json = serde_json::to_string(&entry).unwrap();
        assert!(!json.contains("baseline_skipped"), "{json}");
        assert!(!json.contains("parent_run_id"), "{json}");
        assert!(!json.contains("\"tree\""), "{json}");
        assert_eq!(serde_json::from_str::<Entry>(&json).unwrap(), entry);
        let mut skipped = entry;
        skipped.mutants.as_mut().unwrap().baseline_skipped = true;
        let json = serde_json::to_string(&skipped).unwrap();
        assert!(json.contains("\"baseline_skipped\":true"), "{json}");
        assert_eq!(serde_json::from_str::<Entry>(&json).unwrap(), skipped);
    }

    // ---- replay ----

    #[test]
    fn a_gap_opens_once_however_often_it_is_missed() {
        let mut gaps = Gaps::default();
        let applied = gaps.apply(&observe(sweep(1, "s"), Some("a"), &[("x", 1)], &[]));
        assert_eq!(applied.opened, [("x".to_string(), 1)]);
        assert_eq!(gaps.open_count("x"), 1);
        let applied = gaps.apply(&observe(sweep(2, "s"), Some("a"), &[("x", 1)], &[]));
        assert_eq!(applied, Applied::default());
        assert_eq!(gaps.open_count("x"), 1);
    }

    #[test]
    fn the_same_scope_catching_on_changed_content_is_a_closure() {
        let mut gaps = Gaps::default();
        gaps.apply(&observe(sweep(1, "s"), Some("a"), &[("x", 1)], &[]));
        let applied = gaps.apply(&observe(sweep(3, "s"), Some("b"), &[], &[("x", 1)]));
        assert_eq!(applied.opened, []);
        let [closure] = &applied.closures[..] else {
            panic!("one closure expected: {:?}", applied.closures);
        };
        assert_eq!(closure.gap, "x");
        assert_eq!(closure.kind, ClosureKind::Closed);
        assert_eq!(closure.count, 1);
        assert_eq!(closure.tree_changed, Some(true));
        assert_eq!(closure.opened, at(1));
        assert_eq!(closure.closed, at(3));
        assert_eq!(closure.secs_to_close, Some(120));
        assert_eq!(closure.opened_head.as_deref(), Some("head1"));
        assert_eq!(closure.closed_head.as_deref(), Some("head3"));
        assert_eq!(closure.closed_branch.as_deref(), Some("main"));
        assert_eq!(closure.suite, "s");
        assert_eq!(closure.run_id, "s@3");
        assert!(!closure.repeat);
        assert_eq!(gaps.open_count("x"), 0);
    }

    fn kind_after(miss: Entry, catch: Entry) -> (ClosureKind, Option<bool>) {
        let mut gaps = Gaps::default();
        gaps.apply(&miss);
        let applied = gaps.apply(&catch);
        let [closure] = &applied.closures[..] else {
            panic!("one closure expected: {:?}", applied.closures);
        };
        (closure.kind, closure.tree_changed)
    }

    #[test]
    fn every_other_catch_has_its_own_kind() {
        let miss =
            |suite: &str, tree: Option<&str>| observe(sweep(1, suite), tree, &[("x", 1)], &[]);
        let catch =
            |suite: &str, tree: Option<&str>| observe(sweep(2, suite), tree, &[], &[("x", 1)]);
        assert_eq!(
            kind_after(miss("s", Some("a")), catch("s", Some("a"))),
            (ClosureKind::CaughtUnchanged, Some(false))
        );
        assert_eq!(
            kind_after(miss("s", None), catch("s", Some("a"))),
            (ClosureKind::Unverified, None)
        );
        assert_eq!(
            kind_after(miss("s", Some("a")), catch("s", None)),
            (ClosureKind::Unverified, None)
        );
        assert_eq!(
            kind_after(miss("s", Some("a")), catch("t", Some("b"))),
            (ClosureKind::CaughtOtherScope, Some(true))
        );
        assert_eq!(
            kind_after(miss("s", Some("a")), catch("t", Some("a"))),
            (ClosureKind::CaughtOtherScope, Some(false))
        );
        // Same suite name, different argv: a different scope.
        let mut wider = catch("s", Some("b"));
        wider
            .mutants
            .as_mut()
            .unwrap()
            .argv
            .push("--test-workspace=true".to_string());
        assert_eq!(
            kind_after(miss("s", Some("a")), wider),
            (ClosureKind::CaughtOtherScope, Some(true))
        );
    }

    #[test]
    fn a_partial_catch_closes_only_what_it_caught() {
        let mut gaps = Gaps::default();
        gaps.apply(&observe(sweep(1, "s"), Some("a"), &[("x", 2)], &[]));
        assert_eq!(gaps.open_count("x"), 2);
        // A diff touched one of two identical operators and caught it.
        let applied = gaps.apply(&observe(sweep(2, "s"), Some("b"), &[], &[("x", 1)]));
        assert_eq!(applied.closures.len(), 1);
        assert_eq!(applied.closures[0].count, 1);
        assert_eq!(gaps.open_count("x"), 1);
        // One caught and one still missed: nothing changes.
        let applied = gaps.apply(&observe(sweep(3, "s"), Some("c"), &[("x", 1)], &[("x", 1)]));
        assert_eq!(applied, Applied::default());
        assert_eq!(gaps.open_count("x"), 1);
    }

    #[test]
    fn a_sweep_that_never_generated_a_gap_leaves_it_open() {
        let mut gaps = Gaps::default();
        gaps.apply(&observe(sweep(1, "s"), Some("a"), &[("x", 1)], &[]));
        let applied = gaps.apply(&observe(sweep(2, "s"), Some("b"), &[("y", 1)], &[("z", 1)]));
        assert_eq!(applied.opened, [("y".to_string(), 1)]);
        assert_eq!(applied.closures, []);
        assert_eq!(gaps.open_count("x"), 1);
        // A run with no observations at all changes nothing.
        let mut bare = sweep(3, "s");
        bare.mutants = None;
        assert_eq!(gaps.apply(&bare), Applied::default());
        assert_eq!(gaps.open_count("x"), 1);
    }

    #[test]
    fn a_baseline_skipped_sweep_opens_but_never_closes() {
        let mut gaps = Gaps::default();
        gaps.apply(&observe(sweep(1, "s"), Some("a"), &[("x", 1)], &[]));
        let mut skipped = observe(sweep(2, "s"), Some("b"), &[("y", 1)], &[("x", 1)]);
        skipped.mutants.as_mut().unwrap().baseline_skipped = true;
        let applied = gaps.apply(&skipped);
        assert_eq!(applied.opened, [("y".to_string(), 1)]);
        assert_eq!(applied.closures, []);
        assert_eq!(gaps.open_count("x"), 1);
    }

    #[test]
    fn the_last_miss_sets_the_scope_and_tree_a_catch_is_judged_by() {
        let mut gaps = Gaps::default();
        gaps.apply(&observe(sweep(1, "s"), Some("a"), &[("x", 1)], &[]));
        gaps.apply(&observe(sweep(2, "t"), Some("b"), &[("x", 1)], &[]));
        let applied = gaps.apply(&observe(sweep(3, "t"), Some("b"), &[], &[("x", 1)]));
        assert_eq!(applied.closures[0].kind, ClosureKind::CaughtUnchanged);
        // ... but the gap's opening is when it was first missed.
        assert_eq!(applied.closures[0].opened, at(1));
    }

    /// Sweeps overlap: one that started later can finish earlier. Time to
    /// close runs from the start of the sweep that found the gap, so it is
    /// never negative.
    #[test]
    fn time_to_close_runs_from_the_finding_sweep_start() {
        let mut gaps = Gaps::default();
        let mut long = observe(sweep(1, "s"), Some("a"), &[("x", 1)], &[]);
        long.finished = at(10);
        gaps.apply(&long);
        let mut quick = observe(sweep(2, "s"), Some("b"), &[], &[("x", 1)]);
        quick.finished = at(5);
        let applied = gaps.apply(&quick);
        assert_eq!(applied.closures[0].secs_to_close, Some(240));
        assert_eq!(applied.closures[0].opened, at(10));
    }

    /// The everyday loop: a diff-scoped sweep misses, a test is written,
    /// the same diff is swept again and catches the same mutant in the same
    /// place — a strict closure.
    #[test]
    fn re_sweeping_the_same_diff_closes_at_the_same_place() {
        let diff_sweep =
            |minute: u32, tree: &str, missed: &[(&str, u64)], caught: &[(&str, u64)]| {
                let mut entry = observe(sweep(minute, "s"), Some(tree), missed, caught);
                entry.mutants.as_mut().unwrap().argv = vec![
                    "cargo".into(),
                    "mutants".into(),
                    "--in-diff".into(),
                    "d.diff".into(),
                ];
                entry
            };
        let entries = vec![
            diff_sweep(1, "a", &[("x", 1)], &[]),
            diff_sweep(2, "b", &[], &[("x", 1)]),
        ];
        let summary = summarize(&ledger(entries), Path::new("/m"), &shared(), None);
        assert_eq!(summary.gaps.closures[0].kind, ClosureKind::Closed);
        assert_eq!(summary.gaps.closed, 1);
        assert_eq!(summary.gaps.closed_any_scope, 1);
    }

    /// The same name caught somewhere else — another occurrence, or code
    /// that moved — is no strict closure, though it counts in any-scope.
    #[test]
    fn a_catch_somewhere_else_counts_only_in_any_scope() {
        let mut gaps = Gaps::default();
        gaps.apply(&observe(sweep(1, "s"), Some("a"), &[("x", 1)], &[]));
        let mut moved = observe(sweep(2, "s"), Some("b"), &[], &[("x", 1)]);
        moved.mutants.as_mut().unwrap().caught_at =
            BTreeMap::from([("x".to_string(), vec!["7:3".to_string()])]);
        let applied = gaps.apply(&moved);
        assert_eq!(applied.closures[0].kind, ClosureKind::CaughtElsewhere);
        assert_eq!(applied.closures[0].tree_changed, Some(true));
        let entries = vec![observe(sweep(1, "s"), Some("a"), &[("x", 1)], &[]), moved];
        let summary = summarize(&ledger(entries), Path::new("/m"), &shared(), None);
        assert_eq!(
            (
                summary.gaps.closed,
                summary.gaps.closed_any_scope,
                summary.gaps.caught_elsewhere
            ),
            (0, 1, 1)
        );
        assert_eq!(summary.gaps.not_closed, 0);
    }

    fn placed(places: &[(&str, &[&str])]) -> BTreeMap<String, Vec<String>> {
        places
            .iter()
            .map(|(gap, at)| (gap.to_string(), at.iter().map(|p| p.to_string()).collect()))
            .collect()
    }

    fn kinds_and_counts(applied: &Applied) -> Vec<(ClosureKind, u64)> {
        applied.closures.iter().map(|c| (c.kind, c.count)).collect()
    }

    /// A deleted mutant's same-named sibling can slide into its line:col.
    /// The sweep that missed it generated two occurrences; one is gone, so
    /// the catch is no strict closure — and with both still there, it is.
    #[test]
    fn a_vanished_occurrence_keeps_a_catch_out_of_strict() {
        let miss = || {
            let mut entry = observe(sweep(1, "s"), Some("a"), &[("x", 1)], &[("x", 1)]);
            let sweep = entry.mutants.as_mut().unwrap();
            sweep.missed_at = placed(&[("x", &["10:5"])]);
            sweep.caught_at = placed(&[("x", &["11:5"])]);
            entry
        };
        let catch = |caught: u64, places: &[&str]| {
            let mut entry = observe(sweep(2, "s"), Some("b"), &[], &[("x", caught)]);
            entry.mutants.as_mut().unwrap().caught_at = placed(&[("x", places)]);
            entry
        };
        let mut gaps = Gaps::default();
        gaps.apply(&miss());
        let slid = gaps.apply(&catch(1, &["10:5"]));
        assert_eq!(kinds_and_counts(&slid), [(ClosureKind::CaughtElsewhere, 1)]);
        let mut gaps = Gaps::default();
        gaps.apply(&miss());
        let kept = gaps.apply(&catch(2, &["10:5", "11:5"]));
        assert_eq!(kinds_and_counts(&kept), [(ClosureKind::Closed, 1)]);
    }

    /// Only the occurrences caught where they were missed are strict; the
    /// rest of the same catch is reported as caught elsewhere.
    #[test]
    fn a_strict_closure_counts_only_what_it_caught_in_place() {
        let mut gaps = Gaps::default();
        let mut miss = observe(sweep(1, "s"), Some("a"), &[("x", 2)], &[]);
        miss.mutants.as_mut().unwrap().missed_at = placed(&[("x", &["1:1", "2:1"])]);
        gaps.apply(&miss);
        let mut catch = observe(sweep(2, "s"), Some("b"), &[], &[("x", 2)]);
        catch.mutants.as_mut().unwrap().caught_at = placed(&[("x", &["1:1", "7:1"])]);
        let applied = gaps.apply(&catch);
        assert_eq!(
            kinds_and_counts(&applied),
            [(ClosureKind::Closed, 1), (ClosureKind::CaughtElsewhere, 1)]
        );
    }

    /// A partial close spends the places it caught. Discriminates against
    /// keeping every last-miss place: a later catch at a place already
    /// spent would count as strict for the occurrence still open, which may
    /// have moved.
    #[test]
    fn a_partial_close_spends_the_places_it_caught() {
        let mut gaps = Gaps::default();
        let mut miss = observe(sweep(1, "s"), Some("a"), &[("x", 2)], &[]);
        miss.mutants.as_mut().unwrap().missed_at = placed(&[("x", &["1:1", "2:1"])]);
        gaps.apply(&miss);
        let mut first = observe(sweep(2, "s"), Some("b"), &[], &[("x", 1)]);
        first.mutants.as_mut().unwrap().caught_at = placed(&[("x", &["1:1"])]);
        let applied = gaps.apply(&first);
        assert_eq!(
            kinds_and_counts(&applied),
            [(ClosureKind::CaughtElsewhere, 1)]
        );
        assert_eq!(gaps.open_count("x"), 1);
        let mut second = observe(sweep(3, "s"), Some("c"), &[], &[("x", 2)]);
        second.mutants.as_mut().unwrap().caught_at = placed(&[("x", &["1:1", "3:1"])]);
        let applied = gaps.apply(&second);
        assert_eq!(
            kinds_and_counts(&applied),
            [(ClosureKind::CaughtElsewhere, 1)]
        );
    }

    /// The place a catch is judged against is the *last* miss's.
    #[test]
    fn the_last_miss_sets_the_place() {
        let missed_at = |minute: u32, tree: &str, place: &str| {
            let mut entry = observe(sweep(minute, "s"), Some(tree), &[("x", 1)], &[]);
            entry.mutants.as_mut().unwrap().missed_at = placed(&[("x", &[place])]);
            entry
        };
        let mut gaps = Gaps::default();
        gaps.apply(&missed_at(1, "a", "5:1"));
        gaps.apply(&missed_at(2, "b", "9:1"));
        let mut catch = observe(sweep(3, "s"), Some("c"), &[], &[("x", 1)]);
        catch.mutants.as_mut().unwrap().caught_at = placed(&[("x", &["5:1"])]);
        let applied = gaps.apply(&catch);
        assert_eq!(
            kinds_and_counts(&applied),
            [(ClosureKind::CaughtElsewhere, 1)]
        );
    }

    /// Without positions on either side the place cannot be checked: the
    /// catch is unverified, never assumed strict.
    #[test]
    fn a_catch_without_positions_is_unverified() {
        for strip_miss in [true, false] {
            let mut miss = observe(sweep(1, "s"), Some("a"), &[("x", 1)], &[]);
            let mut catch = observe(sweep(2, "s"), Some("b"), &[], &[("x", 1)]);
            match strip_miss {
                true => miss.mutants.as_mut().unwrap().missed_at.clear(),
                false => catch.mutants.as_mut().unwrap().caught_at.clear(),
            }
            let mut gaps = Gaps::default();
            gaps.apply(&miss);
            let applied = gaps.apply(&catch);
            assert_eq!(
                applied.closures[0].kind,
                ClosureKind::Unverified,
                "{strip_miss}"
            );
        }
    }

    /// A catch that leaves occurrences open does not move the gap's scope:
    /// only a miss does.
    #[test]
    fn a_partial_catch_keeps_the_scope_of_the_last_miss() {
        let mut gaps = Gaps::default();
        gaps.apply(&observe(sweep(1, "s"), Some("a"), &[("x", 2)], &[]));
        let applied = gaps.apply(&observe(sweep(2, "t"), Some("b"), &[], &[("x", 1)]));
        assert_eq!(applied.closures[0].kind, ClosureKind::CaughtOtherScope);
        let applied = gaps.apply(&observe(sweep(3, "t"), Some("b"), &[], &[("x", 1)]));
        assert_eq!(applied.closures[0].kind, ClosureKind::CaughtOtherScope);
        assert_eq!(applied.closures[0].tree_changed, Some(true));
    }

    // ---- summary ----

    fn closure_kinds(summary: &Summary) -> Vec<(ClosureKind, bool)> {
        summary
            .gaps
            .closures
            .iter()
            .map(|c| (c.kind, c.repeat))
            .collect()
    }

    /// Two worktrees, one on the old tree and one with the fix, sweeping in
    /// turn: one fix, counted once.
    #[test]
    fn alternating_worktrees_count_one_fix_once() {
        let entries = vec![
            observe(sweep(1, "s"), Some("old"), &[("x", 1)], &[]),
            observe(sweep(2, "s"), Some("fix"), &[], &[("x", 1)]),
            observe(sweep(3, "s"), Some("old"), &[("x", 1)], &[]),
            observe(sweep(4, "s"), Some("fix"), &[], &[("x", 1)]),
        ];
        let summary = summarize(&ledger(entries), Path::new("/m"), &shared(), None);
        assert_eq!(summary.gaps.found, 1);
        assert_eq!(summary.gaps.closed, 1);
        assert_eq!(summary.gaps.closed_any_scope, 1);
        assert_eq!(summary.gaps.not_closed, 0);
        assert_eq!(summary.gaps.closures_total, 2);
        // Newest first; the later closure is the repeat.
        assert_eq!(
            closure_kinds(&summary),
            [(ClosureKind::Closed, true), (ClosureKind::Closed, false)]
        );
        assert_eq!(summary.gaps.closures[0].closed, at(4));
    }

    #[test]
    fn the_any_scope_count_adds_only_other_scope_catches_after_a_change() {
        let entries = vec![
            observe(
                sweep(1, "s"),
                Some("a"),
                &[("x", 1), ("y", 1), ("z", 1), ("w", 1)],
                &[],
            ),
            observe(
                sweep(2, "s"),
                Some("b"),
                &[("y", 1), ("z", 1), ("w", 1)],
                &[("x", 1)],
            ),
            observe(sweep(3, "t"), Some("c"), &[], &[("y", 1)]),
            observe(sweep(4, "t"), Some("c"), &[], &[("z", 1)]),
        ];
        // x: closed. y: other scope, tree b -> c. z: other scope, but z's
        // last miss was on b at minute 2 and the catch is on c: changed.
        // w: never caught.
        let summary = summarize(&ledger(entries), Path::new("/m"), &shared(), None);
        let gaps = &summary.gaps;
        assert_eq!(gaps.found, 4);
        assert_eq!(gaps.closed, 1);
        assert_eq!(gaps.closed_any_scope, 3);
        assert_eq!(gaps.caught_other_scope, 2);
        assert_eq!(gaps.not_closed, 1);
        assert_eq!(gaps.sweeps, 4);

        let same_tree = vec![
            observe(sweep(1, "s"), Some("a"), &[("x", 1)], &[]),
            observe(sweep(2, "t"), Some("a"), &[], &[("x", 1)]),
        ];
        let summary = summarize(&ledger(same_tree), Path::new("/m"), &shared(), None);
        assert_eq!(summary.gaps.closed_any_scope, 0);
        assert_eq!(summary.gaps.caught_other_scope, 1);
        assert_eq!(summary.gaps.not_closed, 1);
    }

    #[test]
    fn unchanged_and_unverified_catches_are_counted_apart() {
        let entries = vec![
            observe(sweep(1, "s"), Some("a"), &[("x", 1)], &[]),
            observe(sweep(2, "s"), None, &[("y", 1)], &[]),
            observe(sweep(3, "s"), Some("a"), &[], &[("x", 1), ("y", 1)]),
        ];
        let summary = summarize(&ledger(entries), Path::new("/m"), &shared(), None);
        assert_eq!(summary.gaps.caught_unchanged, 1);
        assert_eq!(summary.gaps.unverified, 1);
        assert_eq!(summary.gaps.closed, 0);
        assert_eq!(summary.gaps.median_secs_to_close, None);
    }

    #[test]
    fn the_window_counts_from_since_but_replays_all_history() {
        let entries = vec![
            observe(sweep(1, "s"), Some("a"), &[("x", 1)], &[]),
            observe(sweep(5, "s"), Some("b"), &[("y", 1)], &[("x", 1)]),
        ];
        let since = OffsetDateTime::parse(&at(5), &Rfc3339).unwrap();
        let summary = summarize(
            &ledger(entries.clone()),
            Path::new("/m"),
            &shared(),
            Some(since),
        );
        // The entry finishing exactly at `since` is in; x opened before it.
        assert_eq!(summary.runs.total, 1);
        assert_eq!(summary.gaps.found, 1);
        assert_eq!(summary.gaps.closed, 1);
        assert_eq!(summary.gaps.sweeps, 1);
        assert_eq!(summary.first.as_deref(), Some(at(5).as_str()));
        assert_eq!(summary.since.as_deref(), Some(at(5).as_str()));
        let later = OffsetDateTime::parse(&at(6), &Rfc3339).unwrap();
        let summary = summarize(&ledger(entries), Path::new("/m"), &shared(), Some(later));
        assert_eq!(summary.runs.total, 0);
        assert_eq!(summary.gaps.closed, 0);
        assert_eq!(summary.first, None);
    }

    #[test]
    fn runs_suites_and_reasons_are_tallied_for_this_repo_only() {
        let mut nextest = sweep(2, "tests");
        nextest.parser = "nextest".to_string();
        nextest.verdict = "met".to_string();
        nextest.mutants = None;
        let mut broken = sweep(3, "tests");
        broken.parser = "nextest".to_string();
        broken.verdict = "instrument_error".to_string();
        broken.reason = Some("zero_selected".to_string());
        broken.mutants = None;
        let mut foreign = observe(sweep(4, "s"), Some("a"), &[("x", 1)], &[]);
        foreign.repo = "/other/.git".to_string();
        let entries = vec![sweep(1, "mut"), nextest, broken, foreign];
        let summary = summarize(&ledger(entries), Path::new("/m"), &shared(), None);
        assert_eq!(
            summary.runs,
            Tally {
                total: 3,
                met: 1,
                violated: 1,
                instrument_error: 1,
                other: 0
            }
        );
        let json = serde_json::to_value(&summary.runs).unwrap();
        assert!(json.get("other").is_none(), "{json}");
        assert!(!render_compact(&summary).contains("not known"));
        // A verdict this build does not know is counted, and said.
        let mut later = sweep(4, "s");
        later.verdict = "inconclusive".to_string();
        let unknown = summarize(&ledger(vec![later]), Path::new("/m"), &shared(), None);
        assert_eq!((unknown.runs.total, unknown.runs.other), (1, 1));
        let json = serde_json::to_value(&unknown.runs).unwrap();
        assert_eq!(json["other"], 1, "{json}");
        let text = render_compact(&unknown);
        assert!(
            text.contains(
                "runs     1: 0 met, 0 violated, 0 instrument_error, 1 not known to this build\n"
            ),
            "{text}"
        );
        assert_eq!(summary.instrument_errors, counts(&[("zero_selected", 1)]));
        assert_eq!(summary.gaps.sweeps, 1);
        assert_eq!(summary.gaps.found, 0);
        assert_eq!(summary.other_repos, 1);
        assert_eq!(summary.suites_total, 2);
        assert_eq!(summary.suites[0].suite, "tests");
        assert_eq!(summary.suites[0].runs.total, 2);
        assert_eq!(summary.suites[1].suite, "mut");
        assert_eq!(summary.first.as_deref(), Some(at(1).as_str()));
        assert_eq!(summary.last.as_deref(), Some(at(3).as_str()));
        // First and last are by finish, though replay is by start: a sweep
        // that started first can finish last.
        let mut long = sweep(1, "s");
        long.finished = at(9);
        let short = sweep(2, "s");
        let summary = summarize(&ledger(vec![long, short]), Path::new("/m"), &shared(), None);
        assert_eq!(summary.first.as_deref(), Some(at(2).as_str()));
        assert_eq!(summary.last.as_deref(), Some(at(9).as_str()));
        let mut garbled = sweep(3, "s");
        garbled.finished = "not a time".to_string();
        let summary = summarize(
            &ledger(vec![sweep(1, "s"), garbled.clone(), sweep(2, "s")]),
            Path::new("/m"),
            &shared(),
            None,
        );
        assert_eq!(summary.runs.total, 3);
        assert_eq!(summary.first.as_deref(), Some(at(1).as_str()));
        assert_eq!(summary.last.as_deref(), Some(at(2).as_str()));
        let summary = summarize(&ledger(vec![garbled]), Path::new("/m"), &shared(), None);
        assert_eq!(summary.runs.total, 1);
        assert_eq!((summary.first, summary.last), (None, None));
        assert_eq!(summary.repo, REPO);
        assert_eq!(summary.other_repos, 0);
        assert_eq!(summary.metrics_dir, "/m");
        assert!(summary.experimental);
    }

    /// In the repository's own directory a moved repository keeps its
    /// history: entries recorded under its old path still count.
    #[test]
    fn an_exclusive_dir_counts_entries_from_before_a_move() {
        let mut moved = observe(sweep(1, "s"), Some("a"), &[("x", 1)], &[]);
        moved.repo = "/old/place/.git".to_string();
        let caught = observe(sweep(2, "s"), Some("b"), &[], &[("x", 1)]);
        let own = Owner {
            repo: REPO.to_string(),
            exclusive: true,
        };
        let entries = vec![moved, caught];
        assert_eq!(
            ever_missed(&entries, &own),
            BTreeSet::from(["x".to_string()])
        );
        assert_eq!(ever_missed(&entries, &shared()), BTreeSet::new());
        let summary = summarize(&ledger(entries.clone()), Path::new("/m"), &own, None);
        assert_eq!(
            (summary.runs.total, summary.gaps.closed, summary.other_repos),
            (2, 1, 0)
        );
        let summary = summarize(&ledger(entries), Path::new("/m"), &shared(), None);
        assert_eq!(
            (summary.runs.total, summary.gaps.found, summary.other_repos),
            (1, 0, 1)
        );
        assert!(render_compact(&summary).contains(
            "others   1 entries from other repository paths not counted (a shared dir)\n"
        ));
    }

    #[test]
    fn a_dir_is_the_repository_s_own_inside_its_git_dir_or_run_store() {
        let scratch = Scratch::outside_repo("metrics-owner");
        let base = resolved_base(&scratch);
        let tree = base.join("w");
        let ctx = git_context(&text(&tree), &text(&tree.join(".git")));
        let owner = |dir: &Path| owner_for(dir, &ctx).exclusive;
        assert!(owner(&under(&tree, &[".git", "panoptest", "metrics"])));
        assert!(owner(&under(&tree, &[".panoptest", "metrics"])));
        assert!(!owner(&under(&base, &["shared", "metrics"])));
        assert_eq!(owner_for(&base, &ctx).repo, text(&tree.join(".git")));
        let bare = RunContext {
            config_root: text(&tree),
            root_source: RootSource::Cwd,
            git: None,
        };
        assert!(owner_for(&under(&tree, &[".panoptest", "metrics"]), &bare).exclusive);
        assert!(!owner_for(&under(&tree, &[".git", "panoptest"]), &bare).exclusive);
    }

    #[test]
    fn median_to_close_is_the_lower_median_of_closed_events() {
        assert_eq!(lower_median(vec![]), None);
        assert_eq!(lower_median(vec![5]), Some(5));
        assert_eq!(lower_median(vec![9, 1]), Some(1));
        assert_eq!(lower_median(vec![3, 1, 2]), Some(2));
        assert_eq!(lower_median(vec![4, 1, 3, 2]), Some(2));
        let entries = vec![
            observe(sweep(1, "s"), Some("a"), &[("x", 1), ("y", 1)], &[]),
            observe(sweep(2, "s"), Some("b"), &[("y", 1)], &[("x", 1)]),
            observe(sweep(5, "s"), Some("c"), &[], &[("y", 1)]),
        ];
        let summary = summarize(&ledger(entries), Path::new("/m"), &shared(), None);
        assert_eq!(summary.gaps.median_secs_to_close, Some(60));
    }

    #[test]
    fn fit_cuts_oldest_closures_then_smallest_suites_to_the_byte() {
        let mut entries = vec![observe(
            sweep(1, "s"),
            Some("a"),
            &[("x", 1), ("y", 1), ("z", 1)],
            &[],
        )];
        for (minute, gap) in [(2, "x"), (3, "y"), (4, "z")] {
            entries.push(observe(sweep(minute, "s"), Some("b"), &[], &[(gap, 1)]));
        }
        let mut other = sweep(5, "other");
        other.mutants = None;
        entries.push(other);
        let full = summarize(&ledger(entries), Path::new("/m"), &shared(), None);
        let len = json_len(&full);

        let mut exact = full.clone();
        fit(&mut exact, len);
        assert_eq!(exact, full, "a summary exactly at the cap is untouched");

        let mut cut = full.clone();
        fit(&mut cut, len - 1);
        assert_eq!(cut.gaps.closures.len(), 2);
        assert_eq!(
            cut.gaps.closures[1].gap, "y",
            "the oldest closure goes first"
        );
        assert_eq!(cut.gaps.closures_total, 3);
        assert_eq!(cut.suites.len(), 2);
        assert!(json_len(&cut) < len);

        let mut no_closures = full.clone();
        no_closures.gaps.closures.clear();
        let bare_len = json_len(&no_closures);
        fit(&mut no_closures, bare_len - 1);
        assert_eq!(no_closures.suites.len(), 1);
        assert_eq!(
            no_closures.suites[0].suite, "s",
            "the smallest suite goes first"
        );
        assert_eq!(no_closures.suites_total, 2);

        // A cap nothing can meet stops when there is nothing left to cut.
        let mut starved = full;
        fit(&mut starved, 10);
        assert!(starved.gaps.closures.is_empty() && starved.suites.is_empty());
    }

    /// A summary lists the most recent closures only; its counts stay
    /// exact.
    #[test]
    fn a_summary_lists_the_latest_closures_and_counts_them_all() {
        let listed = |closures: usize| {
            let names: Vec<String> = (0..closures).map(|i| format!("g{i:03}")).collect();
            let missed: Vec<(&str, u64)> = names.iter().map(|g| (g.as_str(), 1)).collect();
            let mut entries = vec![observe(sweep(0, "s"), Some("a"), &missed, &[])];
            for (i, name) in names.iter().enumerate() {
                let minute = 1 + i as u32 % 59;
                let mut entry = observe(sweep(minute, "s"), Some("b"), &[], &[(name.as_str(), 1)]);
                entry.started = format!("2026-11-01T{:02}:{minute:02}:00Z", 1 + i / 59);
                entry.finished = entry.started.clone();
                entries.push(entry);
            }
            summarize(&ledger(entries), Path::new("/m"), &shared(), None).gaps
        };
        let at_bound = listed(LISTED_CLOSURES);
        assert_eq!(at_bound.closures.len(), LISTED_CLOSURES);
        let over = listed(LISTED_CLOSURES + 1);
        assert_eq!(over.closures.len(), LISTED_CLOSURES);
        assert_eq!(over.closures_total, LISTED_CLOSURES as u64 + 1);
        assert_eq!(over.closed, LISTED_CLOSURES as u64 + 1);
        assert_eq!(
            over.closures[0].gap,
            format!("g{LISTED_CLOSURES:03}"),
            "newest first"
        );
        assert_eq!(
            over.closures[LISTED_CLOSURES - 1].gap,
            "g001",
            "the oldest is dropped"
        );
    }

    #[test]
    fn tail_keeps_the_end_and_marks_a_cut() {
        assert_eq!(tail("abcd", 3), "…bcd");
        assert_eq!(tail("abc", 3), "abc");
        assert_eq!(tail("aéé", 2), "…éé");
        assert_eq!(tail("", 2), "");
    }

    #[test]
    fn head_keeps_the_start_and_marks_a_cut() {
        assert_eq!(head("abcd", 3), "abc…");
        assert_eq!(head("abc", 3), "abc");
        assert_eq!(head("ééa", 2), "éé…");
        assert_eq!(head("", 2), "");
    }

    /// The cap holds whatever the ledger contains: paths are shortened
    /// first (the warning keeps its start, which names the cause), and only
    /// then is what the ledger alone supplied dropped.
    #[test]
    fn fit_honours_the_cap_on_pathological_contents() {
        let mut long = summarize(&Ledger::default(), Path::new("/m"), &shared(), None);
        long.metrics_dir = "d".repeat(9000);
        long.repo = "r".repeat(300);
        let cause = "`/w/.git` exists, but git gave no answer about this tree";
        long.warning = Some(format!("{cause}: metrics go to `{}`", "d".repeat(9000)));
        long.instrument_errors = counts(&[(&"e".repeat(2000), 1)]);
        long.first = Some(at(1));
        long.last = Some(at(2));

        // At exactly its own size nothing is cut.
        let mut exact = long.clone();
        fit(&mut exact, json_len(&long));
        assert_eq!(exact, long);

        // Shortened paths, reasons kept, when that is enough — to the byte.
        let mut shortened = long.clone();
        shortened.metrics_dir = tail(&long.metrics_dir, KEPT_PATH_CHARS);
        shortened.repo = tail(&long.repo, KEPT_PATH_CHARS);
        shortened.warning = long.warning.as_deref().map(|w| head(w, KEPT_PATH_CHARS));
        let mut cut = long.clone();
        fit(&mut cut, json_len(&shortened));
        assert_eq!(cut, shortened);
        assert_eq!(cut.metrics_dir.chars().count(), KEPT_PATH_CHARS + 1);
        let warning = cut.warning.as_deref().unwrap();
        assert!(warning.starts_with(cause), "{warning}");
        assert_eq!(warning.chars().count(), KEPT_PATH_CHARS + 1);

        // And when it is not, the ledger-supplied strings go too.
        let mut starved = long.clone();
        fit(
            &mut starved,
            crate::output::MCP_HARD_CAP_BYTES.min(json_len(&shortened) - 1),
        );
        assert!(starved.instrument_errors.is_empty());
        assert_eq!((starved.first.clone(), starved.last.clone()), (None, None));
        assert!(json_len(&starved) <= crate::output::MCP_HARD_CAP_BYTES);
    }

    #[test]
    fn compact_text_names_the_counts_or_says_there_is_nothing() {
        let empty = summarize(&Ledger::default(), Path::new("/m"), &shared(), None);
        let text = render_compact(&empty);
        assert_eq!(text, "metrics  /m\nno runs recorded\n");
        // Nothing counted, and what may be why is still said.
        let mut why = empty.clone();
        why.other_repos = 2;
        why.damaged_segments = 1;
        assert_eq!(
            render_compact(&why),
            "metrics  /m\nno runs recorded\n\
             others   2 entries from other repository paths not counted (a shared dir)\n\
             skipped  0 unreadable lines, 1 damaged segments\n"
        );
        let entries = vec![
            observe(sweep(1, "s"), Some("a"), &[("x", 1)], &[]),
            observe(sweep(2, "s"), Some("b"), &[], &[("x", 1)]),
        ];
        let text = render_compact(&summarize(
            &ledger(entries),
            Path::new("/m"),
            &shared(),
            None,
        ));
        assert!(
            text.contains("2 sweeps; 1 found, 1 closed by a change (1 in any scope), 0 not closed"),
            "{text}"
        );
        assert!(text.contains("median time to close: 1m00s"), "{text}");
        assert!(text.contains(" closed x  head1..head2"), "{text}");
        assert!(!text.contains("errors"), "{text}");
        assert!(!text.contains("more (--json"), "{text}");
        assert!(!text.contains("skipped"), "{text}");
        assert!(!text.contains("others"), "{text}");
    }

    /// A head is read back from a ledger line, so it may be anything: the
    /// compact text shortens it without ever cutting a character in two.
    #[test]
    fn compact_text_survives_a_head_that_is_not_ascii() {
        let entries = vec![
            observe(sweep(1, "s"), Some("a"), &[("x", 1)], &[]),
            observe(sweep(2, "s"), Some("b"), &[], &[("x", 1)]),
        ];
        let mut summary = summarize(&ledger(entries), Path::new("/m"), &shared(), None);
        summary.gaps.closures[0].opened_head = Some("aéééé".to_string());
        summary.gaps.closures[0].closed_head = Some("0123456789".to_string());
        let text = render_compact(&summary);
        assert!(text.contains(" closed x  aéééé..01234567"), "{text}");
    }

    /// Each optional line of the compact text appears exactly when its
    /// count says it should.
    #[test]
    fn compact_text_adds_lines_only_when_they_have_something_to_say() {
        let entries = vec![
            observe(sweep(1, "s"), Some("a"), &[("x", 1)], &[]),
            observe(sweep(2, "s"), Some("b"), &[], &[("x", 1)]),
        ];
        let base = summarize(&ledger(entries), Path::new("/m"), &shared(), None);
        let window = format!("window   {} .. {}\n", at(1), at(2));
        assert!(render_compact(&base).contains(&window));
        // Runs counted, but no finish that was a time: no window line.
        let mut unknown = base.clone();
        (unknown.first, unknown.last) = (None, None);
        let text = render_compact(&unknown);
        assert!(!text.contains("window"), "{text}");
        assert!(text.contains("runs     2: 0 met, 2 violated"), "{text}");

        let mut errors = base.clone();
        errors.instrument_errors = counts(&[("zero_selected", 2), ("zero_mutants", 1)]);
        let text = render_compact(&errors);
        assert!(
            text.contains("errors   zero_mutants 1, zero_selected 2\n"),
            "{text}"
        );

        let mut ten = base.clone();
        ten.gaps.closures_total = 10;
        assert!(!render_compact(&ten).contains("more (--json"));
        let mut eleven = base.clone();
        eleven.gaps.closures_total = 11;
        assert!(render_compact(&eleven).contains("  … 1 more (--json lists the latest 100)\n"));

        for (lines, segments) in [(1, 0), (0, 1)] {
            let mut skipped = base.clone();
            skipped.skipped_lines = lines;
            skipped.damaged_segments = segments;
            let text = render_compact(&skipped);
            assert!(
                text.contains(&format!(
                    "skipped  {lines} unreadable lines, {segments} damaged segments\n"
                )),
                "{text}"
            );
        }
    }

    #[test]
    fn since_accepts_rfc3339_or_a_utc_date() {
        assert_eq!(
            parse_since("2026-11-01").unwrap(),
            OffsetDateTime::parse("2026-11-01T00:00:00Z", &Rfc3339).unwrap()
        );
        assert_eq!(
            parse_since("2026-11-01T12:00:00+02:00").unwrap(),
            OffsetDateTime::parse("2026-11-01T10:00:00Z", &Rfc3339).unwrap()
        );
        assert!(parse_since("yesterday").unwrap_err().contains("yesterday"));
    }

    // ---- files ----

    fn day(text: &str) -> Date {
        parse_date(text).unwrap()
    }

    #[test]
    fn day_files_are_exactly_dated_gzip_jsonl() {
        assert_eq!(day_file("2026-11-03.jsonl.gz"), Some(day("2026-11-03")));
        for name in [
            "2026-11-03.jsonl",
            "2026-13-01.jsonl.gz",
            "2026-1a-01.jsonl.gz",
            "26-11-03.jsonl.gz",
            "2026-11-03.jsonl.gz.tmp-7",
            "2026_11_03.jsonl.gz",
            "2026-11x03.jsonl.gz",
            "2026-11-033.jsonl.gz",
            "2026-02-30.jsonl.gz",
            "+2026-11-03.jsonl.gz",
            "x.jsonl.gz",
            "notes.txt",
        ] {
            assert_eq!(day_file(name), None, "{name}");
        }
        assert_eq!(date_name(day("0999-01-02")), "0999-01-02");
    }

    fn noon(date: &str) -> OffsetDateTime {
        OffsetDateTime::parse(&format!("{date}T12:00:00Z"), &Rfc3339).unwrap()
    }

    /// Only a missing directory is an empty ledger; any other failure to
    /// list it is an error, never a silent "nothing recorded".
    #[test]
    fn an_unreadable_metrics_dir_is_an_error() {
        let scratch = Scratch::outside_repo("metrics-not-a-dir");
        let file = scratch.path().join("file");
        std::fs::write(&file, "x").unwrap();
        assert!(read_dir(&file).is_err());
    }

    /// RFC 3339 strings do not sort as times: `time` trims trailing
    /// fractional zeros, so `…:00Z` sorts after `…:00.5Z` as text.
    #[test]
    fn replay_order_is_by_time_not_by_text() {
        let scratch = Scratch::outside_repo("metrics-subsecond");
        let dir = scratch.path();
        let mut whole = sweep(1, "s");
        whole.started = "2026-11-01T00:00:00Z".to_string();
        let mut half = sweep(2, "s");
        half.started = "2026-11-01T00:00:00.5Z".to_string();
        append(dir, &half, noon("2026-11-01")).unwrap();
        append(dir, &whole, noon("2026-11-01")).unwrap();
        assert_eq!(read_dir(dir).unwrap().entries, [whole, half]);
    }

    #[test]
    fn appended_entries_read_back_in_started_order() {
        let scratch = Scratch::outside_repo("metrics-append");
        let dir = scratch.path().join("m");
        assert_eq!(read_dir(&dir).unwrap().entries, []);
        // The later-started sweep is written first.
        let late = observe(sweep(5, "s"), Some("a"), &[("x", 1)], &[]);
        let early = observe(sweep(1, "s"), Some("a"), &[("y", 1)], &[]);
        assert!(
            append(&dir, &late, noon("2026-11-01")).unwrap(),
            "first write creates the day"
        );
        assert!(!append(&dir, &early, noon("2026-11-01")).unwrap());
        let read = read_dir(&dir).unwrap();
        assert_eq!(read.entries, [early, late]);
        assert_eq!((read.skipped_lines, read.damaged_segments), (0, 0));
        // A live day is ordinary gzip: concatenated members decode with any
        // standard reader (zcat, zgrep).
        let bytes = std::fs::read(dir.join("2026-11-01.jsonl.gz")).unwrap();
        let mut text = String::new();
        flate2::read::MultiGzDecoder::new(&bytes[..])
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text.lines().count(), 2);
    }

    fn member(text: &str) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(text.as_bytes()).unwrap();
        encoder.finish().unwrap()
    }

    fn line(entry: &Entry) -> String {
        format!("{}\n", serde_json::to_string(entry).unwrap())
    }

    #[test]
    fn a_torn_write_costs_only_itself() {
        let scratch = Scratch::outside_repo("metrics-torn");
        let dir = scratch.path();
        let (a, b, c) = (sweep(1, "s"), sweep(2, "s"), sweep(3, "s"));
        let torn = member(&line(&b));
        let mut bytes = member(&line(&a));
        bytes.extend_from_slice(&torn[..torn.len() / 2]);
        bytes.extend(member(&line(&c)));
        std::fs::write(dir.join("2026-11-01.jsonl.gz"), bytes).unwrap();
        let read = read_dir(dir).unwrap();
        assert_eq!(read.entries, [a, c]);
        assert_eq!(read.damaged_segments, 1);
        // Damage at the very end, with nothing after it to resync to.
        let mut tail = member(&line(&sweep(4, "s")));
        tail.extend_from_slice(&torn[..3]);
        assert_eq!(decode_members(&tail).1, 1);
        assert_eq!(decode_members(&[]), (Vec::new(), 0));
    }

    #[test]
    fn an_unreadable_day_costs_only_itself() {
        let scratch = Scratch::outside_repo("metrics-unreadable-day");
        let dir = scratch.path();
        append(dir, &sweep(1, "s"), noon("2026-11-01")).unwrap();
        append(dir, &sweep(2, "s"), noon("2026-11-03")).unwrap();
        let read = read_dir(dir).unwrap();
        assert_eq!((read.entries.len(), read.damaged_segments), (2, 0));
        // A directory under a day file's name cannot be read as one on any
        // OS; neither can a day removed after the listing.
        std::fs::create_dir(dir.join("2026-11-02.jsonl.gz")).unwrap();
        let read = read_dir(dir).unwrap();
        assert_eq!(read.entries, [sweep(1, "s"), sweep(2, "s")]);
        assert_eq!(read.damaged_segments, 1);
    }

    #[test]
    fn unreadable_lines_are_counted_and_blank_ones_ignored() {
        let scratch = Scratch::outside_repo("metrics-lines");
        let dir = scratch.path();
        let mut later = sweep(2, "s");
        later.v = ENTRY_VERSION + 1;
        let text = format!("\n  \nnot json\n{}{}", line(&sweep(1, "s")), line(&later));
        std::fs::write(dir.join("2026-11-01.jsonl.gz"), member(&text)).unwrap();
        // Neither a plain day file nor anything else is read.
        std::fs::write(dir.join("2026-11-02.jsonl"), line(&sweep(3, "s"))).unwrap();
        std::fs::write(dir.join("notes.txt"), "x").unwrap();
        let read = read_dir(dir).unwrap();
        assert_eq!(read.entries, [sweep(1, "s")]);
        assert_eq!(read.skipped_lines, 2);
    }

    #[test]
    fn a_day_is_recompressed_once_it_is_two_days_old() {
        let scratch = Scratch::outside_repo("metrics-recompress");
        let dir = scratch.path();
        for date in ["2026-11-01", "2026-11-02"] {
            append(dir, &sweep(1, "s"), noon(date)).unwrap();
            append(dir, &sweep(2, "s"), noon(date)).unwrap();
        }
        recompress_closed_days(dir, day("2026-11-03")).unwrap();
        let closed = dir.join("2026-11-01.jsonl.gz");
        let open = dir.join("2026-11-02.jsonl.gz");
        assert!(is_closed_day(&closed).unwrap());
        assert!(!is_closed_day(&open).unwrap());
        // One stream now, with every entry kept.
        let bytes = std::fs::read(&closed).unwrap();
        let mut single = flate2::read::GzDecoder::new(&bytes[..]);
        let mut text = String::new();
        single.read_to_string(&mut text).unwrap();
        assert_eq!(text.lines().count(), 2);
        assert_eq!(read_dir(dir).unwrap().entries.len(), 4);
    }

    #[test]
    fn an_unreadable_closed_day_does_not_stop_the_others() {
        let scratch = Scratch::outside_repo("metrics-recompress-unreadable");
        let dir = scratch.path();
        append(dir, &sweep(1, "s"), noon("2026-11-02")).unwrap();
        std::fs::create_dir(dir.join("2026-11-01.jsonl.gz")).unwrap();
        recompress_closed_days(dir, day("2026-11-05")).unwrap();
        assert!(is_closed_day(&dir.join("2026-11-02.jsonl.gz")).unwrap());
        let read = read_dir(dir).unwrap();
        assert_eq!((read.entries.len(), read.damaged_segments), (1, 1));
    }

    /// A day file this user cannot open fails at the closed-day check, before
    /// its bytes are read: on Unix a directory opens, so only this case
    /// reaches that check's error there. Root opens any file, so the test
    /// stops early when it can.
    #[cfg(unix)]
    #[test]
    fn a_closed_day_that_cannot_be_opened_does_not_stop_the_others() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = Scratch::outside_repo("metrics-recompress-unopenable");
        let dir = scratch.path();
        append(dir, &sweep(1, "s"), noon("2026-11-02")).unwrap();
        let locked = dir.join("2026-11-01.jsonl.gz");
        std::fs::write(&locked, b"").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::File::open(&locked).is_ok() {
            eprintln!("skipped: this user can open a file with no read permission");
            return;
        }
        recompress_closed_days(dir, day("2026-11-05")).unwrap();
        assert!(is_closed_day(&dir.join("2026-11-02.jsonl.gz")).unwrap());
        let read = read_dir(dir).unwrap();
        assert_eq!((read.entries.len(), read.damaged_segments), (1, 1));
    }

    /// A day with damage is left exactly as written: recompressing it would
    /// keep only what decodes, losing the damaged bytes and their count.
    #[test]
    fn a_damaged_day_is_left_as_written() {
        let scratch = Scratch::outside_repo("metrics-damaged");
        let dir = scratch.path();
        let path = dir.join("2026-11-01.jsonl.gz");
        let torn = member(&line(&sweep(2, "s")));
        let mut bytes = member(&line(&sweep(1, "s")));
        bytes.extend_from_slice(&torn[..torn.len() / 2]);
        std::fs::write(&path, &bytes).unwrap();
        recompress_closed_days(dir, day("2026-11-03")).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        let read = read_dir(dir).unwrap();
        assert_eq!((read.entries.len(), read.damaged_segments), (1, 1));
    }

    /// A member appended to a closed day (it cannot happen in use) stays as
    /// it is: the pass skips a day already marked closed.
    #[test]
    fn a_closed_day_is_not_rewritten() {
        let scratch = Scratch::outside_repo("metrics-closed");
        let dir = scratch.path();
        let path = dir.join("2026-11-01.jsonl.gz");
        std::fs::write(&path, member(&line(&sweep(1, "s")))).unwrap();
        recompress_closed_days(dir, day("2026-11-03")).unwrap();
        assert!(is_closed_day(&path).unwrap());
        let mut grown = std::fs::read(&path).unwrap();
        grown.extend(member(&line(&sweep(3, "s"))));
        std::fs::write(&path, &grown).unwrap();
        recompress_closed_days(dir, day("2026-11-04")).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), grown);
    }

    #[test]
    fn only_abandoned_temp_files_are_cleared() {
        let scratch = Scratch::outside_repo("metrics-tmp");
        let dir = scratch.path();
        let stale = dir.join("2026-11-01.jsonl.gz.tmp-1");
        let fresh = dir.join("2026-11-01.jsonl.gz.tmp-2");
        std::fs::write(&stale, "x").unwrap();
        std::fs::write(&fresh, "x").unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(STALE_TMP_SECS);
        std::fs::File::options()
            .write(true)
            .open(&stale)
            .unwrap()
            .set_modified(old)
            .unwrap();
        recompress_closed_days(dir, day("2026-11-03")).unwrap();
        assert!(!stale.exists());
        assert!(fresh.exists());
        assert_eq!(read_dir(dir).unwrap().entries, []);
    }

    // ---- fingerprint ----

    fn repo_with(files: &[(&str, &str)]) -> Scratch {
        // A directory per call: under `cargo test` the tests are threads of
        // one process, so the process id in the name is shared.
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let scratch = Scratch::outside_repo(&format!("metrics-fp-{n}"));
        for (path, text) in files {
            let path = scratch.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        fixture_git::init_committed(scratch.path());
        scratch
    }

    #[test]
    fn the_fingerprint_follows_content_not_commits() {
        let scratch = repo_with(&[("a.txt", "a\n"), (".gitignore", "ignored/\n")]);
        let root = scratch.path();
        let clean = fingerprint(root, far()).unwrap();
        assert_eq!(
            fingerprint(root, far()).unwrap(),
            clean,
            "stable across calls"
        );

        std::fs::write(root.join("a.txt"), "changed\n").unwrap();
        let edited = fingerprint(root, far()).unwrap();
        assert_ne!(edited, clean);
        fixture_git::run(root, &["add", "-A"]);
        fixture_git::run(
            root,
            &[
                "-c",
                "user.email=t@panoptest.invalid",
                "-c",
                "user.name=t",
                "commit",
                "-q",
                "-m",
                "edit",
            ],
        );
        assert_eq!(
            fingerprint(root, far()).unwrap(),
            edited,
            "committing changes nothing"
        );
        std::fs::write(root.join("a.txt"), "a\n").unwrap();
        assert_eq!(
            fingerprint(root, far()).unwrap(),
            clean,
            "reverting restores it"
        );
    }

    /// A symbolic link counts as its text, as git stores it: a dangling
    /// link and a link to a directory still fingerprint, a new target text
    /// is a change, and committing a link changes nothing.
    #[cfg(unix)]
    #[test]
    fn a_link_is_fingerprinted_by_its_text() {
        use std::os::unix::fs::symlink;
        let scratch = repo_with(&[("a.txt", "a\n"), ("sub/b.txt", "b\n")]);
        let root = scratch.path();
        let commit = |message: &str| {
            fixture_git::run(root, &["add", "-A"]);
            fixture_git::run(
                root,
                &[
                    "-c",
                    "user.email=t@panoptest.invalid",
                    "-c",
                    "user.name=t",
                    "commit",
                    "-q",
                    "-m",
                    message,
                ],
            );
        };
        let clean = fingerprint(root, far()).unwrap();
        symlink("nowhere", root.join("dangling")).unwrap();
        let dangling = fingerprint(root, far()).expect("a dangling link fingerprints");
        assert_ne!(dangling, clean);
        symlink("sub", root.join("to-dir")).unwrap();
        let linked = fingerprint(root, far()).expect("a link to a directory fingerprints");
        assert_ne!(linked, dangling);
        commit("links");
        assert_eq!(
            fingerprint(root, far()).unwrap(),
            linked,
            "committing new links changes nothing"
        );
        std::fs::remove_file(root.join("to-dir")).unwrap();
        symlink("a.txt", root.join("to-dir")).unwrap();
        let retargeted = fingerprint(root, far()).unwrap();
        assert_ne!(retargeted, linked, "a new target text is a change");
        commit("retarget");
        assert_eq!(
            fingerprint(root, far()).unwrap(),
            retargeted,
            "committing a changed link changes nothing"
        );
    }

    #[test]
    fn the_fingerprint_sees_new_and_deleted_files_but_not_ignored_ones() {
        let scratch = repo_with(&[
            ("a.txt", "a\n"),
            ("b.txt", "b\n"),
            (".gitignore", "ignored/\n"),
        ]);
        let root = scratch.path();
        let clean = fingerprint(root, far()).unwrap();
        std::fs::create_dir_all(root.join("ignored")).unwrap();
        std::fs::write(root.join("ignored/x"), "x").unwrap();
        std::fs::create_dir_all(root.join(".panoptest/runs")).unwrap();
        std::fs::write(root.join(".panoptest/runs/meta.json"), "{}").unwrap();
        assert_eq!(
            fingerprint(root, far()).unwrap(),
            clean,
            "ignored files and the store don't count"
        );
        std::fs::write(root.join("new.txt"), "n\n").unwrap();
        let added = fingerprint(root, far()).unwrap();
        assert_ne!(added, clean);
        std::fs::remove_file(root.join("new.txt")).unwrap();
        std::fs::remove_file(root.join("b.txt")).unwrap();
        let deleted = fingerprint(root, far()).unwrap();
        assert_ne!(deleted, clean);
        assert_ne!(deleted, added);
    }

    /// Plumbing only: a stat-dirty file would make `git status` or
    /// `git diff` rewrite the index; the fingerprint must not.
    #[test]
    fn the_fingerprint_never_writes_the_index() {
        let scratch = repo_with(&[("a.txt", "a\n")]);
        let root = scratch.path();
        let index = root.join(".git/index");
        std::thread::sleep(std::time::Duration::from_millis(1100));
        std::fs::write(root.join("a.txt"), "a\n").unwrap();
        let before = std::fs::metadata(&index).unwrap().modified().unwrap();
        let first = fingerprint(root, far()).unwrap();
        assert_eq!(
            std::fs::metadata(&index).unwrap().modified().unwrap(),
            before
        );
        assert_eq!(fingerprint(root, far()).unwrap(), first);
    }

    /// An untracked nested repository is listed as a directory: its
    /// content is its own, and it must not cost the outer fingerprint.
    #[test]
    fn a_nested_repository_does_not_break_the_fingerprint() {
        let scratch = repo_with(&[("a.txt", "a\n")]);
        let root = scratch.path();
        let clean = fingerprint(root, far()).unwrap();
        let nested = root.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("n.txt"), "n\n").unwrap();
        fixture_git::init_committed(&nested);
        let with_nested = fingerprint(root, far()).expect("a nested repository still fingerprints");
        assert_ne!(with_nested, clean);
        std::fs::write(nested.join("n.txt"), "changed\n").unwrap();
        assert_eq!(fingerprint(root, far()).unwrap(), with_nested);
    }

    #[test]
    fn a_bounded_query_returns_stdout_only_on_success() {
        let mut ok = Command::new("git");
        ok.arg("--version");
        let out = run_bounded(&mut ok, None, far()).unwrap();
        assert!(String::from_utf8(out).unwrap().starts_with("git version"));
        let mut bad = Command::new("git");
        bad.arg("--no-such-option");
        assert_eq!(run_bounded(&mut bad, None, far()), None);
        let mut missing = Command::new("panoptest-no-such-program");
        assert_eq!(run_bounded(&mut missing, None, far()), None);
    }

    /// A query that outlives its limit is killed and reads as no answer —
    /// promptly, not after the query would have finished on its own.
    #[cfg(unix)]
    #[test]
    fn a_bounded_query_that_hangs_is_abandoned() {
        let mut slow = Command::new("sh");
        slow.args(["-c", "sleep 5"]);
        let started = std::time::Instant::now();
        let limit = std::time::Duration::from_millis(200);
        assert_eq!(run_bounded(&mut slow, None, Instant::now() + limit), None);
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
        // A grandchild that inherits the output pipe and outlives a child
        // that exited 0 must not hold the read past the limit either.
        let mut forks = Command::new("sh");
        forks.args(["-c", "sleep 5 &"]);
        let started = std::time::Instant::now();
        assert_eq!(run_bounded(&mut forks, None, Instant::now() + limit), None);
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
        let mut echo = Command::new("cat");
        let out = run_bounded(&mut echo, Some(b"fed".to_vec()), far());
        assert_eq!(out.as_deref(), Some(&b"fed"[..]));
    }

    /// cargo and git are asked under one budget: within it a sweep is
    /// prepared in full, and a spent budget is an error, so the sweep goes
    /// unrecorded rather than recorded from half an answer.
    #[test]
    fn the_sweep_queries_share_one_budget() {
        let scratch = repo_with(&[
            (
                "Cargo.toml",
                "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            ("src/lib.rs", ""),
        ]);
        let root = scratch.path();
        let argv = vec!["cargo".to_string(), "mutants".to_string()];
        let env = BTreeMap::new();
        let prep = prepare_sweep(root, &argv, &env, root, root, PREP_BUDGET).unwrap();
        assert_eq!(prep.prefix.as_deref(), Some(""));
        assert!(prep.tree.is_some());
        assert_eq!(prep.tree, fingerprint(root, far()));
        let spent = std::time::Duration::ZERO;
        let why = prepare_sweep(root, &argv, &env, root, root, spent).unwrap_err();
        assert_eq!(
            why,
            "the cargo and git queries before the sweep took 0 s or more"
        );
    }

    #[test]
    fn the_test_budget_can_only_shorten_the_real_one() {
        let ms = std::time::Duration::from_millis;
        assert_eq!(prep_budget(None), PREP_BUDGET);
        assert_eq!(prep_budget(Some("250")), ms(250));
        assert_eq!(prep_budget(Some("0")), ms(0));
        assert_eq!(prep_budget(Some("30000")), PREP_BUDGET);
        assert_eq!(prep_budget(Some("30001")), PREP_BUDGET);
        for ignored in ["", "-5", "1.5", "soon", "250ms"] {
            assert_eq!(prep_budget(Some(ignored)), PREP_BUDGET, "{ignored:?}");
        }
    }

    #[test]
    fn no_repository_means_no_fingerprint() {
        let scratch = Scratch::outside_repo("metrics-fp-none");
        assert_eq!(fingerprint(scratch.path(), far()), None);
    }
}
