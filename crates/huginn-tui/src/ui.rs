//! Ratatui layout computation and widget rendering.

use ratatui::{
    layout::{Constraint, Direction, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{
        Block, Borders, Clear, Padding, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState,
    },
    Frame,
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use huginn_config::{Mode, Settings};
use huginn_proto::AgentState;

use crate::input::{input_box_height_with_prompt, input_cursor_and_scroll, wrap_display_lines};
use crate::render::prewrap_visible_indexed;
use crate::selection::apply_selection_highlight;
use crate::state::{
    plan_panel_height, plan_step_progress, show_plan, TuiState, QUIT_CONFIRM_WINDOW, STOP_BTN,
};
use crate::status::{fmt_tokens, spinner_frame, state_label, usage_color, waiting_diamond};
use crate::Theme;

/// Compute the vertical chunk layout for the TUI. Shared by `draw_ui` and the
/// mouse handler so hit-testing agrees with what was actually rendered.
pub(crate) fn compute_layout(area: Rect, state: &TuiState) -> Vec<Rect> {
    let plan_h = plan_panel_height(state);
    let input_h = input_box_height_with_prompt(&state.input, state.input_prompt(), area.width);
    let completion_h = if let Some(c) = &state.completion {
        (c.candidates.len() as u16).clamp(1, 6).saturating_add(2)
    } else {
        0
    };
    Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(5),
            Constraint::Length(plan_h),
            Constraint::Length(1),
            Constraint::Length(completion_h),
            Constraint::Length(input_h),
            Constraint::Length(1),
        ])
        .split(area)
        .to_vec()
}

/// Context-sensitive keyhint footer text, shown in the bottom row.
pub(crate) fn keyhint(state: &TuiState) -> String {
    if state.model_picker.is_some() {
        return "type filter · up/down move · enter apply · esc cancel · alt+m".to_string();
    }
    if state.pending_permission.is_some() {
        "y allow · n deny · enter allow · esc deny".to_string()
    } else if state.pending_question_text.is_some() {
        "enter answer · esc dismiss".to_string()
    } else if state.plan_pending {
        "yes approve · no dismiss · type revise · esc dismiss".to_string()
    } else if state.running {
        "esc interrupt · enter steer · ctrl+c interrupt · ctrl+o previews".to_string()
    } else if state.mode == Mode::Chat {
        "chat is read-only · shift+tab agent to edit · enter send · /help".to_string()
    } else {
        "enter send · shift+enter newline · alt+m model · ctrl+o previews · /help · shift+tab mode · esc esc quit"
            .to_string()
    }
}

/// Build a `Span` for the `[stop]` button in the status strip.
pub(crate) fn stop_span(theme: Theme) -> Span<'static> {
    Span::styled(
        STOP_BTN.to_string(),
        Style::default()
            .fg(theme.error)
            .add_modifier(Modifier::BOLD),
    )
}

