# MCP surface snapshot — capture provenance

What an MCP client sees, one file per reply, compared by
`mcp_surface_matches_the_snapshot` in `tests/mcp.rs`. Each reply mixes two
things (the repository README, "Stability"). Tool names, input schemas and
structured results are panoptest's own and frozen until 1.0: a difference
there is a contract change, to be decided on first. The handshake, the
refusals and the way output schemas are written come from the MCP library
and are not frozen: a library bump may change them. Read every difference,
and name it in the changelog.

Captured 2026-12-19 on macOS 27.2.1 (Darwin 27.2.0) from panoptest
0.6.0-dev on **rmcp 3.1.2**, built with rustc 1.95.0, by running this with no
JSON file in this directory (nextest exit 100: every file differs) and
copying the JSON files it leaves in `target/tmp/mcp-surface-actual/`:

```console
cargo nextest run --locked --test mcp -E 'test(=mcp_surface_matches_the_snapshot)'
```

The move to rmcp 3.16.0 changed four files, recaptured 2026-12-19 the same
way: `initialize-2026-07-28.json`, `list_suites-2026-07-28.json`,
`resources-list.json` and `tools-list.json`. `CHANGELOG.md` names each
change. Five more were first captured then, on 3.16.0:
`tools-list-cursor.json`, `call-arguments-null.json`,
`call-without-name.json`, `tools-list-discover.json` and
`list_suites-discover.json`.

- `initialize-2025-11-25.json`, `initialize-2026-07-28.json` — the
  handshake, named for the protocol version the client asks for.
- `server-discover.json` — the 2026-07-28 opening that has no handshake.
- `tools-list.json` — all nine tools: names, descriptions, input and output
  schemas.
- `resources-list.json` — a method panoptest does not offer.
- `tools-list-cursor.json`, `call-arguments-null.json`,
  `call-without-name.json` — requests rmcp refuses before panoptest sees
  them.
- `tools-list-discover.json` — `tools/list` after `server/discover`, without
  its `tools`: the test checks they equal those in `tools-list.json`.
- `list_suites-discover.json` — `list_suites` called in that session.
  Compared once with the reply from rmcp 3.1.2, and equal.
- One reply from each tool, in a file of its name, to a client on
  2025-11-25. `list_suites-2026-07-28.json` is the same call after asking
  `initialize` for 2026-07-28.

The replies are real, from the built binary over stdio. The run and the
ledger entry behind `run_status`, `get_output`, `get_violations` and
`get_metrics` are seeded by the test with fixed values.

Normalised, because it differs by run, machine or release:

- `<ROOT>`, `<GIT_DIR>`, `<METRICS_DIR>` — the test's scratch directories.
- `<HEAD>` — the scratch repository's commit.
- `<RUN_ID>` — the ids of the runs the test starts.
- `<VERSION>` — panoptest's own version, after checking that it is the
  crate's.
- The JSON-RPC `id` is removed.

Not compared: key order and whitespace. Replies are parsed, then printed
with sorted keys. The 8192-byte caps have their own tests in `tests/mcp.rs`.
