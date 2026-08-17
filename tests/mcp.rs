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
