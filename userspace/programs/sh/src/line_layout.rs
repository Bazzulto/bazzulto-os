//! Where the line being edited sits on screen, and how to move on it.
//!
//! The interactive line editor (`main.rs`, "Interactive line editor") draws
//! the prompt and then the line on the terminal. A line longer than the
//! screen is wide continues on the next row (the terminal wraps it), so a
//! position in the line is a (row, column) on screen, not only a column.
//!
//! # Cell offsets
//!
//! Every place on the edited line is a *cell offset*: how many cells after
//! the first cell of the prompt it is. With the prompt `width` columns wide
//! (the length of `prompt_cells`) and the screen `columns` wide (`TIOCGWINSZ`), byte `i`
//! of the line (the editor keeps printable ASCII only, one cell a byte) is
//! at offset `prompt_width + i`, which is
//!
//! ```text
//!   row    = offset / columns      (rows below the prompt's row)
//!   column = offset % columns      (counted from the prompt's column)
//!
//!   columns = 10, prompt "$ ", line "echo hello world":
//!   offset  0 1 2 3 4 5 6 7 8 9
//!   row 0   $ _ e c h o _ h e l
//!   row 1   l o _ w o r l d            "w" is byte 11, offset 13: row 1, column 3
//! ```
//!
//! # Moving the cursor
//!
//! `motion` moves between two offsets with relative sequences only: cursor
//! up or down (`ESC[<n>A`, `ESC[<n>B`) for the rows, then right or left
//! (`ESC[<n>C`, `ESC[<n>D`) for the columns. The arithmetic above needs
//! the prompt to start at the left margin; `prompt_sp` makes sure it does.
//!
//! # Output that did not end with a newline
//!
//! After `printf abc` the cursor is at column 3, and a prompt written there
//! would put every offset 3 columns off. The shell cannot ask where the
//! cursor is: bzdisplayd answers no queries (no `ESC[6n` report), and
//! a reply would arrive mixed with the keys typed ahead. So it does what
//! zsh (`PROMPT_SP`) and fish do: before the prompt it writes a marker,
//! a reverse-video `%`, and then spaces up to `columns` cells in all.
//!
//! ```text
//!   cursor at column 0:   %_________      fills the row exactly: the cursor
//!                         ^ESC[G ESC[K    waits in the deferred wrap, ESC[G
//!                                         goes back and ESC[K erases it all
//!   cursor at column 3:   abc%______      the spaces wrap onto the next row,
//!                         ___  <- cursor  ESC[G and ESC[K start it clean;
//!                                         "abc%" stays, marking the cut line
//! ```
//!
//! zsh uses a carriage return where this uses `ESC[G` (cursor to column 1):
//! bzdisplayd drops CR, because every `\n` it draws already returns to the
//! margin.
//!
//! # A line taller than the screen
//!
//! When the line needs more rows than the screen has, its first rows have
//! scrolled off the top, and `ESC[<n>A` stops at the top row: the cursor
//! cannot reach them. From the moment the line is that tall, the editor
//! knows which of the line's rows is on the screen's top row (`top`): the
//! last row drawn is on the bottom one (the screen had to scroll to show
//! it), and `top_after_drawing` keeps that up to date. To move to a row
//! outside the screen, the editor repaints the whole screen with the
//! screenful of rows around the target (`window_top`), as readline
//! redraws its display, and moves on it as before.
//!
//! # The deferred wrap
//!
//! A terminal does not move to the next row when a character fills the
//! last column: the cursor waits past it, and only the next character wraps
//! (VT100 "deferred wrap", docs/specs/bzdisplayd-escapes.md). A cursor
//! waiting there is not on the row `offset / columns` says. So after the
//! editor draws text that ends exactly at the right margin, it writes a
//! newline (`ends_in_deferred_wrap`) to put the cursor where the
//! arithmetic says it is: the first column of the next row.
//!
//! This file is pure (no system calls), so the host tests in `sh-tests`
//! include it directly.

