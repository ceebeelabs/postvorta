//! The preview: 4×4 averaging and the median-based stretch.
//!
//! Every file here is written by this test with the crate's own writer from
//! invented values; no byte comes from a camera or a driver.

use std::io::Cursor;

use postvorta_fits::{
    Bayer, BayerPattern, DateObs, Header, Kind, PreviewError, RowOrder, Text, Writer, preview,
};

fn text(value: &str) -> Text {
    Text::new(value).unwrap()
}

fn header(width: u32, height: u32, bayer: Option<Bayer>) -> Header {
    Header {
        width,
        height,
        kind: Kind::Dark,
        exposure_seconds: 1.0,
        date_obs: DateObs::new("2000-01-02T03:04:05.678").unwrap(),
        gain: None,
        offset: None,
        ccd_temperature_celsius: None,
        set_temperature_celsius: None,
        x_binning: 1,
        y_binning: 1,
        x_pixel_size_um: None,
        y_pixel_size_um: None,
        focal_length_mm: None,
        row_order: RowOrder::TopDown,
        bayer,
        instrument: text("Test Camera"),
        software_version: text("0.0.0"),
        frame_id: text("s20000102T030000Z-0a1b2c-0001"),
        session_id: text("s20000102T030000Z-0a1b2c"),
    }
}

/// A file whose pixel at (x, y) is `value(x, y)`.
fn file(width: u32, height: u32, bayer: Option<Bayer>, value: impl Fn(u32, u32) -> u16) -> Vec<u8> {
    let mut data = Vec::new();
    for y in 0..height {
        for x in 0..width {
            let stored = (i32::from(value(x, y)) - 32768) as i16;
            data.extend_from_slice(&stored.to_be_bytes());
        }
    }
    let mut writer = Writer::new(Cursor::new(Vec::new()), &header(width, height, bayer)).unwrap();
    writer.write(&data).unwrap();
    writer.finish().unwrap().into_inner()
}

/// The block means of the golden frame: eight blocks of 4×4 pixels, each of
/// one value. Their median is 1000, and the median of their distances from it
/// is 5.
const MEANS: [u16; 8] = [1000, 1010, 990, 1000, 1005, 995, 1000, 5000];

fn blocks() -> Vec<u8> {
    file(16, 8, None, |x, y| MEANS[(y / 4 * 4 + x / 4) as usize])
}

/// What the golden frame gives. The median's byte was worked out by hand: the
/// spread is 5 × 1.4826, black is 1000 − 2.8 × 7.413 = 979.24, the median
/// falls at 3.2152e-4 of the range above it, and the midtones put it at a
/// quarter, 63.75, which rounds to 64. The byte for 1010 was worked out the
/// same way (0.3307 of the range, 84.3). The others are what the code gave
/// and rise with the means.
const GOLDEN: [u8; 8] = [64, 84, 38, 64, 75, 51, 64, 251];

#[test]
fn averages_four_by_four_blocks_and_stretches_from_the_median() {
    let got = preview(&blocks()).unwrap();
    assert_eq!((got.width, got.height), (4, 2));
    assert!(!got.color);
    assert_eq!(got.pixels, GOLDEN);
}

#[test]
fn the_median_goes_to_a_quarter() {
    let got = preview(&file(40, 40, None, |x, y| {
        1000 + ((x * 7 + y * 13) % 50) as u16
    }))
    .unwrap();
    let mut sorted = got.pixels.clone();
    sorted.sort_unstable();
    let middle = sorted[sorted.len() / 2];
    assert!((i32::from(middle) - 64).abs() <= 3, "{middle}");
}

#[test]
fn averaging_uses_the_mean_of_each_block() {
    // One bright pixel in a block of 16 changes that block by 1/16 of it.
    let plain = file(8, 4, None, |_, _| 2000);
    let bright = file(8, 4, None, |x, y| {
        if (x, y) == (1, 1) { 2000 + 1600 } else { 2000 }
    });
    // Two blocks, the median of which is the mean of both: the stretch needs
    // only the order, so check the order.
    let flat = preview(&plain).unwrap();
    assert_eq!(flat.pixels[0], flat.pixels[1]);
    let got = preview(&bright).unwrap();
    assert!(got.pixels[0] > got.pixels[1]);
}

#[test]
fn a_flat_frame_gives_an_even_gray() {
    let got = preview(&file(8, 8, None, |_, _| 3000)).unwrap();
    assert!(got.pixels.windows(2).all(|pair| pair[0] == pair[1]));
}

#[test]
fn edges_that_are_cut_short_are_averaged_over_the_pixels_they_have() {
    // 6 × 5 pixels: blocks of 4×4, 2×4, 4×1 and 2×1.
    let got = preview(&file(6, 5, None, |_, _| 777)).unwrap();
    assert_eq!((got.width, got.height), (2, 2));
    assert!(got.pixels.windows(2).all(|pair| pair[0] == pair[1]));
}

#[test]
fn a_color_frame_is_gray_and_says_it_is_color() {
    let bayer = Bayer {
        pattern: BayerPattern::Rggb,
        x_offset: 0,
        y_offset: 0,
    };
    let color = preview(&file(16, 8, Some(bayer), |x, y| {
        MEANS[(y / 4 * 4 + x / 4) as usize]
    }))
    .unwrap();
    assert!(color.color);
    assert_eq!(color.pixels, GOLDEN);
}

#[test]
fn the_file_is_not_changed() {
    let bytes = blocks();
    let before = bytes.clone();
    preview(&bytes).unwrap();
    assert_eq!(bytes, before);
}

#[test]
fn a_file_that_is_cut_short_has_no_preview() {
    let bytes = blocks();
    assert_eq!(preview(&bytes[..2880 + 100]), Err(PreviewError::Short));
    assert!(matches!(
        preview(&bytes[..100]),
        Err(PreviewError::Header(_))
    ));
    assert!(matches!(preview(&[]), Err(PreviewError::Header(_))));
}

#[test]
fn a_file_of_another_kind_has_no_preview() {
    let mut bytes = blocks();
    let at = bytes.windows(8).position(|w| w == b"BITPIX  ").unwrap();
    // BITPIX = 8 in place of 16, in the same width.
    bytes[at + 10..at + 30].copy_from_slice(b"                   8");
    assert!(matches!(preview(&bytes), Err(PreviewError::Header(_))));
}

#[test]
fn a_saturated_frame_stays_white() {
    let got = preview(&file(16, 8, None, |_, _| 65535)).unwrap();
    assert_eq!(got.pixels, [255; 8]);
}

#[test]
fn a_mostly_saturated_frame_keeps_its_saturation_white() {
    // Six of eight blocks saturated: the median is full scale.
    let got = preview(&file(16, 8, None, |x, y| {
        if (y / 4 * 4 + x / 4) < 6 { 65535 } else { 1000 }
    }))
    .unwrap();
    assert_eq!(got.pixels, [255, 255, 255, 255, 255, 255, 0, 0]);
}
