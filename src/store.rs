// SPDX-License-Identifier: MIT OR Apache-2.0
//! The run store: `.panoptest/runs/<run-id>/` under the consuming repo.
//!
//! `meta.json` records env-override NAMES only — test environments can hold
//! secrets, and the record type structurally has no field for values. A
//! reader finding no `finished` stamp reports the run as running or
//! interrupted, never as a verdict.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::verdict::Verdict;

/// Unfinished runs younger than this are presumed live and never pruned.
pub const LIVE_GRACE_SECS: i64 = 3600;

/// File in each run dir naming the spawned tool's pid, written best-effort
/// by the runner right after spawn. An out-of-process supervisor (the MCP
/// facade's `cancel_run`) reads it to reach the tool's process group.
pub const TOOL_PID_FILE: &str = "tool.pid";

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("no stored run `{0}` (see `panoptest runs`)")]
    UnknownRun(String),
    #[error("stored run `{0}` has an unreadable meta.json: {1}")]
    Corrupt(String, String),
    #[error("run store I/O error at `{0}`: {1}")]
    Io(PathBuf, std::io::Error),
}

/// The on-disk `meta.json` for one run — and the core of the `--json`
/// verdict object (report adds the derived fields).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RunRecord {
    pub schema: u32,
    pub run_id: String,
    pub suite: String,
    /// The fully templated argv actually spawned.
    pub argv: Vec<String>,
    /// Repo-root-relative working directory of the run.
    pub cwd: String,
    /// Names of env overrides applied over the inherited environment.
    /// Values never land in the store.
    pub env_names: Vec<String>,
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

/// Read-time classification of a stored run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunState {
    /// A verdict was recorded.
    Finished,
    /// No finish stamp, started less than [`LIVE_GRACE_SECS`] ago.
    Running,
    /// No finish stamp and past the grace window: the run died without a
    /// verdict — an instrument error at read time, never inferred as a pass
    /// or a failure.
    Interrupted,
}

impl RunRecord {
    /// Classify against `now`; a record whose `started` cannot be parsed is
    /// `Interrupted` (conservative: it can never present as a verdict).
    pub fn state(&self, now: OffsetDateTime) -> RunState {
        if self.finished.is_some() && self.verdict.is_some() {
            return RunState::Finished;
        }
        match OffsetDateTime::parse(&self.started, &Rfc3339) {
            Ok(started) if (now - started).whole_seconds() < LIVE_GRACE_SECS => RunState::Running,
            _ => RunState::Interrupted,
        }
    }
}

/// The env-override names recorded in `meta.json`, sorted (BTreeMap order).
pub fn env_names(env: &BTreeMap<String, String>) -> Vec<String> {
    env.keys().cloned().collect()
}

/// Now, formatted RFC 3339 UTC with the `Z` suffix.
pub fn now_rfc3339() -> String {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .expect("RFC 3339 formatting of a UTC timestamp cannot fail")
}

pub struct Store {
    runs_dir: PathBuf,
}

impl Store {
    /// Open the store for the repo rooted at `root` (the panoptest.toml dir).
    pub fn open(root: &Path) -> Store {
        Store {
            runs_dir: root.join(".panoptest").join("runs"),
        }
    }

