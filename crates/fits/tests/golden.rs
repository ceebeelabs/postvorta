//! Golden bytes for light, dark and bias frames, mono and color.
//!
//! Origin of every fixture here: written by hand from the header set of
//! docs/05-fits.md, section 1. All values are invented; no byte comes from a
//! camera, a driver or another program's file. `DATASUM` was worked out apart
//! from the code under test, as noted at each fixture.

use std::io::Cursor;

use postvorta_fits::{Bayer, BayerPattern, DateObs, Header, Kind, RowOrder, Text, Writer};

fn text(value: &str) -> Text {
    Text::new(value).unwrap()
}

/// A mono light frame with every optional value absent.
fn bare() -> Header {
    Header {
        width: 4,
        height: 2,
        kind: Kind::Light {
            filter: None,
            object: text("Test Target"),
        },
        exposure_seconds: 300.0,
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
        bayer: None,
        instrument: text("Test Camera"),
        software_version: text("0.0.0"),
        frame_id: text("s20000102T030000Z-0a1b2c-0001"),
        session_id: text("s20000102T030000Z-0a1b2c"),
    }
}

/// 4 x 2 pixels, as delivered: big-endian, offset by 32768. They are the
/// unsigned values 0, 1, 2, 3, 65535, 32768, 4660 and 256.
const DATA: [u8; 16] = [
    0x80, 0x00, 0x80, 0x01, 0x80, 0x02, 0x80, 0x03, //
    0x7f, 0xff, 0x00, 0x00, 0x92, 0x34, 0x81, 0x00,
];

/// The big-endian words 80008001, 80028003, 7FFF0000 and 92348100 add up to
/// 0x2_1236_8104. Adding the carry, 2, back in gives 0x1236_8106.
const DATASUM_CARD: &str = "DATASUM = '305561862'";

/// Pads each card to 80 bytes and the header to one 2880-byte block, then
/// appends `DATA` padded with zeros to one block.
fn file(cards: &[&str]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for card in cards.iter().chain(&["END"]) {
        assert!(card.len() <= 80, "{card}");
        bytes.extend_from_slice(format!("{card:<80}").as_bytes());
    }
    assert!(bytes.len() <= 2880);
    bytes.resize(2880, b' ');
    bytes.extend_from_slice(&DATA);
    bytes.resize(5760, 0);
    bytes
}

fn written(header: &Header) -> Vec<u8> {
    let mut writer = Writer::new(Cursor::new(Vec::new()), header).unwrap();
    writer.write(&DATA).unwrap();
    writer.finish().unwrap().into_inner()
}

fn assert_golden(header: &Header, cards: &[&str]) {
    let got = written(header);
    let want = file(cards);
    // Compared as text first, so that a failure shows the cards.
    assert_eq!(
        String::from_utf8_lossy(&got[..2880]),
        String::from_utf8_lossy(&want[..2880])
    );
    assert_eq!(got, want);
}

#[test]
fn color_light_with_every_value() {
    let header = Header {
        kind: Kind::Light {
            filter: Some(text("L")),
            object: text("Test Target"),
        },
        gain: Some(139),
        offset: Some(21),
        ccd_temperature_celsius: Some(-9.8),
        set_temperature_celsius: Some(-10.0),
        x_pixel_size_um: Some(4.63),
        y_pixel_size_um: Some(4.63),
        focal_length_mm: Some(480.0),
        bayer: Some(Bayer {
            pattern: BayerPattern::Rggb,
            x_offset: 0,
            y_offset: 1,
        }),
        ..bare()
    };
    assert_golden(
        &header,
        &[
            "SIMPLE  =                    T",
            "BITPIX  =                   16",
            "NAXIS   =                    2",
            "NAXIS1  =                    4",
            "NAXIS2  =                    2",
            "BZERO   =                32768",
            "BSCALE  =                    1",
            "IMAGETYP= 'Light Frame'",
            "EXPTIME =                300.0",
            "DATE-OBS= '2000-01-02T03:04:05.678'",
            "TIMESYS = 'UTC     '",
            "FILTER  = 'L       '",
            "GAIN    =                  139",
            "OFFSET  =                   21",
            "CCD-TEMP=                 -9.8",
            "SET-TEMP=                -10.0",
            "XBINNING=                    1",
            "YBINNING=                    1",
            "XPIXSZ  =                 4.63",
            "YPIXSZ  =                 4.63",
            "FOCALLEN=                480.0",
            "ROWORDER= 'TOP-DOWN'",
            "BAYERPAT= 'RGGB    '",
            "XBAYROFF=                    0",
            "YBAYROFF=                    1",
            "INSTRUME= 'Test Camera'",
            "OBJECT  = 'Test Target'",
            "SWCREATE= 'Postvorta 0.0.0'",
            "PVFRAME = 's20000102T030000Z-0a1b2c-0001'",
            "PVSESSN = 's20000102T030000Z-0a1b2c'",
            DATASUM_CARD,
        ],
    );
}

