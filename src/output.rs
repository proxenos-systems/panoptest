// SPDX-License-Identifier: MIT OR Apache-2.0
//! Bounded retrieval from a stored run: grep/head/tail line selection, then
//! a byte cap truncated on a char boundary. The cap is a hard promise: the
//! emitted excerpt NEVER exceeds `max_bytes`, even mid-UTF-8 (honesty test
//! 7). The MCP facade's `get_output` runs on exactly this implementation
//! ([`read_excerpt`]) with its own default and hard cap.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use regex::Regex;

use crate::store::Store;

/// Which stored stream to read. The CLI's clap `ValueEnum` and the MCP
/// facade's string vocabulary both map onto this.
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum StreamKind {
    Stdout,
    Stderr,
    Artifact,
}

/// Frozen MCP caps: `get_output` defaults to [`MCP_DEFAULT_MAX_BYTES`] and
/// never emits more than [`MCP_HARD_CAP_BYTES`], whatever the caller asks.
pub const MCP_DEFAULT_MAX_BYTES: usize = 4096;
pub const MCP_HARD_CAP_BYTES: usize = 8192;

pub struct Selection {
    pub grep: Option<Regex>,
    pub head: Option<usize>,
    pub tail: Option<usize>,
    /// `None` = unbounded (CLI default; the MCP facade always sets a cap).
    pub max_bytes: Option<usize>,
}

pub struct Excerpt {
    pub text: String,
    pub truncated: bool,
    /// Size of the whole source, before selection — so a reader always
    /// knows how much they are NOT seeing.
    pub total_bytes: usize,
}

/// Largest index `<= index` that lands on a char boundary of `s`.
/// (`str::floor_char_boundary` is still unstable; a char is at most 4 bytes,
/// so this loop takes at most 3 steps.)
fn floor_char_boundary(s: &str, index: usize) -> usize {
    if index >= s.len() {
        return s.len();
    }
    let mut i = index;
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Reject absolute paths and any non-plain component (`..`, prefixes):
/// artifact retrieval must never read outside the run's artifacts dir.
pub fn artifact_rel(rel: &str) -> Result<PathBuf, String> {
    let path = Path::new(rel);
    let plain = !path.is_absolute()
        && path
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)));
    if !plain {
        return Err(format!(
            "--path `{rel}` must be a plain relative path inside artifacts/"
        ));
    }
    Ok(path.to_path_buf())
}

/// Resolve stream+path to the on-disk file, enforcing the pairing rules
/// (`artifact` needs a path; the log streams refuse one).
pub fn resolve_stream_path(
    run_dir: &Path,
    stream: StreamKind,
    path: Option<&str>,
) -> Result<PathBuf, String> {
    match stream {
        StreamKind::Artifact => {
            let rel = path.ok_or("--stream artifact needs --path <REL>")?;
            Ok(run_dir.join("artifacts").join(artifact_rel(rel)?))
        }
        stream => {
            if path.is_some() {
                return Err("--path only applies to --stream artifact".to_string());
            }
            Ok(run_dir.join(match stream {
                StreamKind::Stdout => "stdout.log",
                StreamKind::Stderr => "stderr.log",
                StreamKind::Artifact => unreachable!(),
            }))
        }
    }
}

/// The one bounded-retrieval path both the CLI and the MCP facade run on:
/// a typed unknown-run error first (it beats ENOENT noise), then
/// resolution, and a streaming lossy read. Large logs are never loaded as
/// one allocation; non-tail reads stop as soon as their selection and byte
/// cap are decided.
pub fn read_excerpt(
    store: &Store,
    run_id: &str,
    stream: StreamKind,
    path: Option<&str>,
    selection: &Selection,
) -> Result<Excerpt, String> {
    store.read_record(run_id).map_err(|e| e.to_string())?;
    let file = resolve_stream_path(&store.run_dir(run_id), stream, path)?;
    let input =
        std::fs::File::open(&file).map_err(|e| format!("cannot read `{}`: {e}", file.display()))?;
    let total_bytes = input
        .metadata()
        .map_err(|e| format!("cannot inspect `{}`: {e}", file.display()))?
        .len()
        .try_into()
        .unwrap_or(usize::MAX);
    stream_excerpt(BufReader::new(input), total_bytes, selection)
        .map_err(|e| format!("cannot read `{}`: {e}", file.display()))
}

fn decoded_line(bytes: &[u8]) -> String {
    let mut line = String::from_utf8_lossy(bytes).into_owned();
    if line.ends_with('\n') {
        line.pop();
        if line.ends_with('\r') {
            line.pop();
        }
    }
    line
}

fn append_line_bounded(text: &mut String, line: &str, cap: Option<usize>) -> bool {
    let wanted = line.len().saturating_add(1);
    let Some(cap) = cap else {
        text.push_str(line);
        text.push('\n');
        return false;
    };
    let remaining = cap.saturating_sub(text.len());
    if wanted <= remaining {
        text.push_str(line);
        text.push('\n');
        return false;
    }
    if remaining > 0 {
        let take = floor_char_boundary(line, remaining.min(line.len()));
        text.push_str(&line[..take]);
        if take == line.len() && text.len() < cap {
            text.push('\n');
        }
    }
    true
}

