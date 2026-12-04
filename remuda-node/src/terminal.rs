//! Terminal input, output and interaction shared by its views.

pub(crate) mod input;
pub mod keybindings;
pub mod links;
pub mod mouse;
pub(crate) mod output;
pub mod text;

use remuda_core::session::agent::Size;

/// This terminal's size, or the floor if it cannot be determined (no tty, a
/// pipe, a cron job). `Size::new` clamps anyway, so the worst case is a session
/// smaller than its window, never one that drops keystrokes.
pub fn terminal_size() -> Size {
    // This was a hand-written TIOCGWINSZ ioctl, and the only `unsafe` in the
    // crate. crossterm asks the console host on Windows and the same ioctl on
    // unix, so the one call covers both and the block goes away.
    match crossterm::terminal::size() {
        Ok((cols, rows)) if cols > 0 => Size::new(cols, rows),
        _ => Size::default(),
    }
}
