//! TextRenderer — the terminal's text grid, drawn onto a FramebufferSurface
//! using FontManager.
//!
//! # Separation of concerns
//!
//!   FontManager   → rasterizes fonts → produces coverage bitmaps
//!   TextRenderer  → keeps the grid of cells, the cursor, the alternate
//!                   screen and scrollback, and brings the pixels up to date
//!   FramebufferSurface → writes pixels to the framebuffer
//!
//! The display driver never sees character data — only bitmaps.
//!
//! # The grid
//!
//! The screen is `rows × columns` cells of `cell_width × line_height`
//! pixels, starting `margin_left`/`margin_top` pixels from the corner. Each
//! `Cell` remembers its character and how it is drawn (colors, bold). The
//! cursor is a (row, column) position; column `columns` (one past the last)
//! is the "deferred wrap" state described in `draw_char`.
//!
//! # Drawing is deferred
//!
//! The operations (`draw_str`, `newline`, `clear_screen`, the alternate
//! screen, the scrollback view...) change only the cells. The pixels are
//! brought up to date by `flush`, which `render_loop` calls once it has
//! drawn everything that was waiting in the pipes:
//!
//! ```text
//!   bytes ──> draw_str / newline / erase ... ──> screen (cells)
//!                                                   │
//!   flush:  for each cell on view, cursor applied ──┤
//!           shown[i] == wanted?  skip               │
//!           otherwise  blit its image  ─────────────┴──> framebuffer
//! ```
//!
//! `shown` records what each cell position shows on the framebuffer right
//! now, so `flush` paints only the cells that changed. A screen of output
//! that scrolled is moved with one pixel copy (`pending_scroll`), not
//! painted again. Leaving the alternate screen or paging through the
//! scrollback repaints only the cells that differ, and a `cat` of a big
//! file scrolls once per batch instead of once per line.
//!
//! Each cell is painted by copying its image, rendered once per (character,
//! bold, foreground, background) and kept in `cell_images`: the glyph
//! coverage blended between the two colors and packed in the framebuffer's
//! pixel format. Painting a cell is `line_height` row copies; no color is
//! blended or packed per pixel once the image exists. The cache holds two
//! screens of images and drops the least recently used first
//! (`cell_image_cache.rs`).
//!
//! # Rows continued by a wrap
//!
//! `wrapped[r]` is true when row `r` was started by the deferred wrap
//! (`draw_char`), not by a newline: it continues the text of row `r - 1`.
//! A backspace at the left margin of such a row goes back to the last
//! column of the row above (`backspace`), so the kernel's cooked-mode echo
//! of an erase (`BS SPACE BS`) undoes a character that wrapped. On a row
//! that a newline started, the left margin stops it, as on a VT100.

use alloc::vec;
use alloc::vec::Vec;
use bazzulto_display::font_manager::{FontId, FontManager, FontStyle, FontVariant, FontWeight};
use crate::cell_image_cache::{capacity_for_screen, CellImageCache};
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

/// What a cell image is rendered from: character, bold, foreground and
/// background as 0xRRGGBB.
type CellImageKey = (char, bool, u32, u32);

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
    /// The background erased cells take (`sgr::Attributes::erase_background`).
    pen_erase_background: Color,
    /// The cells, row by row: cell (r, c) is `screen[r * columns + c]`.
    screen: Vec<Cell>,
    /// One flag per row: started by a wrap (module comment, "Rows
    /// continued by a wrap").
    wrapped: Vec<bool>,
    /// The main screen, kept while a full-screen program draws on the
    /// alternate screen (`ESC[?1049h` ... `ESC[?1049l`). `None` on the main
    /// screen.
    saved_screen: Option<SavedScreen>,
    /// Lines that scrolled off the top of the main screen.
    scrollback: Scrollback<Cell>,
    /// How many lines the view is moved back into the scrollback; 0 shows
    /// the live screen.
    view_offset: usize,
    /// What each cell position shows on the framebuffer, as painted (the
    /// cursor's colors swapped); `None` when it is not known, which makes
    /// `flush` paint it.
    shown: Vec<Option<Cell>>,
    /// Lines the live screen scrolled since the last `flush`, which moves
    /// the pixels by as much before it compares cells. Only a shortcut:
    /// setting it to 0 makes `flush` paint the changed cells instead.
    pending_scroll: u32,
    /// Rendered cells (module comment), keyed by `CellImageKey`.
    cell_images: CellImageCache<CellImageKey, Vec<u8>>,
}

