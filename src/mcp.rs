// SPDX-License-Identifier: MIT OR Apache-2.0
//! The MCP stdio facade: a thin supervisor over the CLI and the run store.
//! `start_run` and `start_gate`
//! spawns the panoptest binary itself, so the CLI and the facade share one
//! execution path and the runner owns every meta write; verdict JSON is
//! single-sourced from `report::render_json`, byte-identical to the CLI's
//! `--json` (honesty test 10). Async (tokio) stays inside this module —
//! the rest of the crate is synchronous.
//!
//! The registry is resolved per call, in this order: a `--root` pinned at
//! launch, else the client's own roots, else the walk-up from the server's
//! working directory. Asking the client is the only way a server can learn
//! that a session has moved: the process keeps the directory it was
//! launched in for its whole life, so a facade that trusts its own cwd
//! serves the wrong tree the moment the session moves — confidently, and
//! silently.
//!
//! The answer is never cached. A client broadcasts
//! `notifications/roots/list_changed` when its *added directories* change
//! but not when the session simply changes directory, so a cache keyed on
//! that notification would go stale precisely when it mattered. Pulling per
//! call costs one round trip on an already-open pipe and needs no
//! notification handler at all.
//!
//! Measured reality, and the reason `roots` is not the whole answer:
//! **Claude Code does not support it.** 2.1.234 advertises no `roots`
//! capability and never answers `roots/list`
//! (anthropics/claude-code#3315, closed as not planned; earlier versions
//! advertised it and then hung). So on that client every call falls back to
//! the working directory, and a mid-session worktree switch cannot rebind.
//! What remains is that the fallback is now *stated*: `run_status` reports
//! the binding and `RootsReport` names why the client was not followed, and
//! every run record carries the tree it actually measured. A wrong binding
//! stays wrong, but it stops being invisible.
//!
//! A missing registry is a per-call error and the server keeps serving —
//! dying at startup would read as "failed to connect" in the client
//! instead of naming `panoptest init`.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use rmcp::{
    ErrorData, Json, Peer, RoleServer, ServerHandler, ServiceExt,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerInfo},
    tool, tool_handler, tool_router,
    transport::stdio,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;
use tokio::io::AsyncBufReadExt;
use tokio::process::{Child, Command};

use crate::output::{MCP_DEFAULT_MAX_BYTES, MCP_HARD_CAP_BYTES, StreamKind};
use crate::provenance::{RootSource, RunContext};
use crate::store::{RunRecord, RunState, Store};
use crate::{config, output, report};

/// How long `start_run` waits for the CLI to release a run id before
/// declaring the handshake broken (a hung registry read must not wedge the
/// call forever).
const ID_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

/// How long to wait for a client that *declared* `roots` to answer before
/// falling back to the working directory. A tool call must never wedge on a
/// client that advertises the capability without serving it.
const ROOTS_TIMEOUT: Duration = Duration::from_secs(2);

/// How long error paths wait for a failing CLI child to exit.
const EXIT_TIMEOUT: Duration = Duration::from_secs(10);
const VIOLATIONS_DEFAULT_ITEMS: usize = 10;
const VIOLATIONS_MAX_ITEMS: usize = 50;
const VIOLATIONS_DEFAULT_BYTES: usize = 4 * 1024;
const VIOLATIONS_MAX_BYTES: usize = 8 * 1024;