fn spans_display_width(spans: &[Span<'_>]) -> usize {
    spans.iter().map(|s| s.content.as_ref().width()).sum()
}

/// Render the full TUI frame.
pub(crate) fn draw_ui(f: &mut Frame, app_name: &str, settings: &Settings, state: &mut TuiState) {
    let theme = state.theme;
    let pct = if settings.context_window > 0 {
        (state.cached_est_tokens as f64 / settings.context_window as f64) * 100.0
    } else {
        0.0
    };
    let (state_txt, state_color) = state_label(
        &state.agent_state,
        &state.status,
        state.running,
        state.theme,
    );

    let chunks = compute_layout(f.area(), state);
    let plan_h = plan_panel_height(state);

    // Top bar
    let left = Line::from(vec![
        Span::styled(
            format!(" {app_name} "),
            Style::default()
                .fg(theme.status_bg)
                .bg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        Span::styled(
            settings.model.clone(),
            Style::default().fg(theme.fg).add_modifier(Modifier::BOLD),
        ),
        Span::styled("  ·  ", Style::default().fg(theme.dim)),
        Span::styled(
            settings.provider.name.clone(),
            Style::default().fg(theme.dim),
        ),
        Span::styled("  ·  ", Style::default().fg(theme.dim)),
        Span::styled(
            state.mode.label(),
            Style::default().fg(match state.mode {
                Mode::Plan => theme.plan,
                Mode::Agent => theme.accent,
                Mode::Chat => theme.user,
            }),
        ),
    ]);
    let meter_cells = 20usize;
    let filled = ((pct / 100.0) * meter_cells as f64).round() as usize;
    let meter = format!(
        "{}{}",
        "━".repeat(filled.min(meter_cells)),
        "─".repeat(meter_cells.saturating_sub(filled)),
    );
    let right = Line::from(vec![
        Span::styled(
            format!(
                " {}/{} ",
                fmt_tokens(state.cached_est_tokens as u64),
                fmt_tokens(settings.context_window as u64),
            ),
            Style::default().fg(usage_color(pct, theme)),
        ),
        Span::styled(meter, Style::default().fg(usage_color(pct, theme))),
        Span::raw(" "),
    ]);
    let left_w = spans_display_width(&left.spans);
    let right_w = spans_display_width(&right.spans);
    let avail = chunks[0].width as usize;
    let pad = avail.saturating_sub(left_w + right_w);
    let spans = if left_w + right_w <= avail {
        left.spans
            .into_iter()
            .chain(std::iter::once(Span::raw(" ".repeat(pad))))
            .chain(right.spans)
            .collect::<Vec<_>>()
    } else {
        left.spans
    };
    f.render_widget(Paragraph::new(Line::from(spans)), chunks[0]);

    // Log panel
    let content_width = (chunks[1].width.saturating_sub(4)) as usize;
    let log_h = chunks[1].height.saturating_sub(1) as usize;
    state.refresh_log_rows(content_width.max(1));
    state.log_max_scroll = state
        .log_total_rows
        .saturating_sub(log_h)
        .min(usize::from(u16::MAX)) as u16;
    if state.scroll > state.log_max_scroll {
        state.scroll = state.log_max_scroll;
    }
    let (display_lines, offset) = prewrap_visible_indexed(
        &state.cached_log_lines,
        &state.log_row_prefix,
        content_width.max(1),
        state.scroll as usize,
        log_h,
    );
    let display_lines = apply_selection_highlight(display_lines, state.selection, theme);

    let mut log_block = Block::default()
        .borders(Borders::LEFT | Borders::RIGHT | Borders::BOTTOM)
        .border_style(Style::default().fg(theme.border))
        .padding(Padding::horizontal(1));
    if !state.auto_scroll && state.scroll > 0 {
        log_block = log_block.title_bottom(
            Line::from(Span::styled(
                format!(" ↓ {} lines · End ", state.scroll),
                Style::default()
                    .fg(theme.accent)
                    .add_modifier(Modifier::BOLD),
            ))
            .right_aligned(),
        );
    }
    let log_widget = Paragraph::new(display_lines)
        .block(log_block)
        .scroll((0, 0));
    f.render_widget(log_widget, chunks[1]);

    if state.log_max_scroll > 0 && chunks[1].height > 1 {
        let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
            .begin_symbol(None)
            .end_symbol(None)
            .track_style(Style::default().fg(theme.border))
            .thumb_style(Style::default().fg(theme.dim));
        let mut sb_state =
            ScrollbarState::new(state.log_max_scroll as usize).position(offset as usize);
        let sb_area = Rect {
            height: chunks[1].height.saturating_sub(1),
            ..chunks[1]
        };
        f.render_stateful_widget(scrollbar, sb_area, &mut sb_state);
    }

    // Plan panel
    if show_plan(state) && plan_h > 0 {
        let mut lines: Vec<Line> = state
            .plan_preview
            .iter()
            .map(|l| Line::from(Span::styled(l.clone(), Style::default().fg(theme.plan))))
            .collect();
        if state.plan_pending || state.agent_state == AgentState::AwaitingApproval {
            lines.push(Line::from(Span::styled(
                "yes to execute · no to dismiss · or type revisions",
                Style::default().fg(theme.dim),
            )));
        }
        let plan_visible_h = chunks[2].height.saturating_sub(2) as usize;
        let max_plan_scroll = lines.len().saturating_sub(plan_visible_h) as u16;
        if state.plan_scroll > max_plan_scroll {
            state.plan_scroll = max_plan_scroll;
        }
        let plan_widget = Paragraph::new(lines).scroll((state.plan_scroll, 0)).block(
            Block::default()
                .title(Span::styled(" plan ", Style::default().fg(theme.plan)))
                .borders(Borders::ALL)
                .border_style(Style::default().fg(theme.plan)),
        );
        f.render_widget(plan_widget, chunks[2]);
        if max_plan_scroll > 0 && chunks[2].height > 2 {
            let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
                .begin_symbol(None)
                .end_symbol(None)
                .track_style(Style::default().fg(theme.border))
                .thumb_style(Style::default().fg(theme.plan));
            let mut sb_state =
                ScrollbarState::new(max_plan_scroll as usize).position(state.plan_scroll as usize);
            let sb_area = Rect {
                y: chunks[2].y.saturating_add(1),
                height: chunks[2].height.saturating_sub(2),
                ..chunks[2]
            };
            f.render_stateful_widget(scrollbar, sb_area, &mut sb_state);
        }
    }

    // Status strip
    let mut status_line = vec![
        Span::styled(
            format!(" {state_txt} "),
            Style::default()
                .fg(state_color)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            if settings.scope.is_system() {
                " system ".to_string()
            } else {
                format!(" {}", settings.workspace.display())
            },
            Style::default().fg(theme.dim),
        ),
    ];
    if let Some(plan) = &state.active_plan {
        let (done, total) = plan_step_progress(plan);
        if total > 0 {
            status_line.push(Span::styled(
                format!("  {done}/{total} steps"),
                Style::default().fg(theme.plan),
            ));
        }
    }
    if let Some(tool) = &state.live_tool {
        status_line.push(Span::styled(
            format!(" {} {}", spinner_frame(state.tick), tool),
            Style::default().fg(theme.tool),
        ));
    } else if state.running && state.pending_question.is_none() {
        status_line.push(Span::styled(
            format!(" {} awaiting model…", spinner_frame(state.tick)),
            Style::default().fg(theme.plan),
        ));
    }
    if state.pending_question_text.is_some() || state.pending_permission.is_some() {
        status_line.push(Span::styled(
            format!(" {}", waiting_diamond(state.tick)),
            Style::default().fg(theme.plan),
        ));
    }
    if let Some((start_tick, msg)) = &state.copy_status {
        if state.tick.wrapping_sub(*start_tick) < 50 {
            status_line.push(Span::styled(
                format!("  {msg}"),
                Style::default().fg(theme.accent),
            ));
        }
    }
    if !state.cached_task_hint.is_empty() {
        status_line.push(Span::styled(
            format!("  {}", state.cached_task_hint),
            Style::default().fg(theme.plan),
        ));
    }

    if state.running {
        let status_row_w = chunks[3].width as usize;
        let line_w = spans_display_width(&status_line);
        let btn_w = STOP_BTN.width();
        let pad = status_row_w.saturating_sub(line_w + btn_w + 1);
        if pad > 0 {
            status_line.push(Span::raw(" ".repeat(pad)));
        }
        status_line.push(Span::raw(" "));
        status_line.push(stop_span(theme));
    } else if state
        .quit_armed
        .is_some_and(|t| t.elapsed() <= QUIT_CONFIRM_WINDOW)
    {
        let status_row_w = chunks[3].width as usize;
        let hint = " ctrl+c/esc again to quit ";
        let hint_w = hint.width();
        let line_w = spans_display_width(&status_line);
        let pad = status_row_w.saturating_sub(line_w + hint_w + 1);
        if pad > 0 {
            status_line.push(Span::raw(" ".repeat(pad)));
        }
        status_line.push(Span::styled(
            hint.to_string(),
            Style::default()
                .fg(theme.error)
                .add_modifier(Modifier::BOLD),
        ));
    }

    f.render_widget(
        Paragraph::new(Line::from(status_line)).style(Style::default().bg(theme.status_bg)),
        chunks[3],
    );

    // Completion popup
    if let Some(comp) = &state.completion {
        const MAX_ROWS: usize = 6;
        let total = comp.candidates.len();
        let start = if total <= MAX_ROWS {
            0
        } else {
            comp.selected
                .saturating_sub(MAX_ROWS / 2)
                .min(total.saturating_sub(MAX_ROWS))
        };
        let end = (start + MAX_ROWS).min(total);
        let lines: Vec<Line> = comp.candidates[start..end]
            .iter()
            .enumerate()
            .map(|(i, cand)| {
                let idx = start + i;
                let style = if idx == comp.selected {
                    Style::default()
                        .fg(theme.status_bg)
                        .bg(theme.accent)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(theme.fg)
                };
                Line::from(Span::styled(cand.clone(), style))
            })
            .collect();
        let popup = Paragraph::new(lines).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(theme.accent))
                .title(Span::styled(" tab ", Style::default().fg(theme.dim))),
        );
        f.render_widget(popup, chunks[4]);
    }

    // Input box
    let title = if state.pending_permission.is_some() {
        " allow shell? ".to_string()
    } else if let Some(q) = &state.pending_question_text {
        format!(" answer: {q} ")
    } else if state.plan_pending {
        " approve / revise ".into()
    } else {
        " task ".into()
    };
    let prompt = state.input_prompt();
    let prompt_style = Style::default()
        .fg(
            if state.pending_question_text.is_some()
                || state.plan_pending
                || state.pending_permission.is_some()
            {
                theme.plan
            } else {
                theme.accent
            },
        )
        .add_modifier(Modifier::BOLD);
    let input_style = Style::default().fg(theme.fg);
    let content_width = chunks[5].width.saturating_sub(2).max(1) as usize;
    let wrapped = wrap_display_lines(&format!("{}{}", prompt, state.input), content_width);
    let input_lines: Vec<Line> = wrapped
        .into_iter()
        .enumerate()
        .map(|(i, s)| {
            if i == 0 && s.starts_with(prompt) {
                Line::from(vec![
                    Span::styled(prompt.to_string(), prompt_style),
                    Span::styled(s.get(prompt.len()..).unwrap_or("").to_string(), input_style),
                ])
            } else {
                Line::from(Span::styled(s, input_style))
            }
        })
        .collect();
    let ((cx, cy), input_scroll) =
        input_cursor_and_scroll(&state.input, prompt, state.cursor, chunks[5]);
    let input_w = Paragraph::new(input_lines).scroll((input_scroll, 0)).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(if state.plan_pending {
                theme.plan
            } else if state.pending_permission.is_some() {
                theme.tool
            } else {
                theme.border
            }))
            .title(Span::styled(title, Style::default().fg(theme.dim))),
    );
    f.render_widget(input_w, chunks[5]);

    if state.model_picker.is_none() {
        f.set_cursor_position((cx, cy));
    }

    // Keyhint footer
    f.render_widget(
        Paragraph::new(Line::from(Span::styled(
            keyhint(state),
            Style::default().fg(theme.dim),
        ))),
        chunks[6],
    );

    if state.model_picker.is_some() {
        draw_model_picker(f, state, chunks[1]);
    }
}

