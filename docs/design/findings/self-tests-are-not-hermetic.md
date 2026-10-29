# panoptest's own tests inherit the developer's global git config and leak temp directories

> Status: **fixed** in v0.5.0 (options 1 and 3). Found 2026-10-02 in a
> field run (an agent driving panoptest over MCP in a Linux VM guest).

## What happens

Two separate leaks between panoptest's test suite and the machine it
runs on.

1. **Git config in.** The git fixtures run `git commit` with the
   invoking user's global and system git config. A developer with
   `commit.gpgsign = true` and `gpg.format = ssh` gets failing fixtures
   whenever the signing key or agent isn't available to the test
   process.
2. **Temp directories out.** The provenance unit tests create
   `$TMPDIR/panoptest-prov-<name>-<pid>` repositories, removing any
   leftover *before* creating one but never removing it afterwards.
   Every run leaves its directories behind.

## Evidence

- On a developer host, a clean clone at `0654238` (v0.4.2) failed 9
  git-fixture tests on its first run, because the global
  `commit.gpgsign` with `gpg.format = ssh` failed in the session's
  restricted environment. With `GIT_CONFIG_GLOBAL` pointed at an empty
  file, the same tree ran 138/138 and 8/8.
- `git commit` is run without `-c commit.gpgsign=false` or an isolated
  config at `src/provenance.rs:255`, `src/config.rs:638`,
  `tests/core.rs:662`, and `tests/mcp.rs:254`. The helper at
  `src/provenance.rs:236-238` says the tests "never depend on the
  developer's global git config". It pins `init.defaultBranch` and the
  identity, but not signing or anything else.
- `src/provenance.rs:240-242` (`git_repo`) and `:405-406` (the bare-dir
  test) call `remove_dir_all` before `create_dir_all`, and nothing
  removes the directory at the end. Six `git_repo` fixtures plus one
  bare dir make 7 directories per run. In a VM guest, four runs left 28
  directories. The developer host held 14. By contrast, `tests/common`'s
  `Scratch` removes its directory on drop (`tests/common/mod.rs:71`).

## Why it matters

A contributor's first `cargo nextest run` failing for reasons unrelated
to the code is a poor first reading for a tool whose job is honest
readings. A failure that depends on the developer's machine also
undermines the self-hosted gate as evidence. The temp leak is small per
run, but it grows without bound on CI runners and long-lived dev boxes,
and stale fixtures named by pid can collide after pid reuse. The
remove-first is there for exactly that reason.

## Options

Options 1 and 3 were chosen (2026-10-04).

1. **Isolate git per invocation.** Every test `git` call sets
   `GIT_CONFIG_GLOBAL` and `GIT_CONFIG_SYSTEM` to an empty file (or
   `GIT_CONFIG_NOSYSTEM=1` and `HOME` to a temp dir), through one shared
   helper.
2. **Pin only what bit.** Add `-c commit.gpgsign=false` (and
   `tag.gpgsign=false`) at the four commit sites. This is smaller, and
   the next global setting will bite the same way.
3. **Clean up through a guard.** Move the provenance fixtures to a
   drop-guarded scratch type (like `Scratch`), or to `tempfile` if that
   dependency is acceptable, so cleanup also happens on panic.