/// What `ESC[?1049h` saves and `ESC[?1049l` puts back: the cells and the
/// cursor, as xterm's DECSC/DECRC pair does. The SGR state belongs to the
/// streams (`main.rs`), not to the screen, and is not part of it.
struct SavedScreen {
    cells: Vec<Cell>,
    wrapped: Vec<bool>,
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
        let cells = (rows * columns) as usize;
        let image_bytes = (cell_width * line_height) as usize * surface.format().bytes_per_pixel;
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
            pen_erase_background: DEFAULT_BACKGROUND,
            screen: vec![BLANK; cells],
            wrapped: vec![false; rows as usize],
            saved_screen: None,
            scrollback: Scrollback::for_screens(scrollback_screens, rows as usize, columns as usize, BLANK),
            view_offset: 0,
            shown: vec![None; cells],
            pending_scroll: 0,
            cell_images: CellImageCache::new(capacity_for_screen(rows as usize, columns as usize, image_bytes)),
        }
    }

    /// Text grid on screen, as (rows, columns).
    pub fn grid_size(&self) -> (u32, u32) {
        (self.rows, self.columns)
    }

    /// Colors and weight of the characters drawn from now on, and the
    /// background of the cells erased from now on.
    pub fn set_pen(&mut self, foreground: Color, background: Color, bold: bool, erase_background: Color) {
        self.pen_foreground = foreground;
        self.pen_background = background;
        self.pen_bold = bold;
        self.pen_erase_background = erase_background;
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
    pub fn draw_str(&mut self, text: &str) {
        for character in text.chars() {
            match character {
                '\n' => self.newline(),
                '\x08' => self.backspace(),
                _ => self.draw_char(character),
            }
        }
    }

    /// Move the cursor back by one cell and erase that cell.
    ///
    /// Called when a BS (0x08) byte is received.  The TTY line discipline
    /// echoes `\x08 \x08` (BS SPACE BS) for each erased character: the first
    /// BS moves the cursor back, the SPACE overwrites with background, the
    /// second BS repositions ready for new input.
    ///
    /// At the left margin of a row that a wrap started, the cell before is
    /// the last one of the row above (module comment, "Rows continued by a
    /// wrap"): the SPACE then leaves the cursor in the deferred wrap, and
    /// the second BS brings it back onto that last column.
    pub fn backspace(&mut self) {
        if self.cursor_col == 0 {
            if self.cursor_row == 0 || !self.wrapped[self.cursor_row as usize] {
                return; // the left margin of a line: nothing before it
            }
            self.cursor_row -= 1;
            self.cursor_col = self.columns;
        }
        self.cursor_col = self.cursor_col.min(self.columns) - 1;
        let index = self.cell_index(self.cursor_row, self.cursor_col);
        self.screen[index] = self.erased_cell();
    }

    /// Clear the entire screen and reset the cursor to the home position.
    ///
    /// Called when the ANSI escape sequence `ESC[2J` is received. The
    /// cleared lines do not go to the scrollback (as in xterm). The cells
    /// take the current background (BCE, `erased_cell`).
    pub fn clear_screen(&mut self) {
        self.cursor_row = 0;
        self.cursor_col = 0;
        let erased = self.erased_cell();
        self.screen.fill(erased);
        self.wrapped.fill(false);
        self.pending_scroll = 0;
    }

    /// `ESC[?1049h`: save the main screen and cursor, then show a blank
    /// alternate screen. A full-screen program (`edit`, `less`) draws there,
    /// so the shell's screen survives it. A second `h` saves nothing: the
    /// main screen is already put away.
    pub fn enter_alternate_screen(&mut self) {
        if self.saved_screen.is_some() {
            return;
        }
        self.saved_screen = Some(SavedScreen {
            cells: self.screen.clone(),
            wrapped: self.wrapped.clone(),
            cursor_row: self.cursor_row,
            cursor_col: self.cursor_col,
        });
        self.clear_screen();
    }

    /// `ESC[?1049l`: put back the main screen saved by
    /// `enter_alternate_screen`, with the cursor where it was. Without a
    /// saved screen it does nothing, like xterm. The next `flush` paints
    /// the cells that differ from the alternate screen.
    pub fn leave_alternate_screen(&mut self) {
        let Some(saved) = self.saved_screen.take() else { return };
        self.screen = saved.cells;
        self.wrapped = saved.wrapped;
        self.cursor_row = saved.cursor_row;
        self.cursor_col = saved.cursor_col;
        self.pending_scroll = 0;
    }

    /// Erase from the cursor to the end of the current line, in the
    /// current background (BCE).
    ///
    /// Called when the ANSI escape sequence `ESC[K` is received.
    pub fn erase_to_end_of_line(&mut self) {
        let start = self.cell_index(self.cursor_row, 0) + self.cursor_col.min(self.columns) as usize;
        let end = self.cell_index(self.cursor_row, 0) + self.columns as usize;
        let erased = self.erased_cell();
        self.screen[start..end].fill(erased);
    }

    /// Erase from the cursor to the end of the screen (`ESC[J`,
    /// `ESC[0J`): the rest of the cursor's row as `ESC[K` does, then every
    /// row below. The cursor does not move.
    pub fn erase_below(&mut self) {
        self.erase_to_end_of_line();
        let start = self.cell_index(self.cursor_row + 1, 0);
        let erased = self.erased_cell();
        self.screen[start..].fill(erased);
        self.wrapped[self.cursor_row as usize + 1..].fill(false);
    }

    /// Erase from the top of the screen to the cursor, its cell included
    /// (`ESC[1J`). The cursor does not move.
    pub fn erase_above(&mut self) {
        let end = self.cell_index(self.cursor_row, 0) + (self.cursor_col + 1).min(self.columns) as usize;
        let erased = self.erased_cell();
        self.screen[..end].fill(erased);
    }

    /// Move the cursor up `count` rows, to the top row at most, in the
    /// same column (`ESC[<n>A`). It never scrolls. Like every cursor
    /// movement, it ends a deferred wrap: the cursor stays on the last
    /// column, as in xterm.
    pub fn cursor_up(&mut self, count: u32) {
        self.cursor_row = self.cursor_row.saturating_sub(count);
        self.cursor_col = self.cursor_col.min(self.columns - 1);
    }

    /// Move the cursor down `count` rows, to the bottom row at most, in
    /// the same column (`ESC[<n>B`). It never scrolls.
    pub fn cursor_down(&mut self, count: u32) {
        self.cursor_row = self.cursor_row.saturating_add(count).min(self.rows - 1);
        self.cursor_col = self.cursor_col.min(self.columns - 1);
    }

    /// Move the cursor to 1-based column `column` of its row, clamped to
    /// the grid (`ESC[<n>G`).
    pub fn cursor_to_column(&mut self, column: u32) {
        self.cursor_col = column.saturating_sub(1).min(self.columns - 1);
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
    /// scrollback; the alternate screen has none (as in xterm). The row
    /// that comes in at the bottom takes the current background (BCE).
    pub fn newline(&mut self) {
        self.cursor_col = 0;
        if self.cursor_row + 1 < self.rows {
            self.cursor_row += 1;
            self.wrapped[self.cursor_row as usize] = false;
            return;
        }
        if self.saved_screen.is_none() {
            self.scrollback.push(&self.screen[..self.columns as usize]);
        }
        self.screen.copy_within(self.columns as usize.., 0);
        self.wrapped.copy_within(1.., 0);
        self.wrapped[self.rows as usize - 1] = false;
        let last_row = self.cell_index(self.rows - 1, 0);
        let erased = self.erased_cell();
        self.screen[last_row..].fill(erased);
        self.pending_scroll = self.pending_scroll.saturating_add(1);
    }

    // -----------------------------------------------------------------------
    // Scrollback view
    // -----------------------------------------------------------------------

    /// Shift-PgUp: show one screen further back. Nothing on the alternate
    /// screen, which has no scrollback.
    pub fn page_up(&mut self) {
        let offset = (self.view_offset + self.rows as usize).min(self.scrollback.len());
        self.move_view(offset);
    }

    /// Shift-PgDn: show one screen further forward, at most the live screen.
    pub fn page_down(&mut self) {
        let offset = self.view_offset.saturating_sub(self.rows as usize);
        self.move_view(offset);
    }

    /// Show the live screen again (any other key, or new output).
    pub fn return_to_live(&mut self) {
        self.move_view(0);
    }

    fn move_view(&mut self, offset: usize) {
        if self.saved_screen.is_some() || offset == self.view_offset {
            return;
        }
        self.view_offset = offset;
        self.pending_scroll = 0;
    }

    // -----------------------------------------------------------------------
    // Bringing the pixels up to date
    // -----------------------------------------------------------------------

    /// Paint every cell of the view that differs from what the framebuffer
    /// shows (`shown`), with the cursor drawn when `show_cursor` (a block:
    /// the cell under it with its colors swapped, as the macOS Terminal
    /// does; never while the view is in the scrollback).
    ///
    /// The view: with the view moved back by `view_offset` lines, the top
    /// `view_offset` rows come from the scrollback (the newest line just
    /// above the live screen's first row) and the live screen fills the
    /// rest.
    pub fn flush(&mut self, show_cursor: bool, font_manager: &mut FontManager, surface: &mut FramebufferSurface) {
        let columns = self.columns as usize;
        if self.pending_scroll > 0 {
            // The rows that are still on screen move up with one copy; the
            // rows they leave behind are unknown and get painted below.
            let lines = self.pending_scroll.min(self.rows);
            surface.scroll_up(self.margin_top, self.rows * self.line_height, lines * self.line_height);
            self.shown.copy_within(lines as usize * columns.., 0);
            let vacated = (self.rows - lines) as usize * columns;
            self.shown[vacated..].fill(None);
            self.pending_scroll = 0;
        }
        let offset = self.view_offset;
        let cursor = if show_cursor && offset == 0 { Some(self.cursor_cell()) } else { None };
        for row in 0..self.rows {
            for col in 0..self.columns {
                let mut cell = if (row as usize) < offset {
                    self.scrollback.line(offset - 1 - row as usize).map_or(BLANK, |line| line[col as usize])
                } else {
                    self.screen[self.cell_index(row - offset as u32, col)]
                };
                if cursor == Some((row, col)) {
                    core::mem::swap(&mut cell.foreground, &mut cell.background);
                }
                let index = self.cell_index(row, col);
                if self.shown[index] != Some(cell) {
                    self.paint_cell(row, col, cell, font_manager, surface);
                    self.shown[index] = Some(cell);
                }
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

    /// What an erased cell becomes: a space in the current background, as
    /// xterm's background color erase (BCE) does. The foreground is the
    /// terminal's, so the cursor on an erased cell is a white block.
    fn erased_cell(&self) -> Cell {
        Cell { background: self.pen_erase_background, ..BLANK }
    }

    fn draw_char(&mut self, character: char) {
        // Deferred wrap (as on a VT100): a character written in the last
        // column leaves the cursor past it, so a full last row does not
        // scroll; the next character wraps first.
        if self.cursor_col >= self.columns {
            self.newline();
            self.wrapped[self.cursor_row as usize] = true;
        }
        let cell = Cell {
            character,
            foreground: self.pen_foreground,
            background: self.pen_background,
            bold: self.pen_bold,
        };
        let index = self.cell_index(self.cursor_row, self.cursor_col);
        self.screen[index] = cell;
        self.cursor_col += 1;
    }

    /// Paint `cell` at screen position (row, col) by copying its image.
    fn paint_cell(&mut self, row: u32, col: u32, cell: Cell, font_manager: &mut FontManager, surface: &mut FramebufferSurface) {
        let key = (cell.character, cell.bold, rgb(cell.foreground), rgb(cell.background));
        if self.cell_images.get(&key).is_none() {
            let image = self.render_cell(cell, font_manager, surface);
            self.cell_images.insert(key, image);
        }
        let (x, y) = (self.cell_x(col), self.cell_y(row));
        if let Some(image) = self.cell_images.peek(&key) {
            surface.blit(x, y, self.cell_width, self.line_height, image);
        }
    }

    /// The pixels of one cell, packed for the framebuffer: the background,
    /// with the glyph's coverage blended over it in the foreground color.
    /// The glyph is cut to the cell, so a cell never draws on its
    /// neighbours and painting cells in any order gives the same pixels.
    fn render_cell(&mut self, cell: Cell, font_manager: &mut FontManager, surface: &FramebufferSurface) -> Vec<u8> {
        let format = *surface.format();
        let bytes_per_pixel = format.bytes_per_pixel;
        let (width, height) = (self.cell_width as i32, self.line_height as i32);
        let background = format.pack(cell.background.r, cell.background.g, cell.background.b);
        let mut image = vec![0u8; (width * height) as usize * bytes_per_pixel];
        for pixel in image.chunks_exact_mut(bytes_per_pixel) {
            format.store(pixel, background);
        }
        if cell.character == ' ' {
            return image;
        }
        let font = if cell.bold { self.bold_font(font_manager) } else { self.regular_font };
        let ascender = font_manager.ascender_pixels(font, self.point_size) as i32;
        let Some(bitmap) = font_manager.rasterize(font, cell.character, self.point_size) else { return image };
        // Where the bitmap's top-left corner falls inside the cell.
        let left = bitmap.x_offset;
        let top = ascender - bitmap.y_offset - bitmap.height as i32 + 1;
        for bitmap_row in 0..bitmap.height as i32 {
            let y = top + bitmap_row;
            if y < 0 || y >= height {
                continue;
            }
            for bitmap_col in 0..bitmap.width as i32 {
                let x = left + bitmap_col;
                let coverage = bitmap.coverage[(bitmap_row * bitmap.width as i32 + bitmap_col) as usize];
                if x < 0 || x >= width || coverage == 0 {
                    continue;
                }
                let color = blend(coverage, cell.foreground, cell.background);
                let start = (y * width + x) as usize * bytes_per_pixel;
                format.store(&mut image[start..start + bytes_per_pixel], format.pack(color.r, color.g, color.b));
            }
        }
        image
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

fn rgb(color: Color) -> u32 {
    (color.r as u32) << 16 | (color.g as u32) << 8 | color.b as u32
}

// ---------------------------------------------------------------------------
// Alpha blending (coverage × foreground + (1−coverage) × background)
// ---------------------------------------------------------------------------

/// Blend: `sharpened_coverage/255 × fg + (1 − sharpened_coverage/255) × bg`.
///
/// fontdue outputs linear greyscale coverage (0=transparent, 255=opaque).
/// On a low-DPI framebuffer the mid-grey anti-alias pixels look blurry, so we
/// apply a "screen"-mode sharpening curve before blending:
///
///   sharpened = 2c − c²/255     (equivalent to 1 − (1−c)²)
///
/// This maps:  0→0, 64→112, 128→192, 192→240, 255→255
/// Mid-grey values are pushed toward white, tightening the glyph edge and
/// reducing the blurry halo without eliminating anti-aliasing entirely.
///
/// Uses integer arithmetic only — no floating-point. Runs only when a cell
/// image is rendered, never when one is painted.
fn blend(coverage: u8, foreground: Color, background: Color) -> Color {
    let c = coverage as u32;
    let alpha = ((2 * c * 255 - c * c) / 255).min(255);
    let inverse = 255 - alpha;
    let mix = |f: u8, b: u8| ((f as u32 * alpha + b as u32 * inverse) / 255) as u8;
    Color {
        r: mix(foreground.r, background.r),
        g: mix(foreground.g, background.g),
        b: mix(foreground.b, background.b),
    }
}
