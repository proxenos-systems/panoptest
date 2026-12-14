// SPDX-License-Identifier: MIT OR Apache-2.0
//! The declared parser: counts a suite's own command hands over.
//!
//! A script that runs tests its own way can tell panoptest what it ran. Before
//! the spawn, panoptest names a fresh file inside the run's `artifacts/` in
//! [`COUNTS_FILE_ENV`]; the command writes `{"run": N, "failed": M}` there and
//! exits the way a test runner does — 0 when nothing failed, non-zero when
//! something did. The verdict engine then judges the counts with the same
//! rules it applies to nextest's, and checks them against that exit.
//!
//! The file is the only channel, and it fails closed: absent, not a regular
//! file (a symbolic link to one included), empty, larger than
//! [`MAX_BYTES`], not exactly the two keys, or `failed > run` all read as
//! `unparseable_output`, never as evidence. Only the file's own name is
//! checked for a link: a script that replaces `artifacts/` itself with a
//! link is not refused, since panoptest guards against a buggy script, not
//! a hostile one. The path is new for every run, and a file already at it
//! is removed before the spawn, so one left over from an earlier attempt
//! cannot be read as this one's.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::{ParseOutcome, TestEvidenceSource};
use crate::verdict::{Reason, TestCounts};

/// The variable naming the counts file in the child's environment.
/// Contract (registry schema 1): renaming it breaks every declared suite.
pub const COUNTS_FILE_ENV: &str = "PANOPTEST_COUNTS_FILE";

/// The counts file's name inside the run's `artifacts/` directory.
pub const COUNTS_FILE_NAME: &str = "counts.json";

/// A counts file is two small integers; anything larger is not one.
pub const MAX_BYTES: u64 = 4 * 1024;

/// Pre-spawn state: where this run's counts file is.
pub struct Prep {
    path: PathBuf,
}

/// Name a fresh counts file for this run. The value overrides any the
/// suite's `env` or the inherited environment carried: the only file this
/// run's verdict may read is its own.
pub fn prepare(run_dir: &Path, env: &mut BTreeMap<String, String>) -> Result<Prep, String> {
    let artifacts = run_dir.join("artifacts");
    let path = std::path::absolute(artifacts.join(COUNTS_FILE_NAME))
        .map_err(|e| format!("failed to resolve the counts file path: {e}"))?;
    // The child is handed the path as text: one that is not UTF-8 would
    // reach it changed, and its counts would land where this run never reads.
    let Some(text) = path.to_str().map(str::to_string) else {
        return Err(format!(
            "the counts file path `{}` is not valid UTF-8",
            path.display()
        ));
    };
    std::fs::create_dir_all(&artifacts)
        .map_err(|e| format!("failed to create `{}`: {e}", artifacts.display()))?;
    // Freshness must not rest on the run directory being new.
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("failed to remove `{}`: {e}", path.display())),
    }
    env.insert(COUNTS_FILE_ENV.to_string(), text);
    Ok(Prep { path })
}

/// The file's whole schema: exactly these two keys.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Declared {
    run: u64,
    failed: u64,
}

/// Read the counts the command declared. The exit code is judged by the
/// verdict engine, against these counts, not here.
pub fn parse(prep: &Prep) -> ParseOutcome {
    match read_counts(&prep.path) {
        Some(counts) => ParseOutcome::Tests {
            counts,
            failed: Vec::new(),
            source: TestEvidenceSource::Declared,
        },
        None => ParseOutcome::Broken(Reason::UnparseableOutput),
    }
}

/// Open `path` only if it is a regular file, and not a symbolic link to
/// one: a link can point at a file that outlives this run or changes after
/// it, which is not evidence that stays put. On Unix the open does not
/// block, so a named pipe left in the file's place is refused at once
/// instead of waiting for a writer that never comes (the run's timeout no
/// longer applies by then), and a link fails to open. On Windows the open
/// takes a link itself, which is not a file. The check is on the open
/// handle, so the path cannot be swapped between the check and the read.
///
/// Recorded, not proven (AGENTS.md, code for another OS): on Windows only
/// a regular file, a missing one and a directory are tested. The
/// named-pipe tests are Unix-only, the link test stops where the OS will
/// not make a link, and no mutation sweep has run on Windows.
fn open_regular(path: &Path) -> Option<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_OPEN_REPARSE_POINT: open a link itself, not its target.
        options.custom_flags(0x0020_0000);
    }
    let file = options.open(path).ok()?;
    file.metadata().ok()?.is_file().then_some(file)
}

