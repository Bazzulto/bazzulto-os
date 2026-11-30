// bsl_display — Bazzulto.Display: geometry, colors, surfaces, and font
// loading and rasterization with the system font.

#![no_std]
#![no_main]

use bazzulto_display::color::{Color, ColorF};
use bazzulto_display::font_manager::{FontError, FontManager, FontVariant};
use bazzulto_display::geometry::{Point, Rect, Size};
use bazzulto_display::surface::{pack_rgba, Surface};
use bsl_test_support::{check, finish};

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);

    let rect = Rect::new(2, 3, 10, 5);
    check(rect.right() == 12 && rect.bottom() == 8, "Rect edges");
    check(rect.contains(Point::new(11, 7)) && !rect.contains(Point::new(12, 7)), "Rect::contains");
    check(rect.intersection(Rect::new(10, 0, 10, 4)) == Some(Rect::new(10, 3, 2, 1)), "Rect::intersection");
    check(rect.intersection(Rect::new(50, 50, 1, 1)).is_none(), "Rect::intersection none");
    check(Rect::new(i32::MAX - 1, 0, u32::MAX, 1).right() == i32::MAX, "Rect::right clamps");
    check(Size::new(4, 3).area() == 12 && Size::new(0, 3).is_empty(), "Size");
    check(ColorF::from(Color::WHITE) == ColorF::new(1.0, 1.0, 1.0, 1.0), "ColorF::from");

    let mut surface = Surface::new(16, 8);
    surface.fill_rect(Rect::new(-4, -4, 8, 8), Color::RED);
    surface.set_pixel(15, 7, Color::BLUE);
    surface.set_pixel(16, 0, Color::BLUE);
    check(surface.pixel(0, 0) == Some(pack_rgba(Color::RED)), "fill_rect clips");
    check(surface.pixel(3, 3) == Some(pack_rgba(Color::RED)) && surface.pixel(4, 0) == Some(0), "fill_rect bounds");
    check(surface.pixel(15, 7) == Some(0x0000_ffff), "set_pixel RGBA order");
    check(surface.pixel(16, 0).is_none(), "pixel out of bounds");
    surface.clear();
    check(surface.pixels().iter().all(|&pixel| pixel == 0), "Surface::clear");

    let mut fonts = FontManager::new();
    check(fonts.load_font("NoSuchFamily", FontVariant::default()).err() == Some(FontError::NotFound), "load_font NotFound");
    match fonts.load_font("JetBrainsMono", FontVariant::default()) {
        Ok(font) => {
            check(fonts.ascender_pixels(font, 16.0) > 0, "ascender_pixels");
            let glyph = fonts.rasterize(font, 'A', 16.0);
            check(glyph.is_some_and(|glyph| glyph.width > 0 && glyph.coverage.iter().any(|&value| value > 0)), "rasterize 'A'");
        }
        Err(_) => check(false, "load_font JetBrainsMono"),
    }

    finish("bsl_display")
}
