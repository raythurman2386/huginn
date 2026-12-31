//! Input-box editing, readline shortcuts, display wrapping, cursor math,
//! and prompt-history recall.

use ratatui::layout::Rect;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Maximum height (in rows, including top and bottom borders) the input box may grow to.
pub(crate) const MAX_INPUT_BOX_HEIGHT: u16 = 12;

/// Maximum number of characters the input buffer may hold.
pub(crate) const MAX_INPUT_CHARS: usize = 100_000;

/// Maximum number of entries retained in prompt history.
pub(crate) const MAX_HISTORY: usize = 100;

/// Clamp a byte index onto a valid UTF-8 char boundary within `s`.
pub(crate) fn clamp_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Insert `c` at `cursor`, first repairing a stale or mid-character index.
pub(crate) fn insert_char_at_cursor(input: &mut String, cursor: &mut usize, c: char) {
    *cursor = clamp_char_boundary(input, *cursor);
    input.insert(*cursor, c);
    *cursor += c.len_utf8();
}

/// Delete the character immediately before `cursor` (Backspace).
pub(crate) fn delete_char_before_cursor(input: &mut String, cursor: &mut usize) {
    *cursor = clamp_char_boundary(input, *cursor);
    if let Some(prev) = input[..*cursor].char_indices().next_back().map(|(i, _)| i) {
        input.remove(prev);
        *cursor = prev;
    }
}

/// Delete the character at `cursor` (Delete).
pub(crate) fn delete_char_at_cursor(input: &mut String, cursor: &mut usize) {
    *cursor = clamp_char_boundary(input, *cursor);
    if *cursor < input.len() {
        input.remove(*cursor);
    }
}

/// Move `cursor` one character left.
pub(crate) fn move_cursor_left(input: &str, cursor: &mut usize) {
    *cursor = clamp_char_boundary(input, *cursor);
    if let Some(prev) = input[..*cursor].char_indices().next_back().map(|(i, _)| i) {
        *cursor = prev;
    }
}

/// Move `cursor` one character right.
pub(crate) fn move_cursor_right(input: &str, cursor: &mut usize) {
    *cursor = clamp_char_boundary(input, *cursor);
    if let Some(c) = input[*cursor..].chars().next() {
        *cursor += c.len_utf8();
    }
}

/// Kill text from start of input to `cursor` (`Ctrl+U`).
pub(crate) fn kill_to_start(input: &mut String, cursor: &mut usize) {
    *cursor = clamp_char_boundary(input, *cursor);
    if *cursor > 0 {
        input.drain(..*cursor);
        *cursor = 0;
    }
}

/// Kill text from `cursor` to end of input (`Ctrl+K`).
pub(crate) fn kill_to_end(input: &mut String, cursor: &mut usize) {
    *cursor = clamp_char_boundary(input, *cursor);
    input.truncate(*cursor);
}

/// Kill the word immediately before `cursor` (`Ctrl+W`).
pub(crate) fn kill_word_before(input: &mut String, cursor: &mut usize) {
    *cursor = clamp_char_boundary(input, *cursor);
    if *cursor == 0 {
        return;
    }
    let before = &input[..*cursor];
    let mut start = *cursor;
    let mut iter = before.char_indices().rev().peekable();
    while let Some(&(i, c)) = iter.peek() {
        if c.is_whitespace() {
            start = i;
            iter.next();
        } else {
            break;
        }
    }
    while let Some(&(i, c)) = iter.peek() {
        if !c.is_whitespace() {
            start = i;
            iter.next();
        } else {
            break;
        }
    }
    input.drain(start..*cursor);
    *cursor = start;
}

