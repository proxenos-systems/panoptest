// SPDX-License-Identifier: MIT OR Apache-2.0
//! Which tree a run actually measured.
//!
//! A verdict is only as trustworthy as its binding. A run that resolved a
//! different `panoptest.toml` than the caller believed produces a confident
//! green about the wrong checkout — an instrument lie of exactly the class
//! this crate exists to eliminate, and a silent one, because nothing in the
//! verdict names the tree it came from. Every record therefore states the
//! config root it resolved and the git identity of the tree at that root,
//! so a wrong binding is visible in the record instead of inferred from
//! surprise.
//!
//! Capture is best-effort: git absent, or a root that is not a repository,
//! yields no git block rather than failing the run. Recording nothing is
//! honest; refusing to run because provenance is unavailable is not.

use std::path::{Path, PathBuf};
use std::process::Command;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// How the config root was chosen.
///
/// The distinction is the audit trail. `ClientRoot` and `Call` both mean the
/// caller's own location decided the binding — asked for over the roots
/// protocol, or stated outright in the tool call; `Cwd` means the server
/// used the directory it happened to be launched in, which goes stale the
/// moment a session moves. A record that cannot tell those apart cannot
/// answer the only question that matters after a wrong verdict: was the
/// binding ever checked?
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RootSource {
    /// Walked up from the process working directory.
    Cwd,
    /// Named explicitly by `--root`.
    Flag,
    /// Taken from the MCP client's declared roots.
    ClientRoot,
    /// Named by the caller in the tool call itself. The binding follows the
    /// session because the session said where it is — over the one channel
    /// every client supports, whatever it does about `roots`.
    Call,
}

impl RootSource {
    /// The wire spelling — contract, both on `--root-source` and in every
    /// record agents read.
    pub fn as_str(self) -> &'static str {
        match self {
            RootSource::Cwd => "cwd",
            RootSource::Flag => "flag",
            RootSource::ClientRoot => "client_root",
            RootSource::Call => "call",
        }
    }
}

/// The tree a run measured, as the record states it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RunContext {
    /// The directory holding the resolved `panoptest.toml`.
    pub config_root: String,
    pub root_source: RootSource,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git: Option<GitContext>,
}

/// Git identity of the tree at the config root.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GitContext {
    /// Full commit sha of `HEAD`.
    pub head: String,
    /// `None` on a detached HEAD.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The working tree differs from `HEAD`. Load-bearing: panoptest
    /// measures the working tree, not the commit, so a sha recorded without
    /// this would claim a precision the run does not have.
    pub dirty: bool,
    /// Root of the enclosing worktree.
    pub worktree_root: String,
    /// The shared git directory. Two worktrees of one repository share this
    /// and differ in `worktree_root`, so the pair names a checkout exactly —
    /// which is the whole point of recording it.
    pub common_dir: String,
}

/// Record where this run resolved and what tree sits there.
///
/// The config root and every git-emitted directory pass through
/// [`resolve`], because the two sources spell paths differently when left
/// alone: git resolves symlinks on its own (`/var/…` comes back
/// `/private/var/…`) but answers with forward slashes on Windows, where
/// `canonicalize` spells the same directory with backslashes. And
/// `config_root` differing from `worktree_root` is *meaningful* (a
/// registry may legitimately sit in a subdirectory of the checkout), so a
/// spelling artifact must not be able to imitate it.
pub fn capture(config_root: &Path, root_source: RootSource) -> RunContext {
    RunContext {
        config_root: resolve(config_root).display().to_string(),
        root_source,
        git: capture_git(config_root),
    }
}

/// Symlink-resolved, minus Windows' verbatim prefix. Falls back to the
/// path as given: an unresolvable root is still worth naming.
///
/// Every path panoptest reports goes through here, so that two renderings
/// of one directory are never spelled differently — a difference between
/// two recorded paths always means a difference between two directories.
pub fn resolve(path: &Path) -> PathBuf {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    strip_verbatim(resolved)
}

/// Run `git -C <root> <args>`, returning trimmed stdout on success.
///
/// argv array, never a shell — the same injection surface as the runner:
/// none. Any failure (git absent, not a repository, non-zero exit) is
/// `None`: provenance is evidence, and absent evidence is recorded absent.
fn git(root: &Path, args: &[&str]) -> Option<String> {
    // Every call here is a read. Without this, `status` refreshes stale
    // stat data and rewrites the index under `index.lock`, a write that can
    // make a git command running beside it fail.
    let out = Command::new("git")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8(out.stdout)
        .ok()
        .map(|s| s.trim_end().to_string())
}

