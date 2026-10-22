// SPDX-License-Identifier: MIT OR Apache-2.0
//! The run store: `.panoptest/runs/<run-id>/` under the consuming repo.
//!
//! `meta.json` records env-override NAMES only — test environments can hold
//! secrets, and the record type structurally has no field for values. A
//! reader finding no `finished` stamp reports the run as running or
//! interrupted, never as a verdict.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use atomic_write_file::AtomicWriteFile;
use regex::Regex;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::provenance::RunContext;
use crate::verdict::Verdict;

/// Unfinished runs with no heartbeat file — written by panoptest before
/// 0.5 — younger than this are presumed live and never pruned. Every newer
/// run has a heartbeat, and its liveness is read from that instead.
pub const LIVE_GRACE_SECS: i64 = 3600;

/// File in each run dir whose mtime the supervising process refreshes
/// every [`HEARTBEAT_INTERVAL`] for the run's whole life. Liveness is read
/// from the mtime alone — never a pid — so it means the same thing to a
/// reader on another host or in another PID namespace (a VM guest's store
/// read over a shared mount), where a pid names nothing.
pub const HEARTBEAT_FILE: &str = "heartbeat";

/// How often the supervisor beats.
pub const HEARTBEAT_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

/// A heartbeat older than this is stale: the supervisor is presumed dead
/// and its unfinished run interrupted. Four intervals (two minutes), not
/// one, because a live supervisor's beat can arrive late or be seen late:
/// a host saturated by the very mutation sweep being supervised can delay
/// the beating thread, a shared mount can cache attributes for tens of
/// seconds (NFS's default ceiling is 60 s), and coarse filesystems round
/// mtimes. Two minutes absorbs those, and is still a few minutes — not the
/// suite's hours-long cap — before a dead run reads dead and its directory
/// becomes prunable. Reader and writer clocks must agree to well within
/// this window; a heartbeat stamped in the reader's future reads fresh.
pub const HEARTBEAT_STALE_SECS: i64 = 4 * HEARTBEAT_INTERVAL.as_secs() as i64;

/// File at the store root (`.panoptest/clock-probe`, beside `runs/` and
/// never inside a run dir) that a reader rewrites to learn the time by the
/// store filesystem's own clock: see [`Store::clock`].
pub const CLOCK_PROBE_FILE: &str = "clock-probe";

/// File `prune` leaves in a run dir the first time it finds the run's
/// heartbeat stale: the heartbeat mtime it saw and when, both by the store
/// filesystem's clock. See [`Store::prune_at`].
pub const PRUNE_CANDIDATE_FILE: &str = "prune-candidate";

/// What [`PRUNE_CANDIDATE_FILE`] holds. RFC 3339 at full precision, so the
/// heartbeat mtime round-trips exactly for the equality test.
#[derive(Serialize, Deserialize)]
struct PruneCandidate {
    heartbeat: String,
    seen_at: String,
}

/// The time a liveness judgement is made at, by both clocks it needs.
///
/// A heartbeat's mtime is stamped by whatever stamps mtimes on the store's
/// filesystem — on a shared mount that is the host's clock, not the
/// writer's or the reader's (measured: a VM guest whose clock was set 300 s
/// behind its host saw every mtime on the shared filesystem stamped with
/// the host's clock). Comparing it with the reader's wall clock turns any
/// skew past [`HEARTBEAT_STALE_SECS`] into a wrong answer: a reader ahead
/// of the filesystem reads a live run as interrupted, and could prune it.
/// So mtimes are compared with `filesystem` — the mtime of a probe the
/// reader has just written — and only `started` stamps, which a writer's
/// wall clock produced, are compared with `wall`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct StoreClock {
    /// This process's wall clock.
    pub wall: OffsetDateTime,
    /// The store filesystem's clock, read back from the probe; `None` when
    /// the probe could not be written or read (a read-only store).
    pub filesystem: Option<OffsetDateTime>,
}

impl StoreClock {
    /// A clock with no filesystem reading: mtimes fall back to the wall
    /// clock, and [`Store::prune`] then never deletes on a heartbeat.
    pub fn wall_only(wall: OffsetDateTime) -> StoreClock {
        StoreClock {
            wall,
            filesystem: None,
        }
    }

    /// What file mtimes are compared with: the filesystem's clock when it
    /// could be read, else the wall clock.
    pub fn mtime_now(&self) -> OffsetDateTime {
        self.filesystem.unwrap_or(self.wall)
    }
}

/// File in each run dir naming the spawned tool's pid, written best-effort
/// by the runner right after spawn. An out-of-process supervisor (the MCP
/// facade's `cancel_run`) reads it to reach the tool's process group.
pub const TOOL_PID_FILE: &str = "tool.pid";
pub const VIOLATIONS_FILE: &str = "violations.jsonl";
pub const INTERNAL_NEXTEST_PROFILE_ENV: &str = "PANOPTEST_INTERNAL_NEXTEST_PROFILE";
pub const STATUS_PREVIEW_ITEMS: usize = 5;
pub const STATUS_PREVIEW_BYTES: usize = 2 * 1024;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("invalid run id `{0}`")]
    InvalidRunId(String),
    #[error("no stored run `{0}` (see `panoptest runs`)")]
    UnknownRun(String),
    #[error("stored run `{0}` has an unreadable meta.json: {1}")]
    Corrupt(String, String),
    #[error("run store I/O error at `{0}`: {1}")]
    Io(PathBuf, std::io::Error),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RunTarget {
    Suite {
        name: String,
        /// The fully templated argv actually spawned, including any
        /// parser-owned arguments injected before execution.
        argv: Vec<String>,
        /// Repo-root-relative working directory of the run.
        cwd: String,
        /// Names of env overrides applied over the inherited environment.
        env_names: Vec<String>,
    },
    Gate {
        name: String,
        members: Vec<GateMemberRecord>,
    },
}

