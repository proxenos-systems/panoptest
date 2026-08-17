// SPDX-License-Identifier: MIT OR Apache-2.0
//! Wire-level tests of the MCP stdio facade: a hand-rolled JSON-RPC client
//! speaks newline-delimited frames to the real binary, so these pin the
//! protocol surface itself rather than an SDK loopback. Tests that need
//! external tools carry the load-bearing `e2e_` name prefix (they join the
//! self-e2e filterset).

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use serde_json::{Value, json};

mod common;
use common::Scratch;

/// A minimal MCP client over the spawned binary's stdio. One JSON object
/// per `\n`-terminated line in each direction.
struct McpClient {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: mpsc::Receiver<String>,
    next_id: i64,
    /// The `initialize` response, for assertions on server identity.
    init: Value,
}

impl McpClient {
    fn spawn(dir: &std::path::Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_panoptest"))
            .arg("mcp")
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let mut client = McpClient {
            child,
            stdin: Some(stdin),
            lines: rx,
            next_id: 0,
            init: Value::Null,
        };
        client.init = client.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "panoptest-tests", "version": "0"}
            }),
        );
        client.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        client
    }

    fn send(&mut self, value: Value) {
        let stdin = self.stdin.as_mut().expect("client already closed");
        let mut line = value.to_string();
        line.push('\n');
        stdin.write_all(line.as_bytes()).unwrap();
        stdin.flush().unwrap();
    }

    /// Next parsed line from the server; a hung server fails the test.
    fn recv(&mut self) -> Value {
        let line = self
            .lines
            .recv_timeout(Duration::from_secs(30))
            .expect("the server went quiet");
        serde_json::from_str(&line).expect("the server emitted a non-JSON line")
    }

    /// Send a request and return its response, skipping any
    /// server-initiated notifications in between.
    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        loop {
            let msg = self.recv();
            if msg["id"] == json!(id) {
                return msg;
            }
        }
    }

    fn call_tool(&mut self, name: &str, args: Value) -> Value {
        self.request("tools/call", json!({"name": name, "arguments": args}))
    }

    /// Close stdin (a clean client disconnect) and return the server's exit
    /// code — the frozen contract says 0.
    fn close(mut self) -> Option<i32> {
        drop(self.stdin.take());
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status.code();
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the server did not exit on client disconnect"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn write_registry(dir: &std::path::Path, suites: &str) {
    std::fs::write(
        dir.join("panoptest.toml"),
        format!("schema = 1\n\n{suites}"),
    )
    .unwrap();
}

#[test]
fn mcp_initialize_names_the_server_and_lists_tools() {
    let scratch = Scratch::new("mcp-init");
    write_registry(scratch.path(), "");
    let mut client = McpClient::spawn(scratch.path());
    assert_eq!(client.init["result"]["serverInfo"]["name"], "panoptest");

    let tools = client.request("tools/list", json!({}));
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"list_suites"), "{names:?}");

    // A clean client disconnect is exit 0 (EXPECTATION_MET), never an error.
    assert_eq!(client.close(), Some(0));
}

#[test]
fn mcp_list_suites_returns_the_frozen_shape() {
    let scratch = Scratch::new("mcp-list-suites");
    write_registry(
        scratch.path(),
        "[suite.msweep]\n\
         cmd = [\"cargo\", \"mutants\", \"-p\", \"{package}\"]\n\
         params = [\"package\"]\n\
         parser = \"mutants\"\n\
         expect = \"all-caught\"\n\
         description = \"scoped sweep\"\n\
         \n\
         [suite.ok]\n\
         cmd = [\"cargo\", \"--version\"]\n\
         parser = \"generic\"\n",
    );
    let mut client = McpClient::spawn(scratch.path());
    let response = client.call_tool("list_suites", json!({}));
    let suites = &response["result"]["structuredContent"];
    // BTreeMap order: msweep before ok.
    assert_eq!(
        suites[0],
        json!({
            "name": "msweep",
            "parser": "mutants",
            "expect": "all-caught",
            "params": ["package"],
            "description": "scoped sweep"
        }),
        "{response}"
    );
    assert_eq!(
        suites[1],
        json!({
            "name": "ok",
            "parser": "generic",
            "expect": "pass",
            "params": [],
            "description": null
        }),
        "{response}"
    );
}

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_panoptest"))
}