#[test]
fn mono_light_omits_every_missing_value() {
    assert_golden(
        &bare(),
        &[
            "SIMPLE  =                    T",
            "BITPIX  =                   16",
            "NAXIS   =                    2",
            "NAXIS1  =                    4",
            "NAXIS2  =                    2",
            "BZERO   =                32768",
            "BSCALE  =                    1",
            "IMAGETYP= 'Light Frame'",
            "EXPTIME =                300.0",
            "DATE-OBS= '2000-01-02T03:04:05.678'",
            "TIMESYS = 'UTC     '",
            "XBINNING=                    1",
            "YBINNING=                    1",
            "ROWORDER= 'TOP-DOWN'",
            "INSTRUME= 'Test Camera'",
            "OBJECT  = 'Test Target'",
            "SWCREATE= 'Postvorta 0.0.0'",
            "PVFRAME = 's20000102T030000Z-0a1b2c-0001'",
            "PVSESSN = 's20000102T030000Z-0a1b2c'",
            DATASUM_CARD,
        ],
    );
}

#[test]
fn mono_dark_writes_zero_gain_and_offset() {
    let header = Header {
        kind: Kind::Dark,
        gain: Some(0),
        offset: Some(0),
        ccd_temperature_celsius: Some(0.0),
        set_temperature_celsius: Some(0.0),
        ..bare()
    };
    assert_golden(
        &header,
        &[
            "SIMPLE  =                    T",
            "BITPIX  =                   16",
            "NAXIS   =                    2",
            "NAXIS1  =                    4",
            "NAXIS2  =                    2",
            "BZERO   =                32768",
            "BSCALE  =                    1",
            "IMAGETYP= 'Dark Frame'",
            "EXPTIME =                300.0",
            "DATE-OBS= '2000-01-02T03:04:05.678'",
            "TIMESYS = 'UTC     '",
            "GAIN    =                    0",
            "OFFSET  =                    0",
            "CCD-TEMP=                  0.0",
            "SET-TEMP=                  0.0",
            "XBINNING=                    1",
            "YBINNING=                    1",
            "ROWORDER= 'TOP-DOWN'",
            "INSTRUME= 'Test Camera'",
            "SWCREATE= 'Postvorta 0.0.0'",
            "PVFRAME = 's20000102T030000Z-0a1b2c-0001'",
            "PVSESSN = 's20000102T030000Z-0a1b2c'",
            DATASUM_CARD,
        ],
    );
}

#[test]
fn color_bias() {
    let header = Header {
        kind: Kind::Bias,
        exposure_seconds: 0.000032,
        gain: Some(100),
        bayer: Some(Bayer {
            pattern: BayerPattern::Gbrg,
            x_offset: 1,
            y_offset: 0,
        }),
        ..bare()
    };
    assert_golden(
        &header,
        &[
            "SIMPLE  =                    T",
            "BITPIX  =                   16",
            "NAXIS   =                    2",
            "NAXIS1  =                    4",
            "NAXIS2  =                    2",
            "BZERO   =                32768",
            "BSCALE  =                    1",
            "IMAGETYP= 'Bias Frame'",
            "EXPTIME =             0.000032",
            "DATE-OBS= '2000-01-02T03:04:05.678'",
            "TIMESYS = 'UTC     '",
            "GAIN    =                  100",
            "XBINNING=                    1",
            "YBINNING=                    1",
            "ROWORDER= 'TOP-DOWN'",
            "BAYERPAT= 'GBRG    '",
            "XBAYROFF=                    1",
            "YBAYROFF=                    0",
            "INSTRUME= 'Test Camera'",
            "SWCREATE= 'Postvorta 0.0.0'",
            "PVFRAME = 's20000102T030000Z-0a1b2c-0001'",
            "PVSESSN = 's20000102T030000Z-0a1b2c'",
            DATASUM_CARD,
        ],
    );
}

