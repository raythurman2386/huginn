//! Mouse selection (copy-on-highlight) over the scrollback.
//!
//! Pure functions operating on pre-wrapped display lines using terminal
//! display-column coordinates (accounting for wide CJK/emoji characters and
//! combining marks via `unicode-width` + `unicode-segmentation`).

use crossterm::Command as CrosstermCommand;
use ratatui::text::{Line, Span};
use std::fmt;
use std::io::IsTerminal;
use std::process::Command;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::Theme;

/// A row/column anchor in the *display-line* coordinate space (display rows
/// into the visible window, display columns in terminal cells).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayPos {
    pub row: usize,
    pub col: usize,
}

/// An active or completed mouse-drag selection over the scrollback. Both
/// endpoints are display-line coordinates; `start` is the anchor where the
/// press began and `end` is the current/dragged position. Order is normalised
/// when extracting text so the user can drag upwards.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    pub start: DisplayPos,
    pub end: DisplayPos,
}

impl Selection {
    pub fn new(start: DisplayPos, end: DisplayPos) -> Self {
        Self { start, end }
    }

    /// Update the moving endpoint on drag.
    pub fn extend(&mut self, end: DisplayPos) {
        self.end = end;
    }

    /// Order the two endpoints so `lo` ≤ `hi` (row-major).
    pub fn ordered(&self) -> (DisplayPos, DisplayPos) {
        let (lo, hi) = if self.start.row < self.end.row
            || (self.start.row == self.end.row && self.start.col <= self.end.col)
        {
            (self.start, self.end)
        } else {
            (self.end, self.start)
        };
        (lo, hi)
    }
}

fn grapheme_in_range(col: usize, gw: usize, start: usize, end: usize) -> bool {
    if start >= end {
        return false;
    }
    if gw == 0 {
        col >= start && col < end
    } else {
        col + gw > start && col < end
    }
}

/// Reconstruct the selected text from the pre-wrapped display lines.
///
/// `lines` is the output of `prewrap_lines` — one `Line` per visible row. The
/// selection is in display-column coordinates and clamped to available rows.
/// Multi-row selections join rows with `\n`.
pub fn selection_text(lines: &[Line<'static>], sel: Selection) -> String {
    if lines.is_empty() {
        return String::new();
    }
    let (lo, hi) = sel.ordered();
    if lo.row >= lines.len() {
        return String::new();
    }
    let last_row = lines.len().saturating_sub(1);
    let hi_row = hi.row.min(last_row);

    let mut out = String::new();
    for (r, row_line) in lines.iter().enumerate().take(hi_row + 1).skip(lo.row) {
        let row_text: String = row_line.spans.iter().map(|s| s.content.as_ref()).collect();
        let (start, end) = if r == lo.row && r == hi_row {
            (lo.col, hi.col)
        } else if r == lo.row {
            (lo.col, usize::MAX)
        } else if r == hi_row {
            (0, hi.col)
        } else {
            (0, usize::MAX)
        };
        if start == 0 && end == usize::MAX {
            out.push_str(&row_text);
        } else if start < end {
            let mut col = 0usize;
            for g in row_text.graphemes(true) {
                let gw = g.width();
                if grapheme_in_range(col, gw, start, end) {
                    out.push_str(g);
                }
                col += gw;
                if col >= end {
                    break;
                }
            }
        }
        if r < hi_row {
            out.push('\n');
        }
    }
    out
}

/// Apply a `SELECT_BG` highlight to the lines within the selection range.
///
/// Each display line is split into up to three spans: before the selection,
/// the selected segment (with `SELECT_BG`), and after. Uses display-column
/// widths so wide characters never drift out of alignment with mouse hits.
pub fn apply_selection_highlight(
    lines: Vec<Line<'static>>,
    sel: Option<Selection>,
    theme: Theme,
) -> Vec<Line<'static>> {
    let Some(sel) = sel else {
        return lines;
    };
    let (lo, hi) = sel.ordered();
    lines
        .into_iter()
        .enumerate()
        .map(|(row, line)| {
            if row < lo.row || row > hi.row {
                return line;
            }
            let (start, end) = if row == lo.row && row == hi.row {
                (lo.col, hi.col)
            } else if row == lo.row {
                (lo.col, usize::MAX)
            } else if row == hi.row {
                (0, hi.col)
            } else {
                (0, usize::MAX)
            };
            if start >= end {
                return line;
            }

            let mut out: Vec<Span<'static>> = Vec::new();
            let mut col = 0usize;
            for span in line.spans {
                let text = span.content.as_ref();
                let span_w = text.width();
                let span_end = col + span_w;
                if span_end <= start || col >= end {
                    out.push(span);
                    col = span_end;
                    continue;
                }
                let mut before = String::new();
                let mut mid = String::new();
                let mut after = String::new();
                for g in text.graphemes(true) {
                    let gw = g.width();
                    if grapheme_in_range(col, gw, start, end) {
                        mid.push_str(g);
                    } else if mid.is_empty() && col < end {
                        before.push_str(g);
                    } else {
                        after.push_str(g);
                    }
                    col += gw;
                }
                if mid.is_empty() {
                    out.push(span);
                } else {
                    if !before.is_empty() {
                        out.push(Span::styled(before, span.style));
                    }
                    out.push(Span::styled(mid, span.style.bg(theme.select_bg)));
                    if !after.is_empty() {
                        out.push(Span::styled(after, span.style));
                    }
                }
            }
            Line::from(out)
        })
        .collect()
}