/// One suite as `list_suites` reports it — the frozen shape.
#[derive(Serialize, JsonSchema)]
struct SuiteInfo {
    name: String,
    parser: String,
    expect: String,
    params: Vec<String>,
    description: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct GateInfo {
    name: String,
    suites: Vec<String>,
    params: Vec<String>,
    description: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
struct StartRunRequest {
    /// Name of a suite registered in panoptest.toml
    suite: String,
    /// Suite parameters, e.g. {"package": "scanner"}
    #[serde(default)]
    params: BTreeMap<String, String>,
}

#[derive(Serialize, JsonSchema)]
struct StartRunResponse {
    run_id: String,
    /// The tree this run measures, captured at bind time — so a wrong
    /// binding is visible immediately, not only once a verdict arrives.
    context: RunContext,
    /// How the client's roots figured in that choice. Present even when
    /// they were used, so "the caller's location was consulted" is an
    /// observation rather than an assumption.
    roots: RootsReport,
}

/// How the server is bound right now, and whether the run being read
/// measured that same tree.
#[derive(Serialize)]
struct Binding {
    config_root: String,
    source: RootSource,
    /// Whether the record's own config root matches the binding above.
    /// `None` for records written before provenance existed — unknown, and
    /// said so rather than guessed.
    matches_record: Option<bool>,
    /// How the client's roots figured in this binding, including why they
    /// were passed over if they were.
    roots: RootsReport,
}

#[derive(Deserialize, JsonSchema)]
struct StartGateRequest {
    /// Name of a gate registered in panoptest.toml
    gate: String,
    /// Gate parameters, forwarded only to member suites that declare them
    #[serde(default)]
    params: BTreeMap<String, String>,
}

#[derive(Deserialize, JsonSchema)]
struct RunStatusRequest {
    /// A run id as returned by start_run (or `panoptest runs`)
    run_id: String,
}

#[derive(Deserialize, JsonSchema)]
struct GetOutputRequest {
    /// A run id as returned by start_run (or `panoptest runs`)
    run_id: String,
    /// Which stored stream to read: stdout | stderr | artifact (default stdout)
    stream: Option<String>,
    /// Artifact path relative to the run's artifacts/ dir (stream = artifact only)
    path: Option<String>,
    /// Keep only lines matching this regex
    grep: Option<String>,
    /// Keep only the first N lines
    head: Option<u64>,
    /// Keep only the last N lines
    tail: Option<u64>,
    /// Byte cap on the excerpt (default 4096; hard cap 8192)
    max_bytes: Option<u64>,
}

#[derive(Serialize, JsonSchema)]
struct OutputResponse {
    text: String,
    /// The excerpt was cut at the byte cap (on a char boundary).
    truncated: bool,
    /// Size of the whole source stream before selection — what you are NOT
    /// seeing.
    total_bytes: u64,
}

#[derive(Deserialize, JsonSchema)]
struct GetViolationsRequest {
    run_id: String,
    /// Zero-based item offset (default 0)
    offset: Option<u64>,
    /// Item limit (default 10; hard cap 50)
    limit: Option<u64>,
    /// Violation payload byte cap (default 4096; hard cap 8192)
    max_bytes: Option<u64>,
}

#[derive(Serialize, JsonSchema)]
struct ViolationsResponse {
    items: Vec<String>,
    total: u64,
    next_offset: Option<u64>,
    /// True when an individual entry had to be shortened to honor max_bytes.
    truncated: bool,
}

#[derive(Deserialize, JsonSchema)]
struct CancelRunRequest {
    /// A run id returned by this server's start_run
    run_id: String,
}

#[derive(Serialize, JsonSchema)]
struct CancelRunResponse {
    run_id: String,
    result: String,
}

fn invalid(msg: impl Into<String>) -> ErrorData {
    ErrorData::invalid_params(msg.into(), None)
}

/// Why the binding is what it is.
///
/// Every degradation to the working directory is named. Falling back
/// silently is what made the original defect invisible; a facade that
/// cannot say *why* it ignored the caller's location is asking to be
/// trusted on exactly the point it is least reliable about.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(tag = "outcome", rename_all = "snake_case")]
enum RootsOutcome {
    /// Asked, and a client root resolved a registry.
    Used,
    /// A `--root` given at launch outranked them; the client was not asked.
    Pinned,
    /// Asked and refused — the client rejected the request, or an SDK rule
    /// stopped it before the wire. `detail` carries the reason verbatim.
    Refused { detail: String },
    /// Asked, and no answer arrived in time.
    TimedOut,
    /// The client advertised no `roots` capability, so it was not asked.
    NotDeclared,
    /// Answered, but with nothing this server can read as a local path
    /// (a remote URI, or an empty list).
    NoLocalRoot,
}

/// What happened when the client was asked where it is working.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, JsonSchema)]
struct RootsReport {
    #[serde(flatten)]
    outcome: RootsOutcome,
    /// Whether the client advertised the `roots` capability at initialize.
    ///
    /// Reported beside the outcome because this is what decided whether
    /// the client was asked at all, and the pair is the whole diagnosis
    /// when a binding looks wrong. Measured against Claude Code 2.1.234:
    /// `{declared: false, outcome: not_declared}` — it advertises no
    /// `roots` capability, and asking past that buys nothing: it never
    /// answers `roots/list` either (anthropics/claude-code#3315). Roots
    /// cannot rebind a session that moves there; the working directory
    /// is all there is.
    declared: bool,
}

/// One call's resolved registry, and how the client's roots figured in it.
struct Bound {
    registry: config::Registry,
    roots: RootsReport,
}

/// What the client says about where it is working.
enum ClientBinding {
    /// Nothing usable; the working directory is all there is to go on.
    Absent(RootsOutcome),
    /// A client root that resolves a registry.
    Root(PathBuf),
    /// The client named where it works and no registry resolves there.
    ///
    /// This is reported, never papered over. Falling back to this
    /// process's working directory here would rebuild the exact bug this
    /// module exists to fix: the caller says "I am in this worktree", the
    /// worktree has no registry, and the server quietly runs the parent
    /// checkout's suites instead and calls them green.
    Unresolved(config::ConfigError),
}

/// Ask the client where it is actually working.
///
/// The one place `roots` is touched. SEP-2577 deprecates the mechanism
/// (functional, slated for removal, with no successor in the SDK), so
/// keeping it to a single function means one edit when a replacement
/// lands — rather than `Root` spread through every tool.
#[allow(deprecated)]
async fn client_root(peer: &Peer<RoleServer>) -> ClientBinding {
    // Only asked when the capability was advertised. Asking anyway was
    // tried and abandoned: Claude Code 2.1.234 declares no roots AND never
    // answers `roots/list` (anthropics/claude-code#3315, closed as not
    // planned — earlier versions declared it and hung instead). So a
    // speculative ask buys nothing on the client it was aimed at, and
    // conforming clients declare. The refusal memo below is what keeps the
    // #3315 shape — declared but never answered — to one stall per session.
    let listed = match tokio::time::timeout(ROOTS_TIMEOUT, peer.list_roots()).await {
        Ok(Ok(listed)) => listed,
        Ok(Err(error)) => {
            return ClientBinding::Absent(RootsOutcome::Refused {
                detail: error.to_string(),
            });
        }
        Err(_) => return ClientBinding::Absent(RootsOutcome::TimedOut),
    };
    // Clients may list several (the session's own directory plus
    // explicitly added ones). The first that resolves wins; the first
    // failure is what gets reported if none do, since the leading root is
    // the session's own and the one that follows a worktree switch.
    let mut first_error = None;
    for dir in listed
        .roots
        .iter()
        .filter_map(|root| file_uri_to_path(&root.uri))
    {
        match config::discover_root(&dir) {
            Ok(root) => return ClientBinding::Root(root),
            Err(error) => first_error = first_error.or(Some(error)),
        }
    }
    match first_error {
        Some(error) => ClientBinding::Unresolved(error),
        None => ClientBinding::Absent(RootsOutcome::NoLocalRoot),
    }
}

/// Decode a `file://` URI to a local path.
///
/// Hand-rolled rather than taking a URL crate for one field: the input is a
/// local path the client itself encoded, so only percent-escapes and the
/// Windows drive-letter spelling need handling. Anything naming another
/// host is not a tree this server can run tests in.
fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let path = match rest.strip_prefix("localhost") {
        Some(after) => after,
        None => rest,
    };
    if !path.starts_with('/') {
        return None;
    }
    let mut decoded = percent_decode(path)?;
    // `file:///C:/x` decodes to `/C:/x`; the leading slash is URI syntax,
    // not part of the path. A real POSIX path never looks like this.
    let bytes = decoded.as_bytes();
    if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' {
        decoded.remove(0);
    }
    Some(PathBuf::from(decoded))
}

