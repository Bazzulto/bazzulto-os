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
//! (`prompt_width`) and the screen `columns` wide (`TIOCGWINSZ`), byte `i`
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
//! (`ESC[<n>C`, `ESC[<n>D`) for the columns. Relative moves keep working
//! when the prompt does not start at the left margin (the output before it
//! did not end with a newline) as long as the line fits on the row.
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

/// How many cells `prompt` takes on its last row: its characters after the
/// last newline, without escape sequences (`ESC [` ... final byte, as the
/// prompt may set colors).
pub fn prompt_width(prompt: &str) -> usize {
    let last_row = prompt.rsplit('\n').next().unwrap_or("");
    let mut width = 0;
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
            width += 1;
        }
    }
    width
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