fn stream_excerpt(
    mut input: impl BufRead,
    total_bytes: usize,
    selection: &Selection,
) -> std::io::Result<Excerpt> {
    if let Some(tail) = selection.tail {
        let mut lines = VecDeque::with_capacity(tail.min(1024));
        let mut bytes = Vec::new();
        loop {
            bytes.clear();
            if input.read_until(b'\n', &mut bytes)? == 0 {
                break;
            }
            let mut line = decoded_line(&bytes);
            if selection
                .grep
                .as_ref()
                .is_some_and(|regex| !regex.is_match(&line))
            {
                continue;
            }
            let original_len = line.len();
            if let Some(cap) = selection.max_bytes
                && line.len() > cap
            {
                line.truncate(floor_char_boundary(&line, cap));
            }
            if tail > 0 {
                lines.push_back((line, original_len));
                if lines.len() > tail {
                    lines.pop_front();
                }
            }
        }
        let selected_bytes = lines
            .iter()
            .map(|(_, original_len)| original_len.saturating_add(1))
            .sum::<usize>();
        let mut text = String::new();
        for (line, _) in lines {
            if append_line_bounded(&mut text, &line, selection.max_bytes) {
                break;
            }
        }
        return Ok(Excerpt {
            text,
            truncated: selection.max_bytes.is_some_and(|cap| selected_bytes > cap),
            total_bytes,
        });
    }

    let mut text = String::new();
    let mut selected = 0usize;
    let mut truncated = false;
    let mut bytes = Vec::new();
    loop {
        bytes.clear();
        if input.read_until(b'\n', &mut bytes)? == 0 {
            break;
        }
        let line = decoded_line(&bytes);
        if selection
            .grep
            .as_ref()
            .is_some_and(|regex| !regex.is_match(&line))
        {
            continue;
        }
        if selection.head.is_some_and(|head| selected >= head) {
            break;
        }
        selected += 1;
        if append_line_bounded(&mut text, &line, selection.max_bytes) {
            truncated = true;
            break;
        }
    }
    Ok(Excerpt {
        text,
        truncated,
        total_bytes,
    })
}

/// Select lines (grep, then head|tail), then enforce the byte cap.
pub fn excerpt(source: &str, selection: &Selection) -> Excerpt {
    let total_bytes = source.len();
    let lines: Vec<&str> = match &selection.grep {
        Some(re) => source.lines().filter(|l| re.is_match(l)).collect(),
        None => source.lines().collect(),
    };
    let selected: &[&str] = if let Some(n) = selection.head {
        &lines[..n.min(lines.len())]
    } else if let Some(n) = selection.tail {
        &lines[lines.len() - n.min(lines.len())..]
    } else {
        &lines
    };
    let mut text = selected.join("\n");
    if !text.is_empty() {
        text.push('\n');
    }
    let mut truncated = false;
    if let Some(cap) = selection.max_bytes
        && text.len() > cap
    {
        text.truncate(floor_char_boundary(&text, cap));
        truncated = true;
    }
    Excerpt {
        text,
        truncated,
        total_bytes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(max_bytes: Option<usize>) -> Selection {
        Selection {
            grep: None,
            head: None,
            tail: None,
            max_bytes,
        }
    }

    /// Honesty test 7: the cap holds for EVERY value, the output stays valid
    /// UTF-8 (mid-char truncation backs off), and the true total is always
    /// reported.
    #[test]
    fn truncation_never_exceeds_max_bytes() {
        let source = "héllo 🦀 wörld\nsécond 🧪 line\n";
        for cap in 0..source.len() + 4 {
            // NB: `String::truncate` panics on a non-boundary index, so the
            // loop surviving every cap value IS the mid-UTF-8 proof.
            let ex = excerpt(source, &plain(Some(cap)));
            assert!(ex.text.len() <= cap, "cap {cap}: got {}", ex.text.len());
            assert_eq!(ex.total_bytes, source.len());
            assert_eq!(ex.truncated, ex.text.len() < source.len());
        }
    }

    #[test]
    fn grep_then_tail_compose() {
        let source = "keep 1\ndrop\nkeep 2\nkeep 3\n";
        let ex = excerpt(
            source,
            &Selection {
                grep: Some(Regex::new("^keep").unwrap()),
                head: None,
                tail: Some(2),
                max_bytes: None,
            },
        );
        assert_eq!(ex.text, "keep 2\nkeep 3\n");
        assert!(!ex.truncated);
        assert_eq!(ex.total_bytes, source.len());
    }

    #[test]
    fn head_takes_the_first_lines() {
        let ex = excerpt(
            "a\nb\nc\n",
            &Selection {
                grep: None,
                head: Some(2),
                tail: None,
                max_bytes: None,
            },
        );
        assert_eq!(ex.text, "a\nb\n");
    }

    /// The guard is component-kind based, not `is_absolute()`-based — the
    /// `a/../..` case discriminates against the weaker check.
    #[test]
    fn artifact_rel_refuses_every_escape() {
        for bad in ["../x", "/abs", "a/../..", "..", "./x"] {
            assert!(artifact_rel(bad).is_err(), "{bad} should be refused");
        }
        #[cfg(windows)]
        for bad in ["C:\\x", "\\x", "C:x"] {
            assert!(artifact_rel(bad).is_err(), "{bad} should be refused");
        }
        for good in ["a.txt", "a/b.txt", "logs/x/y.log"] {
            assert!(artifact_rel(good).is_ok(), "{good} should be accepted");
        }
    }

    #[test]
    fn empty_selection_is_empty_not_a_newline() {
        let ex = excerpt(
            "a\nb\n",
            &Selection {
                grep: Some(Regex::new("nomatch").unwrap()),
                head: None,
                tail: None,
                max_bytes: None,
            },
        );
        assert_eq!(ex.text, "");
    }
}
