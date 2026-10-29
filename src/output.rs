// SPDX-License-Identifier: MIT OR Apache-2.0
//! Bounded retrieval from a stored run: grep/head/tail line selection, then
//! a byte cap truncated on a char boundary. The cap is a hard promise: the
//! emitted excerpt NEVER exceeds `max_bytes`, even mid-UTF-8 (honesty test
//! 7). The MCP facade's `get_output` runs on exactly this implementation
//! ([`read_excerpt`]) with its own default and hard cap.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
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
    /// Byte position in the source stream to start reading from (`0` = the
    /// start). Forward reads only: a tail read ignores it, and the MCP
    /// facade refuses the combination.
    pub offset: u64,
}

pub struct Excerpt {
    pub text: String,
    pub truncated: bool,
    /// Size of the whole source, before selection — so a reader always
    /// knows how much they are NOT seeing.
    pub total_bytes: usize,
    /// Where a forward read stopped short of the source's end — at the byte
    /// cap or the `head` limit — as a byte position in the source: pass it
    /// back as `offset` to read on. `None` once the read reached the end
    /// (and always for a tail read). Without `grep`, successive pages
    /// concatenate to exactly the stream, a line cut by the cap resuming
    /// mid-line. With `grep`, pages hold whole matching lines; a single
    /// matching line longer than the cap is cut and its rest skipped.
    pub next_offset: Option<u64>,
}

