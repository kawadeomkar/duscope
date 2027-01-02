//! Tests that run duscope in a pseudo-terminal, through `termlens`.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod clean;
mod escapes;
mod facts;
mod failed_read;
mod marks;
mod names;
mod nav_eval;
mod nav_redraw;
mod not_saved;
mod output;
mod pixels;
mod planted_links;
mod reveal;
mod terminal_exports;
mod view;
mod views;

use termlens::Screen;

/// What a run left on the terminal: the rows scrolled off the top, then the
/// screen with the rows a wrap split joined. `Screen::logical_text()` alone
/// is the screen, so it misses the start of whatever printed more rows than
/// the terminal has: a panic's message above its backtrace, where
/// `RUST_BACKTRACE` is set as in CI.
fn printed(screen: &Screen) -> String {
    let history = screen.scrollback_text();
    let shown = screen.logical_text();
    if history.is_empty() {
        shown
    } else {
        format!("{history}\n{shown}")
    }
}