fn capture_git(root: &Path) -> Option<GitContext> {
    // One invocation: `rev-parse` emits results in argument order, so the
    // four lines arrive as sha / toplevel / common-dir / branch.
    //
    // `--path-format=absolute` would spare the normalization below but is
    // git 2.31+; normalizing costs three lines and no version floor.
    //
    // A repository with no commits fails this call outright (HEAD resolves
    // to nothing) and so records no git block at all. That is the honest
    // reading: there is no commit for a verdict to be about.
    let out = git(
        root,
        &[
            "rev-parse",
            "HEAD",
            "--show-toplevel",
            "--git-common-dir",
            "--abbrev-ref",
            "HEAD",
        ],
    )?;
    let mut lines = out.lines();
    let head = lines.next()?.to_string();
    let worktree_root = resolve(Path::new(lines.next()?)).display().to_string();
    let common_dir = normalize_common_dir(root, lines.next()?);
    // Detached HEAD: `--abbrev-ref` has no name to give and echoes the
    // literal "HEAD".
    let branch = match lines.next()? {
        "HEAD" => None,
        name => Some(name.to_string()),
    };
    Some(GitContext {
        head,
        branch,
        dirty: is_dirty(root),
        worktree_root,
        common_dir,
    })
}

/// `--git-common-dir` answers relative to the `-C` directory in a main
/// checkout (`.git`) and absolute in a linked worktree. Left as-is the two
/// spellings would never compare equal, which would defeat the field's only
/// purpose.
fn normalize_common_dir(root: &Path, raw: &str) -> String {
    let path = Path::new(raw);
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    };
    resolve(&joined).display().to_string()
}

/// `canonicalize` yields verbatim (`\\?\C:\...`) paths on Windows. They are
/// correct and unreadable; records are agent-facing, so shed the prefix.
fn strip_verbatim(path: PathBuf) -> PathBuf {
    match path.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(stripped) => PathBuf::from(stripped),
        None => path,
    }
}

/// The root of the git worktree containing `dir`, if any.
///
/// This is the boundary [`crate::config::discover_root`] refuses to walk
/// past: a registry above it describes a different checkout, and binding to
/// one silently is the failure this crate exists to catch.
pub fn worktree_root(dir: &Path) -> Option<PathBuf> {
    git(dir, &["rev-parse", "--show-toplevel"]).map(PathBuf::from)
}