/// Largest index `<= index` that lands on a char boundary of `s`.
/// (`str::floor_char_boundary` is not stable at the 1.88 MSRV. A search,
/// not a decrementing loop: nothing here can spin.)
fn floor_char_boundary(s: &str, index: usize) -> usize {
    if index >= s.len() {
        return s.len();
    }
    (0..=index)
        .rev()
        .find(|&i| s.is_char_boundary(i))
        .unwrap_or(0)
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
    let mut input =
        std::fs::File::open(&file).map_err(|e| format!("cannot read `{}`: {e}", file.display()))?;
    let total_bytes = input
        .metadata()
        .map_err(|e| format!("cannot inspect `{}`: {e}", file.display()))?
        .len()
        .try_into()
        .unwrap_or(usize::MAX);
    if selection.tail.is_none() && selection.offset > 0 {
        // Past the end is not an error: it reads as nothing left.
        input
            .seek(SeekFrom::Start(selection.offset))
            .map_err(|e| format!("cannot read `{}`: {e}", file.display()))?;
    }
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

/// Append `line` and its newline within `cap`. `None` when all of it fit;
/// otherwise `Some(take)`, the bytes of `line` that did (the newline never
/// did).
fn append_line_bounded(text: &mut String, line: &str, cap: Option<usize>) -> Option<usize> {
    let wanted = line.len().saturating_add(1);
    let Some(cap) = cap else {
        text.push_str(line);
        text.push('\n');
        return None;
    };
    let remaining = cap.saturating_sub(text.len());
    if wanted <= remaining {
        text.push_str(line);
        text.push('\n');
        return None;
    }
    let take = floor_char_boundary(line, remaining.min(line.len()));
    text.push_str(&line[..take]);
    Some(take)
}

/// How many bytes of the raw `source` line spell the first `decoded` bytes
/// of its lossy decoding — the two differ only where the source is not
/// UTF-8, and a resumable offset must count the source. `decoded` lies on a
/// char boundary of the decoding, so it never splits a replacement char.
fn source_prefix_len(source: &[u8], decoded: usize) -> usize {
    let (mut source_len, mut decoded_len) = (0, 0);
    for chunk in source.utf8_chunks() {
        let valid = chunk.valid().len();
        if decoded_len + valid >= decoded {
            return source_len + (decoded - decoded_len);
        }
        decoded_len += valid;
        source_len += valid;
        if !chunk.invalid().is_empty() {
            // Lossy decoding spells each invalid sequence as one U+FFFD.
            decoded_len += char::REPLACEMENT_CHARACTER.len_utf8();
            if decoded_len > decoded {
                return source_len;
            }
            source_len += chunk.invalid().len();
        }
    }
    source_len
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
            // Bounds memory: `tail N` never holds N long lines whole. A
            // line that already fits is left as it is.
            if let Some(cap) = selection.max_bytes {
                line.truncate(floor_char_boundary(&line, cap));
            }
            lines.push_back((line, original_len));
            if lines.len() > tail {
                lines.pop_front();
            }
        }
        let selected_bytes = lines
            .iter()
            .map(|(_, original_len)| original_len.saturating_add(1))
            .sum::<usize>();
        let mut text = String::new();
        for (line, original_len) in lines {
            if append_line_bounded(&mut text, &line, selection.max_bytes).is_some() {
                break;
            }
            // A line cut above can still fit here whole: drop the newline,
            // as a forward read would, and stop (nothing more fits).
            if line.len() < original_len {
                text.pop();
                break;
            }
        }
        return Ok(Excerpt {
            text,
            truncated: selection.max_bytes.is_some_and(|cap| selected_bytes > cap),
            total_bytes,
            next_offset: None,
        });
    }

    let mut text = String::new();
    let mut selected = 0usize;
    let mut truncated = false;
    let mut next_offset = None;
    // The source position of the next unread byte.
    let mut position = selection.offset;
    let mut bytes = Vec::new();
    loop {
        bytes.clear();
        let line_start = position;
        let read = input.read_until(b'\n', &mut bytes)?;
        if read == 0 {
            break;
        }
        position += read as u64;
        let line = decoded_line(&bytes);
        if selection
            .grep
            .as_ref()
            .is_some_and(|regex| !regex.is_match(&line))
        {
            continue;
        }
        if selection.head.is_some_and(|head| selected >= head) {
            next_offset = Some(line_start);
            break;
        }
        // A grep page holds whole lines: the rest of a cut line would not
        // match the pattern on its own, so resuming inside it would drop
        // it. Only a matching line that alone exceeds the cap is cut, and
        // then its remainder is skipped (the page says `truncated`).
        if selection.grep.is_some()
            && !text.is_empty()
            && selection
                .max_bytes
                .is_some_and(|cap| text.len() + line.len() + 1 > cap)
        {
            truncated = true;
            next_offset = Some(line_start);
            break;
        }
        selected += 1;
        if let Some(take) = append_line_bounded(&mut text, &line, selection.max_bytes) {
            truncated = true;
            next_offset = Some(if selection.grep.is_some() {
                position
            } else {
                // Resume exactly where the emitted text stopped: mid-line,
                // or at the newline the cap left out.
                line_start + source_prefix_len(&bytes, take) as u64
            });
            break;
        }
    }
    Ok(Excerpt {
        text,
        truncated,
        total_bytes,
        next_offset,
    })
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
            offset: 0,
        }
    }

    /// The shipped streaming path over an in-memory `source`.
    fn read(source: &str, selection: &Selection) -> Excerpt {
        stream_excerpt(std::io::Cursor::new(source), source.len(), selection).unwrap()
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
            let tail = Selection {
                tail: Some(2),
                ..plain(Some(cap))
            };
            for ex in [read(source, &plain(Some(cap))), read(source, &tail)] {
                assert!(ex.text.len() <= cap, "cap {cap}: got {}", ex.text.len());
                assert_eq!(ex.total_bytes, source.len());
                assert_eq!(ex.truncated, ex.text.len() < source.len());
            }
        }
    }

    #[test]
    fn grep_then_tail_compose() {
        let source = "keep 1\ndrop\nkeep 2\nkeep 3\n";
        let ex = read(
            source,
            &Selection {
                grep: Some(Regex::new("^keep").unwrap()),
                head: None,
                tail: Some(2),
                max_bytes: None,
                offset: 0,
            },
        );
        assert_eq!(ex.text, "keep 2\nkeep 3\n");
        assert!(!ex.truncated);
        assert_eq!(ex.total_bytes, source.len());
        let one = read(
            source,
            &Selection {
                grep: Some(Regex::new("^keep").unwrap()),
                head: None,
                tail: Some(1),
                max_bytes: None,
                offset: 0,
            },
        );
        assert_eq!(one.text, "keep 3\n");
    }

    #[test]
    fn head_takes_the_first_lines() {
        let ex = read(
            "a\nb\nc\n",
            &Selection {
                grep: None,
                head: Some(2),
                tail: None,
                max_bytes: None,
                offset: 0,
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
        let ex = read(
            "a\nb\n",
            &Selection {
                grep: Some(Regex::new("nomatch").unwrap()),
                head: None,
                tail: None,
                max_bytes: None,
                offset: 0,
            },
        );
        assert_eq!(ex.text, "");
    }

    /// One forward page through `source`, the way `read_excerpt` reads a
    /// file: positioned at `offset`, then streamed.
    fn page(source: &[u8], grep: Option<&str>, max_bytes: usize, offset: u64) -> Excerpt {
        let mut input = std::io::Cursor::new(source);
        input.set_position(offset);
        let selection = Selection {
            grep: grep.map(|re| Regex::new(re).unwrap()),
            head: None,
            tail: None,
            max_bytes: Some(max_bytes),
            offset,
        };
        stream_excerpt(input, source.len(), &selection).unwrap()
    }

    /// Read every page; return the concatenated text.
    fn read_all(source: &[u8], grep: Option<&str>, max_bytes: usize) -> String {
        let (mut text, mut offset, mut pages) = (String::new(), 0, 0);
        loop {
            let excerpt = page(source, grep, max_bytes, offset);
            assert!(
                excerpt.text.len() <= max_bytes,
                "the cap holds on every page"
            );
            text.push_str(&excerpt.text);
            pages += 1;
            assert!(pages < 10_000, "paging made no progress");
            match excerpt.next_offset {
                Some(next) => {
                    assert!(next > offset, "next_offset must advance");
                    offset = next;
                }
                None => return text,
            }
        }
    }

    /// The point of `offset`: a stream larger than the cap can be read
    /// whole, in capped pages, with nothing skipped or repeated — a cut
    /// mid-line resumes mid-line, and a cut on a multi-byte char backs off
    /// and resumes before it. Discriminates against a reader with only
    /// head and tail, which can never reach the middle.
    #[test]
    fn capped_pages_concatenate_to_the_whole_stream() {
        let mut source = String::new();
        for index in 0..400 {
            source.push_str(&format!(
                "line {index:03} héllo 🦀 {}\n",
                "x".repeat(index % 50)
            ));
        }
        source.push_str("a final line without a newline");
        for cap in [64, 100, 4096, 8192] {
            let mut expected = source.clone();
            expected.push('\n');
            assert_eq!(
                read_all(source.as_bytes(), None, cap),
                expected,
                "cap {cap}"
            );
        }
    }

    /// Paging composes with grep: every matching line arrives exactly once.
    #[test]
    fn grep_pages_cover_every_match_once() {
        let mut source = String::new();
        for index in 0..300 {
            let tag = if index % 3 == 0 { "MISSED" } else { "caught" };
            source.push_str(&format!("{tag} src/lib.rs:{index}: replace a with b\n"));
        }
        let text = read_all(source.as_bytes(), Some("^MISSED"), 512);
        let expected: String = source
            .lines()
            .filter(|line| line.starts_with("MISSED"))
            .map(|line| format!("{line}\n"))
            .collect();
        assert_eq!(text, expected);
    }

    /// Offsets count the SOURCE bytes even where lossy decoding changes the
    /// length (an invalid byte decodes to a 3-byte U+FFFD).
    #[test]
    fn offsets_count_source_bytes_through_invalid_utf8() {
        let mut source = Vec::new();
        for _ in 0..200 {
            source.extend_from_slice(b"ok \xff\xfe bad bytes \xc3 here\n");
        }
        let expected: String = String::from_utf8_lossy(&source).into_owned();
        assert_eq!(read_all(&source, None, 37), expected);
    }

    /// A head-limited read says where the next line starts; a read that
    /// reached the end says there is no more.
    #[test]
    fn head_reports_where_it_stopped() {
        let source = b"a\nb\nc\n";
        let mut input = std::io::Cursor::new(&source[..]);
        input.set_position(0);
        let selection = Selection {
            grep: None,
            head: Some(2),
            tail: None,
            max_bytes: Some(4096),
            offset: 0,
        };
        let excerpt = stream_excerpt(input, source.len(), &selection).unwrap();
        assert_eq!(excerpt.text, "a\nb\n");
        assert_eq!(excerpt.next_offset, Some(4));
        assert_eq!(page(source, None, 4096, 4).text, "c\n");
        assert_eq!(page(source, None, 4096, 4).next_offset, None);
        assert_eq!(
            page(source, None, 4096, 99).text,
            "",
            "past the end is empty"
        );
    }

    fn tail_read(source: &[u8], grep: Option<&str>, tail: usize, cap: usize) -> Excerpt {
        let selection = Selection {
            grep: grep.map(|re| Regex::new(re).unwrap()),
            head: None,
            tail: Some(tail),
            max_bytes: Some(cap),
            offset: 0,
        };
        stream_excerpt(std::io::Cursor::new(source), source.len(), &selection).unwrap()
    }

    /// The shipped tail path: the last matching lines, within the cap,
    /// and `truncated` exactly when the selection did not fit.
    #[test]
    fn tail_keeps_the_last_matching_lines_within_the_cap() {
        let source = b"keep 1\ndrop\nkeep 2\nkeep 3\n";
        let fits = tail_read(source, Some("^keep"), 2, 14);
        assert_eq!(fits.text, "keep 2\nkeep 3\n");
        assert!(!fits.truncated);
        assert_eq!(fits.next_offset, None);
        assert_eq!(fits.total_bytes, source.len());
        let over = tail_read(source, Some("^keep"), 2, 13);
        assert_eq!(over.text, "keep 2\nkeep 3");
        assert!(over.truncated);
        assert_eq!(tail_read(source, None, 0, 64).text, "");
    }

    /// A cap inside a multi-byte char backs off the same way on both paths:
    /// a tail read of one line prints exactly what a forward read prints,
    /// never a newline after a cut line (which would pass it off as whole).
    #[test]
    fn tail_and_forward_cut_a_line_alike() {
        let source = "aaa€\n".as_bytes();
        for cap in 0..source.len() + 2 {
            assert_eq!(
                tail_read(source, None, 1, cap).text,
                page(source, None, cap, 0).text,
                "cap {cap}"
            );
        }
    }

    /// A grep page stops exactly at the cap: a selection that fits to the
    /// byte is one page; one byte less stops before the line that spills.
    #[test]
    fn grep_page_stops_exactly_at_the_cap() {
        let source = b"m1\nm2\n";
        let fits = page(source, Some("^m"), 6, 0);
        assert_eq!(fits.text, "m1\nm2\n");
        assert!(!fits.truncated);
        assert_eq!(fits.next_offset, None);
        let over = page(source, Some("^m"), 5, 0);
        assert_eq!(over.text, "m1\n");
        assert!(over.truncated);
        assert_eq!(over.next_offset, Some(3));
    }
}