fn read_counts(path: &Path) -> Option<TestCounts> {
    let mut bytes = Vec::new();
    open_regular(path)?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_BYTES {
        return None;
    }
    // PowerShell 5.1's `-Encoding UTF8` writes a byte-order mark first.
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    // A derived struct also accepts a JSON array as its fields in order, so
    // `[1, 0]` would read as counts; the file must be an object. Checked on
    // the first byte, not by a parse into `serde_json::Value`, which keeps
    // the last of two duplicate keys where this parse refuses them.
    if bytes.iter().find(|b| !b" \t\n\r".contains(b)) != Some(&b'{') {
        return None;
    }
    let declared: Declared = serde_json::from_slice(bytes).ok()?;
    let passed = declared.run.checked_sub(declared.failed)?;
    Some(TestCounts {
        run: declared.run,
        passed,
        failed: declared.failed,
        skipped: 0,
        not_run: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::scratch::Scratch;

    fn counts(run: u64, failed: u64) -> Option<TestCounts> {
        Some(TestCounts {
            run,
            passed: run - failed,
            failed,
            skipped: 0,
            not_run: None,
        })
    }

    /// File contents to reading. Every row that is not exactly the two
    /// non-negative integer keys, with `failed <= run`, reads as nothing.
    #[test]
    fn counts_file_table() {
        let scratch = Scratch::outside_repo("declared-counts-table");
        let path = scratch.path().join(COUNTS_FILE_NAME);
        // Valid JSON padded with whitespace to exactly the documented cap
        // (4 KiB, README), and one byte over it: the cap is on the file, not
        // on its meaning. The literal, not `MAX_BYTES`, so a changed constant
        // shows here.
        const DOCUMENTED_CAP: usize = 4096;
        let base = r#"{"run": 1, "failed": 0}"#;
        let at_limit = format!("{base}{}", " ".repeat(DOCUMENTED_CAP - base.len()));
        let oversized = format!("{at_limit} ");
        assert_eq!(at_limit.len(), DOCUMENTED_CAP);
        assert_eq!(oversized.len(), DOCUMENTED_CAP + 1);
        let rows: Vec<(&str, &str, Option<TestCounts>)> = vec![
            ("one passed", r#"{"run": 1, "failed": 0}"#, counts(1, 0)),
            ("some failed", r#"{"run": 7, "failed": 3}"#, counts(7, 3)),
            ("all failed", r#"{"run": 2, "failed": 2}"#, counts(2, 2)),
            ("zero run", r#"{"run": 0, "failed": 0}"#, counts(0, 0)),
            ("key order", r#"{"failed": 1, "run": 4}"#, counts(4, 1)),
            (
                "whitespace and CRLF",
                "\r\n { \"run\" : 3 ,\r\n \"failed\" : 0 } \r\n",
                counts(3, 0),
            ),
            ("at the size limit", &at_limit, counts(1, 0)),
            (
                "a byte-order mark",
                "\u{FEFF}{\"run\": 1, \"failed\": 0}",
                counts(1, 0),
            ),
            (
                "two byte-order marks",
                "\u{FEFF}\u{FEFF}{\"run\": 1, \"failed\": 0}",
                None,
            ),
            ("empty", "", None),
            ("not json", "selected 3, failed 0", None),
            ("trailing garbage", r#"{"run": 1, "failed": 0} x"#, None),
            (
                "two objects",
                r#"{"run": 1, "failed": 0}{"run": 1, "failed": 0}"#,
                None,
            ),
            (
                "unknown key",
                r#"{"run": 1, "failed": 0, "skipped": 0}"#,
                None,
            ),
            ("missing failed", r#"{"run": 1}"#, None),
            ("missing run", r#"{"failed": 0}"#, None),
            ("negative", r#"{"run": -1, "failed": 0}"#, None),
            ("float", r#"{"run": 1.0, "failed": 0}"#, None),
            ("quoted number", r#"{"run": "1", "failed": 0}"#, None),
            ("null", r#"{"run": null, "failed": 0}"#, None),
            (
                "duplicate key",
                r#"{"run": 1, "run": 2, "failed": 0}"#,
                None,
            ),
            ("failed over run", r#"{"run": 1, "failed": 2}"#, None),
            ("array", "[1, 0]", None),
            ("whitespace then an array", " \r\n\t[1, 0]", None),
            ("a byte-order mark then an array", "\u{FEFF}[1, 0]", None),
            ("over the size limit", &oversized, None),
        ];
        for (name, contents, want) in rows {
            std::fs::write(&path, contents).unwrap();
            assert_eq!(read_counts(&path), want, "{name}");
        }
        std::fs::remove_file(&path).unwrap();
        assert_eq!(read_counts(&path), None, "absent");
    }

    /// A file that does not read is an instrument error, never evidence; one
    /// that does is test evidence marked as declared.
    #[test]
    fn parse_reads_declared_tests_or_unparseable_output() {
        let scratch = Scratch::outside_repo("declared-parse");
        let mut env = BTreeMap::new();
        let prep = prepare(scratch.path(), &mut env).unwrap();
        assert!(matches!(
            parse(&prep),
            ParseOutcome::Broken(Reason::UnparseableOutput)
        ));
        std::fs::write(&prep.path, r#"{"run": 5, "failed": 2}"#).unwrap();
        match parse(&prep) {
            ParseOutcome::Tests {
                counts: got,
                failed,
                source,
            } => {
                assert_eq!(Some(got), counts(5, 2));
                assert!(failed.is_empty());
                assert_eq!(source, TestEvidenceSource::Declared);
            }
            other => panic!("expected declared tests, got {other:?}"),
        }
    }

    /// The child is told an absolute path inside this run's `artifacts/`,
    /// which exists before the spawn, and no value from the suite's `env`
    /// survives.
    #[test]
    fn prepare_names_a_fresh_file_in_the_run_artifacts() {
        let scratch = Scratch::outside_repo("declared-prepare");
        let run_dir = scratch.path().join("run");
        std::fs::create_dir(&run_dir).unwrap();
        let mut env = BTreeMap::from([(
            COUNTS_FILE_ENV.to_string(),
            "/elsewhere/counts.json".to_string(),
        )]);
        let prep = prepare(&run_dir, &mut env).unwrap();
        let named = PathBuf::from(&env[COUNTS_FILE_ENV]);
        assert!(named.is_absolute(), "{}", named.display());
        assert_eq!(named, prep.path);
        assert_eq!(
            named,
            std::path::absolute(run_dir.join("artifacts").join("counts.json")).unwrap()
        );
        assert!(run_dir.join("artifacts").is_dir());
        assert!(!named.exists(), "the run starts with no counts file");
    }

    /// A counts file already in the run's `artifacts/` (a reused run
    /// directory, say) is removed before the spawn: a script that then
    /// writes nothing reads as nothing, not as the old counts.
    #[test]
    fn prepare_removes_a_counts_file_already_there() {
        let scratch = Scratch::outside_repo("declared-stale");
        let artifacts = scratch.path().join("artifacts");
        std::fs::create_dir(&artifacts).unwrap();
        std::fs::write(
            artifacts.join(COUNTS_FILE_NAME),
            r#"{"run": 1, "failed": 0}"#,
        )
        .unwrap();
        let prep = prepare(scratch.path(), &mut BTreeMap::new()).unwrap();
        assert!(!prep.path.exists());
        assert!(matches!(
            parse(&prep),
            ParseOutcome::Broken(Reason::UnparseableOutput)
        ));
    }

    /// A counts path that cannot be removed stops the run: only a missing
    /// file is fine. A directory there makes the removal fail on every OS.
    #[test]
    fn prepare_stops_when_the_counts_path_cannot_be_removed() {
        let scratch = Scratch::outside_repo("declared-unremovable");
        let artifacts = scratch.path().join("artifacts");
        std::fs::create_dir_all(artifacts.join(COUNTS_FILE_NAME)).unwrap();
        let mut env = BTreeMap::new();
        let err = prepare(scratch.path(), &mut env).map(|_| ()).unwrap_err();
        assert!(err.starts_with("failed to remove `"), "{err}");
        assert!(env.is_empty());
    }

    /// The child is handed the path as text, so one that is not UTF-8 would
    /// reach it changed, and the counts would land where this run never
    /// reads. Refused before anything is created: macOS refuses such a name
    /// itself, so the message is what shows this check made the refusal.
    #[cfg(unix)]
    #[test]
    fn a_run_dir_that_is_not_utf8_is_refused() {
        use std::os::unix::ffi::OsStrExt;
        let scratch = Scratch::outside_repo("declared-not-utf8");
        let run_dir = scratch.path().join(std::ffi::OsStr::from_bytes(b"caf\xe9"));
        let mut env = BTreeMap::new();
        let err = prepare(&run_dir, &mut env).map(|_| ()).unwrap_err();
        assert!(err.contains("is not valid UTF-8"), "{err}");
        assert!(env.is_empty());
    }

    /// Only a regular file holds counts. A directory where the file should
    /// be reads as nothing (documentation more than proof: reading a
    /// directory fails anyway; the named-pipe tests pin the check).
    #[test]
    fn a_directory_is_not_a_counts_file() {
        let scratch = Scratch::outside_repo("declared-directory");
        let path = scratch.path().join(COUNTS_FILE_NAME);
        std::fs::create_dir(&path).unwrap();
        assert_eq!(read_counts(&path), None);
    }

    /// A script can leave a named pipe where its counts file belongs. A
    /// blocking open would wait for a writer that never comes, after the
    /// run's own timeout stopped applying, and the run would never finish:
    /// it must read as nothing, at once. The read runs on a thread so a
    /// regression fails here within seconds instead of hanging the suite.
    #[cfg(unix)]
    #[test]
    fn a_named_pipe_is_refused_without_waiting_for_a_writer() {
        let scratch = Scratch::outside_repo("declared-fifo");
        let path = scratch.path().join(COUNTS_FILE_NAME);
        let c_path = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        // SAFETY: a valid NUL-terminated path; mkfifo only creates a node.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        let (tx, rx) = std::sync::mpsc::channel();
        let reader = path.clone();
        std::thread::spawn(move || {
            let _ = tx.send(read_counts(&reader));
        });
        let got = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap_or_else(|_| {
                // Unblock the stuck reader so the process can exit, then fail.
                let _ = std::fs::OpenOptions::new().write(true).open(&path);
                panic!("reading a named pipe blocked waiting for a writer");
            });
        assert_eq!(got, None);
    }

    /// A named pipe that does hold valid counts is still refused: only a
    /// regular file is evidence that stays put. The pipe is held open for
    /// reading so the bytes a writer leaves survive its close; without the
    /// regular-file check the read gets them and then EOF, and would read
    /// them as counts.
    #[cfg(unix)]
    #[test]
    fn a_named_pipe_holding_valid_counts_is_still_refused() {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let scratch = Scratch::outside_repo("declared-fifo-data");
        let path = scratch.path().join(COUNTS_FILE_NAME);
        let c_path = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        // SAFETY: a valid NUL-terminated path; mkfifo only creates a node.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        let nonblocking = |write: bool| {
            std::fs::OpenOptions::new()
                .read(!write)
                .write(write)
                .custom_flags(libc::O_NONBLOCK)
                .open(&path)
                .unwrap()
        };
        let _held = nonblocking(false);
        let mut writer = nonblocking(true);
        writer.write_all(br#"{"run": 1, "failed": 0}"#).unwrap();
        drop(writer);
        assert_eq!(read_counts(&path), None);
    }

    /// A symbolic link to a file holding valid counts is refused: its target
    /// can outlive the run or change after it. Windows makes links only with
    /// Developer Mode or the right privilege; without it the test says so on
    /// stderr and stops.
    #[test]
    fn a_link_to_valid_counts_is_refused() {
        let scratch = Scratch::outside_repo("declared-link");
        let target = scratch.path().join("elsewhere.json");
        std::fs::write(&target, r#"{"run": 1, "failed": 0}"#).unwrap();
        assert_eq!(read_counts(&target), counts(1, 0), "the target reads");
        let path = scratch.path().join(COUNTS_FILE_NAME);
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(&target, &path);
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_file(&target, &path);
        if let Err(e) = made {
            eprintln!("skipped: the OS refused to make a link ({e})");
            return;
        }
        assert_eq!(read_counts(&path), None);
    }

    /// The names a declared suite's script is written against are contract.
    #[test]
    fn declared_names_are_the_contract_strings() {
        assert_eq!(COUNTS_FILE_ENV, "PANOPTEST_COUNTS_FILE");
        assert_eq!(COUNTS_FILE_NAME, "counts.json");
        assert_eq!(crate::config::ParserKind::Declared.as_str(), "declared");
    }
}
