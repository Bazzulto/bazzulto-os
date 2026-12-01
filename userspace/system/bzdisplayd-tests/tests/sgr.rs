// bzdisplayd-tests/tests/sgr.rs — SGR parameters and the colors they give
// (bzdisplayd/src/sgr.rs).

#[path = "../../bzdisplayd/src/sgr.rs"]
#[allow(dead_code)]
mod sgr;

use sgr::*;

fn after(parameters: &str) -> Attributes {
    let mut attributes = Attributes::RESET;
    attributes.apply(parameters.as_bytes());
    attributes
}

#[test]
fn foreground_and_background_numbers_pick_the_palette() {
    assert_eq!(after("31").foreground, Ink::Palette(1));
    assert_eq!(after("37").foreground, Ink::Palette(7));
    assert_eq!(after("90").foreground, Ink::Palette(8));
    assert_eq!(after("97").foreground, Ink::Palette(15));
    assert_eq!(after("40").background, Ink::Palette(0));
    assert_eq!(after("44").background, Ink::Palette(4));
    assert_eq!(after("100").background, Ink::Palette(8));
    assert_eq!(after("107").background, Ink::Palette(15));
}

#[test]
fn combined_parameters_apply_left_to_right() {
    let attributes = after("1;31;44");
    assert!(attributes.bold);
    assert_eq!(attributes.foreground, Ink::Palette(1));
    assert_eq!(attributes.background, Ink::Palette(4));
    // A later number overrides an earlier one; 0 in the middle resets.
    assert_eq!(after("31;32").foreground, Ink::Palette(2));
    assert_eq!(after("1;31;0;34"), Attributes { foreground: Ink::Palette(4), ..Attributes::RESET });
}

#[test]
fn reset_forms_and_attribute_offs() {
    assert_eq!(after("1;7;31;42;0"), Attributes::RESET);
    assert_eq!(after("1;7;31;42;"), Attributes::RESET); // trailing empty field is 0
    let mut attributes = after("1;7;31;42");
    attributes.apply(b"");
    assert_eq!(attributes, Attributes::RESET);
    assert!(!after("1;22").bold);
    assert!(!after("7;27").inverse);
    assert_eq!(after("31;39").foreground, Ink::TerminalDefault);
    assert_eq!(after("41;49").background, Ink::TerminalDefault);
}

#[test]
fn unknown_and_malformed_fields_are_ignored() {
    assert_eq!(after("4;5;38;99999999999"), Attributes::RESET);
    assert_eq!(after("x;31").foreground, Ink::Palette(1));
    assert_eq!(after("?1;32").foreground, Ink::Palette(2));
}

#[test]
fn stream_default_is_white_on_stdout_and_red_on_stderr() {
    let reset = Attributes::RESET;
    assert_eq!(reset.colors(DEFAULT_FOREGROUND), (Color::WHITE, Color::BLACK));
    assert_eq!(reset.colors(STDERR_FOREGROUND), (Color { r: 205, g: 0, b: 0 }, Color::BLACK));
}

#[test]
fn an_explicit_foreground_wins_over_the_stderr_red() {
    assert_eq!(after("32").colors(STDERR_FOREGROUND).0, Color { r: 0, g: 205, b: 0 });
    assert_eq!(after("39").colors(STDERR_FOREGROUND).0, Color::WHITE);
    // A background or bold alone keeps the stream's red.
    assert_eq!(after("1;44").colors(STDERR_FOREGROUND).0, STDERR_FOREGROUND);
    // 0 brings the red back.
    assert_eq!(after("32;0").colors(STDERR_FOREGROUND).0, STDERR_FOREGROUND);
}

#[test]
fn inverse_swaps_the_resolved_colors() {
    assert_eq!(after("7").colors(DEFAULT_FOREGROUND), (Color::BLACK, Color::WHITE));
    assert_eq!(after("7;31;43").colors(DEFAULT_FOREGROUND), (PALETTE[3], PALETTE[1]));
}

#[test]
fn palette_values_are_xterms() {
    assert_eq!(PALETTE[0], Color { r: 0, g: 0, b: 0 });
    assert_eq!(PALETTE[4], Color { r: 0, g: 0, b: 238 });
    assert_eq!(PALETTE[7], Color { r: 229, g: 229, b: 229 });
    assert_eq!(PALETTE[8], Color { r: 127, g: 127, b: 127 });
    assert_eq!(PALETTE[12], Color { r: 92, g: 92, b: 255 });
    assert_eq!(PALETTE[15], Color::WHITE);
}
