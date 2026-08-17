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

use panoptest::store::{RunRecord, RunTarget, Store};
use panoptest::verdict::{Counts, Evidence, Verdict, VerdictKind};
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

    // Pin the complete v0.2 tool vocabulary.
    let tools = client.request("tools/list", json!({}));
    let mut names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "cancel_run",
            "get_output",
            "get_violations",
            "list_gates",
            "list_suites",
            "run_status",
            "start_gate",
            "start_run"
        ],
        "the advertised tool set drifted"
    );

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
fn mcp_lists_and_starts_named_gates() {
    let scratch = Scratch::new("mcp-gates");
    write_registry(
        scratch.path(),
        "[suite.ok]\ncmd = [\"cargo\", \"--version\"]\nparser = \"generic\"\n\
         [gate.verify]\nsuites = [\"ok\"]\ndescription = \"required checks\"\n",
    );
    let mut client = McpClient::spawn(scratch.path());
    let listed = client.call_tool("list_gates", json!({}));
    assert_eq!(
        listed["result"]["structuredContent"][0],
        json!({
            "name": "verify",
            "suites": ["ok"],
            "params": [],
            "description": "required checks"
        })
    );
    let started = client.call_tool("start_gate", json!({"gate": "verify"}));
    let run_id = started["result"]["structuredContent"]["run_id"]
        .as_str()
        .unwrap();
    let done = poll_until_state(&mut client, run_id, "finished");
    let record = &done["result"]["structuredContent"]["record"];
    assert_eq!(record["target"]["kind"], "gate");
    assert_eq!(record["verdict"]["kind"], "met");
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
    assert_eq!(body["record"]["state"], "running");
    assert!(
        body["record"]["verdict"].is_null(),
        "a running run carries no verdict"
    );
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

/// A finished run seeded straight through the store — get_output tests
/// need no child processes.
fn seed_finished_run(root: &std::path::Path, id: &str, stdout: &str) {
    let store = Store::open(root);
    store.create_run_dir(id).unwrap();
    std::fs::write(store.run_dir(id).join("stdout.log"), stdout).unwrap();
    store
        .write_record(&RunRecord {
            schema: 1,
            run_id: id.to_string(),
            parent_run_id: None,
            target: RunTarget::Suite {
                name: "seeded".to_string(),
                argv: vec!["true".to_string()],
                cwd: ".".to_string(),
                env_names: Vec::new(),
            },
            started: panoptest::store::now_rfc3339(),
            finished: Some(panoptest::store::now_rfc3339()),
            duration_secs: Some(0.1),
            tool_exit: Some(0),
            verdict: Some(Verdict {
                kind: VerdictKind::Met,
                reason: None,
                evidence: Evidence::Weak,
                counts: Counts::default(),
                violations_total: 0,
                violations: Vec::new(),
            }),
        })
        .unwrap();
}

/// Honesty test 7, the MCP half: the hard cap holds against any request,
/// the default applies when none is given, and the true total is always
/// reported. Discriminates against a clamp-free passthrough (which would
/// return all 20000 bytes) and against a wrong default.
#[test]
fn mcp_get_output_clamps_both_caps() {
    let scratch = Scratch::new("mcp-output-caps");
    write_registry(scratch.path(), "");
    let id = "20260101-000000Z-1-000001";
    let big = "x".repeat(19_999) + "\n";
    seed_finished_run(scratch.path(), id, &big);
    let mut client = McpClient::spawn(scratch.path());

    let huge = client.call_tool("get_output", json!({"run_id": id, "max_bytes": 999_999}));
    let body = &huge["result"]["structuredContent"];
    let text = body["text"].as_str().unwrap();
    assert!(text.len() <= 8192, "hard cap breached: {}", text.len());
    assert_eq!(body["truncated"], true, "{huge}");
    assert_eq!(body["total_bytes"], 20_000, "{huge}");

    let default = client.call_tool("get_output", json!({"run_id": id}));
    let body = &default["result"]["structuredContent"];
    assert!(
        body["text"].as_str().unwrap().len() <= 4096,
        "default cap breached"
    );
    assert_eq!(body["truncated"], true, "{default}");
}

#[test]
fn mcp_violation_pages_are_item_and_byte_bounded() {
    let scratch = Scratch::new("mcp-violation-pages");
    write_registry(scratch.path(), "");
    let id = "20260101-000000Z-7-000001";
    seed_finished_run(scratch.path(), id, "");
    let store = Store::open(scratch.path());
    let mut record = store.read_record(id).unwrap();
    let violations: Vec<String> = (0..75)
        .map(|index| format!("violation-{index:03}-{}", "x".repeat(100)))
        .collect();
    let verdict = record.verdict.as_mut().unwrap();
    verdict.kind = VerdictKind::Violated;
    verdict.violations_total = violations.len() as u64;
    verdict.violations = violations.clone();
    store.write_record(&record).unwrap();

    let mut client = McpClient::spawn(scratch.path());
    let first = client.call_tool(
        "get_violations",
        json!({"run_id": id, "limit": 999, "max_bytes": 999_999}),
    );
    let body = &first["result"]["structuredContent"];
    assert_eq!(body["items"].as_array().unwrap().len(), 50);
    assert_eq!(body["total"], 75);
    assert_eq!(body["next_offset"], 50);
    let second = client.call_tool("get_violations", json!({"run_id": id, "offset": 50}));
    assert_eq!(
        second["result"]["structuredContent"]["items"]
            .as_array()
            .unwrap()
            .len(),
        10
    );
}

/// The traversal guard holds over the wire, not just in the CLI.
#[test]
fn mcp_get_output_traversal_refused_over_the_wire() {
    let scratch = Scratch::new("mcp-output-traversal");
    write_registry(scratch.path(), "");
    let id = "20260101-000000Z-2-000001";
    seed_finished_run(scratch.path(), id, "hello\n");
    let mut client = McpClient::spawn(scratch.path());
    for bad in ["../meta.json", "/etc/hosts", "a/../../meta.json"] {
        let response = client.call_tool(
            "get_output",
            json!({"run_id": id, "stream": "artifact", "path": bad}),
        );
        assert!(
            response["error"]["message"].is_string(),
            "{bad} was not refused: {response}"
        );
    }
}

/// clap enforces these for the CLI; the MCP layer must re-enforce them
/// itself, and forgetting one is exactly what this test catches.
#[test]
fn mcp_get_output_validation_matches_the_cli() {
    let scratch = Scratch::new("mcp-output-validation");
    write_registry(scratch.path(), "");
    let id = "20260101-000000Z-3-000001";
    seed_finished_run(scratch.path(), id, "hello\n");
    let mut client = McpClient::spawn(scratch.path());
    for (label, args) in [
        ("head+tail", json!({"run_id": id, "head": 1, "tail": 1})),
        (
            "artifact sans path",
            json!({"run_id": id, "stream": "artifact"}),
        ),
        ("path sans artifact", json!({"run_id": id, "path": "x"})),
        ("bad grep", json!({"run_id": id, "grep": "("})),
        ("unknown stream", json!({"run_id": id, "stream": "nope"})),
        (
            "unknown run",
            json!({"run_id": "20990101-000000Z-9-000001"}),
        ),
    ] {
        let response = client.call_tool("get_output", args);
        assert!(
            response["error"]["message"].is_string(),
            "{label} was not refused: {response}"
        );
    }
}

/// cancel_run reaches only this server's own children (the frozen "the
/// child's process group"): a foreign or unknown run is refused, never
/// guessed at via a possibly recycled tool.pid.
#[test]
fn mcp_cancel_foreign_or_unknown_run_is_refused() {
    let scratch = Scratch::new("mcp-cancel-foreign");
    write_registry(scratch.path(), "");
    let id = "20260101-000000Z-4-000001";
    seed_finished_run(scratch.path(), id, "");
    let mut client = McpClient::spawn(scratch.path());
    let response = client.call_tool("cancel_run", json!({"run_id": id}));
    let message = response["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("not started by this MCP server"),
        "{response}"
    );

    let unknown = client.call_tool("cancel_run", json!({"run_id": "20990101-000000Z-9-000001"}));
    assert!(unknown["error"]["message"].is_string(), "{unknown}");
}

/// A cancelled run reads as interrupted IMMEDIATELY (the tombstoned table
/// entry), with no finished record ever written; a second cancel is
/// refused as already ended.
#[test]
fn mcp_cancel_marks_interrupted() {
    let scratch = Scratch::new("mcp-cancel-interrupted");
    let sleeper = if cfg!(windows) {
        "[\"ping\", \"-n\", \"60\", \"127.0.0.1\"]"
    } else {
        "[\"sh\", \"-c\", \"sleep 60\"]"
    };
    write_registry(
        scratch.path(),
        &format!("[suite.slow]\ncmd = {sleeper}\nparser = \"generic\"\n"),
    );
    let mut client = McpClient::spawn(scratch.path());
    let started = client.call_tool("start_run", json!({"suite": "slow"}));
    let run_id = started["result"]["structuredContent"]["run_id"]
        .as_str()
        .unwrap()
        .to_string();

    let cancelled = client.call_tool("cancel_run", json!({"run_id": run_id}));
    assert_eq!(
        cancelled["result"]["structuredContent"]["result"], "killed",
        "{cancelled}"
    );
    let status = client.call_tool("run_status", json!({"run_id": run_id}));
    assert_eq!(
        status["result"]["structuredContent"]["state"], "interrupted",
        "{status}"
    );
    // No verdict was fabricated for the cancelled run.
    let record = Store::open(scratch.path()).read_record(&run_id).unwrap();
    assert!(record.finished.is_none(), "a finished record was written");

    let again = client.call_tool("cancel_run", json!({"run_id": run_id}));
    let message = again["error"]["message"].as_str().unwrap_or_default();
    assert!(message.contains("already ended"), "{again}");
}

/// The whole-topology discriminator (unix): cancel kills the CLI, the
/// tool, and the tool's grandchildren. A direct-child-only kill leaves the
/// background sleep alive (fails the dead-pid check); killing the tool
/// before the CLI lets the CLI write a finished record (fails the
/// interrupted check); removing the table entry instead of tombstoning
/// drops the run onto the grace heuristic and reports it running (fails
/// the state check).
#[cfg(unix)]
#[test]
fn e2e_mcp_cancel_kills_the_whole_group() {
    let scratch = Scratch::new("mcp-cancel-group");
    write_registry(
        scratch.path(),
        "[suite.tree]\ncmd = [\"sh\", \"-c\", \"sleep 60 & echo $!; wait\"]\nparser = \"generic\"\n",
    );
    let mut client = McpClient::spawn(scratch.path());
    let started = client.call_tool("start_run", json!({"suite": "tree"}));
    let run_id = started["result"]["structuredContent"]["run_id"]
        .as_str()
        .unwrap()
        .to_string();

    // Wait for the tool to exist and print its background child's pid.
    let store = Store::open(scratch.path());
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let (tool_pid, bg_pid) = loop {
        let tool = std::fs::read_to_string(store.tool_pid_path(&run_id))
            .ok()
            .map(|s| s.trim().to_string());
        let bg = std::fs::read_to_string(store.run_dir(&run_id).join("stdout.log"))
            .ok()
            .map(|s| s.trim().to_string());
        if let (Some(tool), Some(bg)) = (tool, bg)
            && !tool.is_empty()
            && !bg.is_empty()
        {
            break (tool, bg);
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the tool never started"
        );
        std::thread::sleep(Duration::from_millis(50));
    };

    let cancelled = client.call_tool("cancel_run", json!({"run_id": run_id}));
    assert_eq!(
        cancelled["result"]["structuredContent"]["result"], "killed",
        "{cancelled}"
    );

    // Everything died: the tool (group leader) and its background child.
    for pid in [&tool_pid, &bg_pid] {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let alive = Command::new("kill")
                .args(["-0", pid])
                .stderr(Stdio::null())
                .status()
                .unwrap()
                .success();
            if !alive {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "pid {pid} survived the cancel"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    let status = client.call_tool("run_status", json!({"run_id": run_id}));
    assert_eq!(
        status["result"]["structuredContent"]["state"], "interrupted",
        "{status}"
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
