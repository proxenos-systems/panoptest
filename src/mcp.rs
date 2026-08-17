// SPDX-License-Identifier: MIT OR Apache-2.0
//! The MCP stdio facade (M3): a thin supervisor over the CLI and the run
//! store. The five tools are frozen in docs/kickoff-v0.md. `start_run`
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

use crate::store::{RunRecord, RunState, Store};
use crate::{config, report};

/// How long `start_run` waits for the CLI to release a run id before
/// declaring the handshake broken (a hung registry read must not wedge the
/// call forever).
const ID_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

/// How long error paths wait for a failing CLI child to exit.
const EXIT_TIMEOUT: Duration = Duration::from_secs(10);

/// One suite as `list_suites` reports it — the frozen shape.
#[derive(Serialize, JsonSchema)]
struct SuiteInfo {
    name: String,
    parser: String,
    expect: String,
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
struct RunStatusRequest {
    /// A run id as returned by start_run (or `panoptest runs`)
    run_id: String,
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
    Running(Child),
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

/// The `run_status` result. Structured content is `{state, record?}`;
/// the text content carries the EXACT `report::render_json` bytes — the
/// single serialization `run --json` and `show --json` print (honesty
/// test 10). A running record has no verdict to show, so its text is a
/// one-liner and the structured side carries only `{state, started}` —
/// mirroring the CLI's refusal to present a verdict-less run as one.
fn status_result(state: RunState, record: &RunRecord) -> CallToolResult {
    let state_str = match state {
        RunState::Finished => "finished",
        RunState::Running => "running",
        RunState::Interrupted => "interrupted",
    };
    match state {
        RunState::Running => {
            let mut result = CallToolResult::structured(json!({
                "state": state_str,
                "started": record.started,
            }));
            result.content = vec![ContentBlock::text(format!(
                "run {}: running (started {})",
                record.run_id, record.started
            ))];
            result
        }
        RunState::Finished | RunState::Interrupted => {
            let canonical = report::render_json(record);
            let parsed: Value =
                serde_json::from_str(&canonical).expect("render_json emits valid JSON");
            let mut result = CallToolResult::structured(json!({
                "state": state_str,
                "record": parsed,
            }));
            result.content = vec![ContentBlock::text(canonical)];
            result
        }
    }
}

fn id_shaped(line: &str) -> bool {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"^\d{8}-\d{6}Z-\d+$").expect("a valid literal regex"))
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
        // The CLI child IS the runner (one execution path, frozen rule);
        // spawning ourselves by exact path keeps the versions coherent.
        let exe = std::env::current_exe().map_err(|e| {
            ErrorData::internal_error(format!("cannot locate the panoptest binary: {e}"), None)
        })?;
        let mut cmd = Command::new(exe);
        cmd.arg("run").arg(&req.suite);
        for (key, value) in &req.params {
            cmd.arg("--param").arg(format!("{key}={value}"));
        }
        cmd.arg("--json")
            .arg("--print-run-id")
            .stdin(Stdio::null())
            // The record is read from the store, never from the pipe — a
            // nulled stdout removes half the pipe-deadlock surface.
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| {
            ErrorData::internal_error(format!("cannot spawn the runner: {e}"), None)
        })?;
        let stderr = child.stderr.take().expect("stderr was piped");
        let mut lines = tokio::io::BufReader::new(stderr).lines();

        // The first stderr line is the id, released only once the started
        // record exists. Anything else — a diagnostic, EOF, or silence —
        // means the CLI is failing before any id: relay its stderr.
        match tokio::time::timeout(ID_HANDSHAKE_TIMEOUT, lines.next_line()).await {
            Ok(Ok(Some(line))) if id_shaped(&line) => {
                // Keep draining stderr to EOF so the CLI can never block on
                // a full pipe.
                tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
                self.children
                    .lock()
                    .expect("child table poisoned")
                    .insert(line.clone(), Supervised::Running(child));
                Ok(Json(StartRunResponse { run_id: line }))
            }
            Ok(Ok(first)) => {
                let mut message = first.unwrap_or_default();
                // Bounded tail of whatever else the CLI had to say.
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
