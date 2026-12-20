// SPDX-License-Identifier: MIT OR Apache-2.0
//! Wire-level tests of the MCP stdio facade: a hand-rolled JSON-RPC client
//! speaks newline-delimited frames to the real binary, so these pin the
//! protocol surface itself rather than an SDK loopback. Tests that need
//! external tools carry the load-bearing `e2e_` name prefix (they join the
//! self-e2e filterset).

use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use panoptest::store::{RunRecord, RunTarget, Store};
use panoptest::verdict::{Counts, Evidence, Verdict, VerdictKind};
use serde_json::{Value, json};

mod common;
use common::{Scratch, git};

/// A minimal MCP client over the spawned binary's stdio. One JSON object
/// per `\n`-terminated line in each direction.
struct McpClient {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: mpsc::Receiver<String>,
    next_id: i64,
    /// The `initialize` response, for assertions on server identity.
    init: Value,
    /// What to answer `roots/list` with. Empty means the client declared no
    /// roots capability at all — the pre-roots client, and the fallback
    /// path.
    roots: Vec<String>,
    /// How many times the server asked. The count is the assertion that the
    /// answer is pulled per call rather than cached.
    roots_requests: usize,
    /// Answer `roots/list` with a JSON-RPC error, as a host with no roots
    /// implementation does.
    refuse_roots: bool,
}

impl McpClient {
    fn spawn(dir: &std::path::Path) -> Self {
        Self::spawn_inner(dir, Vec::new(), &[], &[])
    }

    /// A client that declares `roots` and answers with `roots`, the way a
    /// session-aware host does.
    fn spawn_with_roots(dir: &std::path::Path, roots: &[&std::path::Path]) -> Self {
        Self::spawn_inner(dir, roots.iter().map(|p| file_uri(p)).collect(), &[], &[])
    }

    /// A server pinned at launch with `--root`: the deliberate binding a
    /// per-call `root` may agree with, but must never silently override.
    fn spawn_pinned(dir: &std::path::Path, pin: &std::path::Path) -> Self {
        Self::spawn_inner(
            dir,
            Vec::new(),
            &[OsStr::new("--root"), pin.as_os_str()],
            &[],
        )
    }

    /// Spawn with metrics switched on and recorded into `metrics_dir`.
    fn spawn_with_metrics(dir: &std::path::Path, metrics_dir: &std::path::Path) -> Self {
        Self::spawn_inner(
            dir,
            Vec::new(),
            &[],
            &[
                ("PANOPTEST_METRICS", OsStr::new("on")),
                ("PANOPTEST_METRICS_DIR", metrics_dir.as_os_str()),
            ],
        )
    }

    fn spawn_inner(
        dir: &std::path::Path,
        roots: Vec<String>,
        extra: &[&OsStr],
        env: &[(&str, &OsStr)],
    ) -> Self {
        let mut client = Self::connect(dir, roots, extra, env);
        // What a host on the newest protocol asks for. The server answers
        // 2025-11-25: 2026-07-28 has no `initialize`, and a session opened
        // its own way (`server/discover`) may not be sent `roots/list`.
        client.initialize("2026-07-28");
        client
    }

    /// The server's process and pipes, before any handshake.
    fn connect(
        dir: &std::path::Path,
        roots: Vec<String>,
        extra: &[&OsStr],
        env: &[(&str, &OsStr)],
    ) -> Self {
        // Metrics off unless a test opts in (`env`): the server's runs
        // inherit its environment, and scratch repos sit under target/tmp,
        // inside this repository, whose real ledger they must never touch.
        let mut child = Command::new(env!("CARGO_BIN_EXE_panoptest"))
            .env("PANOPTEST_METRICS", "off")
            .env_remove("PANOPTEST_METRICS_DIR")
            .env_remove(panoptest::metrics::TEST_PREP_BUDGET_ENV)
            .envs(env.iter().copied())
            .arg("mcp")
            .args(extra)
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
        McpClient {
            child,
            stdin: Some(stdin),
            lines: rx,
            next_id: 0,
            init: Value::Null,
            roots,
            roots_requests: 0,
            refuse_roots: false,
        }
    }

