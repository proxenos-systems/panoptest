// SPDX-License-Identifier: MIT OR Apache-2.0
//! Bounded retrieval from a stored run: grep/head/tail line selection, then
//! a byte cap truncated on a char boundary. The cap is a hard promise: the
//! emitted excerpt NEVER exceeds `max_bytes`, even mid-UTF-8 (honesty test
//! 7). M3's `get_output` runs on exactly this implementation with its own
//! default and hard cap.

use regex::Regex;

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