fn draw_model_picker(f: &mut Frame, state: &TuiState, log: Rect) {
    let Some(picker) = state.model_picker.as_ref() else {
        return;
    };
    if log.width < 8 || log.height < 4 {
        return;
    }
    let theme = state.theme;
    const MAX_ROWS: usize = 8;
    let filtered = picker.filtered();
    let inner_cap = (log.height as usize).saturating_sub(4);
    let row_slots = inner_cap.clamp(1, MAX_ROWS);
    let shown = if filtered.is_empty() {
        1
    } else {
        filtered.len().min(row_slots)
    };
    let height = (shown + 4).min(log.height as usize) as u16;
    let width = 52.min(log.width);
    let rect = centered_in(log, width, height);
    let row_w = rect.width.saturating_sub(2) as usize;

    f.render_widget(Clear, rect);
    let block = Block::default()
        .title(Span::styled(
            " model ",
            Style::default()
                .fg(theme.accent)
                .add_modifier(Modifier::BOLD),
        ))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.accent))
        .style(Style::default().bg(theme.status_bg));

    let total = filtered.len();
    let selected = if total == 0 {
        0
    } else {
        picker.selected().min(total - 1)
    };
    let start = if total <= shown {
        0
    } else {
        selected
            .saturating_sub(shown / 2)
            .min(total.saturating_sub(shown))
    };
    let end = (start + shown).min(total);

    let mut lines = Vec::new();
    let filter_style = if picker.query().is_empty() {
        Style::default().fg(theme.dim).bg(theme.status_bg)
    } else {
        Style::default().fg(theme.fg).bg(theme.status_bg)
    };
    let filter_text = if picker.query().is_empty() {
        "filter".to_string()
    } else {
        picker.query().to_string()
    };
    lines.push(Line::from(Span::styled(filter_text, filter_style)));

    if filtered.is_empty() {
        lines.push(Line::from(Span::styled(
            padded_to("no matches", row_w),
            Style::default().fg(theme.dim).bg(theme.status_bg),
        )));
    } else {
        for (offset, entry) in filtered[start..end].iter().enumerate() {
            let idx = start + offset;
            let style = if idx == selected {
                Style::default()
                    .fg(theme.status_bg)
                    .bg(theme.accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme.fg).bg(theme.status_bg)
            };
            lines.push(Line::from(Span::styled(
                padded_to(&entry.label, row_w),
                style,
            )));
        }
    }
    lines.push(Line::from(Span::styled(
        "enter apply · esc cancel · alt+m",
        Style::default().fg(theme.dim).bg(theme.status_bg),
    )));

    f.render_widget(
        Paragraph::new(lines)
            .style(Style::default().bg(theme.status_bg))
            .block(block),
        rect,
    );
}

fn centered_in(area: Rect, width: u16, height: u16) -> Rect {
    let width = width.min(area.width);
    let height = height.min(area.height);
    let x = area.x.saturating_add(area.width.saturating_sub(width) / 2);
    let y = area
        .y
        .saturating_add(area.height.saturating_sub(height) / 2);
    Rect::new(x, y, width, height)
}

fn padded_to(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0usize;
    for ch in text.chars() {
        let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + cw > width {
            break;
        }
        out.push(ch);
        used += cw;
    }
    if used < width {
        out.push_str(&" ".repeat(width - used));
    }
    out
}