    /// The `initialize` handshake, asking for protocol `version`.
    fn initialize(&mut self, version: &str) {
        let declared = if self.roots.is_empty() {
            json!({})
        } else {
            json!({"roots": {"listChanged": true}})
        };
        self.init = self.request(
            "initialize",
            json!({
                "protocolVersion": version,
                "capabilities": declared,
                "clientInfo": {"name": "panoptest-tests", "version": "0"}
            }),
        );
        self.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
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

    /// Send a request and return its response, servicing any
    /// server-initiated traffic in between. `roots/list` is answered here:
    /// the server issues it while handling our call, so a client that only
    /// waited for its own id would deadlock until the server's timeout.
    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        loop {
            let msg = self.recv();
            if msg["method"] == json!("roots/list") && msg.get("id").is_some() {
                self.roots_requests += 1;
                let reply = if self.refuse_roots {
                    // What a host with no roots implementation answers.
                    json!({
                        "jsonrpc": "2.0",
                        "id": msg["id"].clone(),
                        "error": {"code": -32601, "message": "Method not found"},
                    })
                } else {
                    let roots: Vec<Value> =
                        self.roots.iter().map(|uri| json!({"uri": uri})).collect();
                    json!({
                        "jsonrpc": "2.0",
                        "id": msg["id"].clone(),
                        "result": {"roots": roots},
                    })
                };
                self.send(reply);
                continue;
            }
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

/// `file://` URI for a local path. A space is percent-escaped so the
/// server's decoder is exercised on the wire, not only in unit tests.
fn file_uri(path: &std::path::Path) -> String {
    let text = path.to_str().unwrap().replace('\\', "/");
    let escaped = text.replace('%', "%25").replace(' ', "%20");
    // POSIX paths are already rooted; a Windows path starts at the drive
    // letter and needs the URI's own leading slash.
    if escaped.starts_with('/') {
        format!("file://{escaped}")
    } else {
        format!("file:///{escaped}")
    }
}

fn write_registry(dir: &std::path::Path, suites: &str) {
    std::fs::write(
        dir.join("panoptest.toml"),
        format!("schema = 1\n\n{suites}"),
    )
    .unwrap();
}

/// A suite whose command exists on every runner and exits 0 at once. The
/// name is what the assertions read: a run that reaches the wrong registry
/// cannot find it.
fn suite(name: &str) -> String {
    format!("[suite.{name}]\ncmd = [\"cargo\", \"--version\"]\nparser = \"generic\"\n")
}

/// A committed repository holding `suites`.
fn commit_repo(dir: &std::path::Path, suites: &str) {
    write_registry(dir, suites);
    git::init_committed(dir);
}

/// A linked worktree at `.claude/worktrees/<branch>` — nested inside the
/// checkout it branches from, exactly as Claude Code arranges them — with
/// `suites` as its own registry, or none at all when `suites` is `None`.
fn add_worktree(repo: &std::path::Path, branch: &str, suites: Option<&str>) -> PathBuf {
    let linked = repo.join(".claude").join("worktrees").join(branch);
    git::run(
        repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            branch,
            linked.to_str().unwrap(),
        ],
    );
    match suites {
        Some(text) => write_registry(&linked, text),
        None => std::fs::remove_file(linked.join("panoptest.toml")).unwrap(),
    }
    linked
}

/// The spelling panoptest reports a path in: symlink-resolved, minus
/// Windows' verbatim prefix — what `provenance::resolve` produces.
///
/// Message assertions must use it rather than the path the test spelled.
/// Comparing against the latter passes on macOS only by accident, because
/// the resolved `/private/var/…` happens to contain the raw `/var/…` as a
/// substring; a platform where it did not would fail for no real reason.
fn reported(path: &std::path::Path) -> String {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let text = resolved.display().to_string();
    text.strip_prefix(r"\\?\").unwrap_or(&text).to_string()
}

/// The text of a refusal, whichever channel carried it.
///
/// A `panoptest.toml` that cannot be found or loaded is a tool result
/// flagged `isError` — the spec's shape for an error the model can fix, and
/// what keeps clients from counting it toward a broken-server circuit
/// breaker. Request-level refusals (a relative `root`, two bindings that
/// disagree) stay JSON-RPC errors, and a request the SDK cannot even
/// deserialize — an unknown argument — comes back as an `isError` result
/// too. A test that knew only one shape would silently read the other as
/// success.
fn refusal(response: &Value) -> Option<String> {
    if let Some(message) = response["error"]["message"].as_str() {
        return Some(message.to_string());
    }
    let result = response.get("result")?;
    if result["isError"] == json!(true) {
        return Some(result["content"][0]["text"].as_str()?.to_string());
    }
    None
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
            "get_metrics",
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

/// Replace each known value with its placeholder in every string of
/// `value`. A reply's `text` is JSON inside a string, so a Windows path
/// also appears there with its backslashes escaped.
fn normalise(value: &mut Value, known: &[(String, &str)]) {
    match value {
        Value::String(text) => {
            for (real, placeholder) in known {
                let quoted = json!(real).to_string();
                *text = text
                    .replace(quoted.trim_matches('"'), placeholder)
                    .replace(real.as_str(), placeholder);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|item| normalise(item, known)),
        Value::Object(fields) => fields
            .values_mut()
            .for_each(|field| normalise(field, known)),
        _ => {}
    }
}

/// What a client sees, compared with files captured from the server
/// (`tests/fixtures/mcp`): the handshakes, the whole `tools/list`, and one
/// reply from each tool. The tool shapes are frozen (README, "Stability"),
/// and much of each frame is written by the MCP library rather than by this
/// crate, so a library bump is the change this is here to catch.
///
/// A difference is a contract change to decide on, not a file to refresh:
/// nothing here rewrites the snapshot. The README beside the files lists
/// what is normalised.
#[test]
fn mcp_surface_matches_the_snapshot() {
    use panoptest::metrics::{Entry, append};
    use panoptest::provenance::{RootSource, capture};

    let scratch = Scratch::new("mcp-surface");
    let metrics = Scratch::new("mcp-surface-ledger");
    let root = scratch.path();
    let sleeper = if cfg!(windows) {
        "[\"ping\", \"-n\", \"60\", \"127.0.0.1\"]"
    } else {
        "[\"sh\", \"-c\", \"sleep 60\"]"
    };
    std::fs::write(root.join(".gitignore"), ".panoptest/\n").unwrap();
    commit_repo(
        root,
        &format!(
            "{}\n[suite.slow]\ncmd = {sleeper}\nparser = \"generic\"\n\
             description = \"a described suite\"\n\n\
             [gate.verify]\nsuites = [\"ok\"]\ndescription = \"a described gate\"\n",
            suite("ok")
        ),
    );

    // One finished run and one ledger entry, every field fixed.
    let seeded = "20260101-000000Z-1-000001";
    seed_finished_run(root, seeded, "first line\nsecond line\n");
    let store = Store::open(root);
    let mut record = store.read_record(seeded).unwrap();
    record.context = Some(capture(root, RootSource::Cwd));
    record.started = "2026-01-01T00:00:00Z".to_string();
    record.finished = Some("2026-01-01T00:00:01Z".to_string());
    record.duration_secs = Some(1.0);
    let verdict = record.verdict.as_mut().unwrap();
    verdict.kind = VerdictKind::Violated;
    verdict.violations = (0..7).map(|n| format!("t::failed_{n}")).collect();
    verdict.violations_total = 7;
    store.write_record(&record).unwrap();
    let repo = reported(&root.join(".git"));
    let entry = Entry {
        v: 1,
        repo: repo.clone(),
        run_id: seeded.to_string(),
        parent_run_id: None,
        suite: "ok".to_string(),
        parser: "generic".to_string(),
        started: "2026-01-01T00:00:00Z".to_string(),
        finished: "2026-01-01T00:00:01Z".to_string(),
        verdict: "met".to_string(),
        reason: None,
        git: None,
        mutants: None,
    };
    append(metrics.path(), &entry, time::OffsetDateTime::now_utc()).unwrap();

    let connect = || {
        McpClient::connect(
            root,
            Vec::new(),
            &[],
            &[
                ("PANOPTEST_METRICS", OsStr::new("on")),
                ("PANOPTEST_METRICS_DIR", metrics.path().as_os_str()),
            ],
        )
    };
    let mut frames: Vec<(&str, Value)> = Vec::new();

    let mut client = connect();
    client.initialize("2025-11-25");
    frames.push(("initialize-2025-11-25", client.init.clone()));
    frames.push(("tools-list", client.request("tools/list", json!({}))));
    frames.push((
        "resources-list",
        client.request("resources/list", json!({})),
    ));
    // Requests a client should not send, which the library answers alone.
    for (file, method, params) in [
        ("tools-list-cursor", "tools/list", json!({"cursor": "x"})),
        (
            "call-arguments-null",
            "tools/call",
            json!({"name": "list_suites", "arguments": null}),
        ),
        ("call-without-name", "tools/call", json!({"arguments": {}})),
    ] {
        frames.push((file, client.request(method, params)));
    }
    for (file, tool, args) in [
        // First, while the ledger holds only the seeded entry: the live
        // runs below add their own.
        ("get_metrics", "get_metrics", json!({})),
        ("list_suites", "list_suites", json!({})),
        ("list_gates", "list_gates", json!({})),
        ("run_status", "run_status", json!({"run_id": seeded})),
        (
            "get_output",
            "get_output",
            json!({"run_id": seeded, "head": 1}),
        ),
        (
            "get_violations",
            "get_violations",
            json!({"run_id": seeded, "limit": 2}),
        ),
    ] {
        frames.push((file, client.call_tool(tool, args)));
    }
    let mut live = Vec::new();
    for (file, tool, args) in [
        ("start_run", "start_run", json!({"suite": "ok"})),
        ("start_gate", "start_gate", json!({"gate": "verify"})),
    ] {
        let started = client.call_tool(tool, args);
        let id = started["result"]["structuredContent"]["run_id"]
            .as_str()
            .unwrap_or_else(|| panic!("{tool} must start: {started}"))
            .to_string();
        poll_until_state(&mut client, &id, "finished");
        live.push(id);
        frames.push((file, started));
    }
    let slow = client.call_tool("start_run", json!({"suite": "slow"}));
    let id = slow["result"]["structuredContent"]["run_id"]
        .as_str()
        .unwrap_or_else(|| panic!("the slow suite must start: {slow}"))
        .to_string();
    frames.push((
        "cancel_run",
        client.call_tool("cancel_run", json!({"run_id": id})),
    ));
    live.push(id);

    // The same server asked for 2026-07-28, both ways a client can ask.
    let mut client = connect();
    client.initialize("2026-07-28");
    frames.push(("initialize-2026-07-28", client.init.clone()));
    frames.push((
        "list_suites-2026-07-28",
        client.call_tool("list_suites", json!({})),
    ));
    let mut client = connect();
    let meta = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": {"name": "panoptest-tests", "version": "0"},
        "io.modelcontextprotocol/clientCapabilities": {},
    });
    frames.push((
        "server-discover",
        client.request("server/discover", json!({"_meta": meta.clone()})),
    ));
    // The tools are the ones in `tools-list`, so the file leaves them out.
    let mut listed = client.request("tools/list", json!({"_meta": meta.clone()}));
    let (_, handshake) = frames.iter().find(|(n, _)| *n == "tools-list").unwrap();
    let result = listed["result"].as_object_mut().unwrap();
    let same_tools = result.get("tools") == Some(&handshake["result"]["tools"]);
    if same_tools {
        result.remove("tools");
    }
    frames.push(("tools-list-discover", listed));
    frames.push((
        "list_suites-discover",
        client.request(
            "tools/call",
            json!({"name": "list_suites", "arguments": {}, "_meta": meta}),
        ),
    ));

    // Longest first: the repository's git directory is inside the root.
    let mut known = vec![
        (repo, "<GIT_DIR>"),
        (reported(metrics.path()), "<METRICS_DIR>"),
        (reported(root), "<ROOT>"),
        (
            record.context.unwrap().git.expect("a git tree").head,
            "<HEAD>",
        ),
    ];
    known.extend(live.into_iter().map(|id| (id, "<RUN_ID>")));

    let actual = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("mcp-surface-actual");
    std::fs::create_dir_all(&actual).unwrap();
    let expected = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/mcp"));
    let mut changed = Vec::new();
    for (name, mut frame) in frames {
        // The request id counts calls, polls included.
        frame.as_object_mut().unwrap().remove("id");
        for pointer in [
            "/result/serverInfo/version",
            "/result/_meta/io.modelcontextprotocol~1serverInfo/version",
        ] {
            if let Some(version) = frame.pointer_mut(pointer) {
                assert_eq!(*version, env!("CARGO_PKG_VERSION"), "{name}{pointer}");
                *version = json!("<VERSION>");
            }
        }
        normalise(&mut frame, &known);
        let got = serde_json::to_string_pretty(&frame).unwrap() + "\n";
        let file = format!("{name}.json");
        std::fs::write(actual.join(&file), &got).unwrap();
        let want = std::fs::read_to_string(expected.join(&file)).unwrap_or_default();
        if got != want {
            let line = got
                .lines()
                .zip(want.lines())
                .take_while(|(g, w)| g == w)
                .count();
            changed.push(format!(
                "{file}:{}\n  snapshot: {}\n  server:   {}",
                line + 1,
                want.lines().nth(line).unwrap_or("<end of file>"),
                got.lines().nth(line).unwrap_or("<end of file>"),
            ));
        }
    }
    if !same_tools {
        changed.push("tools-list-discover.json: its tools are not those of tools-list.json".into());
    }
    assert!(
        changed.is_empty(),
        "the MCP surface differs from tests/fixtures/mcp (first differing line of each file; \
         the server's frames are in {}):\n{}",
        actual.display(),
        changed.join("\n")
    );
}

/// A client may ask one question and leave before any session is opened: a
/// clean disconnect, so exit 0, also when the answer is that the server does
/// not know its protocol version. rmcp reports this as an error, since no
/// session was opened. With nothing asked, with only a `ping`, or with a
/// request refused for having no `_meta`, the exit stays 1.
#[test]
fn mcp_a_disconnect_after_discover_is_clean() {
    let scratch = Scratch::new("mcp-discover-exit");
    write_registry(scratch.path(), "");
    let connect = || McpClient::connect(scratch.path(), Vec::new(), &[], &[]);
    let ask = |method: &str, version: &str| {
        let mut client = connect();
        let reply = client.request(
            method,
            json!({"_meta": {
                "io.modelcontextprotocol/protocolVersion": version,
                "io.modelcontextprotocol/clientInfo": {"name": "panoptest-tests", "version": "0"},
                "io.modelcontextprotocol/clientCapabilities": {},
            }}),
        );
        (reply, client.close())
    };

    let (known, after_known) = ask("server/discover", "2026-07-28");
    assert!(known["result"]["supportedVersions"].is_array(), "{known}");
    // rmcp refuses these two in different places.
    let (discover, after_discover) = ask("server/discover", "2099-01-01");
    let (list, after_list) = ask("tools/list", "2099-01-01");
    for refused in [&discover, &list] {
        assert_eq!(refused["error"]["code"], -32022, "{refused}");
    }
    assert_eq!(
        [after_known, after_discover, after_list],
        [Some(0); 3],
        "after server/discover, and after server/discover and tools/list with an unknown version"
    );

    let mut client = connect();
    let refused = client.request("tools/list", json!({}));
    assert_eq!(refused["error"]["code"], -32602, "{refused}");
    assert_eq!(client.close(), Some(1));
    let mut client = connect();
    let pong = client.request("ping", json!({}));
    assert!(pong["result"].is_object(), "{pong}");
    assert_eq!(client.close(), Some(1));
    assert_eq!(connect().close(), Some(1));
}

/// The reply to `initialize` opens the session. A client that leaves then,
/// without sending `notifications/initialized`, has disconnected cleanly.
#[test]
fn mcp_a_disconnect_right_after_initialize_is_clean() {
    let scratch = Scratch::new("mcp-initialize-exit");
    write_registry(scratch.path(), "");
    let mut client = McpClient::connect(scratch.path(), Vec::new(), &[], &[]);
    let reply = client.request(
        "initialize",
        json!({
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "panoptest-tests", "version": "0"}
        }),
    );
    assert_eq!(reply["result"]["protocolVersion"], "2025-11-25", "{reply}");
    assert_eq!(client.close(), Some(0));
}

/// MCP specifies `structuredContent` as a JSON *object*. A tool that answers
/// with a bare array validates against no object schema, so a strict client
/// rejects the whole response and the tool reads as broken — which is how
/// `list_suites` and `list_gates` shipped through 0.4.1. The guard is the
/// advertised `outputSchema`, because that is what a client validates
/// against and it covers every tool at once, run or not.
#[test]
fn mcp_every_tool_declares_an_object_output_schema() {
    let scratch = Scratch::new("mcp-output-schema");
    write_registry(scratch.path(), "");
    let mut client = McpClient::spawn(scratch.path());
    let tools = client.request("tools/list", json!({}));
    for tool in tools["result"]["tools"].as_array().unwrap() {
        let name = tool["name"].as_str().unwrap();
        let Some(schema) = tool.get("outputSchema") else {
            continue; // A tool may decline to declare one; none may declare a non-object.
        };
        assert_eq!(
            schema["type"],
            json!("object"),
            "`{name}` declares a non-object outputSchema: {schema}"
        );
    }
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
    let suites = &response["result"]["structuredContent"]["suites"];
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
        listed["result"]["structuredContent"]["gates"][0],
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
    // Metrics off unless a test opts in: scratch repos sit under target/tmp,
    // inside this repository, whose real ledger they must never touch.
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_panoptest"));
    cmd.env("PANOPTEST_METRICS", "off")
        .env_remove("PANOPTEST_METRICS_DIR")
        .env_remove(panoptest::metrics::TEST_PREP_BUDGET_ENV);
    cmd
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
            // Fixtures predate provenance deliberately: `None` is the
            // shape a pre-0.3 record deserializes to, and these assert the
            // rest of the view still renders without it.
            context: None,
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
    assert_eq!(text.len(), 8192, "the hard cap, to the byte");
    assert_eq!(body["truncated"], true, "{huge}");
    assert_eq!(body["total_bytes"], 20_000, "{huge}");

    let default = client.call_tool("get_output", json!({"run_id": id}));
    let body = &default["result"]["structuredContent"];
    assert_eq!(
        body["text"].as_str().unwrap().len(),
        4096,
        "the default cap, to the byte"
    );
    assert_eq!(body["truncated"], true, "{default}");
}

/// The middle of a stream larger than the cap is reachable over MCP:
/// `next_offset` pages through it under the frozen 8 KiB cap, and the pages
/// concatenate to the whole stream. Discriminates against the pre-0.5
/// facade, which had no `offset` at all (an unknown argument, refused) and
/// so could reach only a head and a tail.
#[test]
fn mcp_get_output_pages_through_a_stream_larger_than_the_cap() {
    let scratch = Scratch::new("mcp-output-offset");
    write_registry(scratch.path(), "");
    let id = "20260101-000000Z-8-000001";
    let stdout: String = (0..2000)
        .map(|index| format!("MISSED src/lib.rs:{index}: replace a with b\n"))
        .collect();
    assert!(stdout.len() > 4 * 8192);
    seed_finished_run(scratch.path(), id, &stdout);
    let mut client = McpClient::spawn(scratch.path());

    let mut text = String::new();
    let mut offset = 0u64;
    let mut pages = 0;
    loop {
        let response = client.call_tool(
            "get_output",
            json!({"run_id": id, "max_bytes": 999_999, "offset": offset}),
        );
        let body = &response["result"]["structuredContent"];
        let page = body["text"]
            .as_str()
            .unwrap_or_else(|| panic!("{response}"));
        assert!(page.len() <= 8192, "the hard cap holds on every page");
        assert_eq!(body["total_bytes"], stdout.len());
        text.push_str(page);
        pages += 1;
        match body["next_offset"].as_u64() {
            Some(next) => offset = next,
            None => {
                assert!(body["next_offset"].is_null(), "{response}");
                break;
            }
        }
        assert!(pages < 100, "paging made no progress");
    }
    assert!(pages >= 5, "{pages} pages");
    assert_eq!(text, stdout, "the pages must reassemble the stream exactly");

    // Forward paging and a tail read do not compose.
    let refused = client.call_tool("get_output", json!({"run_id": id, "offset": 10, "tail": 3}));
    assert!(refused["error"]["message"].is_string(), "{refused}");
}

/// `run_status` inlines a bounded preview of the violations; when it is not
/// the whole list, the reply says so and names the tool that pages the
/// rest. A caller that took the preview for the evidence used to leave the
/// protocol and read the run directory instead.
#[test]
fn mcp_run_status_names_get_violations_beside_a_short_preview() {
    let scratch = Scratch::new("mcp-status-preview");
    write_registry(scratch.path(), "");
    let id = "20260101-000000Z-9-000001";
    seed_finished_run(scratch.path(), id, "");
    let store = Store::open(scratch.path());
    let mut record = store.read_record(id).unwrap();
    let violations: Vec<String> = (0..12).map(|index| format!("t::failed_{index}")).collect();
    let verdict = record.verdict.as_mut().unwrap();
    verdict.kind = VerdictKind::Violated;
    verdict.violations_total = violations.len() as u64;
    verdict.violations = violations;
    store.write_record(&record).unwrap();
    let complete = "20260101-000000Z-9-000002";
    seed_finished_run(scratch.path(), complete, "");

    let mut client = McpClient::spawn(scratch.path());
    let status = client.call_tool("run_status", json!({"run_id": id}));
    let structured = &status["result"]["structuredContent"];
    assert_eq!(
        structured["more_violations"],
        json!({"shown": 5, "total": 12, "tool": "get_violations"}),
        "{status}"
    );
    let status = client.call_tool("run_status", json!({"run_id": complete}));
    assert!(
        status["result"]["structuredContent"]
            .get("more_violations")
            .is_none(),
        "a complete preview needs no pointer: {status}"
    );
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

    // Entries that fill the byte cap exactly, then one-byte entries: a cap
    // one byte higher would admit one more.
    for (id, args, fit) in [
        (
            "20260101-000000Z-7-000002",
            json!({"limit": 50, "max_bytes": 999_999}),
            8,
        ),
        ("20260101-000000Z-7-000003", json!({}), 4),
    ] {
        seed_finished_run(scratch.path(), id, "");
        let mut record = store.read_record(id).unwrap();
        let verdict = record.verdict.as_mut().unwrap();
        verdict.kind = VerdictKind::Violated;
        verdict.violations = vec!["x".repeat(1024); fit];
        verdict.violations.resize(20, "x".to_string());
        verdict.violations_total = 20;
        store.write_record(&record).unwrap();
        let mut args = args;
        args["run_id"] = json!(id);
        let page = client.call_tool("get_violations", args);
        let body = &page["result"]["structuredContent"];
        assert_eq!(body["items"].as_array().unwrap().len(), fit, "{page}");
        assert_eq!(body["next_offset"], fit, "{page}");
    }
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
    // Validation must not over-refuse: head or tail alone is a legal read.
    for (label, args) in [
        ("head alone", json!({"run_id": id, "head": 1})),
        ("tail alone", json!({"run_id": id, "tail": 1})),
    ] {
        let response = client.call_tool("get_output", args);
        assert!(
            response.get("error").is_none(),
            "{label} was refused: {response}"
        );
        let text = response["result"]["structuredContent"]["text"]
            .as_str()
            .unwrap_or_default();
        assert!(text.contains("hello"), "{label}: {response}");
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
        let pid: libc::pid_t = pid.trim().parse().expect("a numeric pid");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            if !common::pid_is_live(pid) {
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
    // A registry the caller could still create is a tool result flagged
    // isError, not a protocol error a client would read as a broken server.
    let response = client.call_tool("list_suites", json!({}));
    assert!(response.get("error").is_none(), "{response}");
    let message = refusal(&response).expect("a tool-level refusal");
    assert!(message.contains("panoptest init"), "{response}");
    assert!(message.contains("[suite.<name>]"), "{response}");

    // The error was per-call: the server still answers.
    let again = client.call_tool("list_suites", json!({}));
    assert!(refusal(&again).is_some(), "{again}");
    assert_eq!(client.close(), Some(0));
}

/// The defect this exists for: a bad `panoptest.toml` is the model's to
/// fix, so the answer must ride back as a normal tool result flagged
/// `isError` — a JSON-RPC protocol error reads as a broken server, and
/// clients circuit-break the tools on three of them. Discriminates against
/// any config-load failure reaching `ErrorData`: every assertion below is
/// the shape that makes a wrong registry fixable rather than fatal.
#[test]
fn mcp_bad_config_is_an_is_error_tool_result_naming_the_format() {
    let bad = Scratch::outside_repo("mcp-bad-config");
    // The wrong shape agents actually write: an array of tables.
    std::fs::write(
        bad.path().join("panoptest.toml"),
        "schema = 1\n\n[[suites]]\nname = \"ok\"\ncmd = [\"cargo\", \"--version\"]\n",
    )
    .unwrap();
    let launch = Scratch::outside_repo("mcp-bad-config-launch");
    write_registry(launch.path(), &suite("from_launch_dir"));

    let mut client = McpClient::spawn(launch.path());
    let response = client.call_tool(
        "start_run",
        json!({"suite": "ok", "root": bad.path().to_str().unwrap()}),
    );
    assert!(
        response.get("error").is_none(),
        "a config problem must not be a protocol error: {response}"
    );
    let result = &response["result"];
    assert_eq!(result["isError"], json!(true), "{response}");
    let text = result["content"][0]["text"]
        .as_str()
        .expect("an isError result carries its message as text");
    // The parser's own complaint, then the shape the file should have had.
    assert!(text.contains("[suite.<name>]"), "{text}");
    // Nothing was recorded: the refusal came before any spawn.
    assert!(!bad.path().join(".panoptest").exists());
    assert!(!launch.path().join(".panoptest").exists());
    // The server keeps serving.
    assert_eq!(
        suite_names(&client.call_tool("list_suites", json!({}))),
        ["from_launch_dir"]
    );
    assert_eq!(client.close(), Some(0));
}

/// Suite names from a `list_suites` result, sorted.
fn suite_names(result: &Value) -> Vec<String> {
    result["result"]["structuredContent"]["suites"]
        .as_array()
        .expect("list_suites returns a `suites` array")
        .iter()
        .map(|suite| suite["name"].as_str().unwrap().to_string())
        .collect()
}

/// The worktree bug, at the wire.
///
/// The server is launched in one tree and the client says it is working in
/// another; every tool must serve the client's. Discriminates against
/// resolving from the server's own working directory — which is what a
/// process launched before the session moved is stuck with, and which
/// answers with total confidence about the wrong tree.
#[test]
fn mcp_binds_to_the_clients_root_not_its_own_cwd() {
    let launch = Scratch::outside_repo("mcp-roots-launch");
    write_registry(
        launch.path(),
        "[suite.from_launch_dir]\ncmd = [\"true\"]\nparser = \"generic\"\n",
    );
    let session = Scratch::outside_repo("mcp-roots-session");
    write_registry(
        session.path(),
        "[suite.from_client_root]\ncmd = [\"true\"]\nparser = \"generic\"\n",
    );

    let mut client = McpClient::spawn_with_roots(launch.path(), &[session.path()]);
    let listed = client.call_tool("list_suites", json!({}));
    assert_eq!(
        suite_names(&listed),
        ["from_client_root"],
        "the client's root must outrank the directory the server was launched in"
    );

    // Pulled per call, never cached: a cache keyed on list_changed would go
    // stale exactly when the session changes directory, which is the whole
    // failure being fixed.
    let asked_once = client.roots_requests;
    assert!(asked_once > 0, "the server never asked for roots");
    client.call_tool("list_gates", json!({}));
    assert!(
        client.roots_requests > asked_once,
        "roots must be re-read on every call, not cached"
    );
    assert_eq!(client.close(), Some(0));
}

/// A client that declares no roots must be served exactly as before.
/// Discriminates against a change that makes the facade depend on a
/// capability older hosts do not have.
#[test]
fn mcp_without_client_roots_falls_back_to_the_working_directory() {
    let launch = Scratch::outside_repo("mcp-roots-absent");
    write_registry(
        launch.path(),
        "[suite.from_launch_dir]\ncmd = [\"true\"]\nparser = \"generic\"\n",
    );
    let mut client = McpClient::spawn(launch.path());
    assert_eq!(
        suite_names(&client.call_tool("list_suites", json!({}))),
        ["from_launch_dir"]
    );
    assert_eq!(
        client.roots_requests, 0,
        "a client that declares nothing must not be asked"
    );
    assert_eq!(client.close(), Some(0));
}

/// The anthropics/claude-code#3315 shape: a client that advertises `roots`
/// and then will not serve it. That must cost one refusal, not one per
/// call. Discriminates against asking on every call, which would add a
/// round trip — or a full timeout — to every tool call for the life of the
/// session, against a client that has already proven it will never answer.
#[test]
fn mcp_a_client_that_refuses_roots_is_asked_only_once() {
    let launch = Scratch::outside_repo("mcp-roots-refused");
    write_registry(
        launch.path(),
        "[suite.from_launch_dir]\ncmd = [\"true\"]\nparser = \"generic\"\n",
    );
    // Declares the capability (so it is asked at all), then refuses.
    let mut client = McpClient::spawn_with_roots(launch.path(), &[launch.path()]);
    client.refuse_roots = true;

    for _ in 0..3 {
        assert_eq!(
            suite_names(&client.call_tool("list_suites", json!({}))),
            ["from_launch_dir"],
            "a refusal falls back to the working directory, it does not fail the call"
        );
    }
    assert_eq!(
        client.roots_requests, 1,
        "the refusal is a fixed capability and must be remembered for the session"
    );
    assert_eq!(client.close(), Some(0));
}

/// A run started before the session moved stays readable afterwards, and
/// the reply says which tree it came from. Discriminates against reading
/// the store of whatever root is bound now, which would report a perfectly
/// real run as missing.
#[test]
fn mcp_run_status_reads_the_tree_the_run_came_from() {
    let first = Scratch::outside_repo("mcp-rebind-first");
    write_registry(
        first.path(),
        "[suite.quick]\ncmd = [\"true\"]\nparser = \"generic\"\n",
    );
    let second = Scratch::outside_repo("mcp-rebind-second");
    write_registry(
        second.path(),
        "[suite.quick]\ncmd = [\"true\"]\nparser = \"generic\"\n",
    );

    let mut client = McpClient::spawn_with_roots(first.path(), &[first.path()]);
    let started = client.call_tool("start_run", json!({"suite": "quick"}));
    let run_id = started["result"]["structuredContent"]["run_id"]
        .as_str()
        .expect("start_run returns a run id")
        .to_string();
    let context = &started["result"]["structuredContent"]["context"];
    assert_eq!(
        context["root_source"], "client_root",
        "start_run must say how it bound"
    );
    // The roots path must be reported as actually taken, not merely
    // assumed from the resulting path. A server that silently fell back
    // would otherwise be indistinguishable here whenever the fallback
    // happens to land on the same directory — which is every time the
    // session has not moved yet.
    assert_eq!(
        started["result"]["structuredContent"]["roots"]["outcome"], "used",
        "the client's roots must be reported as consulted: {started}"
    );

    // The session moves, exactly as EnterWorktree does mid-session.
    client.roots = vec![file_uri(second.path())];

    let status = client.call_tool("run_status", json!({"run_id": run_id}));
    let structured = &status["result"]["structuredContent"];
    assert!(
        structured["record"].get("run_id").is_some(),
        "the run must still be readable after the session moved: {status}"
    );
    let binding = &structured["binding"];
    assert_eq!(
        binding["outcome"], "bound",
        "a binding that resolved must say so: {binding}"
    );
    assert_eq!(binding["matches_record"], json!(false), "{binding}");
    assert_eq!(binding["source"], "client_root");
    assert_eq!(client.close(), Some(0));
}

/// The composition of the two fixes, and the case that motivated both.
///
/// The client names a worktree that has no registry of its own. Discovery
/// refuses to climb out of it — and the facade must NOT then quietly fall
/// back to its own working directory, which still holds a perfectly
/// loadable registry for the parent checkout. Discriminates against a
/// `client_root() -> Option` that treats "the client's root does not
/// resolve" and "the client offered nothing" as the same thing: that
/// version rebuilds the original bug by another route, serving the parent
/// checkout's suites with total confidence.
#[test]
fn mcp_refuses_an_unresolvable_client_root_instead_of_falling_back() {
    let launch = Scratch::outside_repo("mcp-roots-noreg-launch");
    write_registry(
        launch.path(),
        "[suite.from_launch_dir]\ncmd = [\"true\"]\nparser = \"generic\"\n",
    );

    // A committed repo whose nested worktree carries no registry — the
    // shape of a Claude Code worktree branched from before adoption.
    let repo = Scratch::outside_repo("mcp-roots-noreg-repo");
    commit_repo(
        repo.path(),
        "[suite.from_parent_checkout]\ncmd = [\"true\"]\nparser = \"generic\"\n",
    );
    let linked = add_worktree(repo.path(), "side", None);

    let mut client = McpClient::spawn_with_roots(launch.path(), &[&linked]);
    let listed = client.call_tool("list_suites", json!({}));
    let message = refusal(&listed).expect("a refusal, not a silent fallback");
    assert!(
        message.contains("outside this git worktree"),
        "the refusal must name why: {message}"
    );
    assert!(
        !message.contains("from_launch_dir"),
        "and must not have served the launch directory's registry: {message}"
    );

    // The server keeps serving: a bad binding is a per-call error.
    let again = client.call_tool("list_gates", json!({}));
    assert!(refusal(&again).is_some(), "{again}");
    assert_eq!(client.close(), Some(0));
}

/// The gap v0.3 could not close, closed at the wire.
///
/// The server is launched in one checkout; the caller names another in the
/// call itself. Discriminates against ignoring the parameter and against
/// asserting without binding: the suite exists ONLY in the worktree, so
/// either mistake fails with "not registered" instead of running.
#[test]
fn mcp_call_root_binds_the_named_worktree() {
    let launch = Scratch::outside_repo("mcp-call-root-launch");
    write_registry(launch.path(), &suite("from_launch_dir"));
    let repo = Scratch::outside_repo("mcp-call-root-repo");
    commit_repo(repo.path(), &suite("from_parent_checkout"));
    let side = add_worktree(repo.path(), "side", Some(&suite("from_worktree")));

    let mut client = McpClient::spawn(launch.path());
    let started = client.call_tool(
        "start_run",
        json!({"suite": "from_worktree", "root": side.to_str().unwrap()}),
    );
    let body = &started["result"]["structuredContent"];
    let run_id = body["run_id"]
        .as_str()
        .unwrap_or_else(|| panic!("the call's root must bind: {started}"))
        .to_string();
    assert_eq!(body["context"]["root_source"], "call", "{started}");
    assert_eq!(
        body["context"]["git"]["branch"], "side",
        "the record must name the checkout it measured: {started}"
    );
    assert_eq!(
        body["roots"]["outcome"], "call",
        "a call that names its own root needs nothing from the client: {started}"
    );
    assert_eq!(
        std::fs::canonicalize(body["context"]["config_root"].as_str().unwrap()).unwrap(),
        std::fs::canonicalize(&side).unwrap()
    );

    // The evidence landed in the tree the caller named, and in no other.
    assert!(
        side.join(".panoptest")
            .join("runs")
            .join(&run_id)
            .join("meta.json")
            .is_file(),
        "the run store must be the worktree's"
    );
    for other in [launch.path(), repo.path()] {
        assert!(
            !other.join(".panoptest").exists(),
            "a run bound elsewhere wrote to `{}`",
            other.display()
        );
    }
    poll_until_state(&mut client, &run_id, "finished");
}

/// A call-bound run read from a server that has no binding of its own.
///
/// The recommended setup for a server launched outside the tree it
/// measures: every run names its `root`, and the server itself never
/// resolves a registry. Its `run_status` used to carry `unresolved` with the
/// registry-discovery error and its `panoptest init` advice beside every
/// such run — an error for a problem the caller does not have, whose fix
/// would plant a stray registry. Discriminates against that: the outcome is
/// `call_bound`, with no error text at all.
#[test]
fn mcp_a_call_bound_run_reads_without_an_error_note() {
    let launch = Scratch::outside_repo("mcp-call-bound-launch");
    let tree = Scratch::outside_repo("mcp-call-bound-tree");
    write_registry(tree.path(), &suite("ok"));

    let mut client = McpClient::spawn(launch.path());
    let started = client.call_tool(
        "start_run",
        json!({"suite": "ok", "root": tree.path().to_str().unwrap()}),
    );
    let run_id = started["result"]["structuredContent"]["run_id"]
        .as_str()
        .unwrap_or_else(|| panic!("the call's root must bind: {started}"))
        .to_string();
    let done = poll_until_state(&mut client, &run_id, "finished");
    let structured = &done["result"]["structuredContent"];
    assert_eq!(structured["record"]["context"]["root_source"], "call");
    assert_eq!(
        structured["binding"],
        json!({"outcome": "call_bound"}),
        "{done}"
    );
    assert!(
        !done.to_string().contains("panoptest init"),
        "no advice for a problem the caller does not have: {done}"
    );
    assert!(
        !launch.path().join("panoptest.toml").exists(),
        "nothing may create a registry in the launch directory"
    );
}

/// A root that resolves nothing is refused, and refusing writes nowhere.
///
/// Each probe names a suite the LAUNCH directory has, so a `root` that were
/// quietly ignored would succeed and record a run there — which is the whole
/// failure, reached by a new route. Nothing may be recorded in the tree the
/// caller meant either: a run refused before it started measured nothing,
/// and has no store it could honestly appear in.
#[test]
fn mcp_call_root_that_resolves_nothing_is_refused_and_records_nothing() {
    let launch = Scratch::outside_repo("mcp-call-root-bad-launch");
    write_registry(launch.path(), &suite("from_launch_dir"));
    let bare = Scratch::outside_repo("mcp-call-root-bare");
    // A registry-bearing checkout whose nested worktree has none: the shape
    // where climbing out lands on a real, perfectly loadable registry.
    let repo = Scratch::outside_repo("mcp-call-root-noreg");
    commit_repo(repo.path(), &suite("from_parent_checkout"));
    let side = add_worktree(repo.path(), "side", None);

    let mut client = McpClient::spawn(launch.path());
    for (label, root, needle) in [
        ("no registry", bare.path().to_path_buf(), "panoptest init"),
        (
            "across the worktree boundary",
            side.clone(),
            "outside this git worktree",
        ),
        (
            "nonexistent",
            bare.path().join("no-such-dir"),
            "not an existing directory",
        ),
        ("relative", PathBuf::from("."), "absolute"),
    ] {
        let response = client.call_tool(
            "start_run",
            json!({"suite": "from_launch_dir", "root": root.to_str().unwrap()}),
        );
        let message =
            refusal(&response).unwrap_or_else(|| panic!("{label} was not refused: {response}"));
        assert!(message.contains(needle), "{label}: {message}");
    }
    for dir in [launch.path(), bare.path(), repo.path(), side.as_path()] {
        assert!(
            !dir.join(".panoptest").exists(),
            "a refused call recorded a run in `{}`",
            dir.display()
        );
    }
    // The server keeps serving: a refused binding is a per-call error.
    assert_eq!(
        suite_names(&client.call_tool("list_suites", json!({}))),
        ["from_launch_dir"]
    );
    assert_eq!(client.close(), Some(0));
}

/// Two deliberate bindings that disagree are refused, naming both.
///
/// Discriminates against silently letting either win: a pin that overrode
/// the call would run the wrong tree, and a call that overrode the pin would
/// defeat the point of pinning. The caller told only one of the two trees
/// could not tell which to change.
#[test]
fn mcp_call_root_against_a_different_launch_pin_names_both() {
    let pinned = Scratch::outside_repo("mcp-call-root-pin");
    write_registry(pinned.path(), &suite("from_pin"));
    let other = Scratch::outside_repo("mcp-call-root-other");
    write_registry(other.path(), &suite("from_other"));

    let mut client = McpClient::spawn_pinned(pinned.path(), pinned.path());
    let response = client.call_tool(
        "start_run",
        json!({"suite": "from_other", "root": other.path().to_str().unwrap()}),
    );
    let message =
        refusal(&response).unwrap_or_else(|| panic!("the conflict was not refused: {response}"));
    assert!(message.contains("root_mismatch"), "{message}");
    // Echoed as each side spelled them — the pin as it was passed on argv,
    // the call root as it arrived in the call — so the caller can match the
    // refusal against what it wrote. Not `reported()`, which is for paths
    // panoptest resolved itself.
    for dir in [pinned.path(), other.path()] {
        assert!(
            message.contains(dir.to_str().unwrap()),
            "both trees must be named; `{}` is missing from: {message}",
            dir.display()
        );
    }
    for dir in [pinned.path(), other.path()] {
        assert!(
            !dir.join(".panoptest").exists(),
            "a refused conflict recorded a run in `{}`",
            dir.display()
        );
    }
    // The pin still serves everything else.
    assert_eq!(
        suite_names(&client.call_tool("list_suites", json!({}))),
        ["from_pin"]
    );
    assert_eq!(client.close(), Some(0));
}

/// A pin and a call root that resolve the SAME registry are not a conflict.
///
/// Two spellings that a raw comparison would call different: a subdirectory
/// that only agrees after the walk-up, and a detour through `..` that only
/// agrees after resolution. Discriminates against comparing paths as given —
/// which would refuse every benign difference in spelling and leave the
/// conflict rule firing on agreements. The pin is what bound either way, so
/// the record says `flag`.
#[test]
fn mcp_call_root_agreeing_with_the_launch_pin_is_accepted() {
    let pinned = Scratch::outside_repo("mcp-call-root-agree");
    write_registry(pinned.path(), &suite("from_pin"));
    let nested = pinned.path().join("crates").join("inner");
    std::fs::create_dir_all(&nested).unwrap();

    let mut client = McpClient::spawn_pinned(pinned.path(), pinned.path());
    for (label, root) in [
        ("a subdirectory of the pin", nested.clone()),
        (
            "the pin, spelled the long way",
            nested.join("..").join(".."),
        ),
    ] {
        let started = client.call_tool(
            "start_run",
            json!({"suite": "from_pin", "root": root.to_str().unwrap()}),
        );
        let body = &started["result"]["structuredContent"];
        let run_id = body["run_id"]
            .as_str()
            .unwrap_or_else(|| panic!("{label} must not be refused: {started}"))
            .to_string();
        assert_eq!(body["context"]["root_source"], "flag", "{label}: {started}");
        assert_eq!(body["roots"]["outcome"], "pinned", "{label}: {started}");
        assert_eq!(
            std::fs::canonicalize(body["context"]["config_root"].as_str().unwrap()).unwrap(),
            std::fs::canonicalize(pinned.path()).unwrap(),
            "{label}"
        );
        poll_until_state(&mut client, &run_id, "finished");
    }
}

/// The case a root cannot catch: the tree is right and the checkout is not.
#[test]
fn mcp_expected_branch_gates_the_start() {
    let repo = Scratch::outside_repo("mcp-expected-branch");
    commit_repo(repo.path(), &suite("ok"));
    let mut client = McpClient::spawn(repo.path());

    let refused = client.call_tool(
        "start_run",
        json!({"suite": "ok", "expected_branch": "agent/fix-x"}),
    );
    let message =
        refusal(&refused).unwrap_or_else(|| panic!("the wrong branch ran anyway: {refused}"));
    for needle in ["branch_mismatch", "agent/fix-x", "main"] {
        assert!(
            message.contains(needle),
            "`{needle}` missing from: {message}"
        );
    }
    assert!(
        message.contains(&reported(repo.path())),
        "the resolved root must be named: {message}"
    );
    assert!(
        !repo.path().join(".panoptest").exists(),
        "a refused assertion recorded a run"
    );

    // A gate, not a wall: the matching assertion runs.
    let started = client.call_tool(
        "start_run",
        json!({"suite": "ok", "expected_branch": "main"}),
    );
    let run_id = started["result"]["structuredContent"]["run_id"]
        .as_str()
        .unwrap_or_else(|| panic!("a matching branch must run: {started}"))
        .to_string();
    poll_until_state(&mut client, &run_id, "finished");

    // A detached HEAD has no branch to compare, and saying so beats
    // comparing against a name git never gave.
    git::run(repo.path(), &["checkout", "-q", "--detach"]);
    let detached = client.call_tool(
        "start_run",
        json!({"suite": "ok", "expected_branch": "main"}),
    );
    let message = refusal(&detached)
        .unwrap_or_else(|| panic!("a detached HEAD matched a branch: {detached}"));
    assert!(message.contains("branch_mismatch"), "{message}");
    assert!(message.contains("detached"), "{message}");
}

/// An assertion that cannot be checked must fail, not pass.
///
/// Discriminates against treating absent provenance the way the record does
/// (absent, and fine): a record states what it found, but an assertion
/// answers a caller's question, and answering "yes" to a question nobody
/// could check is the instrument lie this crate exists to refuse.
#[test]
fn mcp_expected_branch_cannot_pass_vacuously() {
    let bare = Scratch::outside_repo("mcp-expected-branch-bare");
    write_registry(bare.path(), &suite("ok"));
    // A temp dir sits under a repository on some machines; only assert the
    // contract where the tree genuinely has no git identity.
    let in_repo = git::command(bare.path())
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .is_ok_and(|out| out.status.success());
    if in_repo {
        return;
    }
    let mut client = McpClient::spawn(bare.path());
    let response = client.call_tool(
        "start_run",
        json!({"suite": "ok", "expected_branch": "main"}),
    );
    let message = refusal(&response)
        .unwrap_or_else(|| panic!("an unverifiable assertion passed: {response}"));
    assert!(message.contains("branch_mismatch"), "{message}");
    assert!(message.contains("cannot be verified"), "{message}");
    assert!(
        !bare.path().join(".panoptest").exists(),
        "a refused assertion recorded a run"
    );
}

/// An argument nobody understands is refused, never dropped.
///
/// A misspelled assertion that silently does nothing is the quiet failure
/// this crate exists to eliminate — the caller believes a guard is in place
/// that was never armed. Discriminates against serde's lenient default,
/// under which both calls below succeed.
#[test]
fn mcp_unknown_arguments_are_refused() {
    let scratch = Scratch::new("mcp-unknown-args");
    write_registry(scratch.path(), &suite("ok"));
    let id = "20260101-000000Z-5-000001";
    seed_finished_run(scratch.path(), id, "");
    let mut client = McpClient::spawn(scratch.path());

    let typo = client.call_tool(
        "start_run",
        json!({"suite": "ok", "expected_brnch": "main"}),
    );
    let message = refusal(&typo).unwrap_or_else(|| panic!("a typo'd assertion ran: {typo}"));
    assert!(message.contains("expected_brnch"), "{message}");

    // Reads follow the run's own tree by design; a `root` offered to one
    // asks to point it away from the store holding its evidence.
    let redirect = client.call_tool("run_status", json!({"run_id": id, "root": "/tmp"}));
    assert!(
        refusal(&redirect).is_some(),
        "a read must refuse a root rather than ignore it: {redirect}"
    );
    // And the same read without it is perfectly ordinary.
    let plain = client.call_tool("run_status", json!({"run_id": id}));
    assert_eq!(
        plain["result"]["structuredContent"]["state"], "finished",
        "{plain}"
    );
}

/// The tool schema carries the instruction to pass the caller's directory.
///
/// This is the delivery mechanism, not documentation: `roots` failed because
/// the client had to implement something, while the schema is fetched by
/// every client there is. A silently reworded description would leave the
/// parameter present and unused, which is the state this whole release
/// exists to leave behind.
#[test]
fn mcp_start_tools_advertise_the_binding_parameters() {
    let scratch = Scratch::new("mcp-start-schema");
    write_registry(scratch.path(), "");
    let mut client = McpClient::spawn(scratch.path());
    let tools = client.request("tools/list", json!({}));
    let listed = tools["result"]["tools"].as_array().unwrap();

    for name in ["start_run", "start_gate"] {
        let tool = listed
            .iter()
            .find(|tool| tool["name"] == json!(name))
            .unwrap_or_else(|| panic!("{name} is not advertised"));
        assert!(
            tool["description"]
                .as_str()
                .unwrap_or_default()
                .contains("Pass `root`"),
            "{name} does not tell the caller to pass its root: {tool}"
        );
        let properties = &tool["inputSchema"]["properties"];
        assert!(
            properties["expected_branch"].is_object(),
            "{name} lost expected_branch: {tool}"
        );
        let description = properties["root"]["description"]
            .as_str()
            .unwrap_or_else(|| panic!("{name}'s root has no description: {tool}"));
        assert!(
            description.contains("current working directory"),
            "{name}'s root must say which directory to pass: {description}"
        );
        assert_eq!(
            tool["inputSchema"]["additionalProperties"],
            json!(false),
            "{name} must refuse unknown arguments: {tool}"
        );
    }
}

/// A registry-less worktree for a session to move into: the state in which
/// nothing the client says resolves a registry at all.
fn registryless_worktree(name: &str) -> (Scratch, PathBuf) {
    let repo = Scratch::outside_repo(name);
    commit_repo(repo.path(), &suite("from_parent_checkout"));
    let side = add_worktree(repo.path(), "side", None);
    (repo, side)
}

/// The v0.3 promise — "reads follow the run, not the binding" — kept in the
/// one case that broke it.
///
/// The session moves into a worktree with no registry, so nothing resolves a
/// live binding. A run this server started is still readable: its tree is
/// known, and a binding that has nothing to do with it must not be able to
/// make it unreadable. Discriminates against resolving the registry first
/// and failing on it, under which every call below is an error.
#[test]
fn mcp_reads_survive_a_move_into_a_registryless_worktree() {
    let home = Scratch::outside_repo("mcp-reads-survive-home");
    write_registry(home.path(), &suite("ok"));
    let (_repo, side) = registryless_worktree("mcp-reads-survive-repo");

    let mut client = McpClient::spawn_with_roots(home.path(), &[home.path()]);
    let started = client.call_tool("start_run", json!({"suite": "ok"}));
    let run_id = started["result"]["structuredContent"]["run_id"]
        .as_str()
        .unwrap_or_else(|| panic!("start_run must succeed here: {started}"))
        .to_string();
    poll_until_state(&mut client, &run_id, "finished");

    // The session moves, exactly as EnterWorktree does mid-session — into a
    // tree that has no registry of its own.
    client.roots = vec![file_uri(&side)];

    let status = client.call_tool("run_status", json!({"run_id": run_id}));
    let structured = &status["result"]["structuredContent"];
    assert_eq!(
        structured["record"]["run_id"],
        json!(run_id),
        "the run must still read after the session moved: {status}"
    );
    let binding = &structured["binding"];
    assert_eq!(
        binding["outcome"], "unresolved",
        "no live binding resolves, and the reply must say which: {binding}"
    );
    assert!(
        binding["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("outside this git worktree"),
        "the reason must be named, not left as an absence: {binding}"
    );
    // The format hint belongs to an isError answer, not to a note beside a
    // run that read fine.
    assert!(
        !binding["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("expected: schema"),
        "the binding note must not carry the registry format hint: {binding}"
    );

    // A read of a run whose tree we hold needs nothing from the client.
    let asked = client.roots_requests;
    let output = client.call_tool("get_output", json!({"run_id": run_id}));
    assert!(
        output["result"]["structuredContent"]["text"]
            .as_str()
            .unwrap_or_default()
            .contains("cargo"),
        "the run's own output must still be retrievable: {output}"
    );
    assert_eq!(
        client.roots_requests, asked,
        "a read of a known run must not need to ask where the client is"
    );

    let violations = client.call_tool("get_violations", json!({"run_id": run_id}));
    assert_eq!(
        violations["result"]["structuredContent"]["total"], 0,
        "{violations}"
    );
    assert_eq!(client.close(), Some(0));
}

/// Cancellation is a read of the same kind: it reaches the run's own tree.
///
/// Separated from the read battery because it needs a live child — the point
/// is that a session which has moved somewhere unresolvable can still stop
/// what it started.
#[test]
fn mcp_cancel_survives_a_move_into_a_registryless_worktree() {
    let home = Scratch::outside_repo("mcp-cancel-survives-home");
    let sleeper = if cfg!(windows) {
        "[\"ping\", \"-n\", \"60\", \"127.0.0.1\"]"
    } else {
        "[\"sh\", \"-c\", \"sleep 60\"]"
    };
    write_registry(
        home.path(),
        &format!("[suite.slow]\ncmd = {sleeper}\nparser = \"generic\"\n"),
    );
    let (_repo, side) = registryless_worktree("mcp-cancel-survives-repo");

    let mut client = McpClient::spawn_with_roots(home.path(), &[home.path()]);
    let started = client.call_tool("start_run", json!({"suite": "slow"}));
    let run_id = started["result"]["structuredContent"]["run_id"]
        .as_str()
        .unwrap_or_else(|| panic!("start_run must succeed here: {started}"))
        .to_string();

    client.roots = vec![file_uri(&side)];

    let cancelled = client.call_tool("cancel_run", json!({"run_id": run_id}));
    assert_eq!(
        cancelled["result"]["structuredContent"]["result"], "killed",
        "a moved session must still be able to stop its own run: {cancelled}"
    );
    let status = client.call_tool("run_status", json!({"run_id": run_id}));
    assert_eq!(
        status["result"]["structuredContent"]["state"], "interrupted",
        "{status}"
    );
}

/// The other half of the rule, and the reason this is not a blanket
/// weakening: a run this server never started is findable only through the
/// live binding, so failing to resolve one is still fatal there.
///
/// Discriminates against "reads never need a registry", which would leave
/// these calls searching whatever tree the server happened to be launched in
/// and reporting a real run as missing — or worse, finding a different run of
/// the same id.
#[test]
fn mcp_a_foreign_run_still_needs_the_live_binding() {
    let home = Scratch::outside_repo("mcp-foreign-needs-binding-home");
    write_registry(home.path(), &suite("ok"));
    let (_repo, side) = registryless_worktree("mcp-foreign-needs-binding-repo");

    // The session is somewhere unresolvable from the start.
    let mut client = McpClient::spawn_with_roots(home.path(), &[&side]);
    let unknown = "20990101-000000Z-9-000001";
    for tool in ["run_status", "get_output", "get_violations"] {
        let response = client.call_tool(tool, json!({"run_id": unknown}));
        let message = refusal(&response)
            .unwrap_or_else(|| panic!("{tool} answered for a run it cannot locate: {response}"));
        assert!(
            message.contains("outside this git worktree"),
            "{tool} must name why it could not look: {message}"
        );
    }
    assert_eq!(client.close(), Some(0));
}

/// `get_metrics` answers from the shared metrics directory: a run started
/// over MCP lands there (the server's environment reaches its runs), and
/// the summary names this repository and counts it.
#[test]
fn mcp_get_metrics_summarizes_the_ledger() {
    let scratch = Scratch::new("mcp-metrics");
    let metrics = Scratch::new("mcp-metrics-dir");
    commit_repo(scratch.path(), &suite("ok"));
    let root = scratch.path().to_str().unwrap();
    let mut client = McpClient::spawn_with_metrics(scratch.path(), metrics.path());

    let started = client.call_tool("start_run", json!({"suite": "ok", "root": root}));
    let run_id = started["result"]["structuredContent"]["run_id"]
        .as_str()
        .expect("start_run returns a run_id")
        .to_string();
    poll_until_state(&mut client, &run_id, "finished");

    let response = client.call_tool("get_metrics", json!({"root": root}));
    let summary = &response["result"]["structuredContent"];
    assert_eq!(summary["experimental"], true, "{response}");
    let tools = client.request("tools/list", json!({}));
    let schema = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "get_metrics")
        .map(|tool| tool["outputSchema"].clone())
        .expect("get_metrics declares an output schema");
    assert_required_keys_present(&schema, &schema, summary, "structuredContent");
    assert_eq!(
        summary["metrics_dir"],
        reported(metrics.path()),
        "{response}"
    );
    assert_eq!(
        summary["repo"],
        reported(&scratch.path().join(".git")),
        "{response}"
    );
    assert_eq!(summary["runs"]["total"], 1, "{response}");
    assert_eq!(summary["runs"]["met"], 1, "{response}");
    assert_eq!(summary["suites"][0]["suite"], "ok", "{response}");
    assert_eq!(summary["gaps"]["found"], 0, "{response}");

    // A window that starts after the run counts nothing.
    let later = client.call_tool("get_metrics", json!({"root": root, "since": "2999-01-01"}));
    assert_eq!(
        later["result"]["structuredContent"]["runs"]["total"], 0,
        "{later}"
    );
    let bad = client.call_tool("get_metrics", json!({"root": root, "since": "soon"}));
    assert!(
        refusal(&bad).is_some_and(|text| text.contains("soon")),
        "{bad}"
    );
    assert_eq!(bad["error"]["code"], -32602, "invalid params: {bad}");
}

/// A ledger the server cannot read is the server's fault, not the call's:
/// an internal error, so an agent reports it instead of retrying with
/// other arguments.
#[test]
fn mcp_get_metrics_reports_an_unreadable_ledger_as_a_server_fault() {
    let scratch = Scratch::new("mcp-metrics-unreadable");
    let elsewhere = Scratch::new("mcp-metrics-a-file");
    commit_repo(scratch.path(), &suite("ok"));
    let file = elsewhere.path().join("ledger");
    std::fs::write(&file, "not a directory").unwrap();
    let mut client = McpClient::spawn_with_metrics(scratch.path(), &file);
    let response = client.call_tool(
        "get_metrics",
        json!({"root": scratch.path().to_str().unwrap()}),
    );
    assert!(
        refusal(&response).is_some_and(|text| text.contains("cannot read")),
        "{response}"
    );
    assert_eq!(
        response["error"]["code"], -32603,
        "internal error: {response}"
    );
}

/// Every key the advertised output schema marks `required` is in the
/// answer, through `$ref`s, nested objects and arrays. A strict client
/// validates `structuredContent` against that schema, so a field left out
/// when empty but listed as required fails every such answer.
fn assert_required_keys_present(root: &Value, schema: &Value, value: &Value, at: &str) {
    let schema = match schema.get("$ref").and_then(Value::as_str) {
        Some(reference) => {
            let name = reference.trim_start_matches("#/$defs/");
            let resolved = &root["$defs"][name];
            // An unresolved reference would check nothing below it.
            assert!(
                !resolved.is_null(),
                "{at}: the output schema's {reference} does not resolve"
            );
            resolved
        }
        None => schema,
    };
    for key in schema["required"].as_array().into_iter().flatten() {
        let key = key.as_str().unwrap();
        assert!(
            value.get(key).is_some(),
            "{at}.{key} is required by the output schema but absent: {value}"
        );
    }
    if let (Some(properties), Some(object)) = (schema["properties"].as_object(), value.as_object())
    {
        for (key, inner) in object {
            if let Some(property) = properties.get(key) {
                assert_required_keys_present(root, property, inner, &format!("{at}.{key}"));
            }
        }
    }
    if let Some(items) = value.as_array() {
        for (i, item) in items.iter().enumerate() {
            assert_required_keys_present(root, &schema["items"], item, &format!("{at}[{i}]"));
        }
    }
}

/// Hundreds of closures still answer within the 8192-byte cap, and the
/// totals say how much was cut.
#[test]
fn mcp_get_metrics_fits_the_cap() {
    use panoptest::metrics::{Entry, EntryGit, Sweep, append};
    use std::collections::BTreeMap;

    let scratch = Scratch::new("mcp-metrics-cap");
    let metrics = Scratch::new("mcp-metrics-cap-dir");
    commit_repo(scratch.path(), &suite("ok"));
    let repo = reported(&scratch.path().join(".git"));
    let at = |n: u32| format!("2026-11-01T{:02}:{:02}:00Z", n / 60, n % 60);
    let entry = |n: u32, tree: &str, missed: &[String], caught: &[String]| Entry {
        v: 1,
        repo: repo.clone(),
        run_id: format!("run-{n}"),
        parent_run_id: None,
        suite: "mutants".to_string(),
        parser: "mutants".to_string(),
        started: at(n),
        finished: at(n),
        verdict: "violated".to_string(),
        reason: None,
        git: Some(EntryGit {
            head: format!("{n:040}"),
            branch: Some("main".to_string()),
            dirty: false,
        }),
        mutants: Some(Sweep {
            argv: vec!["cargo".to_string(), "mutants".to_string()],
            tree: Some(tree.to_string()),
            baseline_skipped: false,
            missed: missed
                .iter()
                .map(|g| (g.clone(), 1))
                .collect::<BTreeMap<_, _>>(),
            caught: caught
                .iter()
                .map(|g| (g.clone(), 1))
                .collect::<BTreeMap<_, _>>(),
            missed_at: missed
                .iter()
                .map(|g| (g.clone(), vec!["1:1".to_string()]))
                .collect::<BTreeMap<_, _>>(),
            caught_at: caught
                .iter()
                .map(|g| (g.clone(), vec!["1:1".to_string()]))
                .collect::<BTreeMap<_, _>>(),
        }),
    };
    let gaps: Vec<String> = (0..300)
        .map(|i| format!("crates/example-codec/src/frame.rs: replace == with != in decode_{i}"))
        .collect();
    let day = time::OffsetDateTime::now_utc();
    append(metrics.path(), &entry(0, "before", &gaps, &[]), day).unwrap();
    for (i, gap) in gaps.iter().enumerate() {
        let n = 1 + i as u32;
        append(
            metrics.path(),
            &entry(n, "after", &[], std::slice::from_ref(gap)),
            day,
        )
        .unwrap();
    }

    let mut client = McpClient::spawn_with_metrics(scratch.path(), metrics.path());
    let response = client.call_tool(
        "get_metrics",
        json!({"root": scratch.path().to_str().unwrap()}),
    );
    let summary = &response["result"]["structuredContent"];
    assert_eq!(summary["gaps"]["closed"], 300, "{response}");
    assert_eq!(summary["gaps"]["closures_total"], 300, "{response}");
    let shown = summary["gaps"]["closures"].as_array().unwrap();
    assert!(
        !shown.is_empty() && shown.len() < 300,
        "{} shown",
        shown.len()
    );
    assert_eq!(shown[0]["run_id"], "run-300", "newest first");
    let bytes = serde_json::to_vec(summary).unwrap().len();
    assert!(bytes <= 8192, "{bytes} bytes");
}

/// Metrics settings are resolved after the run id is released: a bad
/// setting is a warning about metrics, never a refusal of the run.
#[test]
fn mcp_start_run_survives_a_bad_metrics_setting() {
    let scratch = Scratch::new("mcp-metrics-bad");
    commit_repo(scratch.path(), &suite("ok"));
    let mut client = McpClient::spawn_inner(
        scratch.path(),
        Vec::new(),
        &[],
        &[("PANOPTEST_METRICS", OsStr::new("bogus"))],
    );
    let response = client.call_tool(
        "start_run",
        json!({"suite": "ok", "root": scratch.path().to_str().unwrap()}),
    );
    let run_id = response["result"]["structuredContent"]["run_id"]
        .as_str()
        .unwrap_or_else(|| panic!("the run must start: {response}"))
        .to_string();
    let status = poll_until_state(&mut client, &run_id, "finished");
    assert_eq!(
        status["result"]["structuredContent"]["record"]["verdict"]["kind"], "met",
        "{status}"
    );
}
