//! TextRenderer — the terminal's text grid, drawn onto a FramebufferSurface
//! using FontManager.
//!
//! # Separation of concerns
//!
//!   FontManager   → rasterizes fonts → produces coverage bitmaps
//!   TextRenderer  → keeps the grid of cells, places bitmaps on screen,
//!                   tracks the cursor, the alternate screen and scrollback
//!   FramebufferSurface → writes pixels to the framebuffer
//!
//! The display driver never sees character data — only bitmaps.
//!
//! # The grid
//!
//! The screen is `rows × columns` cells of `cell_width × line_height`
//! pixels, starting `margin_left`/`margin_top` pixels from the corner. Each
//! `Cell` remembers its character and how it was drawn (colors, bold), so
//! any cell can be painted again exactly: under the blinking cursor, when
//! the alternate screen is left, and when the view moves through the
//! scrollback. The cursor is a (row, column) position; column `columns`
//! (one past the last) is the "deferred wrap" state described in
//! `draw_char`.

use alloc::vec::Vec;
use bazzulto_display::font_manager::{FontId, FontManager, FontStyle, FontVariant, FontWeight};
use crate::framebuffer::FramebufferSurface;
use crate::scrollback::Scrollback;
use crate::sgr::{Color, DEFAULT_BACKGROUND, DEFAULT_FOREGROUND};

/// One character position on screen and how its character is drawn.
#[derive(Clone, Copy, PartialEq)]
pub struct Cell {
    pub character: char,
    pub foreground: Color,
    pub background: Color,
    pub bold: bool,
}

/// An empty cell in the terminal's default colors.
const BLANK: Cell = Cell {
    character: ' ',
    foreground: DEFAULT_FOREGROUND,
    background: DEFAULT_BACKGROUND,
    bold: false,
};

/// Largest grid kept, whatever the screen size.
const SCREEN_MAX_COLS: u32 = 256;
const SCREEN_MAX_ROWS: u32 = 128;

/// Font family of the console text (`/system/fonts/JetBrainsMono/`).
pub const FONT_FAMILY: &str = "JetBrainsMono";

pub struct TextRenderer {
    rows: u32,
    columns: u32,
    /// Cursor position in cells; `cursor_col == columns` is a deferred wrap.
    cursor_row: u32,
    cursor_col: u32,
    /// Point size for rasterization.
    point_size: f32,
    margin_left: u32,
    margin_top: u32,
    /// Line height in pixels (point_size + leading).
    line_height: u32,
    /// Fixed cell width for monospace rendering.
    ///
    /// Every character occupies this exact width regardless of its individual
    /// glyph metrics.  Computed once at initialization from a reference glyph
    /// ('M') and never changed.  This ensures uniform spacing across the grid.
    cell_width: u32,
    regular_font: FontId,
    /// The bold face, loaded the first time bold text is drawn. `None`
    /// inside means it could not be loaded: bold text uses the regular face.
    bold_font: Option<Option<FontId>>,
    /// How the next characters are drawn (set from the SGR state of the
    /// stream being drawn).
    pen_foreground: Color,
    pen_background: Color,
    pen_bold: bool,
    /// The cells, row by row: cell (r, c) is `screen[r * columns + c]`.
    screen: Vec<Cell>,
    /// The main screen, kept while a full-screen program draws on the
    /// alternate screen (`ESC[?1049h` ... `ESC[?1049l`). `None` on the main
    /// screen.
    saved_screen: Option<SavedScreen>,
    /// Lines that scrolled off the top of the main screen.
    scrollback: Scrollback<Cell>,
    /// How many lines the view is moved back into the scrollback; 0 shows
    /// the live screen.
    view_offset: usize,
}

/// What `ESC[?1049h` saves and `ESC[?1049l` puts back: the cells and the
/// cursor, as xterm's DECSC/DECRC pair does. The SGR state belongs to the
/// streams (`main.rs`), not to the screen, and is not part of it.
struct SavedScreen {
    cells: Vec<Cell>,
    cursor_row: u32,
    cursor_col: u32,
}

