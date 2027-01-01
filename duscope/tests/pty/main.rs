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