impl RunTarget {
    pub fn name(&self) -> &str {
        match self {
            RunTarget::Suite { name, .. } | RunTarget::Gate { name, .. } => name,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            RunTarget::Suite { .. } => "suite",
            RunTarget::Gate { .. } => "gate",
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateMemberState {
    Pending,
    Running,
    Finished,
    Interrupted,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GateMemberRecord {
    pub suite: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub state: GateMemberState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_exit: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verdict: Option<Verdict>,
}

/// The on-disk `meta.json` for one run — and the core of the `--json`
/// verdict object (report adds the derived fields).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RunRecord {
    pub schema: u32,
    pub run_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_run_id: Option<String>,
    pub target: RunTarget,
    /// Which tree this run measured. `None` only for records written
    /// before provenance existed — absent, never guessed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<RunContext>,
    /// RFC 3339 (UTC, `Z`).
    pub started: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_exit: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verdict: Option<Verdict>,
}

impl RunRecord {
    pub fn target_name(&self) -> &str {
        self.target.name()
    }

    pub fn target_kind(&self) -> &'static str {
        self.target.kind()
    }
}

/// Read-time classification of a stored run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunState {
    /// A verdict was recorded.
    Finished,
    /// No finish stamp, and its heartbeat is fresh — or, for a record with
    /// no heartbeat file, it started less than [`LIVE_GRACE_SECS`] ago.
    Running,
    /// No finish stamp and no sign of life: the run died without a verdict
    /// — an instrument error at read time, never inferred as a pass or a
    /// failure.
    Interrupted,
}

impl RunRecord {
    /// Classify against `clock`, given the mtime of the run's heartbeat
    /// file if it has one ([`Store::heartbeat`]). A fresh heartbeat is a
    /// live supervisor however long the run has taken; a stale one is a
    /// dead supervisor however young the run is. The heartbeat is judged by
    /// the filesystem's clock ([`StoreClock::mtime_now`]), the one that
    /// stamped it. With no heartbeat file (a record from before 0.5) the
    /// age rule applies unchanged, against the wall clock, because
    /// `started` is a wall-clock stamp. A record whose `started` cannot be
    /// parsed is `Interrupted` under that rule (conservative: it can never
    /// present as a verdict).
    pub fn state(&self, clock: &StoreClock, heartbeat: Option<OffsetDateTime>) -> RunState {
        if self.finished.is_some() && self.verdict.is_some() {
            return RunState::Finished;
        }
        if let Some(beat) = heartbeat {
            return if (clock.mtime_now() - beat).whole_seconds() <= HEARTBEAT_STALE_SECS {
                RunState::Running
            } else {
                RunState::Interrupted
            };
        }
        match OffsetDateTime::parse(&self.started, &Rfc3339) {
            Ok(started) if (clock.wall - started).whole_seconds() < LIVE_GRACE_SECS => {
                RunState::Running
            }
            _ => RunState::Interrupted,
        }
    }
}

/// The supervising process's side of the heartbeat: beats once on start —
/// so the file exists before the run's first record does, and "no
/// heartbeat file" keeps meaning "written before heartbeats existed" — then
/// every interval on a background thread until dropped. Dropping it (the
/// verdict is written, or the supervisor unwinds) stops the thread; a
/// supervisor killed outright simply stops beating, which is the point.
pub struct Heartbeat {
    stop: Option<std::sync::mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Heartbeat {
    pub fn start(run_dir: &Path) -> Heartbeat {
        Self::start_every(run_dir, HEARTBEAT_INTERVAL)
    }

    pub fn start_every(run_dir: &Path, interval: std::time::Duration) -> Heartbeat {
        let path = run_dir.join(HEARTBEAT_FILE);
        beat(&path);
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let thread = std::thread::spawn(move || {
            // A stop message or a dropped sender both end the loop.
            while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                stopped.recv_timeout(interval)
            {
                beat(&path);
            }
        });
        Heartbeat {
            stop: Some(stop),
            thread: Some(thread),
        }
    }
}

impl Drop for Heartbeat {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// One beat: rewriting the file moves its mtime. The content (the beat's
/// own time) is for a human reading the directory; readers use the mtime.
/// Best-effort: a beat that cannot be written reads, in time, as a dead
/// supervisor — the conservative direction.
fn beat(path: &Path) {
    let _ = std::fs::write(path, format!("{}\n", now_rfc3339()));
}

/// The env-override names recorded in `meta.json`, sorted (BTreeMap order).
pub fn env_names(env: &BTreeMap<String, String>) -> Vec<String> {
    env.keys()
        .filter(|name| name.as_str() != INTERNAL_NEXTEST_PROFILE_ENV)
        .cloned()
        .collect()
}

/// Now, formatted RFC 3339 UTC with the `Z` suffix.
pub fn now_rfc3339() -> String {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .expect("RFC 3339 formatting of a UTC timestamp cannot fail")
}

pub struct Store {
    /// `.panoptest/`: the store root, holding `runs/` and the clock probe.
    store_dir: PathBuf,
    runs_dir: PathBuf,
}

pub struct ViolationsPage {
    pub items: Vec<String>,
    pub total: u64,
    pub next_offset: Option<u64>,
    pub truncated: bool,
}

static RUN_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn run_id_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\d{8}-\d{6}Z-\d+-\d{6,}$").expect("run id regex is valid"))
}

pub fn validate_run_id(run_id: &str) -> Result<(), StoreError> {
    if run_id_re().is_match(run_id) {
        Ok(())
    } else {
        Err(StoreError::InvalidRunId(run_id.to_string()))
    }
}

impl Store {
    /// Open the store for the repo rooted at `root` (the panoptest.toml dir).
    pub fn open(root: &Path) -> Store {
        Store {
            store_dir: root.join(".panoptest"),
            runs_dir: root.join(".panoptest").join("runs"),
        }
    }

    /// Sortable run id: `YYYYMMDD-HHMMSSZ-<pid>-<sequence>` (UTC). The fixed
    /// width process-local sequence makes parent and child runs unique even
    /// when a gate starts several in the same process and second.
    pub fn new_run_id() -> String {
        let now = OffsetDateTime::now_utc();
        let sequence = RUN_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        format!(
            "{:04}{:02}{:02}-{:02}{:02}{:02}Z-{}-{sequence:06}",
            now.year(),
            now.month() as u8,
            now.day(),
            now.hour(),
            now.minute(),
            now.second(),
            std::process::id()
        )
    }

    pub fn run_dir(&self, run_id: &str) -> PathBuf {
        // Never let a path-like caller value reach Path::join. Operations
        // that need a typed error call `checked_run_dir`; this public pointer
        // remains useful to reporters/tests while still being confined.
        match validate_run_id(run_id) {
            Ok(()) => self.runs_dir.join(run_id),
            Err(_) => self.runs_dir.join("__invalid_run_id__"),
        }
    }

    fn checked_run_dir(&self, run_id: &str) -> Result<PathBuf, StoreError> {
        validate_run_id(run_id)?;
        Ok(self.runs_dir.join(run_id))
    }

    /// Where the runner records the tool's pid for this run (may not exist:
    /// the write is best-effort and post-spawn).
    pub fn tool_pid_path(&self, run_id: &str) -> PathBuf {
        self.run_dir(run_id).join(TOOL_PID_FILE)
    }

    /// The mtime of a run's heartbeat file; `None` when it has none (a
    /// record from before 0.5) or it cannot be read.
    pub fn heartbeat(&self, run_id: &str) -> Option<OffsetDateTime> {
        let modified = self
            .run_dir(run_id)
            .join(HEARTBEAT_FILE)
            .metadata()
            .ok()?
            .modified()
            .ok()?;
        Some(OffsetDateTime::from(modified))
    }

    /// [`RunRecord::state`] with this store's heartbeat for the run — the
    /// one liveness test every reader that did not spawn the run uses,
    /// pruning included.
    pub fn run_state(&self, record: &RunRecord, clock: &StoreClock) -> RunState {
        record.state(clock, self.heartbeat(&record.run_id))
    }

    /// Read the time by the store filesystem's clock: rewrite the probe
    /// file at the store root and read back its mtime, which the same
    /// clock that stamps every heartbeat has just stamped. One probe per
    /// reading call (`runs`, `show`, `run_status`, `prune`), never per run.
    /// Falls back to the wall clock alone when the probe cannot be written
    /// or read — a read-only store, or no store yet. The rewrite replaces
    /// the file's contents in place (no rename), so it also works on
    /// Windows while another reader holds the file open.
    pub fn clock(&self) -> StoreClock {
        let wall = OffsetDateTime::now_utc();
        let probe = self.store_dir.join(CLOCK_PROBE_FILE);
        let filesystem = std::fs::write(&probe, format!("{}\n", now_rfc3339()))
            .ok()
            .and_then(|()| probe.metadata().ok())
            .and_then(|meta| meta.modified().ok())
            .map(OffsetDateTime::from);
        StoreClock { wall, filesystem }
    }

    /// Atomically reserve a unique run directory and create its artifacts
    /// child. Directory creation, not probability, is the final collision
    /// check.
    pub fn allocate_run_dir(&self) -> Result<(String, PathBuf), StoreError> {
        self.allocate_run_dir_from(Self::new_run_id)
    }