impl TextRenderer {
    pub fn new(
        point_size:   f32,
        margin_left:  u32,
        margin_top:   u32,
        regular_font: FontId,
        font_manager: &mut FontManager,
        surface:      &FramebufferSurface,
        scrollback_screens: usize,
    ) -> TextRenderer {
        let line_height = (point_size * 1.25) as u32;
        // Compute fixed cell width from the reference glyph 'M'.
        // For a monospace font every glyph should have the same advance,
        // but fontdue returns floats that truncate differently per glyph.
        // Using a single rounded value eliminates the drift.
        let cell_width = font_manager.rasterize(regular_font, 'M', point_size)
            .map(|bm| (bm.advance_width + 0.5) as u32)
            .unwrap_or((point_size * 0.6) as u32)
            .max(1);
        let rows = (surface.height.saturating_sub(margin_top) / line_height).clamp(1, SCREEN_MAX_ROWS);
        let columns = (surface.width.saturating_sub(margin_left) / cell_width).clamp(1, SCREEN_MAX_COLS);
        let mut screen = Vec::new();
        screen.resize((rows * columns) as usize, BLANK);
        TextRenderer {
            rows,
            columns,
            cursor_row: 0,
            cursor_col: 0,
            point_size,
            margin_left,
            margin_top,
            line_height,
            cell_width,
            regular_font,
            bold_font: None,
            pen_foreground: DEFAULT_FOREGROUND,
            pen_background: DEFAULT_BACKGROUND,
            pen_bold: false,
            screen,
            saved_screen: None,
            scrollback: Scrollback::for_screens(scrollback_screens, rows as usize, columns as usize, BLANK),
            view_offset: 0,
        }
    }

    /// Text grid on screen, as (rows, columns).
    pub fn grid_size(&self) -> (u32, u32) {
        (self.rows, self.columns)
    }

    /// Colors and weight of the characters drawn from now on.
    pub fn set_pen(&mut self, foreground: Color, background: Color, bold: bool) {
        self.pen_foreground = foreground;
        self.pen_background = background;
        self.pen_bold = bold;
    }

    /// Move the cursor to a zero-based (row, col), clamped to the grid.
    pub fn move_to(&mut self, row: u32, col: u32) {
        self.cursor_row = row.min(self.rows - 1);
        self.cursor_col = col.min(self.columns - 1);
    }

    /// Draw a string at the current cursor position.
    ///
    /// Handles `\n` as newline + carriage return and `\x08` as backspace.
    /// Wraps at the right edge of the grid.
    pub fn draw_str(&mut self, text: &str, font_manager: &mut FontManager, surface: &mut FramebufferSurface) {
        for character in text.chars() {
            match character {
                '\n' => self.newline(surface),
                '\x08' => self.backspace(font_manager, surface),
                _ => self.draw_char(character, font_manager, surface),
            }
        }
    }

    /// Move the cursor back by one cell and erase that cell.
    ///
    /// Called when a BS (0x08) byte is received.  The TTY line discipline
    /// echoes `\x08 \x08` (BS SPACE BS) for each erased character: the first
    /// BS moves the cursor back, the SPACE overwrites with background, the
    /// second BS repositions ready for new input.
    pub fn backspace(&mut self, font_manager: &mut FontManager, surface: &mut FramebufferSurface) {
        if self.cursor_col == 0 {
            return; // already at left margin — nothing to erase
        }
        self.cursor_col = self.cursor_col.min(self.columns) - 1;
        let index = self.cell_index(self.cursor_row, self.cursor_col);
        self.screen[index] = BLANK;
        self.paint_cell(self.cursor_row, self.cursor_col, BLANK, false, font_manager, surface);
    }

    /// Draw a block cursor: the cell under it with its colors swapped, as
    /// the macOS Terminal does. Nothing while the view is in the scrollback.
    pub fn draw_cursor(&mut self, font_manager: &mut FontManager, surface: &mut FramebufferSurface) {
        if self.view_offset == 0 {
            let (row, col) = self.cursor_cell();
            let cell = self.screen[self.cell_index(row, col)];
            self.paint_cell(row, col, cell, true, font_manager, surface);
        }
    }

    /// Erase the block cursor by painting the cell under it normally.
    pub fn erase_cursor(&mut self, font_manager: &mut FontManager, surface: &mut FramebufferSurface) {
        if self.view_offset == 0 {
            let (row, col) = self.cursor_cell();
            let cell = self.screen[self.cell_index(row, col)];
            self.paint_cell(row, col, cell, false, font_manager, surface);
        }
    }

    /// Clear the entire screen and reset the cursor to the home position.
    ///
    /// Called when the ANSI escape sequence `ESC[2J` is received. The
    /// cleared lines do not go to the scrollback (as in xterm).
    pub fn clear_screen(&mut self, surface: &mut FramebufferSurface) {
        surface.fill_rect(0, 0, surface.width, surface.height,
            DEFAULT_BACKGROUND.r, DEFAULT_BACKGROUND.g, DEFAULT_BACKGROUND.b);
        self.cursor_row = 0;
        self.cursor_col = 0;
        self.screen.fill(BLANK);
    }