fn percent_decode(input: &str) -> Option<String> {
    let mut out = Vec::with_capacity(input.len());
    let mut bytes = input.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let hi = hex_nibble(bytes.next()?)?;
            let lo = hex_nibble(bytes.next()?)?;
            out.push((hi << 4) | lo);
        } else {
            out.push(byte);
        }
    }
    String::from_utf8(out).ok()
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// One supervised CLI child. Entries transition to `Done` and are NEVER
/// removed: removal would drop a just-finished (or just-cancelled) run back
/// onto the store's grace-window heuristic, which reports a dead run as
/// running for up to an hour — exactly the dishonesty the frozen
/// `run_status` clause forbids.
enum Supervised {
    // Boxed: a tokio Child is ~272 bytes on Windows, dwarfing `Done`.
    Running(Box<Child>),
    Done,
}

/// A run this server started. The root travels with it: the session may
/// move to another worktree mid-run, and a run's own artifacts must stay
/// readable from wherever the caller now is.
struct RunEntry {
    root: PathBuf,
    state: Supervised,
}

/// What the child table knows about a run id.
enum Observed {
    /// Our child, still alive.
    Running,
    /// Our child, exited (any finished record is already on disk — the CLI
    /// writes it before exiting).
    Exited,
    /// Not started by this server: only the store can speak for it.
    Foreign,
}

pub struct PanoptestMcp {
    tool_router: ToolRouter<Self>,
    children: Mutex<HashMap<String, RunEntry>>,
    /// `--root` given at launch: a deliberate pin that outranks the
    /// client's roots and the working directory both.
    pinned_root: Option<PathBuf>,
    /// Set once a client proves it will not serve `roots/list`, so the
    /// refusal is paid once per session rather than on every call.
    ///
    /// This caches a *capability*, which is fixed at initialize and cannot
    /// change while the connection lives. It is emphatically not a cache of
    /// the roots *value*, which changes the moment the session moves and is
    /// therefore re-read every call — caching that is the bug this module
    /// exists to prevent.
    roots_refusal: Mutex<Option<RootsOutcome>>,
}

impl Default for PanoptestMcp {
    fn default() -> Self {
        Self::new(None)
    }
}

