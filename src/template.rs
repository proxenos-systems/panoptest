// SPDX-License-Identifier: MIT OR Apache-2.0
//! `{param}` templating over argv elements. Substitution happens only within
//! a single element — no shell, no word-splitting, ever. This module is the
//! entire injection surface of a suite command: none.

use std::collections::BTreeMap;

use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum TemplateError {
    #[error("unmatched `{{` in `{0}` (use `{{{{` for a literal brace)")]
    UnmatchedOpen(String),
    #[error("unmatched `}}` in `{0}` (use `}}}}` for a literal brace)")]
    UnmatchedClose(String),
    #[error("empty `{{}}` placeholder in `{0}`")]
    EmptyPlaceholder(String),
    #[error("param `{0}` is used in cmd but not declared in `params`")]
    Undeclared(String),
    #[error("param `{0}` was not provided (pass --param {0}=VALUE)")]
    Missing(String),
}

/// Scan one argv element, feeding each placeholder name through `replace`
/// and building the rendered element.
fn scan(
    element: &str,
    replace: &mut dyn FnMut(&str) -> Result<String, TemplateError>,
) -> Result<String, TemplateError> {
    let mut out = String::with_capacity(element.len());
    let mut chars = element.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' => {
                if chars.peek() == Some(&'{') {
                    chars.next();
                    out.push('{');
                    continue;
                }
                let mut name = String::new();
                loop {
                    match chars.next() {
                        Some('}') => break,
                        // A nested `{` means the opening brace was never
                        // closed as a placeholder.
                        Some('{') | None => {
                            return Err(TemplateError::UnmatchedOpen(element.to_string()));
                        }
                        Some(c) => name.push(c),
                    }
                }
                if name.is_empty() {
                    return Err(TemplateError::EmptyPlaceholder(element.to_string()));
                }
                out.push_str(&replace(&name)?);
            }
            '}' => {
                if chars.peek() == Some(&'}') {
                    chars.next();
                    out.push('}');
                } else {
                    return Err(TemplateError::UnmatchedClose(element.to_string()));
                }
            }
            c => out.push(c),
        }
    }
    Ok(out)
}

/// The placeholder names used by one argv element, in order of appearance.
/// Config validation uses this to enforce "every `{param}` used in cmd is
/// declared, and every declared param is used".
pub fn placeholders(element: &str) -> Result<Vec<String>, TemplateError> {
    let mut names = Vec::new();
    scan(element, &mut |name| {
        names.push(name.to_string());
        Ok(String::new())
    })?;
    Ok(names)
}

/// Render a full argv with the given param values. A param value substitutes
/// within its element only: a value with spaces stays one argv element.
pub fn render_argv(
    cmd: &[String],
    declared: &[String],
    given: &BTreeMap<String, String>,
) -> Result<Vec<String>, TemplateError> {
    cmd.iter()
        .map(|element| {
            scan(element, &mut |name| {
                if !declared.iter().any(|d| d == name) {
                    return Err(TemplateError::Undeclared(name.to_string()));
                }
                given
                    .get(name)
                    .cloned()
                    .ok_or_else(|| TemplateError::Missing(name.to_string()))
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn given(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    // Honesty test 9: the templating battery.

    #[test]
    fn substitutes_within_a_single_element() {
        let argv = render_argv(
            &strings(&["cargo", "mutants", "-p", "{package}"]),
            &strings(&["package"]),
            &given(&[("package", "scanner")]),
        )
        .unwrap();
        assert_eq!(argv, strings(&["cargo", "mutants", "-p", "scanner"]));
    }

    #[test]
    fn value_with_spaces_stays_one_argv_element() {
        let argv = render_argv(
            &strings(&["grep", "{pattern}", "file"]),
            &strings(&["pattern"]),
            &given(&[("pattern", "two words; $(rm -rf /)")]),
        )
        .unwrap();
        // No word-splitting, no shell: the value lands verbatim as one element.
        assert_eq!(argv.len(), 3);
        assert_eq!(argv[1], "two words; $(rm -rf /)");
    }

    #[test]
    fn undeclared_param_is_an_error() {
        let err = render_argv(
            &strings(&["echo", "{oops}"]),
            &strings(&["package"]),
            &given(&[("oops", "x")]),
        )
        .unwrap_err();
        assert_eq!(err, TemplateError::Undeclared("oops".to_string()));
    }

    #[test]
    fn missing_param_value_is_an_error() {
        let err = render_argv(
            &strings(&["echo", "{package}"]),
            &strings(&["package"]),
            &given(&[]),
        )
        .unwrap_err();
        assert_eq!(err, TemplateError::Missing("package".to_string()));
    }

    #[test]
    fn double_braces_escape_literals() {
        let argv = render_argv(
            &strings(&["awk", "{{print $1}}"]),
            &strings(&[]),
            &given(&[]),
        )
        .unwrap();
        assert_eq!(argv[1], "{print $1}");
    }

    #[test]
    fn unmatched_braces_are_errors() {
        assert!(matches!(
            placeholders("oops{"),
            Err(TemplateError::UnmatchedOpen(_))
        ));
        assert!(matches!(
            placeholders("{a{b}"),
            Err(TemplateError::UnmatchedOpen(_))
        ));
        assert!(matches!(
            placeholders("oops}"),
            Err(TemplateError::UnmatchedClose(_))
        ));
        assert!(matches!(
            placeholders("{}"),
            Err(TemplateError::EmptyPlaceholder(_))
        ));
    }

    #[test]
    fn placeholders_are_collected_in_order() {
        assert_eq!(
            placeholders("{a}-{b}-{a}").unwrap(),
            strings(&["a", "b", "a"])
        );
        assert_eq!(placeholders("plain {{x}}").unwrap(), Vec::<String>::new());
    }
}
