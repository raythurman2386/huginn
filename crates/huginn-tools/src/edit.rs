//! Tolerant `search_replace` wrapper over [`Sandbox::search_replace`].
//!
//! Attempts an exact match first. When exact match reports `old_string not
//! found` on a single-occurrence edit, falls back to a whitespace/indentation-
//! normalized line match *only* if it resolves uniquely and unambiguously,
//! preserving the file's original indentation and line endings.

use anyhow::Result;

use super::sandbox::Sandbox;

/// Search-and-replace with a unique whitespace/indentation-normalized fallback.
pub fn search_replace(
    sandbox: &Sandbox,
    path: &str,
    old_string: &str,
    new_string: &str,
    replace_all: bool,
) -> Result<String> {
    let exact = sandbox.search_replace(path, old_string, new_string, replace_all)?;
    if replace_all || old_string.is_empty() {
        return Ok(exact);
    }
    let not_found = format!("Error: old_string not found in {}", path);
    if exact != not_found {
        return Ok(exact);
    }

    let resolved = sandbox.safe_resolve(path)?;
    if !resolved.is_file() {
        return Ok(exact);
    }
    let content = std::fs::read_to_string(&resolved)?;

    match find_tolerant_match(&content, old_string) {
        TolerantMatch::Unique { start, end } => {
            let matched = &content[start..end];
            if content.matches(matched).count() != 1 {
                return Ok(format!(
                    "Error: old_string not found exactly in {path}, and whitespace-normalized fallback is ambiguous. Provide more context."
                ));
            }
            let adjusted = adapt_replacement(matched, old_string, new_string);
            sandbox.search_replace(path, matched, &adjusted, false)
        }
        TolerantMatch::Ambiguous(count) => Ok(format!(
            "Error: old_string not found exactly in {path}, and whitespace-normalized fallback matched {count} locations (ambiguous). Provide more context."
        )),
        TolerantMatch::None => Ok(exact),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum TolerantMatch {
    Unique { start: usize, end: usize },
    Ambiguous(usize),
    None,
}

struct LineSpan<'a> {
    start: usize,
    end_no_nl: usize,
    end_with_nl: usize,
    text: &'a str,
}

fn collect_line_spans(content: &str) -> Vec<LineSpan<'_>> {
    let mut spans = Vec::new();
    let bytes = content.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            let end_no_nl = if i > start && bytes[i - 1] == b'\r' {
                i - 1
            } else {
                i
            };
            let end_with_nl = i + 1;
            spans.push(LineSpan {
                start,
                end_no_nl,
                end_with_nl,
                text: &content[start..end_no_nl],
            });
            start = end_with_nl;
        }
        i += 1;
    }
    if start < bytes.len() {
        spans.push(LineSpan {
            start,
            end_no_nl: bytes.len(),
            end_with_nl: bytes.len(),
            text: &content[start..],
        });
    }
    spans
}

fn find_tolerant_match(content: &str, old: &str) -> TolerantMatch {
    if old.trim().is_empty() {
        return TolerantMatch::None;
    }
    let old_lines: Vec<&str> = old.lines().collect();
    if old_lines.is_empty() {
        return TolerantMatch::None;
    }
    let spans = collect_line_spans(content);
    if spans.len() < old_lines.len() {
        return TolerantMatch::None;
    }
    let include_trailing_nl = old.ends_with('\n');

    // Tier 1: line-trimmed comparison (handles indentation, tabs/spaces,
    // trailing whitespace, and CRLF/LF differences).
    let tier1 = scan_windows(
        &spans,
        &old_lines,
        include_trailing_nl,
        |file_line, old_line| file_line.trim() == old_line.trim(),
    );
    if tier1 != TolerantMatch::None {
        return tier1;
    }

    // Tier 2: collapsed internal whitespace comparison.
    let normalized_old: Vec<String> = old_lines.iter().map(|l| collapse_ws(l)).collect();
    scan_windows(
        &spans,
        &normalized_old,
        include_trailing_nl,
        |file_line, old_norm| collapse_ws(file_line) == *old_norm,
    )
}

fn scan_windows<T, F>(
    spans: &[LineSpan<'_>],
    needle: &[T],
    include_trailing_nl: bool,
    eq: F,
) -> TolerantMatch
where
    F: Fn(&str, &T) -> bool,
{
    let win = needle.len();
    let mut first: Option<(usize, usize)> = None;
    let mut count = 0usize;

    for start_idx in 0..=spans.len() - win {
        let mut matched = true;
        for j in 0..win {
            if !eq(spans[start_idx + j].text, &needle[j]) {
                matched = false;
                break;
            }
        }
        if matched {
            count += 1;
            if first.is_none() {
                let start = spans[start_idx].start;
                let last = &spans[start_idx + win - 1];
                let end = if include_trailing_nl {
                    last.end_with_nl
                } else {
                    last.end_no_nl
                };
                first = Some((start, end));
            }
        }
    }

    match (count, first) {
        (0, _) => TolerantMatch::None,
        (1, Some((start, end))) => TolerantMatch::Unique { start, end },
        (n, _) => TolerantMatch::Ambiguous(n),
    }
}

fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for (idx, part) in s.split_whitespace().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        out.push_str(part);
    }
    out
}

fn leading_ws(line: &str) -> &str {
    let trimmed = line.trim_start();
    &line[..line.len() - trimmed.len()]
}