impl PanoptestMcp {
    /// Exact state for our own children (`try_wait`, transitioning the
    /// entry to its tombstone on exit); `Foreign` otherwise. The lock is
    /// never held across an await point.
    fn observe(&self, run_id: &str) -> Observed {
        let mut children = self.children.lock().expect("child table poisoned");
        match children.get_mut(run_id) {
            Some(entry) => match &mut entry.state {
                Supervised::Running(child) => match child.try_wait() {
                    Ok(None) => Observed::Running,
                    // An exited child — or a wait error, which means the
                    // child is gone in a way we cannot query; either way it
                    // is not alive.
                    Ok(Some(_)) | Err(_) => {
                        entry.state = Supervised::Done;
                        Observed::Exited
                    }
                },
                Supervised::Done => Observed::Exited,
            },
            None => Observed::Foreign,
        }
    }

    /// The tree a run of ours measured. Reads of a known run always go to
    /// the store that produced it, whatever the server is bound to now.
    fn root_for(&self, run_id: &str) -> Option<PathBuf> {
        self.children
            .lock()
            .expect("child table poisoned")
            .get(run_id)
            .map(|entry| entry.root.clone())
    }

    /// Resolve the registry for one call: the launch pin, else the client's
    /// roots, else the walk-up. Never cached — see the module doc.
    async fn resolve_registry(&self, peer: &Peer<RoleServer>) -> Result<Bound, ErrorData> {
        let declared = peer
            .peer_info()
            .is_some_and(|info| info.capabilities.roots.is_some());
        let report = |outcome| RootsReport { outcome, declared };

        if let Some(root) = &self.pinned_root {
            let registry =
                config::load(root, RootSource::Flag).map_err(|e| invalid(e.to_string()))?;
            return Ok(Bound {
                registry,
                roots: report(RootsOutcome::Pinned),
            });
        }

        if !declared {
            return self.bind_to_cwd(report(RootsOutcome::NotDeclared));
        }
        // A client that already refused is not asked again this session.
        let remembered = self
            .roots_refusal
            .lock()
            .expect("roots refusal poisoned")
            .clone();
        let outcome = match remembered {
            Some(refusal) => refusal,
            None => match client_root(peer).await {
                ClientBinding::Root(root) => {
                    let registry = config::load(&root, RootSource::ClientRoot)
                        .map_err(|e| invalid(e.to_string()))?;
                    return Ok(Bound {
                        registry,
                        roots: report(RootsOutcome::Used),
                    });
                }
                ClientBinding::Unresolved(error) => return Err(invalid(error.to_string())),
                ClientBinding::Absent(reason) => {
                    // Only a refusal or a hang says the client will never
                    // serve roots. An answer we could not use says nothing
                    // about the next answer, so it is not remembered.
                    if matches!(
                        reason,
                        RootsOutcome::Refused { .. } | RootsOutcome::TimedOut
                    ) {
                        *self.roots_refusal.lock().expect("roots refusal poisoned") =
                            Some(reason.clone());
                    }
                    reason
                }
            },
        };

        self.bind_to_cwd(report(outcome))
    }

    /// The fallback: the same upward search the CLI does, from the
    /// directory this process was launched in. Correct when the session has
    /// not moved, and the only thing available when the client will not say
    /// where it is.
    fn bind_to_cwd(&self, roots: RootsReport) -> Result<Bound, ErrorData> {
        let cwd = std::env::current_dir().map_err(|e| {
            ErrorData::internal_error(format!("cannot determine the working directory: {e}"), None)
        })?;
        let root = config::discover_root(&cwd).map_err(|e| invalid(e.to_string()))?;
        let registry = config::load(&root, RootSource::Cwd).map_err(|e| invalid(e.to_string()))?;
        Ok(Bound { registry, roots })
    }

    /// Open the store a run's artifacts actually live in, and say which
    /// tree that was — a run started before the session moved is still
    /// readable, and the caller is told where it came from.
    fn store_for(&self, run_id: &str, registry: &config::Registry) -> (Store, PathBuf) {
        let root = self
            .root_for(run_id)
            .unwrap_or_else(|| registry.root.clone());
        (Store::open(&root), root)
    }