    /// [`Store::allocate_run_dir`] drawing ids from `next_id` (tests feed
    /// a taken id to force the collision path).
    fn allocate_run_dir_from(
        &self,
        mut next_id: impl FnMut() -> String,
    ) -> Result<(String, PathBuf), StoreError> {
        std::fs::create_dir_all(&self.runs_dir)
            .map_err(|e| StoreError::Io(self.runs_dir.clone(), e))?;
        for _ in 0..1024 {
            let run_id = next_id();
            let dir = self.runs_dir.join(&run_id);
            match std::fs::create_dir(&dir) {
                Ok(()) => {
                    let artifacts = dir.join("artifacts");
                    if let Err(e) = std::fs::create_dir(&artifacts) {
                        let _ = std::fs::remove_dir(&dir);
                        return Err(StoreError::Io(artifacts, e));
                    }
                    return Ok((run_id, dir));
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(StoreError::Io(dir, e)),
            }
        }
        Err(StoreError::Io(
            self.runs_dir.clone(),
            std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "could not reserve a unique run id after 1024 attempts",
            ),
        ))
    }

    /// Create a run directory for a caller-supplied valid id. This is useful
    /// for deterministic fixtures; production runs use `allocate_run_dir`.
    pub fn create_run_dir(&self, run_id: &str) -> Result<PathBuf, StoreError> {
        let dir = self.checked_run_dir(run_id)?;
        std::fs::create_dir_all(dir.join("artifacts"))
            .map_err(|e| StoreError::Io(dir.clone(), e))?;
        Ok(dir)
    }

    pub fn write_record(&self, record: &RunRecord) -> Result<(), StoreError> {
        let dir = self.checked_run_dir(&record.run_id)?;
        if let Some(verdict) = &record.verdict
            && verdict.violations_total == verdict.violations.len() as u64
        {
            write_violations(&dir.join(VIOLATIONS_FILE), &verdict.violations)?;
        }
        let path = dir.join("meta.json");
        let mut stored = record.clone();
        if let Some(verdict) = &mut stored.verdict {
            bound_preview(&mut verdict.violations);
        }
        if let RunTarget::Gate { members, .. } = &mut stored.target {
            for member in members {
                if let Some(verdict) = &mut member.verdict {
                    // Child ids are the retrieval cursor for member detail;
                    // do not multiply the parent status preview per member.
                    verdict.violations.clear();
                }
            }
        }
        let json =
            serde_json::to_string_pretty(&stored).expect("RunRecord serialization cannot fail");
        atomic_write(&path, json.as_bytes())
    }

    pub fn read_record(&self, run_id: &str) -> Result<RunRecord, StoreError> {
        let dir = self.checked_run_dir(run_id)?;
        if !dir.is_dir() {
            return Err(StoreError::UnknownRun(run_id.to_string()));
        }
        let path = dir.join("meta.json");
        let text = std::fs::read_to_string(&path)
            .map_err(|e| StoreError::Corrupt(run_id.to_string(), e.to_string()))?;
        let record: RunRecord = serde_json::from_str(&text)
            .map_err(|e| StoreError::Corrupt(run_id.to_string(), e.to_string()))?;
        if record.schema != 1 {
            return Err(StoreError::Corrupt(
                run_id.to_string(),
                format!(
                    "unsupported run-record schema {} (expected 1)",
                    record.schema
                ),
            ));
        }
        if record.run_id != run_id {
            return Err(StoreError::Corrupt(
                run_id.to_string(),
                format!("record names run id `{}`", record.run_id),
            ));
        }
        Ok(record)
    }

    /// Read a record and hydrate its full immutable violation list for
    /// explicit CLI JSON/compact rendering.
    pub fn read_record_full(&self, run_id: &str) -> Result<RunRecord, StoreError> {
        let mut record = self.read_record(run_id)?;
        if let Some(verdict) = &mut record.verdict {
            verdict.violations = read_all_violations(
                &self.checked_run_dir(run_id)?.join(VIOLATIONS_FILE),
                verdict.violations_total,
                run_id,
            )?;
        }
        if let RunTarget::Gate { members, .. } = &mut record.target {
            for member in members {
                if let Some(child_id) = &member.run_id {
                    let mut child = self.read_record(child_id)?;
                    if child.parent_run_id.as_deref() != Some(run_id)
                        || child.target_name() != member.suite
                    {
                        return Err(StoreError::Corrupt(
                            run_id.to_string(),
                            format!(
                                "gate member `{}` does not match child `{child_id}`",
                                member.suite
                            ),
                        ));
                    }
                    if let Some(verdict) = &mut child.verdict {
                        verdict.violations = read_all_violations(
                            &self.checked_run_dir(child_id)?.join(VIOLATIONS_FILE),
                            verdict.violations_total,
                            child_id,
                        )?;
                    }
                    member.verdict = child.verdict;
                }
            }
        }
        Ok(record)
    }

    /// Read an item- and byte-bounded page directly from the JSONL sidecar.
    pub fn read_violations_page(
        &self,
        run_id: &str,
        offset: u64,
        limit: usize,
        max_bytes: usize,
    ) -> Result<ViolationsPage, StoreError> {
        let record = self.read_record(run_id)?;
        let total = record
            .verdict
            .as_ref()
            .map(|verdict| verdict.violations_total)
            .unwrap_or(0);
        if offset > total {
            return Err(StoreError::Corrupt(
                run_id.to_string(),
                format!("violation offset {offset} exceeds total {total}"),
            ));
        }
        // `offset > total` was refused above, so this covers total == 0.
        if offset == total {
            return Ok(ViolationsPage {
                items: Vec::new(),
                total,
                next_offset: None,
                truncated: false,
            });
        }
        let path = self.checked_run_dir(run_id)?.join(VIOLATIONS_FILE);
        let file = std::fs::File::open(&path)
            .map_err(|e| StoreError::Corrupt(run_id.to_string(), e.to_string()))?;
        let mut items = Vec::new();
        let mut payload_bytes = 0usize;
        let mut consumed = offset;
        let mut truncated = false;
        let skip = usize::try_from(offset).map_err(|_| {
            StoreError::Corrupt(
                run_id.to_string(),
                "violation offset is too large".to_string(),
            )
        })?;
        for line in BufReader::new(file).lines().skip(skip) {
            if items.len() >= limit {
                break;
            }
            if consumed >= total {
                return Err(StoreError::Corrupt(
                    run_id.to_string(),
                    "violations.jsonl contains more entries than meta.json records".to_string(),
                ));
            }
            let line = line.map_err(|e| StoreError::Corrupt(run_id.to_string(), e.to_string()))?;
            let mut item: String = serde_json::from_str(&line)
                .map_err(|e| StoreError::Corrupt(run_id.to_string(), e.to_string()))?;
            let remaining = max_bytes.saturating_sub(payload_bytes);
            if item.len() > remaining {
                truncated = true;
                if items.is_empty() {
                    let take = floor_char_boundary(&item, remaining);
                    item.truncate(take);
                    items.push(item);
                    consumed += 1;
                }
                break;
            }
            payload_bytes += item.len();
            items.push(item);
            consumed += 1;
        }
        if !truncated && items.len() < limit && consumed < total {
            return Err(StoreError::Corrupt(
                run_id.to_string(),
                "violations.jsonl ended before its recorded total".to_string(),
            ));
        }
        Ok(ViolationsPage {
            items,
            total,
            next_offset: (consumed < total).then_some(consumed),
            truncated,
        })
    }