    /// Sortable run id: `YYYYMMDD-HHMMSSZ-<pid>` (UTC). The pid disambiguates
    /// concurrent starts within one second.
    pub fn new_run_id() -> String {
        let now = OffsetDateTime::now_utc();
        format!(
            "{:04}{:02}{:02}-{:02}{:02}{:02}Z-{}",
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
        self.runs_dir.join(run_id)
    }

    /// Where the runner records the tool's pid for this run (may not exist:
    /// the write is best-effort and post-spawn).
    pub fn tool_pid_path(&self, run_id: &str) -> PathBuf {
        self.run_dir(run_id).join(TOOL_PID_FILE)
    }

    /// Create `<run-dir>/artifacts/` (and parents).
    pub fn create_run_dir(&self, run_id: &str) -> Result<PathBuf, StoreError> {
        let dir = self.run_dir(run_id);
        let artifacts = dir.join("artifacts");
        std::fs::create_dir_all(&artifacts).map_err(|e| StoreError::Io(artifacts, e))?;
        Ok(dir)
    }

    pub fn write_record(&self, record: &RunRecord) -> Result<(), StoreError> {
        let path = self.run_dir(&record.run_id).join("meta.json");
        let json =
            serde_json::to_string_pretty(record).expect("RunRecord serialization cannot fail");
        std::fs::write(&path, json).map_err(|e| StoreError::Io(path, e))
    }

    pub fn read_record(&self, run_id: &str) -> Result<RunRecord, StoreError> {
        let dir = self.run_dir(run_id);
        if !dir.is_dir() {
            return Err(StoreError::UnknownRun(run_id.to_string()));
        }
        let path = dir.join("meta.json");
        let text = std::fs::read_to_string(&path)
            .map_err(|e| StoreError::Corrupt(run_id.to_string(), e.to_string()))?;
        serde_json::from_str(&text)
            .map_err(|e| StoreError::Corrupt(run_id.to_string(), e.to_string()))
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
            .collect();
        ids.sort_unstable_by(|a, b| b.cmp(a));
        Ok(ids)
    }

    /// Prune to the newest `retention` runs. `protect` (the run being
    /// started) is never pruned; neither is any unfinished run younger than
    /// the live-grace window — it may still be running.
    pub fn prune(&self, retention: u32, protect: &str) {
        let Ok(ids) = self.list() else { return };
        let now = OffsetDateTime::now_utc();
        for id in ids.iter().skip(retention as usize) {
            if id == protect {
                continue;
            }
            let prunable = match self.read_record(id) {
                Ok(record) => record.state(now) != RunState::Running,
                // No readable meta: fall back to the directory's mtime for
                // the grace check, so a mid-write run is still safe.
                Err(_) => {
                    dir_age_secs(&self.run_dir(id), now).is_some_and(|age| age >= LIVE_GRACE_SECS)
                }
            };
            if prunable {
                // Concurrent pruning may have won the race; nothing to do.
                let _ = std::fs::remove_dir_all(self.run_dir(id));
            }
        }
    }
}

fn dir_age_secs(dir: &Path, now: OffsetDateTime) -> Option<i64> {
    let modified = dir.metadata().ok()?.modified().ok()?;
    let modified = OffsetDateTime::from(modified);
    Some((now - modified).whole_seconds())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verdict::{Counts, Evidence, Verdict, VerdictKind};
    use time::Duration;

    fn record(started: OffsetDateTime, finished: bool) -> RunRecord {
        RunRecord {
            schema: 1,
            run_id: "id".to_string(),
            suite: "s".to_string(),
            argv: vec!["true".to_string()],
            cwd: ".".to_string(),
            env_names: Vec::new(),
            started: started.format(&Rfc3339).unwrap(),
            finished: finished.then(now_rfc3339),
            duration_secs: finished.then_some(1.0),
            tool_exit: finished.then_some(0),
            verdict: finished.then(|| Verdict {
                kind: VerdictKind::Met,
                reason: None,
                evidence: Evidence::Strong,
                counts: Counts::default(),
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

    #[test]
    fn state_classification() {
        let now = OffsetDateTime::now_utc();
        assert_eq!(record(now, true).state(now), RunState::Finished);
        assert_eq!(record(now, false).state(now), RunState::Running);
        let old = now - Duration::hours(2);
        assert_eq!(record(old, false).state(now), RunState::Interrupted);
        // Unparseable start stamp: never presented as anything but interrupted.
        let mut broken = record(now, false);
        broken.started = "not-a-timestamp".to_string();
        assert_eq!(broken.state(now), RunState::Interrupted);
    }

    #[test]
    fn env_names_are_names_only_and_sorted() {
        let mut env = BTreeMap::new();
        env.insert("Z_TOKEN".to_string(), "hunter2".to_string());
        env.insert("A_FLAG".to_string(), "1".to_string());
        assert_eq!(env_names(&env), vec!["A_FLAG", "Z_TOKEN"]);
        // The record type has no field that could carry a value; serialize a
        // record and pin that the secret value cannot appear.
        let mut rec = record(OffsetDateTime::now_utc(), true);
        rec.env_names = env_names(&env);
        let json = serde_json::to_string(&rec).unwrap();
        assert!(json.contains("Z_TOKEN"));
        assert!(!json.contains("hunter2"));
    }
}