fn first_nonempty_indent(s: &str) -> &str {
    s.lines()
        .find(|l| !l.trim().is_empty())
        .map(leading_ws)
        .unwrap_or("")
}

/// Re-indent `new_string` to match the file's original indentation when `old_string`
/// had a different leading indentation, and preserve CRLF line endings if present.
fn adapt_replacement(matched_in_file: &str, old_string: &str, new_string: &str) -> String {
    let file_indent = first_nonempty_indent(matched_in_file);
    let old_indent = first_nonempty_indent(old_string);
    let use_crlf = matched_in_file.contains("\r\n");
    let nl = if use_crlf { "\r\n" } else { "\n" };

    let trailing_nl = new_string.ends_with('\n');
    let mut out = String::with_capacity(new_string.len() + 32);

    for (idx, raw_line) in new_string.lines().enumerate() {
        if idx > 0 {
            out.push_str(nl);
        }
        if raw_line.trim().is_empty() {
            continue;
        }
        if file_indent != old_indent {
            if let Some(rest) = raw_line.strip_prefix(old_indent) {
                out.push_str(file_indent);
                out.push_str(rest);
            } else {
                out.push_str(raw_line);
            }
        } else {
            out.push_str(raw_line);
        }
    }

    if trailing_nl {
        out.push_str(nl);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sb_with_file(name: &str, content: &str) -> (tempfile::TempDir, Sandbox) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(name), content).unwrap();
        let sb = Sandbox::new(dir.path().canonicalize().unwrap());
        (dir, sb)
    }

    #[test]
    fn exact_match_still_works_unchanged() {
        let (dir, sb) = sb_with_file("a.rs", "fn main() {\n    let x = 1;\n}\n");
        let out = search_replace(&sb, "a.rs", "let x = 1;", "let x = 2;", false).unwrap();
        assert!(out.starts_with("Edited"), "{out}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.rs")).unwrap(),
            "fn main() {\n    let x = 2;\n}\n"
        );
    }

    #[test]
    fn tolerant_fallback_matches_different_indentation_and_preserves_original() {
        let src = "fn main() {\n    if true {\n        let x = 1;\n        let y = 2;\n    }\n}\n";
        let (dir, sb) = sb_with_file("a.rs", src);
        let old = "  if true {\n      let x = 1;\n      let y = 2;\n  }";
        let new = "  if true {\n      let x = 10;\n      let y = 20;\n  }";
        let out = search_replace(&sb, "a.rs", old, new, false).unwrap();
        assert!(out.starts_with("Edited"), "{out}");
        let expected =
            "fn main() {\n    if true {\n        let x = 10;\n        let y = 20;\n    }\n}\n";
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.rs")).unwrap(),
            expected
        );
    }

    #[test]
    fn tolerant_fallback_matches_tabs_vs_spaces() {
        let src = "fn f() {\n\tlet a = 1;\n\tlet b = 2;\n}\n";
        let (dir, sb) = sb_with_file("a.rs", src);
        let old = "    let a = 1;\n    let b = 2;";
        let new = "    let a = 3;\n    let b = 4;";
        let out = search_replace(&sb, "a.rs", old, new, false).unwrap();
        assert!(out.starts_with("Edited"), "{out}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.rs")).unwrap(),
            "fn f() {\n\tlet a = 3;\n\tlet b = 4;\n}\n"
        );
    }

    #[test]
    fn tolerant_fallback_matches_internal_whitespace_differences() {
        let src = "fn f() {\n    let   x  =  1;\n}\n";
        let (dir, sb) = sb_with_file("a.rs", src);
        let out = search_replace(&sb, "a.rs", "let x = 1;", "let x = 2;", false).unwrap();
        assert!(out.starts_with("Edited"), "{out}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.rs")).unwrap(),
            "fn f() {\n    let x = 2;\n}\n"
        );
    }

    #[test]
    fn tolerant_fallback_fails_cleanly_on_ambiguity() {
        let src = "fn a() {\n    let x = 1;\n}\nfn b() {\n        let x = 1;\n}\n";
        let (dir, sb) = sb_with_file("a.rs", src);
        let out = search_replace(&sb, "a.rs", "\tlet x = 1;", "\tlet x = 2;", false).unwrap();
        assert!(out.contains("ambiguous"), "expected ambiguity error: {out}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.rs")).unwrap(),
            src
        );
    }

    #[test]
    fn tolerant_fallback_ignores_whitespace_only_old_string() {
        let src = "line1\n\nline2\n";
        let (dir, sb) = sb_with_file("a.rs", src);
        let out = search_replace(&sb, "a.rs", "   \t  ", "x", false).unwrap();
        assert!(out.contains("not found"), "{out}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.rs")).unwrap(),
            src
        );
    }

    #[test]
    fn tolerant_fallback_preserves_crlf() {
        let src = "fn f() {\r\n    let x = 1;\r\n}\r\n";
        let (dir, sb) = sb_with_file("a.rs", src);
        let out = search_replace(&sb, "a.rs", "  let x = 1;\n", "  let x = 2;\n", false).unwrap();
        assert!(out.starts_with("Edited"), "{out}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.rs")).unwrap(),
            "fn f() {\r\n    let x = 2;\r\n}\r\n"
        );
    }
}
