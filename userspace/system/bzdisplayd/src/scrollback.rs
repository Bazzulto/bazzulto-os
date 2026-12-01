//! Scrollback — the lines that scrolled off the top of the main screen.
//!
//! When the cursor is on the last row and a new line comes, the whole
//! text area moves up one row and the top row leaves the screen.
//! `TextRenderer::newline` hands that row to `Scrollback::push` first, so
//! it can be shown again with Shift-PgUp.
//!
//! The buffer is a ring of `capacity` lines of `columns` cells each, in one
//! flat vector: line `i` of the ring is `cells[i * columns ..][.. columns]`.
//! `newest` is the ring slot of the line pushed last; once the ring is
//! full, each push overwrites the oldest line. Nothing is ever moved, so a
//! push costs one row copy whatever the size.
//!
//! ```text
//! capacity 4, after pushing A B C D E F:
//!   slot:     0   1   2   3
//!   line:     E   F   C   D        newest = 1, length = 4
//!   line(0) = F (newest), line(1) = E, line(2) = D, line(3) = C (oldest)
//! ```
//!
//! # Size
//!
//! The capacity is a number of screens, not of lines:
//! `screens × rows on screen` (`Scrollback::for_screens`). `screens` comes
//! from `scrollback_screens` in `/system/config/bzdisplayd.conf` (default
//! 10), and the rows from the real text grid, so the history is always
//! that many pages of Shift-PgUp whatever the resolution and font size.
//!
//! This file is pure (no system calls), so the host tests in
//! `bzdisplayd-tests` include it directly.

use alloc::vec::Vec;

/// Screens of history when the configuration says nothing.
pub const DEFAULT_SCREENS: usize = 10;
/// The most screens a configuration may ask for. A screen of history costs
/// about `rows × columns × 12` bytes (one `Cell`): some 60 KiB at the
/// usual 48 × 100 grid, so 100 screens stay under 6 MiB.
pub const MAX_SCREENS: usize = 100;

pub struct Scrollback<Cell: Copy> {
    cells: Vec<Cell>,
    columns: usize,
    capacity: usize,
    /// Slot of the most recent line (meaningless while `length` is 0).
    newest: usize,
    /// How many lines are stored, at most `capacity`.
    length: usize,
}

impl<Cell: Copy> Scrollback<Cell> {
    /// Room for `screens` screens of `rows` lines of `columns` cells, each
    /// cell starting as `blank`.
    pub fn for_screens(screens: usize, rows: usize, columns: usize, blank: Cell) -> Scrollback<Cell> {
        let capacity = screens * rows;
        let mut cells = Vec::new();
        cells.resize(capacity * columns, blank);
        Scrollback { cells, columns, capacity, newest: 0, length: 0 }
    }

    /// How many lines are stored.
    pub fn len(&self) -> usize {
        self.length
    }

    /// Store a line that left the screen. Only the first `columns` cells
    /// are kept; a shorter line leaves the rest of its slot as it was, so
    /// callers pass whole rows.
    pub fn push(&mut self, line: &[Cell]) {
        if self.capacity == 0 {
            return;
        }
        self.newest = if self.length == 0 { 0 } else { (self.newest + 1) % self.capacity };
        self.length = (self.length + 1).min(self.capacity);
        let start = self.newest * self.columns;
        let count = line.len().min(self.columns);
        self.cells[start..start + count].copy_from_slice(&line[..count]);
    }

    /// The line `age` pushes ago: 0 is the newest. `None` past the oldest.
    pub fn line(&self, age: usize) -> Option<&[Cell]> {
        if age >= self.length {
            return None;
        }
        let slot = (self.newest + self.capacity - age) % self.capacity;
        Some(&self.cells[slot * self.columns..(slot + 1) * self.columns])
    }
}

/// `scrollback_screens` from the text of `bzdisplayd.conf`: lines of
/// `key = value`, `#` starts a comment, a value may be quoted. A missing
/// or invalid value gives `DEFAULT_SCREENS`; 0 turns scrollback off; more
/// than `MAX_SCREENS` is cut to it.
pub fn screens_from_config(text: &str) -> usize {
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        let Some((key, value)) = line.split_once('=') else { continue };
        if key.trim() == "scrollback_screens" {
            let screens = value.trim().trim_matches('"').parse().unwrap_or(DEFAULT_SCREENS);
            return screens.min(MAX_SCREENS);
        }
    }
    DEFAULT_SCREENS
}
