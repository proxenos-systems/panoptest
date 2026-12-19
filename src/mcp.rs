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
//! launch, else the `root` named in the call itself, else the client's own
//! roots, else the walk-up from the server's working directory. Only the
//! caller can say where a session actually is: the process keeps the
//! directory it was launched in for its whole life, so a facade that trusts
//! its own cwd serves the wrong tree the moment the session moves —
//! confidently, and silently.
//!
//! Two channels carry that answer, and both are kept. `roots` is the
//! protocol's own and conforming clients serve it. A per-call `root` is a
//! tool argument, which no client can fail to support: it asks nothing of
//! the host but the call it was already making, and the instruction to pass
//! it rides the schema every client fetches. A launch pin and a call `root`
//! that resolve *different* registries is an error naming both — two
//! deliberate bindings that contradict each other are never reconciled
//! silently, in either direction.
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
//! advertised it and then hung). The roots path cannot rebind a moved
//! session there, which is precisely what the per-call `root` is for: the
//! harness will not answer `roots/list`, but the calling agent knows its own
//! working directory perfectly well and can simply say it in the call. When
//! it says nothing, the fallback is at least *stated*: `run_status` reports
//! the binding and `RootsReport` names why the client was not followed, and
//! every run record carries the tree it actually measured. A wrong binding
//! stays wrong, but it stops being invisible.
//!
//! A missing registry is a per-call error and the server keeps serving —
//! dying at startup would read as "failed to connect" in the client
//! instead of naming `panoptest init`. Where the caller can still fix it —
//! a `panoptest.toml` that cannot be found or loaded — the refusal rides
//! back as a normal tool result flagged `isError`, not a JSON-RPC protocol
//! error: the spec reserves protocol errors for malformed requests, and
//! clients treat them as a broken server (some circuit-break the tools
//! after a few, locking them away precisely when the agent most needs to
//! read the error). See `ResolutionError`.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use rmcp::{
    ErrorData, Json, Peer, RoleServer, ServerHandler, ServiceExt,
    handler::server::{router::tool::ToolRouter, tool::IntoCallToolResult, wrapper::Parameters},
    model::{
        CallToolResponse, CallToolResult, ContentBlock, DiscoverResult, Implementation,
        ServerCapabilities, ServerConfig,
    },
    service::{RequestContext, ServerInitializeError},
    tool, tool_handler, tool_router,
    transport::stdio,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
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

// The two listings are wrapped in an object rather than returned as a bare
// array because MCP's `structuredContent` is specified as a JSON *object*.
// A top-level array validates against no object schema, so a strict client
// rejects the whole response before it reaches the caller — the tool reads
// as broken rather than as returning an odd shape. The element shape inside
// is unchanged.
#[derive(Serialize, JsonSchema)]
struct SuiteListResponse {
    suites: Vec<SuiteInfo>,
}

#[derive(Serialize, JsonSchema)]
struct GateListResponse {
    gates: Vec<GateInfo>,
}

