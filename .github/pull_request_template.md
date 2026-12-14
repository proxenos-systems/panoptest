## What and why

<!-- What this changes, and the problem it solves. Link the issue if there is one. -->

## Evidence

<!-- The checks in CONTRIBUTING.md ("Before you open a pull request") and
AGENTS.md ("Before every push"), each with its final line: nextest's
`Summary`, `check verify`'s verdict, and for a change under src/ the
`self-mutants-diff` sweep. A bug fix: say that its regression test failed
before the fix. -->

- [ ] fmt, clippy, nextest, doctests and `cargo doc` are green
- [ ] `cargo run -- check verify` reads MET
- [ ] files added, moved or removed: `cargo package --locked --list | diff -u .github/package-list.txt -` prints nothing. It lists committed work, so commit first.
- [ ] `src/` changes: the diff mutation sweep reads met (or there is nothing to sweep)
- [ ] user-visible changes have a CHANGELOG line under `[Unreleased]`