    /// `ESC[?1049h`: save the main screen and cursor, then show a blank
    /// alternate screen. A full-screen program (`edit`, `less`) draws there,
    /// so the shell's screen survives it. A second `h` saves nothing: the
    /// main screen is already put away.
    pub fn enter_alternate_screen(&mut self, surface: &mut FramebufferSurface) {
        if self.saved_screen.is_some() {
            return;
        }
        self.saved_screen = Some(SavedScreen {
            cells: self.screen.clone(),
            cursor_row: self.cursor_row,
            cursor_col: self.cursor_col,
        });
        self.clear_screen(surface);
    }

    /// `ESC[?1049l`: put back the main screen saved by
    /// `enter_alternate_screen` and repaint it, with the cursor where it was.
    /// Without a saved screen it does nothing, like xterm.
    pub fn leave_alternate_screen(&mut self, font_manager: &mut FontManager, surface: &mut FramebufferSurface) {
        let Some(saved) = self.saved_screen.take() else { return };
        self.screen = saved.cells;
        self.cursor_row = saved.cursor_row;
        self.cursor_col = saved.cursor_col;
        self.repaint(font_manager, surface);
    }

    /// Erase from the cursor to the end of the current line.
    ///
    /// Called when the ANSI escape sequence `ESC[K` is received.
    pub fn erase_to_end_of_line(&mut self, surface: &mut FramebufferSurface) {
        let start = self.cell_index(self.cursor_row, 0) + self.cursor_col.min(self.columns) as usize;
        let end = self.cell_index(self.cursor_row, 0) + self.columns as usize;
        self.screen[start..end].fill(BLANK);
        let x = self.cell_x(self.cursor_col);
        surface.fill_rect(x, self.cell_y(self.cursor_row), surface.width.saturating_sub(x), self.line_height,
            DEFAULT_BACKGROUND.r, DEFAULT_BACKGROUND.g, DEFAULT_BACKGROUND.b);
    }

    /// Move the cursor forward (right) by `count` cells, to the last
    /// column at most (`ESC[<n>C`).
    pub fn cursor_forward(&mut self, count: u32) {
        self.cursor_col = self.cursor_col.saturating_add(count).min(self.columns - 1);
    }

    /// Move the cursor backward (left) by `count` cells (`ESC[<n>D`).
    pub fn cursor_backward(&mut self, count: u32) {
        self.cursor_col = self.cursor_col.min(self.columns).saturating_sub(count);
    }

    /// Move cursor to a new line, scrolling the text area if at the last row.
    ///
    /// Only whole rows are drawn: the text area is `rows` cells high from the
    /// top margin, and scrolling moves exactly that area, so the pixels left
    /// below the last row (height not a multiple of the cell) stay blank.
    /// On the main screen the row that leaves the top goes to the
    /// scrollback; the alternate screen has none (as in xterm).
    pub fn newline(&mut self, surface: &mut FramebufferSurface) {
        self.cursor_col = 0;
        if self.cursor_row + 1 < self.rows {
            self.cursor_row += 1;
            return;
        }
        if self.saved_screen.is_none() {
            self.scrollback.push(&self.screen[..self.columns as usize]);
        }
        surface.scroll_up(self.margin_top, self.rows * self.line_height, self.line_height);
        self.screen.copy_within(self.columns as usize.., 0);
        let last_row = self.cell_index(self.rows - 1, 0);
        self.screen[last_row..].fill(BLANK);
    }

    // -----------------------------------------------------------------------
    // Scrollback view
    // -----------------------------------------------------------------------

    /// True when the live screen is shown (not the scrollback).
    pub fn is_live(&self) -> bool {
        self.view_offset == 0
    }

    /// Shift-PgUp: show one screen further back. Nothing on the alternate
    /// screen, which has no scrollback.
    pub fn page_up(&mut self, font_manager: &mut FontManager, surface: &mut FramebufferSurface) {
        let offset = (self.view_offset + self.rows as usize).min(self.scrollback.len());
        self.move_view(offset, font_manager, surface);
    }

    /// Shift-PgDn: show one screen further forward, at most the live screen.
    pub fn page_down(&mut self, font_manager: &mut FontManager, surface: &mut FramebufferSurface) {
        let offset = self.view_offset.saturating_sub(self.rows as usize);
        self.move_view(offset, font_manager, surface);
    }

    /// Show the live screen again (any other key, or new output).
    pub fn return_to_live(&mut self, font_manager: &mut FontManager, surface: &mut FramebufferSurface) {
        self.move_view(0, font_manager, surface);
    }

    fn move_view(&mut self, offset: usize, font_manager: &mut FontManager, surface: &mut FramebufferSurface) {
        if self.saved_screen.is_some() || offset == self.view_offset {
            return;
        }
        self.view_offset = offset;
        self.repaint(font_manager, surface);
    }

