// bzdisplayd-tests/tests/pixel_format.rs — packing a color into the pixel
// layout the framebuffer reports (bzdisplayd/src/pixel_format.rs).

#[path = "../../bzdisplayd/src/pixel_format.rs"]
mod pixel_format;

use pixel_format::*;

fn channel(size: u32, shift: u32) -> Channel {
    Channel { size, shift }
}

#[test]
fn descriptor_word_is_size_then_shift() {
    assert_eq!(Channel::from_descriptor(0x0810), channel(8, 16));
    assert_eq!(Channel::from_descriptor(0x050B), channel(5, 11));
}

#[test]
fn xrgb8888_as_qemu_ramfb_reports_it() {
    let format = PixelFormat::new(32, channel(8, 16), channel(8, 8), channel(8, 0)).unwrap();
    assert_eq!(format.bytes_per_pixel, 4);
    assert_eq!(format.pack(0x12, 0x34, 0x56), 0x0012_3456);
    assert_eq!(format.pack(255, 255, 255), 0x00FF_FFFF);
    assert_eq!(format.pack(0, 0, 0), 0);
}

#[test]
fn xbgr8888_swaps_the_channels() {
    let format = PixelFormat::new(32, channel(8, 0), channel(8, 8), channel(8, 16)).unwrap();
    assert_eq!(format.pack(0x12, 0x34, 0x56), 0x0056_3412);
}

#[test]
fn rgb565_scales_each_channel_to_its_size() {
    let format = PixelFormat::new(16, channel(5, 11), channel(6, 5), channel(5, 0)).unwrap();
    assert_eq!(format.bytes_per_pixel, 2);
    assert_eq!(format.pack(255, 255, 255), 0xFFFF);
    assert_eq!(format.pack(255, 0, 0), 0xF800);
    assert_eq!(format.pack(0, 255, 0), 0x07E0);
    assert_eq!(format.pack(0, 0, 255), 0x001F);
    // 128/255 of 31 is 15.56: rounds to 16; of 63 is 31.6: rounds to 32.
    assert_eq!(format.pack(128, 128, 128), (16 << 11) | (32 << 5) | 16);
}

#[test]
fn rgb555_and_24_bpp() {
    let format = PixelFormat::new(16, channel(5, 10), channel(5, 5), channel(5, 0)).unwrap();
    assert_eq!(format.pack(255, 255, 255), 0x7FFF);
    let format = PixelFormat::new(24, channel(8, 16), channel(8, 8), channel(8, 0)).unwrap();
    assert_eq!(format.bytes_per_pixel, 3);
    assert_eq!(format.pack(0xAB, 0xCD, 0xEF), 0xAB_CDEF);
}

#[test]
fn ten_bit_channels_reach_their_maximum() {
    let format = PixelFormat::new(32, channel(10, 20), channel(10, 10), channel(10, 0)).unwrap();
    assert_eq!(format.pack(255, 255, 255), 0x3FFF_FFFF);
    assert_eq!(format.pack(0, 0, 0), 0);
}

#[test]
fn unsupported_layouts_are_refused_with_a_reason() {
    let rgb = [channel(8, 16), channel(8, 8), channel(8, 0)];
    assert!(PixelFormat::new(8, rgb[0], rgb[1], rgb[2]).is_err());
    assert!(PixelFormat::new(15, rgb[0], rgb[1], rgb[2]).is_err());
    assert!(PixelFormat::new(64, rgb[0], rgb[1], rgb[2]).is_err());
    // 8:8:8 at 16/8/0 does not fit 16 bpp.
    assert_eq!(PixelFormat::new(16, rgb[0], rgb[1], rgb[2]), Err("a color channel lies outside the pixel"));
    assert_eq!(PixelFormat::new(32, channel(0, 16), rgb[1], rgb[2]), Err("a color channel is not 1 to 16 bits wide"));
    assert_eq!(PixelFormat::new(32, channel(8, 4), rgb[1], rgb[2]), Err("two color channels overlap"));
}

#[test]
fn store_writes_the_pixel_bytes_little_endian() {
    let format = PixelFormat::new(24, channel(8, 16), channel(8, 8), channel(8, 0)).unwrap();
    let mut bytes = [0u8; 3];
    format.store(&mut bytes, format.pack(0xAB, 0xCD, 0xEF));
    assert_eq!(bytes, [0xEF, 0xCD, 0xAB]);
    let format = PixelFormat::new(16, channel(5, 11), channel(6, 5), channel(5, 0)).unwrap();
    let mut bytes = [0u8; 2];
    format.store(&mut bytes, format.pack(255, 0, 0));
    assert_eq!(bytes, [0x00, 0xF8]);
}
