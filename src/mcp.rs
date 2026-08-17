// SPDX-License-Identifier: MIT OR Apache-2.0
//! The MCP stdio facade: a thin supervisor over the CLI and the run store.
//! `start_run` and `start_gate`
//! spawns the panoptest binary itself, so the CLI and the facade share one
//! execution path and the runner owns every meta write; verdict JSON is
//! single-sourced from `report::render_json`, byte-identical to the CLI's
//! `--json` (honesty test 10). Async (tokio) stays inside this module —
//! the rest of the crate is synchronous.
//!
//! The registry is loaded per call from the server's working directory
//! (the same walk-up as the CLI; spawned children inherit the cwd, so both
//! resolve the same root). A missing registry is a per-call error and the
//! server keeps serving — dying at startup would read as "failed to
//! connect" in the client instead of naming `panoptest init`.

use std::collections::{BTreeMap, HashMap};
use std::process::Stdio;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use rmcp::{
    ErrorData, Json, ServerHandler, ServiceExt,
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
use crate::store::{RunRecord, RunState, Store};
use crate::{config, output, report};

/// How long `start_run` waits for the CLI to release a run id before
/// declaring the handshake broken (a hung registry read must not wedge the
/// call forever).
const ID_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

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

fn load_registry() -> Result<config::Registry, ErrorData> {
    let cwd = std::env::current_dir().map_err(|e| {
        ErrorData::internal_error(format!("cannot determine the working directory: {e}"), None)
    })?;
    let root = config::discover_root(&cwd).map_err(|e| invalid(e.to_string()))?;
    config::load(&root).map_err(|e| invalid(e.to_string()))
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
    children: Mutex<HashMap<String, Supervised>>,
}

impl Default for PanoptestMcp {
    fn default() -> Self {
        Self::new()
    }
}

impl PanoptestMcp {
    /// Exact state for our own children (`try_wait`, transitioning the
    /// entry to its tombstone on exit); `Foreign` otherwise. The lock is
    /// never held across an await point.
    fn observe(&self, run_id: &str) -> Observed {
        let mut children = self.children.lock().expect("child table poisoned");
        match children.get_mut(run_id) {
            Some(Supervised::Running(child)) => match child.try_wait() {
                Ok(None) => Observed::Running,
                // An exited child — or a wait error, which means the child
                // is gone in a way we cannot query; either way it is not
                // alive.
                Ok(Some(_)) | Err(_) => {
                    children.insert(run_id.to_string(), Supervised::Done);
                    Observed::Exited
                }
            },
            Some(Supervised::Done) => Observed::Exited,
            None => Observed::Foreign,
        }
    }

    async fn start_cli(
        &self,
        subcommand: &str,
        name: &str,
        params: &BTreeMap<String, String>,
    ) -> Result<Json<StartRunResponse>, ErrorData> {
        let exe = std::env::current_exe().map_err(|e| {
            ErrorData::internal_error(format!("cannot locate the panoptest binary: {e}"), None)
        })?;
        let mut cmd = Command::new(exe);
        cmd.arg(subcommand).arg(name);
        for (key, value) in params {
            cmd.arg("--param").arg(format!("{key}={value}"));
        }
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
                self.children
                    .lock()
                    .expect("child table poisoned")
                    .insert(line.clone(), Supervised::Running(Box::new(child)));
                Ok(Json(StartRunResponse { run_id: line }))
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
fn status_result(state: RunState, record: &RunRecord) -> CallToolResult {
    let state_str = match state {
        RunState::Finished => "finished",
        RunState::Running => "running",
        RunState::Interrupted => "interrupted",
    };
    let canonical = report::render_json(record, state);
    let parsed: Value = serde_json::from_str(&canonical).expect("render_json emits valid JSON");
    let mut result = CallToolResult::structured(json!({
        "state": state_str,
        "record": parsed,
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
    pub fn new() -> Self {
        Self {
            tool_router: Self::tool_router(),
            children: Mutex::new(HashMap::new()),
        }
    }

    #[tool(description = "Start a suite run; returns {run_id} immediately while the run continues")]
    async fn start_run(
        &self,
        Parameters(req): Parameters<StartRunRequest>,
    ) -> Result<Json<StartRunResponse>, ErrorData> {
        self.start_cli("run", &req.suite, &req.params).await
    }

    #[tool(description = "Start a named gate; returns {run_id} immediately while it runs")]
    async fn start_gate(
        &self,
        Parameters(req): Parameters<StartGateRequest>,
    ) -> Result<Json<StartRunResponse>, ErrorData> {
        self.start_cli("check", &req.gate, &req.params).await
    }

    #[tool(
        description = "State of a run (running | finished | interrupted) plus, once a record \
                       exists, the same canonical verdict JSON `panoptest show --json` prints"
    )]
    async fn run_status(
        &self,
        Parameters(req): Parameters<RunStatusRequest>,
    ) -> Result<CallToolResult, ErrorData> {
        let registry = load_registry()?;
        let store = Store::open(&registry.root);
        // Observe BEFORE reading: if the child already exited, its finished
        // record (written before exit) is guaranteed on disk for the read.
        let observed = self.observe(&req.run_id);
        let record = store
            .read_record(&req.run_id)
            .map_err(|e| invalid(e.to_string()))?;
        let state = match observed {
            Observed::Running => RunState::Running,
            // Exact: our child is gone, so "no finish stamp" means
            // interrupted NOW — never the store's grace-window guess. The
            // server never fabricates a verdict it did not observe.
            Observed::Exited => finished_or_interrupted(&record),
            Observed::Foreign => record.state(OffsetDateTime::now_utc()),
        };
        Ok(status_result(state, &record))
    }

    #[tool(
        description = "Bounded excerpt from a stored run's stdout, stderr, or an artifact file \
                       (grep/head/tail selection; default 4096 bytes, hard cap 8192)"
    )]
    async fn get_output(
        &self,
        Parameters(req): Parameters<GetOutputRequest>,
    ) -> Result<Json<OutputResponse>, ErrorData> {
        let registry = load_registry()?;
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
        let root = registry.root.clone();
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
        Parameters(req): Parameters<GetViolationsRequest>,
    ) -> Result<Json<ViolationsResponse>, ErrorData> {
        let registry = load_registry()?;
        let root = registry.root.clone();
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
        Parameters(req): Parameters<CancelRunRequest>,
    ) -> Result<Json<CancelRunResponse>, ErrorData> {
        let registry = load_registry()?;
        let store = Store::open(&registry.root);
        // Take the child out under the lock (the entry tombstones to Done
        // right here); the killing happens outside it.
        let child = {
            let mut children = self.children.lock().expect("child table poisoned");
            match children.get_mut(&req.run_id) {
                Some(entry @ Supervised::Running(_)) => {
                    match std::mem::replace(entry, Supervised::Done) {
                        Supervised::Running(child) => *child,
                        Supervised::Done => unreachable!("matched Running above"),
                    }
                }
                Some(Supervised::Done) => {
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
    async fn list_suites(&self) -> Result<Json<Vec<SuiteInfo>>, ErrorData> {
        let registry = load_registry()?;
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
    async fn list_gates(&self) -> Result<Json<Vec<GateInfo>>, ErrorData> {
        let registry = load_registry()?;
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
pub fn serve() -> Result<(), String> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("cannot build the async runtime: {e}"))?;
    rt.block_on(async {
        let running = PanoptestMcp::new()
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
