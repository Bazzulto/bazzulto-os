// sh-tests/tests/line_layout.rs — unit tests for sh/line_layout.rs: the
// prompt's width and the cursor moves of a line that wraps.

extern crate alloc;

#[path = "../../sh/src/line_layout.rs"]
mod line_layout;

use line_layout::{ends_in_deferred_wrap, motion, prompt_width};

fn moves(from: usize, to: usize, columns: usize) -> String {
    String::from_utf8(motion(from, to, columns)).unwrap().replace('\x1b', "ESC")
}

#[test]
fn prompt_width_skips_escapes_and_earlier_rows() {
    assert_eq!(prompt_width("$ "), 2);
    assert_eq!(prompt_width("\x1b[32muser\x1b[m$ "), 6);
    assert_eq!(prompt_width("first row\n> "), 2);
    assert_eq!(prompt_width(""), 0);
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