/// 3 x 3 pixels, as delivered: an odd count, so the 18 bytes of data end in
/// the middle of a 32-bit word. They are the unsigned values 1, 2, 3, 65535,
/// 32767, 32768, 4660, 256 and 16606.
const ODD_DATA: [u8; 18] = [
    0x80, 0x01, 0x80, 0x02, 0x80, 0x03, //
    0x7f, 0xff, 0xff, 0xff, 0x00, 0x00, //
    0x92, 0x34, 0x81, 0x00, 0xc0, 0xde,
];

/// The big-endian words 80018002, 80037FFF, FFFF0000, 92348100 and C0DE0000
/// (the last one completed by the zero padding) add up to 0x3_5316_8101.
/// Adding the carry, 3, back in gives 0x5316_8104.
const ODD_DATASUM_CARD: &str = "DATASUM = '1393983748'";

#[test]
fn an_odd_pixel_count_has_the_known_checksum() {
    let header = Header {
        width: 3,
        height: 3,
        ..bare()
    };
    // The same bytes in two writes that split a pixel, and so a word.
    for split in [0, 7] {
        let mut writer = Writer::new(Cursor::new(Vec::new()), &header).unwrap();
        writer.write(&ODD_DATA[..split]).unwrap();
        writer.write(&ODD_DATA[split..]).unwrap();
        let bytes = writer.finish().unwrap().into_inner();

        let card = format!("{ODD_DATASUM_CARD:<80}");
        assert!(
            bytes[..2880]
                .chunks(80)
                .any(|found| found == card.as_bytes())
        );
        assert_eq!(bytes.len(), 5760);
        assert_eq!(bytes[2880..2898], ODD_DATA);
        assert!(bytes[2898..].iter().all(|&byte| byte == 0));
    }
}

#[test]
fn every_bayer_pattern_is_spelled_out() {
    for (pattern, card) in [
        (BayerPattern::Rggb, "BAYERPAT= 'RGGB    '"),
        (BayerPattern::Bggr, "BAYERPAT= 'BGGR    '"),
        (BayerPattern::Grbg, "BAYERPAT= 'GRBG    '"),
        (BayerPattern::Gbrg, "BAYERPAT= 'GBRG    '"),
    ] {
        let header = Header {
            bayer: Some(Bayer {
                pattern,
                x_offset: 0,
                y_offset: 0,
            }),
            ..bare()
        };
        let bytes = written(&header);
        let card = format!("{card:<80}");
        assert!(bytes.chunks(80).any(|found| found == card.as_bytes()));
    }
}

/// The card of `keyword` in the written header.
fn card_of(header: &Header, keyword: &str) -> String {
    let bytes = written(header);
    let name = format!("{keyword:<8}= ");
    let card = bytes[..2880]
        .chunks(80)
        .find(|card| card.starts_with(name.as_bytes()))
        .unwrap();
    String::from_utf8(card.to_vec()).unwrap()
}

#[test]
fn a_quote_is_doubled_and_the_longest_string_fills_the_card() {
    let header = Header {
        instrument: text("a'b"),
        ..bare()
    };
    assert_eq!(
        card_of(&header, "INSTRUME"),
        format!("{:<80}", "INSTRUME= 'a''b    '")
    );

    let longest = "x".repeat(68);
    let header = Header {
        instrument: text(&longest),
        ..bare()
    };
    assert_eq!(
        card_of(&header, "INSTRUME"),
        format!("INSTRUME= '{longest}'")
    );
}

#[test]
fn a_real_value_wider_than_the_fixed_field_keeps_every_digit() {
    let header = Header {
        ccd_temperature_celsius: Some(-0.000_000_123_456_789_012_345),
        ..bare()
    };
    assert_eq!(
        card_of(&header, "CCD-TEMP"),
        format!("{:<80}", "CCD-TEMP= -0.000000123456789012345")
    );
}