/// Word-wrap `s` to `width` display cells (`trim: false`).
pub(crate) fn wrap_display_lines(s: &str, width: usize) -> Vec<String> {
    let w = width.max(1);
    let mut out = Vec::new();
    for para in s.split('\n') {
        if para.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut line = String::new();
        let mut line_w = 0usize;
        for token in wrap_tokens(para) {
            append_wrapped_token(&mut out, &mut line, &mut line_w, token, w);
        }
        out.push(line);
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

fn wrap_tokens(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut prev_ws: Option<bool> = None;
    for (i, g) in s.grapheme_indices(true) {
        let ws = g.chars().all(char::is_whitespace);
        if let Some(prev) = prev_ws {
            if prev != ws {
                out.push(&s[start..i]);
                start = i;
            }
        } else {
            start = i;
        }
        prev_ws = Some(ws);
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

fn append_wrapped_token(
    out: &mut Vec<String>,
    line: &mut String,
    line_w: &mut usize,
    token: &str,
    width: usize,
) {
    let tw = token.width();
    if *line_w > 0 && *line_w + tw > width {
        out.push(std::mem::take(line));
        *line_w = 0;
    }
    if tw <= width {
        line.push_str(token);
        *line_w += tw;
        return;
    }
    for g in token.graphemes(true) {
        let gw = g.width();
        if *line_w > 0 && *line_w + gw > width {
            out.push(std::mem::take(line));
            *line_w = 0;
        }
        line.push_str(g);
        *line_w += gw;
    }
}

/// Number of wrapped lines a string occupies at the given display width.
pub(crate) fn wrapped_line_count(s: &str, width: usize) -> usize {
    wrap_display_lines(s, width).len()
}

/// Height of the input box (in rows, including borders) for a given input,
/// prompt prefix, and terminal width. Matches the draw path's wrap width.
pub(crate) fn input_box_height_with_prompt(input: &str, prompt: &str, term_width: u16) -> u16 {
    let content_width = term_width.saturating_sub(2).max(1) as usize;
    let max_content_rows = MAX_INPUT_BOX_HEIGHT.saturating_sub(2).max(1) as usize;
    let full = format!("{prompt}{input}");
    let lines = wrapped_line_count(&full, content_width).clamp(1, max_content_rows) as u16;
    lines.saturating_add(2)
}

/// Height of the input box (in rows, including borders) using the default `"❯ "` prompt.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn input_box_height(input: &str, term_width: u16) -> u16 {
    input_box_height_with_prompt(input, "❯ ", term_width)
}

/// Compute the terminal `(x, y)` cursor position and vertical scroll offset for
/// the input box so the cursor stays visible even when wrapped input exceeds
/// `MAX_INPUT_BOX_HEIGHT`.
pub(crate) fn input_cursor_and_scroll(
    input: &str,
    prompt: &str,
    cursor: usize,
    input_rect: Rect,
) -> ((u16, u16), u16) {
    let content_width = input_rect.width.saturating_sub(2).max(1) as usize;
    let at = clamp_char_boundary(input, cursor);
    let prefix = format!("{}{}", prompt, &input[..at]);
    let lines = wrap_display_lines(&prefix, content_width);
    let mut row = lines.len().saturating_sub(1);
    let mut col = lines.last().map(|l| l.width()).unwrap_or(0);
    if col >= content_width {
        row += 1;
        col = 0;
    }

    let inner_h = input_rect.height.saturating_sub(2).max(1) as usize;
    let scroll = row.saturating_add(1).saturating_sub(inner_h);
    let visible_row = row.saturating_sub(scroll).min(inner_h.saturating_sub(1));
    let x = input_rect
        .x
        .saturating_add(1)
        .saturating_add(col.min(content_width.saturating_sub(1)) as u16);
    let y = input_rect
        .y
        .saturating_add(1)
        .saturating_add(visible_row as u16);
    ((x, y), scroll.min(usize::from(u16::MAX)) as u16)
}

/// Compute the terminal `(x, y)` cursor position inside the input box.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn input_cursor_position(
    input: &str,
    prompt: &str,
    cursor: usize,
    input_rect: Rect,
) -> (u16, u16) {
    input_cursor_and_scroll(input, prompt, cursor, input_rect).0
}

/// Move `hist_idx` back one and return the recalled prompt.
pub(crate) fn history_recall_up(
    prompt_history: &[String],
    hist_idx: usize,
) -> Option<(String, usize)> {
    if hist_idx == 0 || prompt_history.is_empty() {
        return None;
    }
    let idx = hist_idx.min(prompt_history.len()).saturating_sub(1);
    prompt_history.get(idx).cloned().map(|p| (p, idx))
}

/// Move `hist_idx` forward one, returning empty string when reaching live baseline.
pub(crate) fn history_recall_down(
    prompt_history: &[String],
    hist_idx: usize,
) -> Option<(String, usize)> {
    if hist_idx >= prompt_history.len() {
        return None;
    }
    let idx = hist_idx + 1;
    if idx == prompt_history.len() {
        Some((String::new(), idx))
    } else {
        prompt_history.get(idx).cloned().map(|p| (p, idx))
    }
}

/// Whether Up/Down should walk prompt history rather than scroll the transcript.
pub(crate) fn history_recall_active(
    input_is_empty: bool,
    prompt_history_len: usize,
    hist_idx: usize,
) -> bool {
    input_is_empty || hist_idx < prompt_history_len
}
