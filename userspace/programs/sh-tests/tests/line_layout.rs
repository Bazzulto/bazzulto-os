// sh-tests/tests/line_layout.rs — unit tests for sh/line_layout.rs: the
// prompt's width and the cursor moves of a line that wraps.

extern crate alloc;

#[path = "../../sh/src/line_layout.rs"]
mod line_layout;

use line_layout::{ends_in_deferred_wrap, motion, prompt_cells, prompt_sp, top_after_drawing, window_top};

fn prompt_width(prompt: &str) -> usize {
    prompt_cells(prompt).len()
}

fn moves(from: usize, to: usize, columns: usize) -> String {
    String::from_utf8(motion(from, to, columns)).unwrap().replace('\x1b', "ESC")
}

#[test]
fn prompt_width_skips_escapes_and_earlier_rows() {
    assert_eq!(prompt_width("$ "), 2);
    assert_eq!(prompt_width("\x1b[32muser\x1b[m$ "), 6);
    assert_eq!(prompt_width("first row\n> "), 2);
    assert_eq!(prompt_width(""), 0);
    assert_eq!(prompt_cells("\x1b[1mé\x1b[m> "), vec!['é', '>', ' ']);
}

#[test]
fn prompt_sp_fills_exactly_one_row_then_returns() {
    // The marker and the spaces take `columns` cells: from column 0 they
    // end in the deferred wrap of the same row; from any other column they
    // wrap onto the next one. ESC[G and ESC[K then start that row clean.
    let bytes = String::from_utf8(prompt_sp(10)).unwrap();
    assert_eq!(bytes, "\x1b[1;7m%\x1b[22;27m         \x1b[G\x1b[K");
    assert_eq!(prompt_width(&bytes[..bytes.len() - 6]), 10);
}

#[test]
fn top_is_known_once_the_line_outgrows_the_screen() {
    // A screen 5 rows high: a line whose end is on its row 4 still fits.
    assert_eq!(top_after_drawing(None, 4, 5), None);
    // Its end on row 5: the screen scrolled once, row 1 is on top.
    assert_eq!(top_after_drawing(None, 5, 5), Some(1));
    // Once known, drawing further down scrolls it, drawing above does not.
    assert_eq!(top_after_drawing(Some(1), 8, 5), Some(4));
    assert_eq!(top_after_drawing(Some(4), 6, 5), Some(4));
}

#[test]
fn window_scrolls_the_least_to_show_a_row() {
    // Rows 4..9 on a screen 5 rows high.
    assert_eq!(window_top(4, 1, 5), 1);
    assert_eq!(window_top(4, 0, 5), 0);
    assert_eq!(window_top(4, 9, 5), 5);
    assert_eq!(window_top(4, 12, 5), 8);
}

#[test]
fn same_row_moves_only_the_column() {
    assert_eq!(moves(5, 9, 10), "ESC[4C");
    assert_eq!(moves(9, 2, 10), "ESC[7D");
    assert_eq!(moves(4, 4, 10), "");
}

#[test]
fn moves_across_the_wrap() {
    // Offset 10 is the first column of the second row, 9 the last of the first.
    assert_eq!(moves(10, 9, 10), "ESC[1AESC[9C");
    assert_eq!(moves(9, 10, 10), "ESC[1BESC[9D");
    // Home from the third row: two rows up, back to the prompt's column 2.
    assert_eq!(moves(25, 2, 10), "ESC[2AESC[3D");
    // End of a line of three rows from its start.
    assert_eq!(moves(2, 27, 10), "ESC[2BESC[5C");
}

#[test]
fn deferred_wrap_at_each_right_margin_only() {
    assert!(!ends_in_deferred_wrap(0, 10));
    assert!(!ends_in_deferred_wrap(9, 10));
    assert!(ends_in_deferred_wrap(10, 10));
    assert!(ends_in_deferred_wrap(30, 10));
    assert!(!ends_in_deferred_wrap(31, 10));
}