/// Whether the working tree differs from `HEAD`.
///
/// Only emptiness is read; the listing itself is discarded. Untracked files
/// count — a new, uncommitted test file changes what is measured, and build
/// output is already gitignored. An unreadable status reports dirty: the
/// conservative answer claims less trust, never more.
///
/// The run store is excluded, and that exclusion is load-bearing. A
/// consumer who has not gitignored `.panoptest/` would otherwise see every
/// run after the first report a dirty tree caused entirely by the previous
/// run's own artifacts — the instrument reading its own shadow and calling
/// it evidence. The scope is the config root's subtree, which is the tree
/// the run actually measured.
fn is_dirty(root: &Path) -> bool {
    git(
        root,
        &["status", "--porcelain", "--", ".", ":(exclude).panoptest"],
    )
    .is_none_or(|out| !out.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::test_support::git as fixture_git;
    use crate::test_support::scratch::Scratch;

    /// A scratch git repository holding one committed file, removed when the
    /// guard drops — on a failing test's unwind as well. Its `git` is
    /// isolated from the developer's global and system config (see
    /// `tests/common/git.rs`).
    fn git_repo(name: &str) -> Scratch {
        let repo = Scratch::outside_repo(&format!("prov-{name}"));
        std::fs::write(repo.path().join("seed"), "seed\n").unwrap();
        fixture_git::init_committed(repo.path());
        repo
    }

    /// The founding property: a record can name the exact checkout it
    /// measured. Discriminates against recording only a sha (which cannot
    /// distinguish two worktrees sitting on the same commit).
    #[test]
    fn git_context_names_head_branch_and_checkout() {
        let repo = git_repo("basic");
        let dir = repo.path();
        let git = capture_git(dir).expect("a fresh repo has provenance");
        assert_eq!(git.head.len(), 40, "full sha");
        assert!(git.head.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(git.branch.as_deref(), Some("main"));
        assert!(!git.dirty, "a just-committed tree is clean");
        // `--show-toplevel` resolves symlinks (/var -> /private/var on
        // macOS), so compare against the same resolution.
        let expected = std::fs::canonicalize(dir).unwrap();
        assert_eq!(
            Path::new(&git.worktree_root),
            strip_verbatim(expected).as_path()
        );
        assert!(
            Path::new(&git.common_dir).ends_with(".git"),
            "common_dir was `{}`",
            git.common_dir
        );
        assert!(
            Path::new(&git.common_dir).is_absolute(),
            "a main checkout answers `.git` relative; it must be normalized"
        );
    }

    /// panoptest measures the working tree, not the commit. Discriminates
    /// against recording a sha alone, which would imply the run measured
    /// exactly that commit.
    #[test]
    fn an_uncommitted_change_reads_as_dirty() {
        let repo = git_repo("dirty");
        let dir = repo.path();
        assert!(!capture_git(dir).unwrap().dirty);
        std::fs::write(dir.join("seed"), "changed\n").unwrap();
        assert!(capture_git(dir).unwrap().dirty, "tracked edit");
        fixture_git::run(dir, &["checkout", "--", "seed"]);
        assert!(!capture_git(dir).unwrap().dirty);
        std::fs::write(dir.join("new_test.rs"), "fn t() {}\n").unwrap();
        assert!(
            capture_git(dir).unwrap().dirty,
            "an untracked test file changes what is measured"
        );
    }

    /// Reading a tree's context writes nothing to it. A plain `git status`
    /// refreshes stale stat data and rewrites the index under `index.lock`,
    /// so a read-only `panoptest metrics` could collide with a git command
    /// running beside it. Discriminates against a status that may take
    /// optional locks.
    #[test]
    fn reading_the_context_leaves_the_index_untouched() {
        let repo = git_repo("index-untouched");
        let dir = repo.path();
        let an_hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(dir.join("seed"))
            .unwrap()
            .set_modified(an_hour_ago)
            .unwrap();
        let index = dir.join(".git").join("index");
        let before = std::fs::read(&index).unwrap();
        assert!(
            !capture_git(dir).unwrap().dirty,
            "only the stat data is stale"
        );
        assert_eq!(std::fs::read(&index).unwrap(), before);
    }

    /// panoptest's own run store must never register as tree dirt.
    /// Discriminates against a bare `git status --porcelain`: with
    /// `.panoptest/` un-gitignored, every run after the first would report
    /// dirty because of the previous run's artifacts, and the field would
    /// describe the instrument rather than the tree.
    #[test]
    fn the_run_store_is_not_tree_dirt() {
        let repo = git_repo("store-dirt");
        let dir = repo.path();
        std::fs::create_dir_all(dir.join(".panoptest/runs/20260101-000000Z-1-000000")).unwrap();
        std::fs::write(
            dir.join(".panoptest/runs/20260101-000000Z-1-000000/meta.json"),
            "{}",
        )
        .unwrap();
        assert!(
            !capture_git(dir).unwrap().dirty,
            "a previous run's artifacts are not a change to the measured tree"
        );
        std::fs::write(dir.join("seed"), "changed\n").unwrap();
        assert!(
            capture_git(dir).unwrap().dirty,
            "and a real edit alongside the store is still caught"
        );
    }

    /// `--abbrev-ref` echoes the literal "HEAD" when detached; recording
    /// that as a branch name would be a lie.
    #[test]
    fn a_detached_head_has_no_branch() {
        let repo = git_repo("detached");
        let dir = repo.path();
        fixture_git::run(dir, &["checkout", "-q", "--detach"]);
        let git = capture_git(dir).unwrap();
        assert_eq!(git.branch, None);
        assert_eq!(git.head.len(), 40, "a detached HEAD still has a commit");
    }

    /// The bug this module exists for: two checkouts of one repository must
    /// be distinguishable. Discriminates against recording the repository
    /// alone (`common_dir` matches) or the commit alone (both may sit on the
    /// same sha).
    #[test]
    fn worktrees_of_one_repo_share_a_common_dir_and_differ_in_root() {
        let repo = git_repo("worktree");
        let main = repo.path();
        let linked = main.join("wt");
        fixture_git::run(
            main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "side",
                linked.to_str().unwrap(),
            ],
        );

        let a = capture_git(main).unwrap();
        let b = capture_git(&linked).unwrap();

        assert_eq!(a.head, b.head, "a fresh worktree sits on the same commit");
        assert_eq!(
            a.common_dir, b.common_dir,
            "one repository — the relative `.git` and the worktree's absolute \
             spelling must normalize to the same string"
        );
        assert_ne!(a.worktree_root, b.worktree_root, "two checkouts");
        assert_eq!(a.branch.as_deref(), Some("main"));
        assert_eq!(b.branch.as_deref(), Some("side"));
    }

    /// Absent evidence is recorded absent — never guessed, and never fatal.
    #[test]
    fn a_directory_outside_any_repository_records_no_git_block() {
        let bare = Scratch::outside_repo("prov-bare");
        let dir = bare.path();
        // A temp dir can sit under a repository on some machines; only
        // assert the contract when it genuinely is not one.
        let in_repo = fixture_git::command(dir)
            .args(["rev-parse", "--show-toplevel"])
            .output()
            .is_ok_and(|out| out.status.success());
        if !in_repo {
            let context = capture(dir, RootSource::Cwd);
            assert!(context.git.is_none());
            assert_eq!(context.config_root, resolve(dir).display().to_string());
            assert_eq!(context.root_source, RootSource::Cwd);
        }
    }

    /// One directory must not be spelled two ways inside one record.
    /// `config_root` differing from `worktree_root` is meaningful — a
    /// registry may sit in a subdirectory of the checkout — so a symlinked
    /// temp dir (`/var` vs `/private/var`) must not be able to imitate that
    /// difference. Discriminates against recording the config root raw.
    #[test]
    fn the_config_root_and_worktree_root_agree_when_they_are_one_directory() {
        let repo = git_repo("one-spelling");
        let dir = repo.path();
        let context = capture(dir, RootSource::Cwd);
        let git = context.git.expect("a fresh repo has provenance");
        assert_eq!(
            context.config_root, git.worktree_root,
            "the registry sits at the worktree root, so both must say so identically"
        );
    }

    /// The wire strings are contract — agents read them — and `as_str`
    /// must not drift from the serialized form: the same value travels
    /// over `--root-source` and into every record, and two spellings of
    /// one source would be indistinguishable from two sources.
    #[test]
    fn root_source_has_one_spelling_everywhere() {
        for source in [
            RootSource::Cwd,
            RootSource::Flag,
            RootSource::ClientRoot,
            RootSource::Call,
        ] {
            let json = serde_json::to_string(&source).unwrap();
            assert_eq!(json, format!("\"{}\"", source.as_str()), "{source:?}");
        }
        assert_eq!(RootSource::Cwd.as_str(), "cwd");
        assert_eq!(RootSource::Flag.as_str(), "flag");
        assert_eq!(RootSource::ClientRoot.as_str(), "client_root");
        assert_eq!(RootSource::Call.as_str(), "call");
    }

    /// Fixture git must not read the machine's config. The hostile config
    /// here is the shape that broke a contributor's first run: commit
    /// signing on, with a signer that cannot run. The un-isolated commit is
    /// asserted to FAIL first, so the test proves its own hostile config
    /// bites before it credits the isolation for surviving it.
    #[test]
    fn fixture_git_ignores_the_machines_config() {
        let repo = git_repo("hostile-config");
        let dir = repo.path();
        let hostile = dir.join("hostile.gitconfig");
        std::fs::write(
            &hostile,
            "[commit]\n\tgpgsign = true\n[gpg]\n\tprogram = panoptest-no-such-signer\n",
        )
        .unwrap();
        std::fs::write(dir.join("second"), "second\n").unwrap();
        fixture_git::run(dir, &["add", "second"]);
        let commit = [
            "-c",
            "user.email=test@panoptest.invalid",
            "-c",
            "user.name=panoptest tests",
            "commit",
            "-q",
            "-m",
            "second",
        ];

        let exposed = Command::new("git")
            .env("GIT_CONFIG_GLOBAL", &hostile)
            .arg("-C")
            .arg(dir)
            .args(commit)
            .output()
            .unwrap();
        assert!(
            !exposed.status.success(),
            "the hostile config must make an un-isolated commit fail, or this test proves nothing"
        );

        let mut isolated = Command::new("git");
        isolated.env("GIT_CONFIG_GLOBAL", &hostile);
        fixture_git::isolate(&mut isolated);
        let status = isolated.arg("-C").arg(dir).args(commit).status().unwrap();
        assert!(
            status.success(),
            "isolated fixture git read the hostile config"
        );
    }

    /// A fixture is removed even when its test fails. Discriminates against
    /// cleanup as the test's last line (or no cleanup at all), which leaves
    /// a directory behind on every failed run.
    #[test]
    fn a_fixture_repository_is_removed_even_when_its_test_panics() {
        let (sender, receiver) = std::sync::mpsc::channel();
        let outcome = std::panic::catch_unwind(move || {
            let repo = git_repo("panicking");
            sender.send(repo.path().to_path_buf()).unwrap();
            panic!("a failing fixture test");
        });
        assert!(outcome.is_err());
        let dir = receiver.recv().unwrap();
        assert!(!dir.exists(), "`{}` survived its test", dir.display());
    }
}
