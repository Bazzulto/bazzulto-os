// bzdisplayd-tests/tests/scrollback.rs — the scrollback ring and its size
// (bzdisplayd/src/scrollback.rs).

extern crate alloc;

#[path = "../../bzdisplayd/src/scrollback.rs"]
mod scrollback;

use scrollback::*;

/// A line of `columns` cells all equal to `value`.
fn line(value: u32, columns: usize) -> Vec<u32> {
    vec![value; columns]
}

#[test]
fn capacity_is_screens_times_rows() {
    // 3 screens of 4 rows: 12 lines, whatever the column count.
    let mut buffer = Scrollback::for_screens(3, 4, 5, 0u32);
    for value in 1..=20 {
        buffer.push(&line(value, 5));
    }
    assert_eq!(buffer.len(), 12);
    assert_eq!(buffer.line(0), Some(&line(20, 5)[..]));
    assert_eq!(buffer.line(11), Some(&line(9, 5)[..]));
    assert_eq!(buffer.line(12), None);
}

#[test]
fn newest_first_before_the_ring_is_full() {
    let mut buffer = Scrollback::for_screens(2, 2, 3, 0u32);
    assert_eq!(buffer.len(), 0);
    assert_eq!(buffer.line(0), None);
    buffer.push(&line(1, 3));
    buffer.push(&line(2, 3));
    assert_eq!(buffer.len(), 2);
    assert_eq!(buffer.line(0), Some(&line(2, 3)[..]));
    assert_eq!(buffer.line(1), Some(&line(1, 3)[..]));
    assert_eq!(buffer.line(2), None);
}

#[test]
fn wrapping_keeps_order_at_every_step() {
    let mut buffer = Scrollback::for_screens(1, 4, 2, 0u32);
    for value in 1..=11u32 {
        buffer.push(&line(value, 2));
        let stored = buffer.len();
        assert_eq!(stored, (value as usize).min(4));
        for age in 0..stored {
            assert_eq!(buffer.line(age), Some(&line(value - age as u32, 2)[..]), "after {} pushes, age {}", value, age);
        }
    }
}

#[test]
fn a_longer_line_is_cut_to_the_width() {
    let mut buffer = Scrollback::for_screens(1, 2, 3, 0u32);
    buffer.push(&[1, 2, 3, 4, 5]);
    assert_eq!(buffer.line(0), Some(&[1, 2, 3][..]));
}

#[test]
fn zero_screens_stores_nothing() {
    let mut buffer = Scrollback::for_screens(0, 40, 80, 0u32);
    buffer.push(&line(1, 80));
    assert_eq!(buffer.len(), 0);
    assert_eq!(buffer.line(0), None);
}

#[test]
fn configuration_value() {
    assert_eq!(screens_from_config(""), DEFAULT_SCREENS);
    assert_eq!(screens_from_config("scrollback_screens = 3\n"), 3);
    assert_eq!(screens_from_config("# comment\nscrollback_screens = \"25\"  # pages\n"), 25);
    assert_eq!(screens_from_config("other = 1\nscrollback_screens=0"), 0);
    assert_eq!(screens_from_config("scrollback_screens = many"), DEFAULT_SCREENS);
    assert_eq!(screens_from_config("scrollback_screens = 100000"), MAX_SCREENS);
    assert_eq!(screens_from_config("# scrollback_screens = 4"), DEFAULT_SCREENS);
}