/// Select the word under a display-line position. A "word" is a maximal run of
/// non-whitespace graphemes. Returns `None` if the position is outside the
/// lines or on whitespace.
pub fn word_bounds(lines: &[Line<'static>], pos: DisplayPos) -> Option<Selection> {
    let row_text: String = lines
        .get(pos.row)?
        .spans
        .iter()
        .map(|s| s.content.as_ref())
        .collect();
    let mut items: Vec<(usize, usize, bool)> = Vec::new();
    let mut col = 0usize;
    for g in row_text.graphemes(true) {
        let gw = g.width();
        let is_ws = g.chars().all(char::is_whitespace);
        items.push((col, col + gw, is_ws));
        col += gw;
    }
    if items.is_empty() {
        return None;
    }
    let idx = items
        .iter()
        .position(|&(s, e, _)| pos.col >= s && pos.col < e.max(s + 1))
        .unwrap_or(items.len() - 1);
    if items[idx].2 {
        return None;
    }
    let mut start_i = idx;
    while start_i > 0 && !items[start_i - 1].2 {
        start_i -= 1;
    }
    let mut end_i = idx + 1;
    while end_i < items.len() && !items[end_i].2 {
        end_i += 1;
    }
    Some(Selection::new(
        DisplayPos {
            row: pos.row,
            col: items[start_i].0,
        },
        DisplayPos {
            row: pos.row,
            col: items[end_i - 1].1,
        },
    ))
}

struct Osc52Copy<'a>(&'a str);

impl CrosstermCommand for Osc52Copy<'_> {
    fn write_ansi(&self, f: &mut impl fmt::Write) -> fmt::Result {
        f.write_str("\x1b]52;c;")?;
        write_base64(self.0.as_bytes(), f)?;
        f.write_str("\x07")
    }
}

fn write_base64(bytes: &[u8], f: &mut impl fmt::Write) -> fmt::Result {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        let n = ((b0 as u32) << 16) | ((b1 as u32) << 8) | (b2 as u32);
        let c0 = TABLE[((n >> 18) & 0x3f) as usize] as char;
        let c1 = TABLE[((n >> 12) & 0x3f) as usize] as char;
        let c2 = if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3f) as usize] as char
        } else {
            '='
        };
        let c3 = if chunk.len() > 2 {
            TABLE[(n & 0x3f) as usize] as char
        } else {
            '='
        };
        f.write_char(c0)?;
        f.write_char(c1)?;
        f.write_char(c2)?;
        f.write_char(c3)?;
    }
    Ok(())
}

/// Best-effort clipboard write: tries platform CLI tools (`pbcopy`, `wl-copy`,
/// `xclip`, `xsel`) and falls back to OSC 52 on a TTY so copy works over SSH
/// and headless sessions.
pub fn copy_to_clipboard(text: &str) -> Option<usize> {
    if text.is_empty() {
        return Some(0);
    }
    let n = text.chars().count();
    let candidates: &[(&str, &[&str])] = if cfg!(target_os = "macos") {
        &[("pbcopy", &[])]
    } else {
        &[
            ("wl-copy", &[]),
            ("xclip", &["-selection", "clipboard"]),
            ("xsel", &["--clipboard", "--input"]),
        ]
    };
    for (bin, args) in candidates {
        let mut cmd = Command::new(bin);
        cmd.args(*args);
        cmd.stdin(std::process::Stdio::piped());
        if let Ok(mut child) = cmd.spawn() {
            if let Some(stdin) = child.stdin.as_mut() {
                use std::io::Write;
                let _ = stdin.write_all(text.as_bytes());
            }
            if child.wait().map(|s| s.success()).unwrap_or(false) {
                return Some(n);
            }
        }
    }
    if std::io::stdout().is_terminal() {
        let mut out = std::io::stdout();
        if crossterm::execute!(out, Osc52Copy(text)).is_ok() {
            return Some(n);
        }
    }
    None
}