use alloc::vec::Vec;

/// The characters `prompt` shows on its last row, one cell each: those
/// after the last newline, without escape sequences (`ESC [` ... final
/// byte, as the prompt may set colors) and carriage returns.
pub fn prompt_cells(prompt: &str) -> Vec<char> {
    let last_row = prompt.rsplit('\n').next().unwrap_or("");
    let mut cells = Vec::new();
    let mut in_escape = false;
    let mut characters = last_row.chars().peekable();
    while let Some(character) = characters.next() {
        if in_escape {
            // CSI final bytes are 0x40..=0x7E (ECMA-48 §5.4).
            in_escape = !('\x40'..='\x7e').contains(&character);
        } else if character == '\x1b' && characters.peek() == Some(&'[') {
            characters.next();
            in_escape = true;
        } else if character != '\r' {
            cells.push(character);
        }
    }
    cells
}

/// What goes before the prompt so that it starts at the left margin of a
/// clean row, wherever the cursor was (module comment, "Output that did
/// not end with a newline"): a bold reverse-video `%`, spaces up to
/// `columns` cells, cursor to column 1, erase to the end of the row.
pub fn prompt_sp(columns: usize) -> Vec<u8> {
    let mut bytes = b"\x1b[1;7m%\x1b[22;27m".to_vec();
    bytes.resize(bytes.len() + columns.max(1) - 1, b' ');
    bytes.extend_from_slice(b"\x1b[G\x1b[K");
    bytes
}

/// The line's row on the screen's top row after text was drawn down to
/// row `end_row` (the cursor is there), on a screen `rows` high. `top` is
/// what it was before: `None` while the whole line has fit on the screen,
/// where the prompt's screen row is not known and not needed (module
/// comment, "A line taller than the screen").
pub fn top_after_drawing(top: Option<usize>, end_row: usize, rows: usize) -> Option<usize> {
    let lowest = (end_row + 1).saturating_sub(rows.max(1));
    match top {
        Some(top) => Some(top.max(lowest)),
        None if end_row >= rows.max(1) => Some(lowest),
        None => None,
    }
}

/// The top row of the screenful to repaint so that the line's row `row`
/// is on the screen, which shows rows `top..top + rows` now: the least
/// scrolling that brings it in.
pub fn window_top(top: usize, row: usize, rows: usize) -> usize {
    if row < top { row } else { row + 1 - rows.max(1) }
}

/// The bytes that move the cursor from cell offset `from` to `to` on a
/// screen `columns` wide (module comment, "Moving the cursor").
pub fn motion(from: usize, to: usize, columns: usize) -> Vec<u8> {
    let columns = columns.max(1);
    let mut bytes = Vec::new();
    let (from_row, to_row) = (from / columns, to / columns);
    let (from_column, to_column) = (from % columns, to % columns);
    if to_row < from_row {
        push_csi(&mut bytes, from_row - to_row, b'A');
    } else if to_row > from_row {
        push_csi(&mut bytes, to_row - from_row, b'B');
    }
    if to_column > from_column {
        push_csi(&mut bytes, to_column - from_column, b'C');
    } else if to_column < from_column {
        push_csi(&mut bytes, from_column - to_column, b'D');
    }
    bytes
}

/// True when text drawn up to cell offset `end` leaves the cursor in the
/// deferred wrap: it ends at the right margin (module comment).
pub fn ends_in_deferred_wrap(end: usize, columns: usize) -> bool {
    end > 0 && end % columns.max(1) == 0
}

/// Append `ESC [ <count> <command>`.
fn push_csi(bytes: &mut Vec<u8>, count: usize, command: u8) {
    bytes.extend_from_slice(b"\x1b[");
    bytes.extend_from_slice(alloc::format!("{}", count).as_bytes());
    bytes.push(command);
}