/// Poll `run_status` until the given state (deadline 30s); returns the
/// final response.
fn poll_until_state(client: &mut McpClient, run_id: &str, state: &str) -> Value {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let response = client.call_tool("run_status", json!({"run_id": run_id}));
        if response["result"]["structuredContent"]["state"] == json!(state) {
            return response;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "run {run_id} never reached state {state}: {response}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// start_run returns an id only once its started record is readable: the
/// meta.json must exist the moment the call returns. Discriminates against
/// releasing the id before the record write (that ordering is racy and
/// this test would flake loudly).
#[test]
fn mcp_start_run_releases_a_readable_id() {
    let scratch = Scratch::new("mcp-start-run");
    write_registry(
        scratch.path(),
        "[suite.ok]\ncmd = [\"cargo\", \"--version\"]\nparser = \"generic\"\n",
    );
    let mut client = McpClient::spawn(scratch.path());
    let response = client.call_tool("start_run", json!({"suite": "ok"}));
    let run_id = response["result"]["structuredContent"]["run_id"]
        .as_str()
        .expect("start_run returns a run_id")
        .to_string();
    // Readable from the first instant — no wait, no retry.
    let meta = scratch
        .path()
        .join(".panoptest")
        .join("runs")
        .join(&run_id)
        .join("meta.json");
    assert!(
        meta.is_file(),
        "started record missing at {}",
        meta.display()
    );
    let status = client.call_tool("run_status", json!({"run_id": run_id}));
    assert!(
        status["result"]["structuredContent"]["state"].is_string(),
        "{status}"
    );
    poll_until_state(&mut client, &run_id, "finished");
}

/// A failing CLI child (unknown suite) surfaces as the tool error, with the
/// CLI's own stderr relayed — pins the child-exit-before-id path.
#[test]
fn mcp_start_run_unknown_suite_relays_the_cli_error() {
    let scratch = Scratch::new("mcp-start-unknown");
    write_registry(scratch.path(), "");
    let mut client = McpClient::spawn(scratch.path());
    let response = client.call_tool("start_run", json!({"suite": "nosuch"}));
    let message = response["error"]["message"].as_str().unwrap_or_default();
    assert!(message.contains("not registered"), "{response}");
}

/// The child table gives exact state: running while the child lives,
/// finished the moment it exits.
#[test]
fn mcp_run_status_running_then_finished() {
    let scratch = Scratch::new("mcp-status-lifecycle");
    let sleeper = if cfg!(windows) {
        "[\"ping\", \"-n\", \"3\", \"127.0.0.1\"]"
    } else {
        "[\"sh\", \"-c\", \"sleep 2\"]"
    };
    write_registry(
        scratch.path(),
        &format!("[suite.slow]\ncmd = {sleeper}\nparser = \"generic\"\n"),
    );
    let mut client = McpClient::spawn(scratch.path());
    let response = client.call_tool("start_run", json!({"suite": "slow"}));
    let run_id = response["result"]["structuredContent"]["run_id"]
        .as_str()
        .unwrap()
        .to_string();
    let status = client.call_tool("run_status", json!({"run_id": run_id}));
    let body = &status["result"]["structuredContent"];
    assert_eq!(body["state"], "running", "{status}");
    assert!(body["record"].is_null(), "a running run carries no record");
    let done = poll_until_state(&mut client, &run_id, "finished");
    assert_eq!(
        done["result"]["structuredContent"]["record"]["verdict"]["kind"], "met",
        "{done}"
    );
}

/// A run this server never started still reads honestly — from the store,
/// with the same canonical bytes the CLI prints.
#[test]
fn mcp_run_status_foreign_run_reads_the_store() {
    let scratch = Scratch::new("mcp-status-foreign");
    write_registry(
        scratch.path(),
        "[suite.ok]\ncmd = [\"cargo\", \"--version\"]\nparser = \"generic\"\n",
    );
    let run = cli()
        .args(["run", "ok", "--json"])
        .current_dir(scratch.path())
        .output()
        .unwrap();
    assert_eq!(run.status.code(), Some(0));
    let run_json: Value = serde_json::from_slice(&run.stdout).unwrap();
    let run_id = run_json["run_id"].as_str().unwrap();

    let mut client = McpClient::spawn(scratch.path());
    let status = client.call_tool("run_status", json!({"run_id": run_id}));
    let body = &status["result"]["structuredContent"];
    assert_eq!(body["state"], "finished", "{status}");
    let text = status["result"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(
        format!("{text}\n").into_bytes(),
        run.stdout,
        "foreign-run bytes drifted from the CLI's"
    );
}

/// Honesty test 10: the CLI's `--json` and the MCP facade return
/// byte-identical verdict objects for the same run. The comparison is on
/// BYTES, deliberately: a re-serialization (compact, re-ordered, or
/// missing the injected run_dir key) passes Value-equality and fails here.
/// Chained with core::run_json_and_show_json_are_byte_identical, all three
/// surfaces emit one serialization.
#[test]
fn e2e_mcp_and_cli_verdicts_are_byte_identical() {
    let scratch = Scratch::new("mcp-honesty-ten");
    write_registry(
        scratch.path(),
        "[suite.ok]\ncmd = [\"cargo\", \"--version\"]\nparser = \"generic\"\n",
    );
    let mut client = McpClient::spawn(scratch.path());
    let response = client.call_tool("start_run", json!({"suite": "ok"}));
    let run_id = response["result"]["structuredContent"]["run_id"]
        .as_str()
        .unwrap()
        .to_string();
    let done = poll_until_state(&mut client, &run_id, "finished");

    let show = cli()
        .args(["show", &run_id, "--json"])
        .current_dir(scratch.path())
        .output()
        .unwrap();
    assert_eq!(show.status.code(), Some(0));

    // The text content is the canonical serialization, byte for byte
    // (modulo the CLI's trailing newline)...
    let text = done["result"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(
        format!("{text}\n").into_bytes(),
        show.stdout,
        "MCP and CLI verdict bytes drifted"
    );
    // ...and the structured record is that same object.
    let shown: Value = serde_json::from_slice(&show.stdout).unwrap();
    assert_eq!(done["result"]["structuredContent"]["record"], shown);
}

#[test]
fn mcp_no_registry_is_a_per_call_error_and_the_server_survives() {
    let scratch = Scratch::outside_repo("mcp-no-registry");
    let mut client = McpClient::spawn(scratch.path());
    let response = client.call_tool("list_suites", json!({}));
    let message = response["error"]["message"].as_str().unwrap_or_default();
    assert!(message.contains("panoptest init"), "{response}");

    // The error was per-call: the server still answers.
    let again = client.call_tool("list_suites", json!({}));
    assert!(again["error"]["message"].is_string(), "{again}");
    assert_eq!(client.close(), Some(0));
}