    async fn start_cli(
        &self,
        subcommand: &str,
        name: &str,
        params: &BTreeMap<String, String>,
        bound: &Bound,
    ) -> Result<Json<StartRunResponse>, ErrorData> {
        let registry = &bound.registry;
        let exe = std::env::current_exe().map_err(|e| {
            ErrorData::internal_error(format!("cannot locate the panoptest binary: {e}"), None)
        })?;
        let mut cmd = Command::new(exe);
        cmd.arg(subcommand).arg(name);
        for (key, value) in params {
            cmd.arg("--param").arg(format!("{key}={value}"));
        }
        // Name the tree outright instead of letting the child inherit it.
        // The child would otherwise redo the walk-up from *this* process's
        // working directory — the very directory that goes stale the moment
        // the session moves — and quietly disagree with the facade about
        // what was measured. `--root-source` carries how the root was
        // chosen so the run record can say so too.
        cmd.arg("--root")
            .arg(&registry.root)
            .arg("--root-source")
            .arg(registry.root_source.as_str())
            .current_dir(&registry.root);
        cmd.arg("--json")
            .arg("--print-run-id")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| {
            ErrorData::internal_error(format!("cannot spawn the runner: {e}"), None)
        })?;
        let stderr = child.stderr.take().expect("stderr was piped");
        let mut lines = tokio::io::BufReader::new(stderr).lines();

        match tokio::time::timeout(ID_HANDSHAKE_TIMEOUT, lines.next_line()).await {
            Ok(Ok(Some(line))) if id_shaped(&line) => {
                tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
                self.children.lock().expect("child table poisoned").insert(
                    line.clone(),
                    RunEntry {
                        root: registry.root.clone(),
                        state: Supervised::Running(Box::new(child)),
                    },
                );
                Ok(Json(StartRunResponse {
                    run_id: line,
                    context: crate::provenance::capture(&registry.root, registry.root_source),
                    roots: bound.roots.clone(),
                }))
            }
            Ok(Ok(first)) => {
                let mut message = first.unwrap_or_default();
                while message.len() < 8192 {
                    match tokio::time::timeout(EXIT_TIMEOUT, lines.next_line()).await {
                        Ok(Ok(Some(line))) => {
                            if !message.is_empty() {
                                message.push('\n');
                            }
                            message.push_str(&line);
                        }
                        _ => break,
                    }
                }
                let _ = tokio::time::timeout(EXIT_TIMEOUT, child.wait()).await;
                if message.is_empty() {
                    message = "the runner exited without releasing a run id".to_string();
                }
                Err(invalid(message))
            }
            Ok(Err(e)) => {
                let _ = child.start_kill();
                let _ = tokio::time::timeout(EXIT_TIMEOUT, child.wait()).await;
                Err(ErrorData::internal_error(
                    format!("cannot read the runner's stderr: {e}"),
                    None,
                ))
            }
            Err(_) => {
                let _ = child.start_kill();
                let _ = tokio::time::timeout(EXIT_TIMEOUT, child.wait()).await;
                Err(ErrorData::internal_error(
                    "timed out waiting for the runner to release a run id",
                    None,
                ))
            }
        }
    }
}

/// What the server is bound to for this call, and whether the run being
/// read came from that same tree.
fn binding(bound: &Bound, record: &RunRecord) -> Binding {
    // Rendered through the same resolution the record used, so the two can
    // be compared by eye as well as by `matches_record`. Reporting one
    // directory as `/var/…` here and `/private/var/…` there would make the
    // binding unreadable exactly where reading it matters.
    let config_root = crate::provenance::resolve(&bound.registry.root)
        .display()
        .to_string();
    let matches_record = record
        .context
        .as_ref()
        .map(|context| context.config_root == config_root);
    Binding {
        config_root,
        source: bound.registry.root_source,
        matches_record,
        roots: bound.roots.clone(),
    }
}

/// The finish stamp is the record's own: stamped and verdict-bearing means
/// finished; anything else, with the child known dead, is interrupted.
fn finished_or_interrupted(record: &RunRecord) -> RunState {
    if record.finished.is_some() && record.verdict.is_some() {
        RunState::Finished
    } else {
        RunState::Interrupted
    }
}

/// The `run_status` result. Every state carries the same complete run-view
/// shape; running records are verdict-less and interrupted records receive
/// the report layer's synthetic instrument-error verdict.
fn status_result(state: RunState, record: &RunRecord, binding: Binding) -> CallToolResult {
    let state_str = match state {
        RunState::Finished => "finished",
        RunState::Running => "running",
        RunState::Interrupted => "interrupted",
    };
    let canonical = report::render_json(record, state);
    let parsed: Value = serde_json::from_str(&canonical).expect("render_json emits valid JSON");
    // `binding` sits BESIDE `record`, never inside it: the record is the
    // canonical verdict object and must stay byte-identical to the CLI's
    // (honesty test 10). Where the server is bound right now is a fact
    // about this call, not about the run.
    let mut result = CallToolResult::structured(json!({
        "state": state_str,
        "record": parsed,
        "binding": binding,
    }));
    result.content = vec![ContentBlock::text(canonical)];
    result
}

