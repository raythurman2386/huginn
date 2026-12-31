//! Terminal setup, RAII teardown, panic hook, and synchronized drawing.

use anyhow::Result;
use crossterm::{
    event::{
        DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, KeyboardEnhancementFlags,
        PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
    },
    execute,
    terminal::{
        disable_raw_mode, enable_raw_mode, supports_keyboard_enhancement, BeginSynchronizedUpdate,
        EndSynchronizedUpdate, EnterAlternateScreen, LeaveAlternateScreen,
    },
    Command,
};
use ratatui::{backend::CrosstermBackend, Frame, Terminal};
use std::fmt;
use std::io::{stdout, Stdout, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

static KEYBOARD_ENHANCED: AtomicBool = AtomicBool::new(false);

/// Mouse tracking for clicks, drags, and wheel without any-event hover flood.
struct EnableMouseCaptureLite;

impl Command for EnableMouseCaptureLite {
    fn write_ansi(&self, f: &mut impl fmt::Write) -> fmt::Result {
        f.write_str("\x1b[?1000h\x1b[?1002h\x1b[?1006h")
    }
}

/// Disable xterm alternate-scroll (`?1007`) so wheel reports stay mouse events.
struct DisableAlternateScroll;

impl Command for DisableAlternateScroll {
    fn write_ansi(&self, f: &mut impl fmt::Write) -> fmt::Result {
        f.write_str("\x1b[?1007l")
    }
}

/// RAII guard that restores terminal state on normal exit or any early `?` return.
pub(crate) struct TerminalGuard {
    restored: bool,
    keyboard_enhanced: bool,
}

impl TerminalGuard {
    /// Enter raw mode, alternate screen, mouse capture, bracketed paste, and
    /// optional Kitty keyboard enhancement. Restores everything on drop.
    pub(crate) fn enter() -> Result<(Self, Terminal<CrosstermBackend<Stdout>>)> {
        enable_raw_mode()?;
        let mut guard = Self {
            restored: false,
            keyboard_enhanced: false,
        };
        install_tui_panic_hook();
        let mut out = stdout();
        execute!(
            out,
            EnterAlternateScreen,
            EnableMouseCaptureLite,
            DisableAlternateScroll,
            EnableBracketedPaste
        )?;
        if supports_keyboard_enhancement().unwrap_or(false)
            && execute!(
                out,
                PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
            )
            .is_ok()
        {
            guard.keyboard_enhanced = true;
            KEYBOARD_ENHANCED.store(true, Ordering::SeqCst);
        }
        let backend = CrosstermBackend::new(out);
        let terminal = Terminal::new(backend)?;
        Ok((guard, terminal))
    }

    /// Restore terminal modes idempotently.
    pub(crate) fn restore(&mut self) {
        if self.restored {
            return;
        }
        self.restored = true;
        let mut out = stdout();
        if self.keyboard_enhanced {
            let _ = execute!(out, PopKeyboardEnhancementFlags);
            KEYBOARD_ENHANCED.store(false, Ordering::SeqCst);
        }
        let _ = execute!(
            out,
            LeaveAlternateScreen,
            DisableMouseCapture,
            DisableBracketedPaste
        );
        let _ = disable_raw_mode();
        let _ = out.flush();
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        self.restore();
    }
}

/// Draw a single frame wrapped in DEC 2026 synchronized output escapes.
pub(crate) fn draw_synchronized(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    draw_fn: impl FnOnce(&mut Frame),
) -> Result<()> {
    let _ = execute!(terminal.backend_mut(), BeginSynchronizedUpdate);
    let res = terminal.draw(draw_fn).map(|_| ());
    let _ = execute!(terminal.backend_mut(), EndSynchronizedUpdate);
    res?;
    Ok(())
}

/// Restore cooked mode and leave the alternate screen after a panic.
pub(crate) fn install_tui_panic_hook() {
    static HOOK: OnceLock<()> = OnceLock::new();
    HOOK.get_or_init(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let _ = disable_raw_mode();
            let mut out = stdout();
            if KEYBOARD_ENHANCED.swap(false, Ordering::SeqCst) {
                let _ = execute!(out, PopKeyboardEnhancementFlags);
            }
            let _ = execute!(
                out,
                LeaveAlternateScreen,
                DisableMouseCapture,
                DisableBracketedPaste
            );
            let _ = out.flush();
            prev(info);
        }));
    });
}
