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

use rmcp::{
    ErrorData, Json, ServerHandler, ServiceExt,
    handler::server::router::tool::ToolRouter,
    model::{Implementation, ServerCapabilities, ServerInfo},
    tool, tool_handler, tool_router,
    transport::stdio,
};
use schemars::JsonSchema;
use serde::Serialize;

use crate::config;

/// One suite as `list_suites` reports it — the frozen shape.
#[derive(Serialize, JsonSchema)]
struct SuiteInfo {
    name: String,
    parser: String,
    expect: String,
    params: Vec<String>,
    description: Option<String>,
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

pub struct PanoptestMcp {
    tool_router: ToolRouter<Self>,
}

impl Default for PanoptestMcp {
    fn default() -> Self {
        Self::new()
    }
}

#[tool_router]
impl PanoptestMcp {
    pub fn new() -> Self {
        Self {
            tool_router: Self::tool_router(),
        }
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