    /// Paint every row of the view from the cells. With the view moved
    /// back by `view_offset` lines, the top `view_offset` rows come from the
    /// scrollback (the newest line just above the live screen's first row)
    /// and the live screen fills the rest. Cells are painted row by row,
    /// left to right, the order in which `draw_char` first drew them, so
    /// the pixels come back the same.
    fn repaint(&mut self, font_manager: &mut FontManager, surface: &mut FramebufferSurface) {
        surface.fill_rect(0, 0, surface.width, surface.height,
            DEFAULT_BACKGROUND.r, DEFAULT_BACKGROUND.g, DEFAULT_BACKGROUND.b);
        let offset = self.view_offset;
        for row in 0..self.rows {
            for col in 0..self.columns {
                let cell = if (row as usize) < offset {
                    self.scrollback.line(offset - 1 - row as usize).map_or(BLANK, |line| line[col as usize])
                } else {
                    self.screen[self.cell_index(row - offset as u32, col)]
                };
                self.paint_cell(row, col, cell, false, font_manager, surface);
            }
        }
    }

    // -----------------------------------------------------------------------
    // Internal helpers
    // -----------------------------------------------------------------------

    fn cell_index(&self, row: u32, col: u32) -> usize {
        (row * self.columns + col) as usize
    }

    fn cell_x(&self, col: u32) -> u32 {
        self.margin_left + col * self.cell_width
    }

    fn cell_y(&self, row: u32) -> u32 {
        self.margin_top + row * self.line_height
    }

    /// The cell the cursor is drawn on: during a deferred wrap, the last
    /// column.
    fn cursor_cell(&self) -> (u32, u32) {
        (self.cursor_row, self.cursor_col.min(self.columns - 1))
    }

    fn draw_char(&mut self, character: char, font_manager: &mut FontManager, surface: &mut FramebufferSurface) {
        // Deferred wrap (as on a VT100): a character written in the last
        // column leaves the cursor past it, so a full last row does not
        // scroll; the next character wraps first.
        if self.cursor_col >= self.columns {
            self.newline(surface);
        }
        let cell = Cell {
            character,
            foreground: self.pen_foreground,
            background: self.pen_background,
            bold: self.pen_bold,
        };
        let index = self.cell_index(self.cursor_row, self.cursor_col);
        self.screen[index] = cell;
        self.paint_cell(self.cursor_row, self.cursor_col, cell, false, font_manager, surface);
        self.cursor_col += 1;
    }

    /// Paint `cell` at screen position (row, col), colors swapped when
    /// `inverted` (the cursor). The glyph bitmap does not cover the whole
    /// cell: the cell is filled with the background first so nothing of the
    /// previous character survives.
    fn paint_cell(
        &mut self,
        row: u32,
        col: u32,
        cell: Cell,
        inverted: bool,
        font_manager: &mut FontManager,
        surface: &mut FramebufferSurface,
    ) {
        let (foreground, background) = if inverted {
            (cell.background, cell.foreground)
        } else {
            (cell.foreground, cell.background)
        };
        let (x, y) = (self.cell_x(col), self.cell_y(row));
        surface.fill_rect(x, y, self.cell_width, self.line_height, background.r, background.g, background.b);
        if cell.character == ' ' {
            return;
        }
        let font = if cell.bold { self.bold_font(font_manager) } else { self.regular_font };
        let ascender = font_manager.ascender_pixels(font, self.point_size);
        if let Some(bitmap) = font_manager.rasterize(font, cell.character, self.point_size) {
            let glyph_x = (x as i32 + bitmap.x_offset).max(0) as u32;
            let glyph_top = (y as i32 + ascender as i32 - bitmap.y_offset - bitmap.height as i32 + 1).max(0) as u32;
            surface.draw_bitmap(
                glyph_x, glyph_top,
                &bitmap.coverage, bitmap.width, bitmap.height,
                foreground.r, foreground.g, foreground.b,
                background.r, background.g, background.b,
            );
        }
    }

    /// The bold face, loaded on first use; the regular face if there is
    /// none. Loading parses a TrueType file, so it is not done at start
    /// for a screen that may never show bold text.
    fn bold_font(&mut self, font_manager: &mut FontManager) -> FontId {
        let regular = self.regular_font;
        *self.bold_font.get_or_insert_with(|| {
            font_manager.load_font(FONT_FAMILY, FontVariant { weight: FontWeight::Bold, style: FontStyle::Normal }).ok()
        }).as_ref().unwrap_or(&regular)
    }
}