    /// Stored run ids, newest first (ids sort chronologically).
    pub fn list(&self) -> Result<Vec<String>, StoreError> {
        let entries = match std::fs::read_dir(&self.runs_dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(StoreError::Io(self.runs_dir.clone(), e)),
        };
        let mut ids: Vec<String> = entries
            .filter_map(|e| e.ok())
            .filter(|e| e.path().is_dir())
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|id| validate_run_id(id).is_ok())
            .collect();
        ids.sort_unstable_by(|a, b| b.cmp(a));
        Ok(ids)
    }

    /// Top-level runs only; gate children are displayed and retained through
    /// their parent.
    pub fn list_roots(&self) -> Result<Vec<String>, StoreError> {
        Ok(self
            .list()?
            .into_iter()
            .filter(|id| {
                self.read_record(id)
                    .map(|record| record.parent_run_id.is_none())
                    .unwrap_or(true)
            })
            .collect())
    }

    /// Prune to the newest `retention` runs. `protect` (the run being
    /// started) is never pruned; neither is any run that still reads live
    /// ([`Store::run_state`]: a fresh heartbeat, or a young heartbeat-less
    /// record) — its verdict may yet land. Judged by [`Store::clock`].
    pub fn prune(&self, retention: u32, protect: &str) {
        self.prune_at(retention, protect, &self.clock());
    }