// Every request below refuses unknown arguments rather than ignoring them.
// A misspelled `expected_branch` would otherwise silently disable the
// assertion it was meant to make — the caller believing a guard is armed
// that never was — and a `root` offered to a read, which follows the run's
// own tree by design, would be dropped rather than answered. (A plain
// comment, not a doc one: schemars would carry a doc comment into the
// published tool schema, where this note does not belong.)
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct StartRunRequest {
    /// Name of a suite registered in panoptest.toml
    suite: String,
    /// Suite parameters, e.g. {"package": "scanner"}
    #[serde(default)]
    params: BTreeMap<String, String>,
    /// Absolute path of the directory you are working in right now — your
    /// current working directory. Pass it: it binds this run to that tree's
    /// registry even though this server may have been launched in a
    /// different checkout, which is what happens after moving into a git
    /// worktree. A path with no registry is a named error, never a silent
    /// bind to some other tree.
    root: Option<String>,
    /// Refuse to start unless the bound tree has this branch checked out.
    /// The refusal names the expected branch, the actual one, and the root.
    expected_branch: Option<String>,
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
///
/// Tagged the way [`RootsReport`] is, and with the same `outcome` key, so
/// the caller reads one vocabulary rather than two. (`outcome` rather than
/// `state`, which the reply already uses for the run's own.) A binding that
/// could not be resolved is a distinct answer from a binding that disagrees
/// with the record, and collapsing the two would leave the caller unable to
/// tell "you are somewhere else now" from "you are nowhere at all".
#[derive(Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
enum Binding {
    Bound {
        config_root: String,
        source: RootSource,
        /// Whether the record's own config root matches the binding above.
        /// `None` for records written before provenance existed — unknown,
        /// and said so rather than guessed.
        matches_record: Option<bool>,
        /// How the client's roots figured in this binding, including why
        /// they were passed over if they were.
        roots: RootsReport,
    },
    /// No live binding could be resolved. The run still reads — it is
    /// followed to its own tree — but there is nothing to compare it
    /// against, and `detail` carries the reason verbatim rather than
    /// leaving an absence to be guessed at.
    Unresolved { detail: String },
    /// The run was bound by its own call's `root`, and this server resolves
    /// no binding of its own to compare it with. Nothing is wrong: a server
    /// launched outside any registry, serving runs that each name their
    /// tree, is the recommended setup, and the record's `context` already
    /// says which tree was measured. So no error text and no advice — the
    /// resolution error is the server's, not the run's, and following its
    /// `panoptest init` advice would create a stray registry that then
    /// disagrees with every call-bound record.
    CallBound,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct StartGateRequest {
    /// Name of a gate registered in panoptest.toml
    gate: String,
    /// Gate parameters, forwarded only to member suites that declare them
    #[serde(default)]
    params: BTreeMap<String, String>,
    /// Absolute path of the directory you are working in right now — your
    /// current working directory. Pass it: it binds this gate to that tree's
    /// registry even though this server may have been launched in a
    /// different checkout, which is what happens after moving into a git
    /// worktree. A path with no registry is a named error, never a silent
    /// bind to some other tree.
    root: Option<String>,
    /// Refuse to start unless the bound tree has this branch checked out.
    /// The refusal names the expected branch, the actual one, and the root.
    expected_branch: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct GetMetricsRequest {
    /// Absolute path of the directory you are working in right now. Every
    /// worktree of one repository shares its metrics, so any of them
    /// answers for the repository.
    root: Option<String>,
    /// Only count runs that finished at or after this time: RFC 3339, or
    /// YYYY-MM-DD for midnight UTC. Omit it for all recorded history.
    since: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RunStatusRequest {
    /// A run id as returned by start_run (or `panoptest runs`)
    run_id: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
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
    /// Byte position in the stream to start reading from (default 0). Pass
    /// the previous reply's `next_offset` to read the next page: without
    /// grep the pages concatenate to the whole stream, with grep to every
    /// matching line. Not with `tail`.
    offset: Option<u64>,
}

#[derive(Serialize, JsonSchema)]
struct OutputResponse {
    text: String,
    /// The excerpt was cut at the byte cap (on a char boundary).
    truncated: bool,
    /// Size of the whole source stream before selection — what you are NOT
    /// seeing.
    total_bytes: u64,
    /// Where this read stopped short of the end of the stream (the byte cap
    /// or `head`): pass it as `offset` to read on. `null` once the read
    /// reached the end.
    next_offset: Option<u64>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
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
#[serde(deny_unknown_fields)]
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

/// The one short line that turns a registry failure into a fixable answer:
/// the agent that just wrote a bad `panoptest.toml` is told the shape the
/// file was supposed to have, rather than only the parser's complaint.
const CONFIG_FORMAT_HINT: &str = "expected: schema = 1, then one [suite.<name>] table per suite \
                                  (cmd, parser, expect; optional timeout, env, description) and \
                                  optional [gate.<name>] tables (suites)";

/// Why a call could not resolve a registry — and which channel carries the
/// answer back.
///
/// The split is the MCP spec's: a JSON-RPC protocol error is for a
/// *malformed request*. A `panoptest.toml` the model can rewrite is not one,
/// and clients treat protocol errors as a broken server — some count them
/// toward a circuit breaker that locks the tools away, which is exactly
/// when the agent most needs to read the error. So
/// a found-or-load failure of `panoptest.toml` comes back as a normal tool
/// result flagged `isError`, its text naming the fix; request-level
/// failures (a relative root, two bindings that disagree, a malformed call)
/// stay protocol errors.
#[derive(Clone)]
enum ResolutionError {
    /// A failure the wire keeps reporting as a JSON-RPC protocol error.
    Protocol(ErrorData),
    /// `panoptest.toml` was not found or refused to load: the bare error
    /// message. [`CONFIG_FORMAT_HINT`] joins it only on the way out as a
    /// tool result, so a binding note beside a healthy record stays one
    /// line.
    Config(String),
}

impl ResolutionError {
    /// The bare message carried on either channel, for reporting beside a
    /// record (see [`binding`]).
    fn message(&self) -> &str {
        match self {
            Self::Protocol(error) => error.message.as_ref(),
            Self::Config(message) => message,
        }
    }
}

impl From<ErrorData> for ResolutionError {
    fn from(error: ErrorData) -> Self {
        Self::Protocol(error)
    }
}

impl From<config::ConfigError> for ResolutionError {
    fn from(error: config::ConfigError) -> Self {
        Self::Config(error.to_string())
    }
}

impl IntoCallToolResult for ResolutionError {
    fn into_call_tool_result(self) -> Result<CallToolResponse, ErrorData> {
        match self {
            Self::Protocol(error) => Err(error),
            Self::Config(message) => Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "{message}\n{CONFIG_FORMAT_HINT}"
            ))])
            .into()),
        }
    }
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
    /// The call named its own `root`; the client was not asked.
    Call,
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

/// Resolve a per-call `root` to the directory holding its registry.
///
/// The value is validated before the walk-up, because each failure caught
/// here would otherwise bind something. A relative path could only be joined
/// against this process's working directory — the very directory that goes
/// stale when a session moves, and the whole reason this parameter exists. A
/// path that is not an existing directory sits in no git worktree, so
/// `discover_root` would find no boundary and walk upward unbounded from a
/// name that does not exist; a hallucinated path must not be able to reach a
/// registry that way.
///
/// Past those, resolution is the same walk-up every other surface uses,
/// under the same worktree boundary: a stale root fails as a named error,
/// never as a confident verdict about a tree the caller did not mean.
fn resolve_call_root(dir: &Path) -> Result<PathBuf, ResolutionError> {
    if !dir.is_absolute() {
        return Err(ResolutionError::Protocol(invalid(format!(
            "root `{}` is relative; pass the absolute path of your working directory (a \
             relative path could only resolve against this server's own directory, which is \
             what `root` exists to bypass)",
            dir.display()
        ))));
    }
    if !dir.is_dir() {
        return Err(ResolutionError::Protocol(invalid(format!(
            "root `{}` is not an existing directory",
            dir.display()
        ))));
    }
    Ok(config::discover_root(dir)?)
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
            // Arithmetic, not `(hi << 4) | lo`: the nibbles never overlap,
            // so `|` and `^` agree and a mutant swapping them is invisible.
            out.push(hi * 16 + lo);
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
/// onto the store's read-time liveness test, which reports a dead run as
/// running until its heartbeat goes stale (two minutes; an hour for a
/// record with no heartbeat) — exactly the dishonesty the frozen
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
    /// Set once `server/discover` is answered. rmcp answers it before any
    /// session exists, so a client that asks and leaves ends in
    /// `ConnectionClosed`; [`serve`] reads this to call that clean.
    discovered: Arc<AtomicBool>,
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

    /// Resolve the registry for a tool that takes no `root` of its own.
    ///
    /// The reads are those tools, deliberately: they follow the run's own
    /// tree, and a caller-supplied root there could only point a read away
    /// from the store holding the evidence it is asking about.
    async fn resolve_registry(&self, peer: &Peer<RoleServer>) -> Result<Bound, ResolutionError> {
        self.resolve(peer, None).await
    }

    /// Resolve the registry for one call: the launch pin, else the call's own
    /// `root`, else the client's roots, else the walk-up. Never cached — see
    /// the module doc.
    async fn resolve(
        &self,
        peer: &Peer<RoleServer>,
        call_root: Option<&Path>,
    ) -> Result<Bound, ResolutionError> {
        let declared = peer
            .peer_info()
            .is_some_and(|info| info.capabilities.roots.is_some());
        let report = |outcome| RootsReport { outcome, declared };

        if let Some(dir) = call_root {
            let root = resolve_call_root(dir)?;
            match &self.pinned_root {
                None => {
                    let registry = config::load(&root, RootSource::Call)?;
                    return Ok(Bound {
                        registry,
                        roots: report(RootsOutcome::Call),
                    });
                }
                Some(pin) => {
                    // Compared by resolved registry rather than by spelling,
                    // so a subdirectory of the pin — or the same directory
                    // reached by another name — agrees with it. The refusal
                    // is reserved for two deliberate bindings that genuinely
                    // disagree, and it names both trees: a caller told only
                    // one of them cannot tell which to change.
                    if crate::provenance::resolve(&root) != crate::provenance::resolve(pin) {
                        return Err(ResolutionError::Protocol(invalid(format!(
                            "root_mismatch: this server is pinned to `{}` by --root, but the \
                             call named `{}` (registry `{}`) — two deliberate bindings \
                             disagree; drop the call's root, or serve that tree from a server \
                             without --root",
                            pin.display(),
                            dir.display(),
                            root.display(),
                        ))));
                    }
                    // Agreement, so nothing is in dispute: the pin binds, and
                    // the record says `flag` — this binding would be the same
                    // one with or without the call's root.
                }
            }
        }

        if let Some(root) = &self.pinned_root {
            let registry = config::load(root, RootSource::Flag)?;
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
                    let registry = config::load(&root, RootSource::ClientRoot)?;
                    return Ok(Bound {
                        registry,
                        roots: report(RootsOutcome::Used),
                    });
                }
                ClientBinding::Unresolved(error) => return Err(error.into()),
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
    fn bind_to_cwd(&self, roots: RootsReport) -> Result<Bound, ResolutionError> {
        let cwd = std::env::current_dir().map_err(|e| {
            ResolutionError::Protocol(ErrorData::internal_error(
                format!("cannot determine the working directory: {e}"),
                None,
            ))
        })?;
        let root = config::discover_root(&cwd)?;
        let registry = config::load(&root, RootSource::Cwd)?;
        Ok(Bound { registry, roots })
    }

    /// The tree a read must look in: the run's own if this server started
    /// it, else whatever the live binding resolves — and only then does
    /// resolving have to succeed.
    ///
    /// The order is the whole fix. A run whose tree we hold is not made
    /// unreadable by a binding that has nothing to do with it: resolving
    /// first meant a session that moved into a registry-less worktree could
    /// not read back the run it had started seconds earlier, which is
    /// exactly the promise "reads follow the run" was supposed to keep. A
    /// run this server never started is findable only through the live
    /// binding, so there a resolution failure is still fatal — correctly,
    /// since there is no store to read.
    async fn read_root(
        &self,
        peer: &Peer<RoleServer>,
        run_id: &str,
    ) -> Result<PathBuf, ResolutionError> {
        match self.root_for(run_id) {
            Some(root) => Ok(root),
            None => Ok(self.resolve_registry(peer).await?.registry.root),
        }
    }

    async fn start_cli(
        &self,
        subcommand: &str,
        name: &str,
        params: &BTreeMap<String, String>,
        bound: &Bound,
    ) -> Result<Json<StartRunResponse>, ResolutionError> {
        let registry = &bound.registry;
        let exe = std::env::current_exe().map_err(|e| {
            ResolutionError::Protocol(ErrorData::internal_error(
                format!("cannot locate the panoptest binary: {e}"),
                None,
            ))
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
            ResolutionError::Protocol(ErrorData::internal_error(
                format!("cannot spawn the runner: {e}"),
                None,
            ))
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
                let mut message = drain_refusal(first, &mut lines).await;
                let _ = tokio::time::timeout(EXIT_TIMEOUT, child.wait()).await;
                if message.is_empty() {
                    message = "the runner exited without releasing a run id".to_string();
                }
                Err(ResolutionError::Protocol(invalid(message)))
            }
            Ok(Err(e)) => {
                let _ = child.start_kill();
                let _ = tokio::time::timeout(EXIT_TIMEOUT, child.wait()).await;
                Err(ResolutionError::Protocol(ErrorData::internal_error(
                    format!("cannot read the runner's stderr: {e}"),
                    None,
                )))
            }
            Err(_) => {
                let _ = child.start_kill();
                let _ = tokio::time::timeout(EXIT_TIMEOUT, child.wait()).await;
                Err(ResolutionError::Protocol(ErrorData::internal_error(
                    "timed out waiting for the runner to release a run id",
                    None,
                )))
            }
        }
    }
}

/// What the server is bound to for this call, and whether the run being
/// read came from that same tree.
fn binding(bound: Result<&Bound, &ResolutionError>, record: &RunRecord) -> Binding {
    let bound = match bound {
        Ok(bound) => bound,
        Err(_)
            if record
                .context
                .as_ref()
                .is_some_and(|context| context.root_source == RootSource::Call) =>
        {
            return Binding::CallBound;
        }
        Err(error) => {
            return Binding::Unresolved {
                detail: error.message().to_string(),
            };
        }
    };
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
    Binding::Bound {
        config_root,
        source: bound.registry.root_source,
        matches_record,
        roots: bound.roots.clone(),
    }
}

/// Refuse the call unless the bound tree has `expected` checked out.
///
/// The case `root` cannot catch: the tree is right and the checkout is not.
/// A tree with no branch to compare — detached, or no git provenance at
/// all — is refused rather than passed, because an assertion that passes
/// vacuously has answered a question nobody could check, which is the exact
/// shape of instrument lie this crate exists to refuse.
fn assert_expected_branch(bound: &Bound, expected: &str) -> Result<(), ErrorData> {
    let context = crate::provenance::capture(&bound.registry.root, bound.registry.root_source);
    let root = &context.config_root;
    match context.git {
        None => Err(invalid(format!(
            "branch_mismatch: expected branch `{expected}`, but `{root}` has no git provenance \
             (not a repository, or git unavailable) — the assertion cannot be verified"
        ))),
        Some(git) => match git.branch {
            None => Err(invalid(format!(
                "branch_mismatch: expected branch `{expected}`, but HEAD is detached at {} in \
                 `{root}`",
                git.head
            ))),
            Some(actual) if actual != expected => Err(invalid(format!(
                "branch_mismatch: expected branch `{expected}`, but `{root}` has `{actual}` \
                 checked out"
            ))),
            Some(_) => Ok(()),
        },
    }
}

/// The CLI's refusal before it released a run id: its first stderr line
/// and every line after it, joined, until the stream ends, a line is slow
/// to come, or 8 KiB have been gathered.
async fn drain_refusal<R: tokio::io::AsyncBufRead + Unpin>(
    first: Option<String>,
    lines: &mut tokio::io::Lines<R>,
) -> String {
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
    message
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
    let mut reply = json!({
        "state": state_str,
        "record": parsed,
        "binding": binding,
    });
    // The record inlines a bounded preview. Say outright when it is not the
    // whole list, and which tool holds the rest: a caller that takes the
    // preview for the evidence leaves the protocol to read files instead.
    if let Some(verdict) = &record.verdict
        && (verdict.violations.len() as u64) < verdict.violations_total
    {
        reply["more_violations"] = json!({
            "shown": verdict.violations.len(),
            "total": verdict.violations_total,
            "tool": "get_violations",
        });
    }
    let mut result = CallToolResult::structured(reply);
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
            discovered: Arc::default(),
            pinned_root,
        }
    }

    #[tool(
        description = "Start a suite run; returns {run_id} immediately while the run continues. \
                       Pass `root` = the directory you are working in, so the run binds to your \
                       tree: this server may have been launched in a different checkout."
    )]
    async fn start_run(
        &self,
        peer: Peer<RoleServer>,
        Parameters(req): Parameters<StartRunRequest>,
    ) -> Result<Json<StartRunResponse>, ResolutionError> {
        let bound = self
            .resolve(&peer, req.root.as_deref().map(Path::new))
            .await?;
        if let Some(expected) = req.expected_branch.as_deref() {
            assert_expected_branch(&bound, expected)?;
        }
        self.start_cli("run", &req.suite, &req.params, &bound).await
    }

    #[tool(
        description = "Start a named gate; returns {run_id} immediately while it runs. Pass \
                       `root` = the directory you are working in, so the gate binds to your \
                       tree: this server may have been launched in a different checkout."
    )]
    async fn start_gate(
        &self,
        peer: Peer<RoleServer>,
        Parameters(req): Parameters<StartGateRequest>,
    ) -> Result<Json<StartRunResponse>, ResolutionError> {
        let bound = self
            .resolve(&peer, req.root.as_deref().map(Path::new))
            .await?;
        if let Some(expected) = req.expected_branch.as_deref() {
            assert_expected_branch(&bound, expected)?;
        }
        self.start_cli("check", &req.gate, &req.params, &bound)
            .await
    }

    #[tool(
        description = "State of a run (running | finished | interrupted) plus, once a record \
                       exists, the same canonical verdict JSON `panoptest show --json` prints. \
                       The record's violations are a preview (at most 5 items / 2 KiB); when it \
                       is shorter than `violations_total`, `more_violations` says so and \
                       get_violations pages the rest."
    )]
    async fn run_status(
        &self,
        peer: Peer<RoleServer>,
        Parameters(req): Parameters<RunStatusRequest>,
    ) -> Result<CallToolResult, ResolutionError> {
        // The one read with something to report, so it still asks — but a
        // binding it cannot resolve is now something to state, not something
        // to fail on. Only a run this server never started depends on it.
        let known = self.root_for(&req.run_id);
        let bound = self.resolve_registry(&peer).await;
        let searched = match (known, bound.as_ref()) {
            (Some(root), _) => root,
            (None, Ok(bound)) => bound.registry.root.clone(),
            (None, Err(error)) => return Err(error.clone()),
        };
        let store = Store::open(&searched);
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
            Observed::Foreign => store.run_state(&record, &store.clock()),
        };
        Ok(status_result(
            state,
            &record,
            binding(bound.as_ref(), &record),
        ))
    }

    #[tool(
        description = "Bounded excerpt from a stored run's stdout, stderr, or an artifact file \
                       (grep/head/tail selection; default 4096 bytes, hard cap 8192). A read \
                       that stops short returns `next_offset`; pass it back as `offset` to \
                       page through the whole stream."
    )]
    async fn get_output(
        &self,
        peer: Peer<RoleServer>,
        Parameters(req): Parameters<GetOutputRequest>,
    ) -> Result<Json<OutputResponse>, ResolutionError> {
        let stream = match req.stream.as_deref() {
            None | Some("stdout") => StreamKind::Stdout,
            Some("stderr") => StreamKind::Stderr,
            Some("artifact") => StreamKind::Artifact,
            Some(other) => {
                return Err(invalid(format!(
                    "unknown stream `{other}` (stdout | stderr | artifact)"
                ))
                .into());
            }
        };
        // Re-enforce what clap enforces for the CLI: the selection rules
        // hold on every surface.
        if req.head.is_some() && req.tail.is_some() {
            return Err(invalid("head and tail are mutually exclusive").into());
        }
        if req.offset.is_some() && req.tail.is_some() {
            return Err(invalid(
                "offset and tail are mutually exclusive (offset pages forward; tail reads the end)",
            )
            .into());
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
            offset: req.offset.unwrap_or(0),
        };
        let root = self.read_root(&peer, &req.run_id).await?;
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
            next_offset: excerpt.next_offset,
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
    ) -> Result<Json<ViolationsResponse>, ResolutionError> {
        let root = self.read_root(&peer, &req.run_id).await?;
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
    ) -> Result<Json<CancelRunResponse>, ResolutionError> {
        let store = Store::open(&self.read_root(&peer, &req.run_id).await?);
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
                    return Err(invalid(format!("run {} has already ended", req.run_id)).into());
                }
                // The frozen text scopes cancel to "the child's" group: for
                // a run we never started we hold no child, and a stale
                // tool.pid risks killing a recycled pid.
                None => {
                    return Err(invalid(format!(
                        "run {} was not started by this MCP server; cancel_run only reaches \
                         the server's own runs",
                        req.run_id
                    ))
                    .into());
                }
            }
        };
        kill_run(child, &store.tool_pid_path(&req.run_id)).await;
        Ok(Json(CancelRunResponse {
            run_id: req.run_id,
            result: "killed".to_string(),
        }))
    }

    #[tool(
        description = "Experimental: what panoptest has caught in this repository, across all \
                       its worktrees — runs by verdict, instrument errors by reason (a run \
                       that would have read green while measuring nothing), and mutation gaps \
                       found and closed. Quote `gaps.closed` (the scope that missed a mutant \
                       caught it at the same position after the code changed) together with \
                       `gaps.closed_any_scope`, never alone: the strict count runs low by \
                       design. Capped at 8192 bytes; `*_total` fields show any cut."
    )]
    async fn get_metrics(
        &self,
        peer: Peer<RoleServer>,
        Parameters(req): Parameters<GetMetricsRequest>,
    ) -> Result<Json<crate::metrics::Summary>, ResolutionError> {
        let bound = self
            .resolve(&peer, req.root.as_deref().map(Path::new))
            .await?;
        let since = req
            .since
            .as_deref()
            .map(crate::metrics::parse_since)
            .transpose()
            .map_err(invalid)?;
        let registry = bound.registry;
        // A year of history must not stall the reactor.
        let mut summary =
            tokio::task::spawn_blocking(move || crate::metrics::summary_for(&registry, since))
                .await
                .map_err(|e| {
                    ErrorData::internal_error(format!("the metrics read task failed: {e}"), None)
                })?
                // The request was valid by now: what fails here is the
                // environment, the registry or the files, never the call.
                .map_err(|e| ErrorData::internal_error(e, None))?;
        crate::metrics::fit(&mut summary, MCP_HARD_CAP_BYTES);
        Ok(Json(summary))
    }

    #[tool(description = "List the suites registered in panoptest.toml")]
    async fn list_suites(
        &self,
        peer: Peer<RoleServer>,
    ) -> Result<Json<SuiteListResponse>, ResolutionError> {
        let bound = self.resolve_registry(&peer).await?;
        let registry = &bound.registry;
        Ok(Json(SuiteListResponse {
            suites: registry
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
        }))
    }

    #[tool(description = "List the named gates registered in panoptest.toml")]
    async fn list_gates(
        &self,
        peer: Peer<RoleServer>,
    ) -> Result<Json<GateListResponse>, ResolutionError> {
        let bound = self.resolve_registry(&peer).await?;
        let registry = &bound.registry;
        Ok(Json(GateListResponse {
            gates: registry
                .gates
                .values()
                .map(|gate| GateInfo {
                    name: gate.name.clone(),
                    suites: gate.suites.clone(),
                    params: gate.params.clone(),
                    description: gate.description.clone(),
                })
                .collect(),
        }))
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for PanoptestMcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("panoptest", env!("CARGO_PKG_VERSION")))
            .with_instructions(
                "Evidence-grade test orchestration: run registered suites and read \
                 verdicts (met | violated | instrument_error) with bounded output.",
            )
    }

    /// The trait's own answer, noted for [`serve`].
    async fn discover(
        &self,
        _context: RequestContext<RoleServer>,
    ) -> Result<DiscoverResult, ErrorData> {
        self.discovered.store(true, Ordering::Relaxed);
        Ok(DiscoverResult::from_server_info(
            self.supported_protocol_versions().into_owned(),
            self.get_info(),
        ))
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
        let server = PanoptestMcp::new(pinned_root);
        let discovered = Arc::clone(&server.discovered);
        let running = match server.serve(stdio()).await {
            Ok(running) => running,
            Err(ServerInitializeError::ConnectionClosed(_))
                if discovered.load(Ordering::Relaxed) =>
            {
                return Ok(());
            }
            Err(e) => return Err(format!("mcp serve failed: {e}")),
        };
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
        // Hex letters in both cases, as a two-byte UTF-8 character: any
        // wrong nibble breaks the sequence. (`b` alone would not do — a
        // `byte / 97 + 10` mutant happens to get it right.)
        assert_eq!(
            file_uri_to_path("file:///tmp/caf%C3%A9"),
            Some(PathBuf::from("/tmp/café")),
            "uppercase hex"
        );
        assert_eq!(
            file_uri_to_path("file:///tmp/caf%c3%a9"),
            Some(PathBuf::from("/tmp/café")),
            "lowercase hex"
        );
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

    fn drain(first: &str, rest: &'static [u8]) -> String {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        rt.block_on(async {
            let mut lines = tokio::io::BufReader::new(rest).lines();
            drain_refusal(Some(first.to_string()), &mut lines).await
        })
    }

    /// A multi-line refusal arrives whole, line breaks kept, up to the
    /// 8 KiB cap and no further.
    #[test]
    fn a_pre_id_refusal_relays_every_line_up_to_the_cap() {
        assert_eq!(
            drain("error: one", b"two\nthree\n"),
            "error: one\ntwo\nthree"
        );
        let at_cap = "x".repeat(8192);
        assert_eq!(drain(&at_cap, b"more\n"), at_cap);
        let under = "x".repeat(8191);
        assert_eq!(drain(&under, b"y\n"), format!("{under}\ny"));
    }

    /// With the child known dead, only a stamped record that carries a
    /// verdict reads finished; either half alone reads interrupted.
    #[test]
    fn a_dead_child_reads_finished_only_with_stamp_and_verdict() {
        let raw = r#"{"schema":1,"run_id":"20260101-000000Z-1-000001",
            "target":{"kind":"suite","name":"t","argv":["true"],"cwd":".","env_names":[]},
            "started":"2026-01-01T00:00:00Z","finished":"2026-01-01T00:00:01Z",
            "duration_secs":1.0,"tool_exit":0,
            "verdict":{"kind":"met","evidence":"weak","counts":{},"violations_total":0,"violations":[]}}"#;
        let mut record: RunRecord = serde_json::from_str(raw).unwrap();
        assert_eq!(finished_or_interrupted(&record), RunState::Finished);
        let verdict = record.verdict.take();
        assert_eq!(finished_or_interrupted(&record), RunState::Interrupted);
        record.verdict = verdict;
        record.finished = None;
        assert_eq!(finished_or_interrupted(&record), RunState::Interrupted);
    }
}