/// Kill a supervised CLI child and its tool's process group, then reap.
///
/// Unix ordering is load-bearing: the CLI dies FIRST, so it can never
/// observe its tool's death and write a finished record for a cancelled
/// run — the run must read as interrupted, not as a fabricated verdict.
/// The tool group (its pid from `tool.pid`, a group leader since spawn) is
/// killed second; a missing pid file (the pre-write cancel window, or a
/// failed write) leaves the group to its own lifetime — best-effort, as
/// documented.
///
/// Windows reverses the shape: `taskkill /T` walks live parent-pid links,
/// so the tree kill must start from the still-alive CLI; a second taskkill
/// on the tool pid is the backstop, and everything is best-effort.
async fn kill_run(mut child: Child, tool_pid_path: &std::path::Path) {
    let tool_pid = std::fs::read_to_string(tool_pid_path)
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok());
    #[cfg(unix)]
    {
        let _ = child.start_kill();
        if let Some(pid) = tool_pid {
            // SAFETY: killpg sends a signal to the tool's own group (a
            // leader since `process_group(0)` at spawn), never ours.
            let _ = unsafe { libc::killpg(pid as libc::pid_t, libc::SIGKILL) };
        }
    }
    #[cfg(windows)]
    {
        if let Some(cli_pid) = child.id() {
            let _ = Command::new("taskkill")
                .args(["/PID", &cli_pid.to_string(), "/T", "/F"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await;
        }
        if let Some(pid) = tool_pid {
            let _ = Command::new("taskkill")
                .args(["/PID", &pid.to_string(), "/T", "/F"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await;
        }
        let _ = child.start_kill();
    }
    let _ = tokio::time::timeout(EXIT_TIMEOUT, child.wait()).await;
}

fn id_shaped(line: &str) -> bool {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(r"^\d{8}-\d{6}Z-\d+-\d{6,}$").expect("a valid literal regex")
    })
    .is_match(line)
}

#[tool_router]
impl PanoptestMcp {
    pub fn new(pinned_root: Option<PathBuf>) -> Self {
        Self {
            tool_router: Self::tool_router(),
            children: Mutex::new(HashMap::new()),
            roots_refusal: Mutex::new(None),
            pinned_root,
        }
    }

    #[tool(description = "Start a suite run; returns {run_id} immediately while the run continues")]
    async fn start_run(
        &self,
        peer: Peer<RoleServer>,
        Parameters(req): Parameters<StartRunRequest>,
    ) -> Result<Json<StartRunResponse>, ErrorData> {
        let bound = self.resolve_registry(&peer).await?;
        self.start_cli("run", &req.suite, &req.params, &bound).await
    }

    #[tool(description = "Start a named gate; returns {run_id} immediately while it runs")]
    async fn start_gate(
        &self,
        peer: Peer<RoleServer>,
        Parameters(req): Parameters<StartGateRequest>,
    ) -> Result<Json<StartRunResponse>, ErrorData> {
        let bound = self.resolve_registry(&peer).await?;
        self.start_cli("check", &req.gate, &req.params, &bound)
            .await
    }

    #[tool(
        description = "State of a run (running | finished | interrupted) plus, once a record \
                       exists, the same canonical verdict JSON `panoptest show --json` prints"
    )]
    async fn run_status(
        &self,
        peer: Peer<RoleServer>,
        Parameters(req): Parameters<RunStatusRequest>,
    ) -> Result<CallToolResult, ErrorData> {
        let bound = self.resolve_registry(&peer).await?;
        let registry = &bound.registry;
        let (store, searched) = self.store_for(&req.run_id, registry);
        // Observe BEFORE reading: if the child already exited, its finished
        // record (written before exit) is guaranteed on disk for the read.
        let observed = self.observe(&req.run_id);
        let record = store.read_record(&req.run_id).map_err(|e| {
            // Name the tree that was searched: "no stored run" is otherwise
            // indistinguishable from "you are bound somewhere else now",
            // which is the likelier cause once a session has moved.
            invalid(format!("{e} — searched `{}`", searched.display()))
        })?;
        let state = match observed {
            Observed::Running => RunState::Running,
            // Exact: our child is gone, so "no finish stamp" means
            // interrupted NOW — never the store's grace-window guess. The
            // server never fabricates a verdict it did not observe.
            Observed::Exited => finished_or_interrupted(&record),
            Observed::Foreign => record.state(OffsetDateTime::now_utc()),
        };
        Ok(status_result(state, &record, binding(&bound, &record)))
    }

    #[tool(
        description = "Bounded excerpt from a stored run's stdout, stderr, or an artifact file \
                       (grep/head/tail selection; default 4096 bytes, hard cap 8192)"
    )]
    async fn get_output(
        &self,
        peer: Peer<RoleServer>,
        Parameters(req): Parameters<GetOutputRequest>,
    ) -> Result<Json<OutputResponse>, ErrorData> {
        let bound = self.resolve_registry(&peer).await?;
        let registry = &bound.registry;
        let stream = match req.stream.as_deref() {
            None | Some("stdout") => StreamKind::Stdout,
            Some("stderr") => StreamKind::Stderr,
            Some("artifact") => StreamKind::Artifact,
            Some(other) => {
                return Err(invalid(format!(
                    "unknown stream `{other}` (stdout | stderr | artifact)"
                )));
            }
        };
        // Re-enforce what clap enforces for the CLI: the selection rules
        // hold on every surface.
        if req.head.is_some() && req.tail.is_some() {
            return Err(invalid("head and tail are mutually exclusive"));
        }
        let grep = req
            .grep
            .as_deref()
            .map(regex::Regex::new)
            .transpose()
            .map_err(|e| invalid(format!("bad grep regex: {e}")))?;
        let selection = output::Selection {
            grep,
            head: req
                .head
                .map(|value| usize::try_from(value).unwrap_or(usize::MAX)),
            tail: req
                .tail
                .map(|value| usize::try_from(value).unwrap_or(usize::MAX)),
            // The frozen caps: requested-or-default, never past the hard cap.
            max_bytes: Some(
                req.max_bytes
                    .map(|value| usize::try_from(value).unwrap_or(usize::MAX))
                    .unwrap_or(MCP_DEFAULT_MAX_BYTES)
                    .min(MCP_HARD_CAP_BYTES),
            ),
        };
        let root = self
            .root_for(&req.run_id)
            .unwrap_or_else(|| registry.root.clone());
        let run_id = req.run_id.clone();
        let path = req.path.clone();
        // A multi-hundred-MB mutants log must not stall the reactor.
        let excerpt = tokio::task::spawn_blocking(move || {
            let store = Store::open(&root);
            output::read_excerpt(&store, &run_id, stream, path.as_deref(), &selection)
        })
        .await
        .map_err(|e| ErrorData::internal_error(format!("the output read task failed: {e}"), None))?
        .map_err(invalid)?;
        Ok(Json(OutputResponse {
            text: excerpt.text,
            truncated: excerpt.truncated,
            total_bytes: excerpt.total_bytes as u64,
        }))
    }

    #[tool(
        description = "Page through a run's immutable violations (default 10 items/4096 bytes; \
                       hard caps 50 items/8192 bytes)"
    )]
    async fn get_violations(
        &self,
        peer: Peer<RoleServer>,
        Parameters(req): Parameters<GetViolationsRequest>,
    ) -> Result<Json<ViolationsResponse>, ErrorData> {
        let bound = self.resolve_registry(&peer).await?;
        let registry = &bound.registry;
        let root = self
            .root_for(&req.run_id)
            .unwrap_or_else(|| registry.root.clone());
        let run_id = req.run_id.clone();
        let offset = req.offset.unwrap_or(0);
        let limit = req
            .limit
            .map(|value| usize::try_from(value).unwrap_or(usize::MAX))
            .unwrap_or(VIOLATIONS_DEFAULT_ITEMS)
            .clamp(1, VIOLATIONS_MAX_ITEMS);
        let max_bytes = req
            .max_bytes
            .map(|value| usize::try_from(value).unwrap_or(usize::MAX))
            .unwrap_or(VIOLATIONS_DEFAULT_BYTES)
            .clamp(1, VIOLATIONS_MAX_BYTES);
        let page = tokio::task::spawn_blocking(move || {
            Store::open(&root).read_violations_page(&run_id, offset, limit, max_bytes)
        })
        .await
        .map_err(|e| {
            ErrorData::internal_error(format!("the violation read task failed: {e}"), None)
        })?
        .map_err(|e| invalid(e.to_string()))?;
        Ok(Json(ViolationsResponse {
            items: page.items,
            total: page.total,
            next_offset: page.next_offset,
            truncated: page.truncated,
        }))
    }

    #[tool(
        description = "Cancel a run started by this server: kills the runner and the tool's \
                       whole process group; the run then reads as interrupted"
    )]
    async fn cancel_run(
        &self,
        peer: Peer<RoleServer>,
        Parameters(req): Parameters<CancelRunRequest>,
    ) -> Result<Json<CancelRunResponse>, ErrorData> {
        let bound = self.resolve_registry(&peer).await?;
        let registry = &bound.registry;
        let (store, _) = self.store_for(&req.run_id, registry);
        // Take the child out under the lock (the entry tombstones to Done
        // right here); the killing happens outside it.
        let child = {
            let mut children = self.children.lock().expect("child table poisoned");
            match children.get_mut(&req.run_id) {
                Some(RunEntry {
                    state: state @ Supervised::Running(_),
                    ..
                }) => match std::mem::replace(state, Supervised::Done) {
                    Supervised::Running(child) => *child,
                    Supervised::Done => unreachable!("matched Running above"),
                },
                Some(_) => {
                    return Err(invalid(format!("run {} has already ended", req.run_id)));
                }
                // The frozen text scopes cancel to "the child's" group: for
                // a run we never started we hold no child, and a stale
                // tool.pid risks killing a recycled pid.
                None => {
                    return Err(invalid(format!(
                        "run {} was not started by this MCP server; cancel_run only reaches \
                         the server's own runs",
                        req.run_id
                    )));
                }
            }
        };
        kill_run(child, &store.tool_pid_path(&req.run_id)).await;
        Ok(Json(CancelRunResponse {
            run_id: req.run_id,
            result: "killed".to_string(),
        }))
    }

    #[tool(description = "List the suites registered in panoptest.toml")]
    async fn list_suites(&self, peer: Peer<RoleServer>) -> Result<Json<Vec<SuiteInfo>>, ErrorData> {
        let bound = self.resolve_registry(&peer).await?;
        let registry = &bound.registry;
        Ok(Json(
            registry
                .suites
                .values()
                .map(|s| SuiteInfo {
                    name: s.name.clone(),
                    parser: s.parser.as_str().to_string(),
                    expect: s.expect.as_str().to_string(),
                    params: s.params.clone(),
                    description: s.description.clone(),
                })
                .collect(),
        ))
    }

    #[tool(description = "List the named gates registered in panoptest.toml")]
    async fn list_gates(&self, peer: Peer<RoleServer>) -> Result<Json<Vec<GateInfo>>, ErrorData> {
        let bound = self.resolve_registry(&peer).await?;
        let registry = &bound.registry;
        Ok(Json(
            registry
                .gates
                .values()
                .map(|gate| GateInfo {
                    name: gate.name.clone(),
                    suites: gate.suites.clone(),
                    params: gate.params.clone(),
                    description: gate.description.clone(),
                })
                .collect(),
        ))
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for PanoptestMcp {
    fn get_info(&self) -> ServerInfo {
        ServerInfo::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("panoptest", env!("CARGO_PKG_VERSION")))
            .with_instructions(
                "Evidence-grade test orchestration: run registered suites and read \
                 verdicts (met | violated | instrument_error) with bounded output.",
            )
    }
}