    /// [`Store::prune`] at a given clock (tests inject skew here).
    ///
    /// A run whose liveness rests on its heartbeat is deleted only on a
    /// second observation ([`Store::heartbeat_death_confirmed`]): one
    /// stale-looking reading may be a clock that is wrong, and deleting a
    /// live run's directory cannot be undone. Without a filesystem reading
    /// such a run is never deleted at all. Finished runs, and heartbeat-less
    /// runs from before 0.5, keep their one-observation rules.
    pub fn prune_at(&self, retention: u32, protect: &str, clock: &StoreClock) {
        let Ok(ids) = self.list() else { return };
        let roots: Vec<String> = ids
            .iter()
            .filter(|id| {
                self.read_record(id)
                    .map(|record| record.parent_run_id.is_none())
                    .unwrap_or(true)
            })
            .cloned()
            .collect();
        let mtime_now = clock.mtime_now();
        for id in roots.iter().skip(retention as usize) {
            if id == protect {
                continue;
            }
            let record = self.read_record(id).ok();
            let finished = record
                .as_ref()
                .is_some_and(|record| record.state(clock, None) == RunState::Finished);
            let prunable = if finished {
                true
            } else {
                match (self.heartbeat(id), &record) {
                    (Some(beat), _) => self.heartbeat_death_confirmed(id, beat, clock),
                    (None, Some(record)) => record.state(clock, None) == RunState::Interrupted,
                    // No readable meta and no heartbeat: fall back to the
                    // directory's mtime for the grace check, so a mid-write
                    // run is still safe.
                    (None, None) => dir_age_secs(&self.run_dir(id), mtime_now)
                        .is_some_and(|age| age >= LIVE_GRACE_SECS),
                }
            };
            if prunable {
                for child_id in &ids {
                    let is_child = self
                        .read_record(child_id)
                        .ok()
                        .and_then(|record| record.parent_run_id)
                        .as_deref()
                        == Some(id.as_str());
                    if is_child {
                        let _ = std::fs::remove_dir_all(self.run_dir(child_id));
                    }
                }
                // Concurrent pruning may have won the race; nothing to do.
                let _ = std::fs::remove_dir_all(self.run_dir(id));
            }
        }
    }
}

impl Store {
    /// Whether a run's heartbeat has been seen stale, and UNCHANGED, on two
    /// observations at least [`HEARTBEAT_STALE_SECS`] apart by the store
    /// filesystem's clock. The first stale sighting only records a
    /// candidacy ([`PRUNE_CANDIDATE_FILE`]); any later beat — the mtime no
    /// longer equals the recorded one — re-arms it, and a fresh heartbeat
    /// clears it. A live supervisor beats every [`HEARTBEAT_INTERVAL`], so
    /// it cannot leave the mtime untouched for that long: whoever stamps
    /// the mtimes and however skewed any clock is, an unchanged heartbeat
    /// across the window is a dead one. Both observations are filesystem
    /// time, so without a filesystem reading this never confirms.
    fn heartbeat_death_confirmed(
        &self,
        run_id: &str,
        beat: OffsetDateTime,
        clock: &StoreClock,
    ) -> bool {
        let marker = self.run_dir(run_id).join(PRUNE_CANDIDATE_FILE);
        let Some(now) = clock.filesystem else {
            return false;
        };
        if (now - beat).whole_seconds() <= HEARTBEAT_STALE_SECS {
            let _ = std::fs::remove_file(&marker);
            return false;
        }
        let Ok(beat_text) = beat.format(&Rfc3339) else {
            return false;
        };
        let recorded = std::fs::read_to_string(&marker)
            .ok()
            .and_then(|text| serde_json::from_str::<PruneCandidate>(&text).ok())
            .and_then(|candidate| {
                let seen = OffsetDateTime::parse(&candidate.seen_at, &Rfc3339).ok()?;
                Some((candidate.heartbeat, seen))
            });
        match recorded {
            Some((heartbeat, seen)) if heartbeat == beat_text => {
                (now - seen).whole_seconds() >= HEARTBEAT_STALE_SECS
            }
            // First sighting, a heartbeat that moved, or an unreadable
            // marker: (re-)arm and wait for the second observation.
            _ => {
                if let Ok(seen_at) = now.format(&Rfc3339) {
                    let candidate = PruneCandidate {
                        heartbeat: beat_text,
                        seen_at,
                    };
                    let json = serde_json::to_string(&candidate)
                        .expect("PruneCandidate serialization cannot fail");
                    let _ = std::fs::write(&marker, json);
                }
                false
            }
        }
    }
}

fn bound_preview(violations: &mut Vec<String>) {
    let mut bytes = 0usize;
    violations.truncate(STATUS_PREVIEW_ITEMS);
    violations.retain(|item| {
        let next = bytes.saturating_add(item.len());
        if next > STATUS_PREVIEW_BYTES {
            false
        } else {
            bytes = next;
            true
        }
    });
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), StoreError> {
    let mut file = AtomicWriteFile::options()
        .open(path)
        .map_err(|e| StoreError::Io(path.to_path_buf(), e))?;
    file.write_all(bytes)
        .map_err(|e| StoreError::Io(path.to_path_buf(), e))?;
    file.commit()
        .map_err(|e| StoreError::Io(path.to_path_buf(), e))
}

/// Largest index `<= index` on a char boundary of `value`. A search, not a
/// decrementing loop: nothing here can spin.
fn floor_char_boundary(value: &str, index: usize) -> usize {
    (0..=index.min(value.len()))
        .rev()
        .find(|&i| value.is_char_boundary(i))
        .unwrap_or(0)
}

fn write_violations(path: &Path, violations: &[String]) -> Result<(), StoreError> {
    let mut bytes = Vec::new();
    for violation in violations {
        serde_json::to_writer(&mut bytes, violation).expect("String serialization cannot fail");
        bytes.push(b'\n');
    }
    atomic_write(path, &bytes)
}

fn read_all_violations(
    path: &Path,
    expected: u64,
    run_id: &str,
) -> Result<Vec<String>, StoreError> {
    if expected == 0 {
        return Ok(Vec::new());
    }
    let file = std::fs::File::open(path)
        .map_err(|e| StoreError::Corrupt(run_id.to_string(), e.to_string()))?;
    let mut violations = Vec::new();
    for line in BufReader::new(file).lines() {
        let line = line.map_err(|e| StoreError::Corrupt(run_id.to_string(), e.to_string()))?;
        let value = serde_json::from_str(&line)
            .map_err(|e| StoreError::Corrupt(run_id.to_string(), e.to_string()))?;
        violations.push(value);
    }
    if violations.len() as u64 != expected {
        return Err(StoreError::Corrupt(
            run_id.to_string(),
            format!(
                "violations.jsonl contains {} entries; meta.json records {expected}",
                violations.len()
            ),
        ));
    }
    Ok(violations)
}

fn dir_age_secs(dir: &Path, now: OffsetDateTime) -> Option<i64> {
    let modified = dir.metadata().ok()?.modified().ok()?;
    let modified = OffsetDateTime::from(modified);
    Some((now - modified).whole_seconds())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::scratch::Scratch;
    use crate::verdict::{Counts, Evidence, Verdict, VerdictKind};
    use time::Duration;

    fn record(started: OffsetDateTime, finished: bool) -> RunRecord {
        RunRecord {
            schema: 1,
            run_id: "20260816-120000Z-1-000001".to_string(),
            parent_run_id: None,
            target: RunTarget::Suite {
                name: "s".to_string(),
                argv: vec!["true".to_string()],
                cwd: ".".to_string(),
                env_names: Vec::new(),
            },
            // Fixtures predate provenance deliberately: `None` is the
            // shape a pre-0.3 record deserializes to, and these assert the
            // rest of the view still renders without it.
            context: None,
            started: started.format(&Rfc3339).unwrap(),
            finished: finished.then(now_rfc3339),
            duration_secs: finished.then_some(1.0),
            tool_exit: finished.then_some(0),
            verdict: finished.then(|| Verdict {
                kind: VerdictKind::Met,
                reason: None,
                evidence: Evidence::Strong,
                counts: Counts::default(),
                violations_total: 0,
                violations: Vec::new(),
            }),
        }
    }

    #[test]
    fn run_ids_are_sortable_and_shaped() {
        let id = Store::new_run_id();
        // YYYYMMDD-HHMMSSZ-<pid>
        assert_eq!(&id[8..9], "-");
        assert_eq!(&id[15..17], "Z-");
        assert!(id[..8].chars().all(|c| c.is_ascii_digit()));
    }

    /// A record with no heartbeat file — written before 0.5 — keeps the
    /// age rule exactly.
    #[test]
    fn a_heartbeatless_record_follows_the_age_rule() {
        let now = OffsetDateTime::now_utc();
        let clock = StoreClock::wall_only(now);
        assert_eq!(record(now, true).state(&clock, None), RunState::Finished);
        assert_eq!(record(now, false).state(&clock, None), RunState::Running);
        let old = now - Duration::hours(2);
        assert_eq!(
            record(old, false).state(&clock, None),
            RunState::Interrupted
        );
        // Unparseable start stamp: never presented as anything but interrupted.
        let mut broken = record(now, false);
        broken.started = "not-a-timestamp".to_string();
        assert_eq!(broken.state(&clock, None), RunState::Interrupted);
        // Only a finish stamp AND a verdict make a verdict; either alone
        // is a run still going (young) or one that died (old).
        let mut unstamped = record(now, true);
        unstamped.finished = None;
        assert_eq!(unstamped.state(&clock, None), RunState::Running);
        let mut verdictless = record(old, true);
        verdictless.verdict = None;
        assert_eq!(verdictless.state(&clock, None), RunState::Interrupted);
        // The grace boundary: exactly LIVE_GRACE_SECS old is past it.
        let edge = record(now - Duration::seconds(LIVE_GRACE_SECS), false);
        assert_eq!(edge.state(&clock, None), RunState::Interrupted);
        let inside = record(now - Duration::seconds(LIVE_GRACE_SECS - 1), false);
        assert_eq!(inside.state(&clock, None), RunState::Running);
    }

    /// The heartbeat decides, whatever the run's age. Discriminates against
    /// the age rule both ways: a young run whose supervisor died read
    /// `running` for up to an hour, and a live run past the hour read
    /// `interrupted`.
    #[test]
    fn the_heartbeat_decides_liveness_whatever_the_age() {
        let now = OffsetDateTime::now_utc();
        let clock = StoreClock::wall_only(now);
        let young = record(now - Duration::minutes(5), false);
        let stale = now - Duration::seconds(HEARTBEAT_STALE_SECS + 1);
        assert_eq!(young.state(&clock, Some(stale)), RunState::Interrupted);
        let long = record(now - Duration::hours(8), false);
        let fresh = now - Duration::seconds(10);
        assert_eq!(long.state(&clock, Some(fresh)), RunState::Running);
        // The threshold itself still reads live.
        let edge = now - Duration::seconds(HEARTBEAT_STALE_SECS);
        assert_eq!(young.state(&clock, Some(edge)), RunState::Running);
        // Two minutes, by literal rather than by the constant: a beat a
        // full minute late (an NFS attribute cache's default ceiling) plus
        // a delayed thread still reads live.
        let late = now - Duration::seconds(119);
        assert_eq!(young.state(&clock, Some(late)), RunState::Running);
        let dead = now - Duration::seconds(121);
        assert_eq!(young.state(&clock, Some(dead)), RunState::Interrupted);
        // A finished record is finished, beating or not.
        assert_eq!(
            record(now, true).state(&clock, Some(stale)),
            RunState::Finished
        );
    }

    #[test]
    fn env_names_are_names_only_and_sorted() {
        let mut env = BTreeMap::new();
        env.insert("Z_TOKEN".to_string(), "hunter2".to_string());
        env.insert("A_FLAG".to_string(), "1".to_string());
        env.insert(
            INTERNAL_NEXTEST_PROFILE_ENV.to_string(),
            "default".to_string(),
        );
        assert_eq!(env_names(&env), vec!["A_FLAG", "Z_TOKEN"]);
        // The record type has no field that could carry a value; serialize a
        // record and pin that the secret value cannot appear.
        let mut rec = record(OffsetDateTime::now_utc(), true);
        let RunTarget::Suite {
            env_names: names, ..
        } = &mut rec.target
        else {
            unreachable!()
        };
        *names = env_names(&env);
        let json = serde_json::to_string(&rec).unwrap();
        assert!(json.contains("Z_TOKEN"));
        assert!(!json.contains("hunter2"));
    }

    #[test]
    fn run_ids_are_confined_and_violation_storage_is_bounded() {
        let root = std::env::temp_dir().join(format!(
            "panoptest-store-bounds-{}-{}",
            std::process::id(),
            RUN_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let store = Store::open(&root);
        assert!(matches!(
            store.read_record("../escape"),
            Err(StoreError::InvalidRunId(_))
        ));
        assert!(!store.run_dir("../escape").ends_with("escape"));

        let (run_id, _) = store.allocate_run_dir().unwrap();
        let mut rec = record(OffsetDateTime::now_utc(), true);
        rec.run_id = run_id.clone();
        let violations: Vec<String> = (0..12).map(|index| format!("failure-{index}")).collect();
        let verdict = rec.verdict.as_mut().unwrap();
        verdict.kind = VerdictKind::Violated;
        verdict.violations_total = violations.len() as u64;
        verdict.violations = violations.clone();
        store.write_record(&rec).unwrap();

        let preview = store.read_record(&run_id).unwrap();
        assert_eq!(
            preview.verdict.unwrap().violations.len(),
            STATUS_PREVIEW_ITEMS
        );
        let full = store.read_record_full(&run_id).unwrap();
        assert_eq!(full.verdict.unwrap().violations, violations);
        let page = store.read_violations_page(&run_id, 3, 4, 4096).unwrap();
        assert_eq!(page.items, violations[3..7]);
        assert_eq!(page.total, 12);
        assert_eq!(page.next_offset, Some(7));
        assert!(!page.truncated);
        let _ = std::fs::remove_dir_all(root);
    }

    /// Write a heartbeat file for `run_id` stamped `at`, the way a
    /// supervisor's last beat would have left it.
    fn set_heartbeat(store: &Store, run_id: &str, at: OffsetDateTime) {
        let path = store.run_dir(run_id).join(HEARTBEAT_FILE);
        std::fs::write(&path, "beat\n").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(std::time::SystemTime::from(at))
            .unwrap();
    }

    fn seed(store: &Store, run_id: &str, started: OffsetDateTime, finished: bool) {
        store.create_run_dir(run_id).unwrap();
        let mut rec = record(started, finished);
        rec.run_id = run_id.to_string();
        store.write_record(&rec).unwrap();
    }

    /// The store reads the heartbeat from the run directory's own file.
    #[test]
    fn run_state_reads_the_heartbeat_file() {
        let scratch = Scratch::outside_repo("store-heartbeat-state");
        let store = Store::open(scratch.path());
        let now = OffsetDateTime::now_utc();

        let stopped = "20260101-000000Z-1-000001";
        seed(&store, stopped, now - Duration::minutes(10), false);
        set_heartbeat(&store, stopped, now - Duration::minutes(3));
        let rec = store.read_record(stopped).unwrap();
        assert_eq!(
            store.run_state(&rec, &StoreClock::wall_only(now)),
            RunState::Interrupted
        );

        let long = "20260101-000000Z-1-000002";
        seed(&store, long, now - Duration::hours(8), false);
        set_heartbeat(&store, long, now - Duration::seconds(5));
        let rec = store.read_record(long).unwrap();
        assert_eq!(
            store.run_state(&rec, &StoreClock::wall_only(now)),
            RunState::Running
        );

        let legacy = "20260101-000000Z-1-000003";
        seed(&store, legacy, now - Duration::minutes(10), false);
        let rec = store.read_record(legacy).unwrap();
        assert_eq!(store.heartbeat(legacy), None);
        assert_eq!(
            store.run_state(&rec, &StoreClock::wall_only(now)),
            RunState::Running
        );
    }

    /// Prune uses the same liveness test: a run past the hour whose
    /// heartbeat is fresh is still producing evidence and must keep its
    /// directory. Discriminates against the age rule, which deleted it.
    /// A stale heartbeat and a heartbeat-less old record stay prunable.
    #[test]
    fn prune_never_removes_a_run_whose_heartbeat_is_fresh() {
        let scratch = Scratch::outside_repo("store-heartbeat-prune");
        let store = Store::open(scratch.path());
        let now = OffsetDateTime::now_utc();
        let beating = "20260101-000000Z-1-000001";
        let stale = "20260101-000000Z-1-000002";
        let legacy = "20260101-000000Z-1-000003";
        let newest = "20260101-000000Z-1-000009";
        for id in [beating, stale, legacy] {
            seed(&store, id, now - Duration::hours(8), false);
        }
        set_heartbeat(&store, beating, now - Duration::seconds(5));
        set_heartbeat(&store, stale, now - Duration::minutes(30));
        seed(&store, newest, now, true);

        // A stale heartbeat goes on the second observation, one window on.
        let first = store.clock();
        let later = StoreClock {
            filesystem: first
                .filesystem
                .map(|t| t + Duration::seconds(HEARTBEAT_STALE_SECS)),
            ..first
        };
        store.prune_at(1, "20260101-000000Z-1-000010", &first);
        store.prune_at(1, "20260101-000000Z-1-000010", &later);
        assert!(store.run_dir(beating).is_dir(), "a beating run was pruned");
        assert!(!store.run_dir(stale).exists());
        assert!(!store.run_dir(legacy).exists());
        assert!(store.run_dir(newest).is_dir());
    }

    /// A heartbeat is judged by the clock that stamped it. The reader's
    /// wall clock here runs 300 s ahead of the filesystem's — the skew
    /// measured on a VM guest reading a host-shared store, the other way
    /// round. Discriminates against comparing the mtime with the wall
    /// clock, which read this live run (beat 10 s ago, by the filesystem)
    /// as 310 s stale: interrupted, and prunable.
    #[test]
    fn a_heartbeat_is_judged_by_the_filesystems_clock_not_the_readers() {
        let fs_now = OffsetDateTime::now_utc();
        let young = record(fs_now - Duration::minutes(5), false);
        let ahead = StoreClock {
            wall: fs_now + Duration::seconds(300),
            filesystem: Some(fs_now),
        };
        let beat = fs_now - Duration::seconds(10);
        assert_eq!(young.state(&ahead, Some(beat)), RunState::Running);
        // A reader behind the filesystem still sees a dead run as dead.
        let behind = StoreClock {
            wall: fs_now - Duration::seconds(300),
            filesystem: Some(fs_now),
        };
        let dead = fs_now - Duration::seconds(HEARTBEAT_STALE_SECS + 30);
        assert_eq!(young.state(&behind, Some(dead)), RunState::Interrupted);
        // A legacy record's `started` is a wall-clock stamp, so the age
        // rule stays on the wall clock: 58 minutes by the filesystem is 63
        // by this reader, past the hour.
        let legacy = record(fs_now - Duration::minutes(58), false);
        assert_eq!(legacy.state(&ahead, None), RunState::Interrupted);
    }

    /// The probe lives at the store root, outside `runs/`, and reads back a
    /// filesystem time; a store where it cannot be written (here, a
    /// directory squats on its name — portable, unlike a read-only mount)
    /// falls back to the wall clock alone.
    #[test]
    fn the_clock_probe_reads_the_store_filesystem_or_falls_back() {
        let scratch = Scratch::outside_repo("store-clock-probe");
        let store = Store::open(scratch.path());
        store.allocate_run_dir().unwrap();
        let clock = store.clock();
        let fs_now = clock
            .filesystem
            .expect("a writable store has a filesystem clock");
        assert!(
            (fs_now - clock.wall).whole_seconds().abs() < 60,
            "a local filesystem agrees with the wall clock: {clock:?}"
        );
        let probe = scratch.path().join(".panoptest").join(CLOCK_PROBE_FILE);
        assert!(probe.is_file());
        assert_eq!(store.list().unwrap().len(), 1, "the probe is not a run");

        std::fs::remove_file(&probe).unwrap();
        std::fs::create_dir(&probe).unwrap();
        let clock = store.clock();
        assert_eq!(clock.filesystem, None);
        assert_eq!(clock.mtime_now(), clock.wall);
    }

    /// Prune under reader skew: a run beating by the filesystem's clock is
    /// kept however far ahead the pruner's wall clock runs. Discriminates
    /// against the wall-clock comparison, which deleted it.
    #[test]
    fn prune_never_deletes_a_live_run_under_reader_skew() {
        let scratch = Scratch::outside_repo("store-prune-skew");
        let store = Store::open(scratch.path());
        let now = OffsetDateTime::now_utc();
        let beating = "20260101-000000Z-1-000001";
        let newest = "20260101-000000Z-1-000009";
        seed(&store, beating, now - Duration::hours(8), false);
        seed(&store, newest, now, true);
        let probe = store.clock();
        let fs_now = probe.filesystem.unwrap();
        set_heartbeat(&store, beating, fs_now - Duration::seconds(10));
        let ahead = StoreClock {
            wall: fs_now + Duration::seconds(300),
            ..probe
        };
        store.prune_at(1, "20260101-000000Z-1-000010", &ahead);
        assert!(store.run_dir(beating).is_dir(), "a live run was pruned");
    }

    /// With no filesystem clock (a read-only store), a heartbeat-stale run
    /// is never deleted: by the wall clock alone, stale may only be skew.
    /// A finished run and a heartbeat-less legacy run keep their rules.
    #[test]
    fn prune_without_a_filesystem_clock_never_deletes_on_a_heartbeat() {
        let scratch = Scratch::outside_repo("store-prune-wall-only");
        let store = Store::open(scratch.path());
        let now = OffsetDateTime::now_utc();
        let stale = "20260101-000000Z-1-000001";
        let legacy = "20260101-000000Z-1-000002";
        let finished = "20260101-000000Z-1-000003";
        let newest = "20260101-000000Z-1-000009";
        seed(&store, stale, now - Duration::hours(8), false);
        set_heartbeat(&store, stale, now - Duration::hours(7));
        seed(&store, legacy, now - Duration::hours(8), false);
        seed(&store, finished, now - Duration::hours(8), true);
        seed(&store, newest, now, true);
        let wall_only = StoreClock::wall_only(now + Duration::hours(1));
        store.prune_at(1, "20260101-000000Z-1-000010", &wall_only);
        store.prune_at(1, "20260101-000000Z-1-000010", &wall_only);
        assert!(
            store.run_dir(stale).is_dir(),
            "deleted on a wall-clock reading"
        );
        assert!(!store.run_dir(legacy).exists());
        assert!(!store.run_dir(finished).exists());
    }

    fn at_fs(base: &StoreClock, offset_secs: i64) -> StoreClock {
        StoreClock {
            filesystem: base.filesystem.map(|t| t + Duration::seconds(offset_secs)),
            ..*base
        }
    }

    /// A dead run goes only on the second observation, a full stale window
    /// after the first. Discriminates against a one-reading prune, which
    /// deleted it on the first stale sighting.
    #[test]
    fn prune_deletes_a_dead_run_only_on_a_second_observation() {
        let scratch = Scratch::outside_repo("store-prune-second-look");
        let store = Store::open(scratch.path());
        let now = OffsetDateTime::now_utc();
        let dead = "20260101-000000Z-1-000001";
        let newest = "20260101-000000Z-1-000009";
        let protect = "20260101-000000Z-1-000010";
        seed(&store, dead, now - Duration::hours(8), false);
        set_heartbeat(&store, dead, now - Duration::minutes(30));
        seed(&store, newest, now, true);
        let t0 = store.clock();

        store.prune_at(1, protect, &t0);
        assert!(
            store.run_dir(dead).is_dir(),
            "deleted on the first sighting"
        );
        assert!(store.run_dir(dead).join(PRUNE_CANDIDATE_FILE).is_file());
        store.prune_at(1, protect, &at_fs(&t0, HEARTBEAT_STALE_SECS - 1));
        assert!(store.run_dir(dead).is_dir(), "deleted inside the window");
        store.prune_at(1, protect, &at_fs(&t0, HEARTBEAT_STALE_SECS));
        assert!(!store.run_dir(dead).exists(), "a confirmed dead run stayed");
    }

    /// The guard is skew-proof: here the pruner's filesystem reading is
    /// itself an hour wrong, so every heartbeat looks stale. A supervisor
    /// that keeps beating moves the mtime between observations, and the
    /// candidacy re-arms instead of confirming; a fresh heartbeat clears it.
    #[test]
    fn a_beating_run_survives_a_wrong_clock_and_clears_its_candidacy() {
        let scratch = Scratch::outside_repo("store-prune-moving-beat");
        let store = Store::open(scratch.path());
        let now = OffsetDateTime::now_utc();
        let live = "20260101-000000Z-1-000001";
        let newest = "20260101-000000Z-1-000009";
        let protect = "20260101-000000Z-1-000010";
        seed(&store, live, now - Duration::hours(8), false);
        seed(&store, newest, now, true);
        let wrong = at_fs(&store.clock(), 3600);

        let mut beat = now;
        for step in 0..5 {
            set_heartbeat(&store, live, beat);
            store.prune_at(1, protect, &at_fs(&wrong, step * HEARTBEAT_STALE_SECS));
            assert!(store.run_dir(live).is_dir(), "a beating run was pruned");
            beat += Duration::seconds(30);
        }
        assert!(store.run_dir(live).join(PRUNE_CANDIDATE_FILE).is_file());
        // Judged fresh by a right clock, the candidacy is withdrawn.
        set_heartbeat(&store, live, store.clock().filesystem.unwrap());
        store.prune_at(1, protect, &store.clock());
        assert!(!store.run_dir(live).join(PRUNE_CANDIDATE_FILE).exists());
        assert!(store.run_dir(live).is_dir());
    }

    /// The supervisor's side: the file exists the moment the guard does,
    /// keeps moving while it lives, and stops moving once it is dropped.
    #[test]
    fn the_heartbeat_beats_until_dropped() {
        let scratch = Scratch::outside_repo("store-heartbeat-thread");
        let store = Store::open(scratch.path());
        let id = "20260101-000000Z-1-000001";
        let dir = store.create_run_dir(id).unwrap();
        let long_ago = OffsetDateTime::now_utc() - Duration::hours(1);

        let heartbeat = Heartbeat::start_every(&dir, std::time::Duration::from_millis(10));
        assert!(
            store.heartbeat(id).is_some(),
            "the first beat is synchronous"
        );
        set_heartbeat(&store, id, long_ago);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while store.heartbeat(id).unwrap() <= long_ago {
            assert!(
                std::time::Instant::now() < deadline,
                "the heartbeat never beat"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        drop(heartbeat);
        set_heartbeat(&store, id, long_ago);
        std::thread::sleep(std::time::Duration::from_millis(100));
        // Not equality: some filesystems round mtimes (NTFS to 100 ns).
        assert!(
            store.heartbeat(id).unwrap() < long_ago + Duration::seconds(1),
            "a dropped heartbeat still beat"
        );
    }

    /// Record stamps are RFC 3339 in UTC, `Z`-suffixed, and now.
    #[test]
    fn now_rfc3339_is_utc_rfc3339_with_z() {
        let before = OffsetDateTime::now_utc();
        let stamp = now_rfc3339();
        let after = OffsetDateTime::now_utc();
        assert!(stamp.ends_with('Z'), "{stamp}");
        let parsed = OffsetDateTime::parse(&stamp, &Rfc3339).unwrap();
        assert!(before <= parsed && parsed <= after, "{stamp}");
    }

    /// A taken id is retried, not fatal; any other failure is reported at
    /// once with its own kind and the run dir's path.
    #[test]
    fn allocation_retries_a_taken_id_and_reports_any_other_error() {
        let scratch = Scratch::outside_repo("store-allocate");
        let store = Store::open(scratch.path());
        let taken = "20260101-000000Z-1-000001";
        let fresh = "20260101-000000Z-1-000002";
        store.create_run_dir(taken).unwrap();
        let mut ids = [taken, fresh].into_iter().map(String::from);
        let (id, dir) = store.allocate_run_dir_from(|| ids.next().unwrap()).unwrap();
        assert_eq!(id, fresh);
        assert!(dir.join("artifacts").is_dir());
        let err = store
            .allocate_run_dir_from(|| "no-such-parent/x".to_string())
            .unwrap_err();
        let StoreError::Io(path, e) = err else {
            panic!("{err}")
        };
        assert_eq!(e.kind(), std::io::ErrorKind::NotFound);
        assert!(path.ends_with("no-such-parent/x"), "{}", path.display());
    }

    /// `show` on a gate hydrates each member from its own child record,
    /// and refuses a child that belongs to another gate or another suite.
    #[test]
    fn a_full_gate_read_hydrates_members_and_refuses_a_mismatched_child() {
        let scratch = Scratch::outside_repo("store-gate-full");
        let store = Store::open(scratch.path());
        let gate = "20260101-000000Z-1-000010";
        let child = "20260101-000000Z-1-000011";
        let violations: Vec<String> = (0..7).map(|i| format!("failure-{i}")).collect();
        store.create_run_dir(child).unwrap();
        let write_child = |parent: &str, suite: &str| {
            let mut rec = record(OffsetDateTime::now_utc(), true);
            rec.run_id = child.to_string();
            rec.parent_run_id = Some(parent.to_string());
            if let RunTarget::Suite { name, .. } = &mut rec.target {
                *name = suite.to_string();
            }
            let verdict = rec.verdict.as_mut().unwrap();
            verdict.kind = VerdictKind::Violated;
            verdict.violations_total = violations.len() as u64;
            verdict.violations = violations.clone();
            store.write_record(&rec).unwrap();
            rec.verdict
        };
        let child_verdict = write_child(gate, "s");
        store.create_run_dir(gate).unwrap();
        let mut parent = record(OffsetDateTime::now_utc(), true);
        parent.run_id = gate.to_string();
        parent.target = RunTarget::Gate {
            name: "g".to_string(),
            members: vec![GateMemberRecord {
                suite: "s".to_string(),
                run_id: Some(child.to_string()),
                state: GateMemberState::Finished,
                duration_secs: Some(1.0),
                tool_exit: Some(1),
                verdict: child_verdict,
            }],
        };
        store.write_record(&parent).unwrap();

        let full = store.read_record_full(gate).unwrap();
        let RunTarget::Gate { members, .. } = &full.target else {
            panic!("not a gate")
        };
        assert_eq!(members[0].verdict.as_ref().unwrap().violations, violations);
        write_child("20260101-000000Z-1-000099", "s");
        assert!(
            matches!(store.read_record_full(gate), Err(StoreError::Corrupt(..))),
            "another gate's child"
        );
        write_child(gate, "other");
        assert!(
            matches!(store.read_record_full(gate), Err(StoreError::Corrupt(..))),
            "the right gate, the wrong suite"
        );
    }

    fn seed_violations(store: &Store, run_id: &str, violations: &[&str]) {
        store.create_run_dir(run_id).unwrap();
        let mut rec = record(OffsetDateTime::now_utc(), true);
        rec.run_id = run_id.to_string();
        let verdict = rec.verdict.as_mut().unwrap();
        verdict.kind = VerdictKind::Violated;
        verdict.violations_total = violations.len() as u64;
        verdict.violations = violations.iter().map(|s| s.to_string()).collect();
        store.write_record(&rec).unwrap();
    }

    /// Violation pages honour the byte cap exactly: a page that fits to
    /// the byte, a cap across items, one oversized item cut on a char
    /// boundary, the last page, a short sidecar, and the end page.
    #[test]
    fn violation_pages_honour_the_byte_cap_exactly() {
        let scratch = Scratch::outside_repo("store-violation-bytes");
        let store = Store::open(scratch.path());
        let id = "20260101-000000Z-1-000001";
        let items = [
            "violation0",
            "violation1",
            "violation2",
            "violation3",
            "violation4",
            "\u{e9}\u{e9}\u{e9}\u{e9}",
        ];
        seed_violations(&store, id, &items);
        let page = |offset, limit, max_bytes| {
            store
                .read_violations_page(id, offset, limit, max_bytes)
                .unwrap()
        };

        let fit = page(0, 2, 20);
        assert_eq!(fit.items, ["violation0", "violation1"]);
        assert!(!fit.truncated);
        assert_eq!(fit.next_offset, Some(2));

        let across = page(0, 10, 25);
        assert_eq!(across.items, ["violation0", "violation1"]);
        assert!(across.truncated);
        assert_eq!(across.next_offset, Some(2));

        let oversized = page(0, 10, 4);
        assert_eq!(oversized.items, ["viol"]);
        assert!(oversized.truncated);
        assert_eq!(oversized.next_offset, Some(1));

        let mid_char = page(5, 10, 3);
        assert_eq!(mid_char.items, ["\u{e9}"]);
        assert!(mid_char.truncated);
        assert_eq!(mid_char.next_offset, None);

        let all = page(0, 10, 4096);
        assert_eq!(all.items, items);
        assert!(!all.truncated);
        assert_eq!(all.next_offset, None);

        let short = "20260101-000000Z-1-000002";
        seed_violations(&store, short, &["a", "b", "c"]);
        std::fs::write(
            store.run_dir(short).join("violations.jsonl"),
            "\"a\"\n\"b\"\n",
        )
        .unwrap();
        let Err(StoreError::Corrupt(_, msg)) = store.read_violations_page(short, 0, 10, 4096)
        else {
            panic!("a short sidecar must read as corrupt")
        };
        assert!(msg.contains("ended before"), "{msg}");

        // The end page is known from the total alone; the sidecar is not
        // opened for it.
        std::fs::remove_file(store.run_dir(id).join("violations.jsonl")).unwrap();
        let end = page(6, 10, 4096);
        assert!(end.items.is_empty());
        assert_eq!(end.next_offset, None);
        assert!(!end.truncated);
    }

    /// Only an absent `runs/` lists as empty; an unreadable one is an error.
    #[test]
    fn list_reports_an_unreadable_runs_dir_and_only_absence_reads_empty() {
        let scratch = Scratch::outside_repo("store-list-errors");
        let store = Store::open(scratch.path());
        assert!(store.list().unwrap().is_empty());
        let dir = scratch.path().join(".panoptest");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("runs"), "").unwrap();
        assert!(matches!(store.list(), Err(StoreError::Io(..))));
    }

    /// A run dir with no meta and no heartbeat (mid-allocation, or left by
    /// a crash) is judged by its own age: kept while young, pruned once
    /// past the grace window.
    #[test]
    fn prune_judges_a_metaless_dir_by_its_age() {
        let scratch = Scratch::outside_repo("store-prune-metaless");
        let store = Store::open(scratch.path());
        let orphan = "20260101-000000Z-1-000001";
        let newest = "20260101-000000Z-1-000009";
        let protect = "20260101-000000Z-1-000010";
        store.create_run_dir(orphan).unwrap();
        seed(&store, newest, OffsetDateTime::now_utc(), true);
        let t0 = store.clock();
        store.prune_at(1, protect, &t0);
        assert!(
            store.run_dir(orphan).is_dir(),
            "a young mid-write dir was pruned"
        );
        store.prune_at(1, protect, &at_fs(&t0, LIVE_GRACE_SECS + 60));
        assert!(
            !store.run_dir(orphan).exists(),
            "an hour-old metaless dir stayed"
        );
    }

    /// The status preview stops at exactly 2 KiB: four 512-byte items fit
    /// to the byte, and a fifth of one byte does not.
    #[test]
    fn the_status_preview_is_capped_at_exactly_2_kib() {
        let a = "a".repeat(512);
        let mut preview = vec![a.clone(), a.clone(), a.clone(), a.clone(), "b".to_string()];
        bound_preview(&mut preview);
        assert_eq!(preview, [a.clone(), a.clone(), a.clone(), a]);
    }
}