/// Serve stdio MCP until the client disconnects — the synchronous entry the
/// CLI dispatches to. A clean disconnect returns Ok (exit 0); transport or
/// runtime errors ride the CLI's usage-error path (exit 1).
pub fn serve(pinned_root: Option<PathBuf>) -> Result<(), String> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("cannot build the async runtime: {e}"))?;
    rt.block_on(async {
        let running = PanoptestMcp::new(pinned_root)
            .serve(stdio())
            .await
            .map_err(|e| format!("mcp serve failed: {e}"))?;
        running
            .waiting()
            .await
            .map_err(|e| format!("mcp server task failed: {e}"))?;
        Ok(())
    })
}

// The rest of this module is covered by `tests/mcp.rs`, which drives the
// real binary over the real wire. These few are the exception: URI decoding
// is pure, has edge cases no wire test would naturally reach (a Windows
// drive letter on a Unix CI runner, a malformed escape), and is the one
// place a silent misparse would send a run to the wrong tree.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_uris_decode_to_paths() {
        assert_eq!(
            file_uri_to_path("file:///Users/dev/repo"),
            Some(PathBuf::from("/Users/dev/repo"))
        );
        assert_eq!(
            file_uri_to_path("file:///Users/dev/my%20repo"),
            Some(PathBuf::from("/Users/dev/my repo")),
            "percent escapes are why this is not a strip_prefix"
        );
        assert_eq!(
            file_uri_to_path("file://localhost/Users/dev/repo"),
            Some(PathBuf::from("/Users/dev/repo")),
            "an explicit localhost authority still names this machine"
        );
        assert_eq!(
            file_uri_to_path("file:///100%25"),
            Some(PathBuf::from("/100%"))
        );
    }

    /// The URI's leading slash is syntax, not path. Asserted on every
    /// platform: a Unix-only CI run would otherwise never exercise it, and
    /// the Windows failure would be a silent bind to a nonexistent root.
    #[test]
    fn windows_drive_letters_shed_the_uri_slash() {
        assert_eq!(
            file_uri_to_path("file:///C:/Users/dev/repo"),
            Some(PathBuf::from("C:/Users/dev/repo"))
        );
        assert_eq!(
            file_uri_to_path("file:///c:/x"),
            Some(PathBuf::from("c:/x"))
        );
    }

    /// Anything that is not a local path must be declined, not guessed at:
    /// a wrong guess here binds the run to the wrong tree, which is the
    /// failure this whole path exists to prevent.
    #[test]
    fn non_local_or_malformed_uris_are_declined() {
        for uri in [
            "https://example.com/repo",
            "file://otherhost/repo",
            "file:relative",
            "file:///bad%2",
            "file:///bad%zz",
            "",
        ] {
            assert_eq!(file_uri_to_path(uri), None, "{uri}");
        }
    }
}
