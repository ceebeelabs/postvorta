//! The delivered header: what is taken from it, what stops a frame, and how
//! the delivery's length is checked.
//!
//! Origin of every fixture here: written by hand from docs/05-fits.md. All
//! values are invented; no byte comes from a camera, a driver or another
//! program's file. How a real driver spells each value is not checked.

use std::io::Cursor;

use postvorta_fits::{
    Bayer, BayerPattern, Compared, Data, DateObs, Delivered, Expected, Fault, Header, HeaderReader,
    Kind, LengthError, Problem, Progress, ReadError, Reading, Rejected, RowOrder, Text, Writer,
};

const BLOCK: usize = 2880;

/// 4 x 2 pixels, as delivered.
const DATA: [u8; 16] = [
    0x80, 0x00, 0x80, 0x01, 0x80, 0x02, 0x80, 0x03, //
    0x7f, 0xff, 0x00, 0x00, 0x92, 0x34, 0x81, 0x00,
];

/// The cards of a color light frame that passes every check.
const GOOD: &[&str] = &[
    "SIMPLE  =                    T",
    "BITPIX  =                   16",
    "NAXIS   =                    2",
    "NAXIS1  =                    4",
    "NAXIS2  =                    2",
    "BZERO   =                32768",
    "BSCALE  =                    1",
    "ROWORDER= 'TOP-DOWN'",
    "INSTRUME= 'Test Camera'",
    "EXPTIME =         3.000000E+02",
    "XBINNING=                    1",
    "YBINNING=                    1",
    "XPIXSZ  =                 4.63",
    "YPIXSZ  =                 4.63",
    "IMAGETYP= 'Light Frame'",
    "DATE-OBS= '2000-01-02T03:04:05.678'",
    "GAIN    =              139.000",
    "OFFSET  =               21.000",
    "CCD-TEMP=                 -9.8",
    "FOCALLEN=                480.0",
    "BAYERPAT= 'RGGB    '",
    "XBAYROFF=                    0",
    "YBAYROFF=                    1",
];

fn mismatch(expected: Reading, delivered: Reading) -> Problem {
    Problem::Mismatch(Some(Compared {
        expected,
        delivered: Some(delivered),
    }))
}

fn text(value: &str) -> Text {
    Text::new(value).unwrap()
}

fn expected() -> Expected {
    Expected {
        kind: Kind::Light {
            filter: Some(text("L")),
            object: text("Test Target"),
        },
        exposure_seconds: 300.0,
        gain: 139,
        offset: 21,
        width: 4,
        height: 2,
        bayer: Some(Bayer {
            pattern: BayerPattern::Rggb,
            x_offset: 0,
            y_offset: 1,
        }),
        set_temperature_celsius: Some(-10.0),
        software_version: text("0.0.0"),
        frame_id: text("s20000102T030000Z-0a1b2c-0001"),
        session_id: text("s20000102T030000Z-0a1b2c"),
    }
}

/// `GOOD` with the card of `keyword` replaced, or dropped for `None`, or added
/// at the end if `GOOD` has none.
fn with(keyword: &str, card: Option<&str>) -> Vec<String> {
    let name = format!("{keyword:<8}");
    let mut cards: Vec<String> = GOOD.iter().map(|&card| card.to_owned()).collect();
    let at = cards.iter().position(|card| card.starts_with(&name));
    match (at, card) {
        (Some(at), Some(card)) => cards[at] = card.to_owned(),
        (Some(at), None) => {
            cards.remove(at);
        }
        (None, Some(card)) => cards.push(card.to_owned()),
        (None, None) => panic!("{keyword} is not in the fixture"),
    }
    cards
}

fn header_bytes(cards: &[impl AsRef<str>]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for card in cards.iter().map(AsRef::as_ref).chain(["END"]) {
        assert!(card.len() <= 80, "{card}");
        bytes.extend_from_slice(card.as_bytes());
        // By bytes: formatting would pad by characters.
        bytes.resize(bytes.len().next_multiple_of(80), b' ');
    }
    bytes.resize(bytes.len().next_multiple_of(BLOCK), b' ');
    bytes
}

/// A whole delivered file: the header, `DATA` and its padding.
fn delivery(cards: &[impl AsRef<str>]) -> Vec<u8> {
    let mut bytes = header_bytes(cards);
    bytes.extend_from_slice(&DATA);
    bytes.resize(bytes.len().next_multiple_of(BLOCK), 0);
    bytes
}

fn header_of(bytes: &[u8], size: u64) -> (Delivered, &[u8]) {
    match HeaderReader::new(size).read(bytes).unwrap() {
        Progress::Header(delivered, rest) => (delivered, rest),
        Progress::More(_) => panic!("the header did not end"),
    }
}

fn check(cards: &[impl AsRef<str>], expected: &Expected) -> Result<(Header, Data), Vec<Fault>> {
    let bytes = delivery(cards);
    let (delivered, _) = header_of(&bytes, bytes.len() as u64);
    delivered
        .check(expected)
        .map_err(|rejected| rejected.faults().to_vec())
}

fn accepted(cards: &[impl AsRef<str>], expected: &Expected) -> Header {
    match check(cards, expected) {
        Ok((header, _)) => header,
        Err(faults) => panic!("{faults:?}"),
    }
}

fn faults(cards: &[impl AsRef<str>], expected: &Expected) -> Vec<Fault> {
    match check(cards, expected) {
        Ok(_) => panic!("the header was accepted"),
        Err(faults) => faults,
    }
}

/// The one card of `keyword` makes the frame fail for that keyword alone.
fn stops(keyword: &'static str, card: Option<&str>, problem: Problem) {
    assert_eq!(
        faults(&with(keyword, card), &expected()),
        [Fault { keyword, problem }],
        "{card:?}"
    );
}

#[test]
fn the_new_header_takes_the_allow_listed_values_and_the_core_values() {
    let wanted = expected();
    assert_eq!(
        accepted(GOOD, &wanted),
        Header {
            width: 4,
            height: 2,
            kind: wanted.kind.clone(),
            exposure_seconds: 300.0,
            date_obs: DateObs::new("2000-01-02T03:04:05.678").unwrap(),
            gain: Some(139),
            offset: Some(21),
            ccd_temperature_celsius: Some(-9.8),
            set_temperature_celsius: Some(-10.0),
            x_binning: 1,
            y_binning: 1,
            x_pixel_size_um: Some(4.63),
            y_pixel_size_um: Some(4.63),
            focal_length_mm: Some(480.0),
            row_order: RowOrder::TopDown,
            bayer: wanted.bayer,
            instrument: text("Test Camera"),
            software_version: text("0.0.0"),
            frame_id: wanted.frame_id.clone(),
            session_id: wanted.session_id.clone(),
        }
    );
}

#[test]
fn a_missing_optional_value_is_left_out_and_never_defaulted() {
    for keyword in ["GAIN", "OFFSET", "CCD-TEMP", "XPIXSZ", "YPIXSZ", "FOCALLEN"] {
        let header = accepted(&with(keyword, None), &expected());
        let missing = match keyword {
            "GAIN" => header.gain.is_none(),
            "OFFSET" => header.offset.is_none(),
            "CCD-TEMP" => header.ccd_temperature_celsius.is_none(),
            "XPIXSZ" => header.x_pixel_size_um.is_none(),
            "YPIXSZ" => header.y_pixel_size_um.is_none(),
            _ => header.focal_length_mm.is_none(),
        };
        assert!(missing, "{keyword}");
    }
}

#[test]
fn a_missing_required_value_stops() {
    for keyword in [
        "BITPIX", "NAXIS", "NAXIS1", "NAXIS2", "BZERO", "BSCALE", "ROWORDER", "INSTRUME",
        "EXPTIME", "XBINNING", "YBINNING", "IMAGETYP", "DATE-OBS", "BAYERPAT", "XBAYROFF",
        "YBAYROFF",
    ] {
        stops(keyword, None, Problem::Missing);
    }
}

#[test]
fn a_row_order_other_than_top_down_stops() {
    for card in ["ROWORDER= 'BOTTOM-UP'", "ROWORDER= 'top-down'"] {
        stops("ROWORDER", Some(card), Problem::Unsupported);
    }
}

#[test]
fn a_bayer_contradiction_stops() {
    let patterns = mismatch(Reading::Name("RGGB"), Reading::Name("BGGR"));
    stops("BAYERPAT", Some("BAYERPAT= 'BGGR'"), patterns);
    stops("BAYERPAT", Some("BAYERPAT= 'RGBG'"), Problem::Unsupported);
    let x = mismatch(Reading::Whole(0), Reading::Whole(1));
    stops("XBAYROFF", Some("XBAYROFF= 1"), x);
    let y = mismatch(Reading::Whole(1), Reading::Whole(0));
    stops("YBAYROFF", Some("YBAYROFF= 0"), y);
    stops("XBAYROFF", Some("XBAYROFF= '0'"), Problem::Unreadable);
    stops("YBAYROFF", Some("YBAYROFF= 1.0"), Problem::Unreadable);

    // A mono camera takes none of the three.
    let mono = Expected {
        bayer: None,
        ..expected()
    };
    let contradiction = |keyword| Fault {
        keyword,
        problem: Problem::Mismatch(None),
    };
    assert_eq!(
        faults(GOOD, &mono),
        ["BAYERPAT", "XBAYROFF", "YBAYROFF"].map(contradiction)
    );
    let mut cards = with("BAYERPAT", None);
    cards.retain(|card| !card.starts_with("XBAYROFF") && !card.starts_with("YBAYROFF"));
    assert_eq!(accepted(&cards, &mono).bayer, None);
    cards.push("YBAYROFF= 0".to_owned());
    assert_eq!(faults(&cards, &mono), [contradiction("YBAYROFF")]);
}

#[test]
fn every_bayer_pattern_is_read() {
    for (name, pattern) in [
        ("RGGB", BayerPattern::Rggb),
        ("BGGR", BayerPattern::Bggr),
        ("GRBG", BayerPattern::Grbg),
        ("GBRG", BayerPattern::Gbrg),
    ] {
        assert_eq!(BayerPattern::from_name(name), Some(pattern));
        let bayer = Some(Bayer {
            pattern,
            x_offset: 0,
            y_offset: 1,
        });
        let cards = with("BAYERPAT", Some(&format!("BAYERPAT= '{name}'")));
        let wanted = Expected {
            bayer,
            ..expected()
        };
        assert_eq!(accepted(&cards, &wanted).bayer, bayer);
    }
    assert_eq!(BayerPattern::from_name("rggb"), None);
}

#[test]
fn binning_other_than_one_stops() {
    for keyword in ["XBINNING", "YBINNING"] {
        for value in ["2", "0"] {
            let card = format!("{keyword}= {value}");
            stops(keyword, Some(&card), Problem::Unsupported);
        }
    }
}

#[test]
fn a_pixel_type_other_than_unsigned_16_bit_stops() {
    for value in ["8", "-32", "32"] {
        let card = format!("BITPIX  = {value}");
        stops("BITPIX", Some(&card), Problem::Unsupported);
    }
    stops("NAXIS", Some("NAXIS   = 3"), Problem::Unsupported);
    stops("BZERO", Some("BZERO   = 0"), Problem::Unsupported);
    stops("BSCALE", Some("BSCALE  = 2"), Problem::Unsupported);
    stops("BLANK", Some("BLANK   = 0"), Problem::Unsupported);
    // The same numbers in another spelling pass.
    accepted(&with("BZERO", Some("BZERO   = 3.2768D4")), &expected());
    accepted(&with("BSCALE", Some("BSCALE  = 1.0")), &expected());
}

#[test]
fn a_gain_or_offset_that_is_not_a_whole_number_stops() {
    stops("GAIN", Some("GAIN    = 139.500"), Problem::NotIntegral);
    stops("OFFSET", Some("OFFSET  = 21.001"), Problem::NotIntegral);
}

#[test]
fn zero_gain_and_offset_are_kept() {
    let mut cards = with("GAIN", Some("GAIN    = 0.000"));
    let at = cards
        .iter()
        .position(|card| card.starts_with("OFFSET"))
        .unwrap();
    cards[at] = "OFFSET  = 0.000".to_owned();
    let wanted = Expected {
        gain: 0,
        offset: 0,
        ..expected()
    };
    let header = accepted(&cards, &wanted);
    assert_eq!((header.gain, header.offset), (Some(0), Some(0)));
}

#[test]
fn a_mismatch_with_the_request_or_the_full_frame_stops() {
    for (keyword, card, expected, delivered) in [
        (
            "IMAGETYP",
            "IMAGETYP= 'Dark Frame'",
            Reading::Name("Light Frame"),
            Reading::Name("Dark Frame"),
        ),
        (
            "EXPTIME",
            "EXPTIME = 299.999",
            Reading::real(300.0),
            Reading::real(299.999),
        ),
        (
            "GAIN",
            "GAIN    = 140.000",
            Reading::Whole(139),
            Reading::real(140.0),
        ),
        (
            "OFFSET",
            "OFFSET  = 20.000",
            Reading::Whole(21),
            Reading::real(20.0),
        ),
        (
            "NAXIS1",
            "NAXIS1  = 2",
            Reading::Whole(4),
            Reading::Whole(2),
        ),
        (
            "NAXIS2",
            "NAXIS2  = 4",
            Reading::Whole(2),
            Reading::Whole(4),
        ),
    ] {
        stops(keyword, Some(card), mismatch(expected, delivered));
    }
}

/// The message a mismatch gives, and no delivered text in it.
#[test]
fn a_mismatch_is_said_with_both_values_and_never_delivered_text() {
    let said = |keyword: &str, card: &str| {
        let cards = with(keyword, Some(card));
        Rejected::from(faults(&cards, &expected())).to_string()
    };
    for (keyword, card, message) in [
        (
            "GAIN",
            "GAIN    = 1390.000",
            "GAIN differs from the request or the camera (expected 139, delivered 1390)",
        ),
        (
            "EXPTIME",
            "EXPTIME =         3.000000E+01",
            "EXPTIME differs from the request or the camera (expected 300, delivered 30)",
        ),
        (
            "IMAGETYP",
            "IMAGETYP= 'Bias Frame'",
            "IMAGETYP differs from the request or the camera \
             (expected Light Frame, delivered Bias Frame)",
        ),
        (
            "IMAGETYP",
            "IMAGETYP= 'zz-invented'",
            "IMAGETYP differs from the request or the camera (expected Light Frame)",
        ),
    ] {
        assert_eq!(said(keyword, card), message);
    }
    let mono = Expected {
        bayer: None,
        ..expected()
    };
    assert_eq!(
        faults(GOOD, &mono)[0].to_string(),
        "BAYERPAT differs from the request or the camera"
    );
}

#[test]
fn each_frame_type_is_matched_to_its_own_spelling() {
    for (kind, name) in [(Kind::Dark, "Dark Frame"), (Kind::Bias, "Bias Frame")] {
        let wanted = Expected {
            kind: kind.clone(),
            ..expected()
        };
        let cards = with("IMAGETYP", Some(&format!("IMAGETYP= '{name}'")));
        assert_eq!(accepted(&cards, &wanted).kind, kind);
        assert_eq!(
            faults(GOOD, &wanted),
            [Fault {
                keyword: "IMAGETYP",
                problem: mismatch(Reading::Name(name), Reading::Name("Light Frame"))
            }]
        );
    }
}

#[test]
fn a_value_that_cannot_be_read_stops() {
    for (keyword, card) in [
        ("DATE-OBS", "DATE-OBS= '2000-01-02T03:04:05'"),
        ("DATE-OBS", "DATE-OBS= 20000102"),
        ("EXPTIME", "EXPTIME = '300'"),
        ("EXPTIME", "EXPTIME = inf"),
        ("EXPTIME", "EXPTIME = 1E999"),
        ("EXPTIME", "EXPTIME = 3 00"),
        ("EXPTIME", "EXPTIME ="),
        ("EXPTIME", "EXPTIME   300"),
        ("CCD-TEMP", "CCD-TEMP= nan"),
        ("XBINNING", "XBINNING= 1.0"),
        ("INSTRUME", "INSTRUME= 'Test Camera"),
        ("INSTRUME", "INSTRUME= 'Test' Camera"),
        ("INSTRUME", "INSTRUME= 'Test\tCamera'"),
        ("INSTRUME", "INSTRUME= 'Caméra'"),
    ] {
        stops(keyword, Some(card), Problem::Unreadable);
    }
}

#[test]
fn strings_comments_and_free_format_are_read_as_the_standard_says() {
    let cards = with("INSTRUME", Some("INSTRUME=    ' a''b/c   '/ 'not this'"));
    assert_eq!(accepted(&cards, &expected()).instrument, text(" a'b/c"));
    let cards = with("EXPTIME", Some("EXPTIME = +300 / seconds é"));
    assert_eq!(accepted(&cards, &expected()).exposure_seconds, 300.0);
}

#[test]
fn a_string_continued_on_another_card_is_not_cut_short() {
    let mut cards = with("INSTRUME", Some("INSTRUME= 'Test&'"));
    let at = cards
        .iter()
        .position(|card| card.starts_with("INSTRUME"))
        .unwrap();
    cards.insert(at + 1, "CONTINUE  ' Camera'".to_owned());
    assert_eq!(
        faults(&cards, &expected()),
        [Fault {
            keyword: "INSTRUME",
            problem: Problem::Unreadable
        }]
    );
}

#[test]
fn a_keyword_given_twice_must_agree() {
    let mut cards: Vec<&str> = GOOD.to_vec();
    cards.push("EXPTIME =         3.000000E+02 / again");
    accepted(&cards, &expected());
    cards.push("EXPTIME = 10.0");
    assert_eq!(
        faults(&cards, &expected()),
        [Fault {
            keyword: "EXPTIME",
            problem: Problem::Repeated
        }]
    );
}

#[test]
fn a_value_the_new_header_cannot_hold_stops_before_any_file() {
    stops("CCD-TEMP", Some("CCD-TEMP= 1E-300"), Problem::Unwritable);
}

/// Every keyword of docs/05-fits.md, section 5, a custom keyword and free
/// text. Every value holds `zz`, which nothing allowed does.
const PRIVATE: &[&str] = &[
    "SITELAT = 'zz-01'",
    "SITELONG= 'zz-02'",
    "SITEELEV= 'zz-03'",
    "SITE-LAT= 'zz-04'",
    "SITE-LON= 'zz-05'",
    "OBSLAT  = 'zz-06'",
    "OBSLONG = 'zz-07'",
    "OBSGEO-X= 'zz-08'",
    "OBSGEO-Y= 'zz-09'",
    "OBSGEO-Z= 'zz-10'",
    "OBSGEO-B= 'zz-11'",
    "OBSGEO-L= 'zz-12'",
    "OBSGEO-H= 'zz-13'",
    "OBJCTALT= 'zz-14'",
    "OBJCTAZ = 'zz-15'",
    "CENTALT = 'zz-16'",
    "CENTAZ  = 'zz-17'",
    "AIRMASS = 'zz-18'",
    "OBSERVER= 'zz-19'",
    "TELESCOP= 'zz-20'",
    "MYCUSTOM= 'zz-21'",
    "COMMENT zz-22",
    "HISTORY zz-23",
    "HIERARCH SITE LAT = 'zz-24'",
    "        zz-25",
    "OBJECT  = 'zz-26'",
    "FILTER  = 'zz-27'",
    "SWCREATE= 'zz-28'",
];

fn holds(bytes: &[u8], part: &str) -> bool {
    bytes
        .windows(part.len())
        .any(|window| window == part.as_bytes())
}

fn assert_nothing_private(out: &[u8]) {
    assert!(!holds(out, "zz"));
    for card in PRIVATE {
        let keyword = card[..8].trim_end();
        // The output has these three, with the core's values.
        if !["", "OBJECT", "FILTER", "SWCREATE"].contains(&keyword) {
            assert!(!holds(out, keyword), "{keyword}");
        }
    }
}

fn private_cards() -> Vec<String> {
    let mut cards: Vec<String> = GOOD.iter().chain(PRIVATE).map(|&c| c.to_owned()).collect();
    // A comment on an allowed card is free text too.
    cards[8] = "INSTRUME= 'Test Camera' / zz-29".to_owned();
    cards
}

#[test]
fn nothing_private_reaches_the_output() {
    let bytes = delivery(&private_cards());
    // Cut inside the delivered header: there is no header to write.
    assert!(matches!(
        HeaderReader::new(bytes.len() as u64).read(&bytes[..BLOCK - 1]),
        Ok(Progress::More(_))
    ));

    // Whole, and cut inside the data.
    let data_start = header_bytes(&private_cards()).len();
    assert_eq!(data_start, 2 * BLOCK);
    for end in [bytes.len(), data_start + 5] {
        let (delivered, rest) = header_of(&bytes[..end], bytes.len() as u64);
        let (header, mut data) = delivered.check(&expected()).unwrap();
        let mut out = Cursor::new(Vec::new());
        let mut writer = Writer::new(&mut out, &header).unwrap();
        writer.write(data.take(rest)).unwrap();
        if end == bytes.len() {
            data.finish().unwrap();
            writer.finish().unwrap();
        } else {
            assert_eq!(data.finish(), Err(LengthError::Short));
        }
        assert_nothing_private(out.get_ref());
    }
}

#[test]
fn messages_name_keywords_and_never_delivered_text() {
    let mut cards = private_cards();
    for (at, card) in [
        (7, "ROWORDER= 'zz-row'"),
        (9, "EXPTIME = 987654"),
        (16, "GAIN    = 555.5"),
        (15, "DATE-OBS= 'zz-date'"),
    ] {
        cards[at] = card.to_owned();
    }
    let bytes = delivery(&cards);
    let (delivered, _) = header_of(&bytes, bytes.len() as u64);
    let held = format!("{delivered:?}");
    let rejected = delivered.check(&expected()).unwrap_err();
    for shown in [held.clone(), format!("{rejected:?}"), rejected.to_string()] {
        // `555.5` is not a mismatch, so its value is in no message either.
        for value in ["zz", "555", "Test Camera"] {
            assert!(!shown.contains(value), "{shown}");
        }
    }
    // The delivery's header is never shown whole; the one number that differs
    // from the request is.
    assert!(!held.contains("987654"));
    let message = rejected.to_string();
    assert!(message.contains("delivered 987654"), "{message}");
    for keyword in ["ROWORDER", "EXPTIME", "GAIN", "DATE-OBS"] {
        assert!(message.contains(keyword), "{message}");
    }
    let reader = HeaderReader::new(1);
    let Ok(Progress::More(reader)) = reader.read(&bytes[..BLOCK - 1]) else {
        panic!("the header ended early");
    };
    assert!(!format!("{reader:?}").contains("zz"));
}

#[test]
fn the_header_may_arrive_in_any_pieces() {
    let cards: Vec<&str> = GOOD
        .iter()
        .copied()
        .chain(std::iter::repeat_n("COMMENT filler", 40))
        .collect();
    let bytes = delivery(&cards);
    assert_eq!(bytes.len(), 3 * BLOCK);
    for piece in [1, 79, 2879, BLOCK, 2881, bytes.len()] {
        let mut reader = Some(HeaderReader::new(bytes.len() as u64));
        let mut data = None;
        let mut taken = Vec::new();
        for mut part in bytes.chunks(piece) {
            if let Some(held) = reader.take() {
                match held.read(part).unwrap() {
                    Progress::More(held) => {
                        reader = Some(held);
                        continue;
                    }
                    Progress::Header(delivered, rest) => {
                        data = Some(delivered.check(&expected()).unwrap().1);
                        part = rest;
                    }
                }
            }
            taken.extend_from_slice(data.as_mut().unwrap().take(part));
        }
        assert_eq!(taken, DATA, "pieces of {piece}");
        assert_eq!(data.unwrap().finish(), Ok(()), "pieces of {piece}");
    }
}

#[test]
fn a_header_over_the_limit_is_refused() {
    // 32 blocks of 36 cards; `END` takes one.
    let room = 32 * 36 - 1;
    let mut cards: Vec<String> = GOOD.iter().map(|&card| card.to_owned()).collect();
    cards.resize(room, "COMMENT filler".to_owned());
    accepted(&cards, &expected());

    cards.push("COMMENT filler".to_owned());
    let bytes = delivery(&cards);
    assert!(matches!(
        HeaderReader::new(bytes.len() as u64).read(&bytes),
        Err(ReadError::TooLarge)
    ));
    // It is refused at the limit, without waiting for more.
    assert!(matches!(
        HeaderReader::new(bytes.len() as u64).read(&bytes[..32 * BLOCK]),
        Err(ReadError::TooLarge)
    ));
}

#[test]
fn what_is_not_a_fits_file_is_refused() {
    for first in [
        "SIMPLE  =                    F",
        "XTENSION= 'IMAGE'",
        "<?xml version=\"1.0\"?>",
    ] {
        let mut cards: Vec<&str> = GOOD.to_vec();
        cards[0] = first;
        let bytes = delivery(&cards);
        assert!(matches!(
            HeaderReader::new(bytes.len() as u64).read(&bytes),
            Err(ReadError::NotFits)
        ));
    }
}

/// Reads a delivery of these bytes whose `size` attribute is `size`.
fn length_of(bytes: &[u8], size: usize) -> (Vec<u8>, Result<(), LengthError>) {
    let (delivered, rest) = header_of(bytes, size as u64);
    let (_, mut data) = delivered.check(&expected()).unwrap();
    let taken = data.take(rest).to_vec();
    (taken, data.finish())
}

#[test]
fn short_data_is_refused() {
    let whole = delivery(GOOD);
    // One data block short, with a size that matches what arrives.
    assert_eq!(length_of(&whole[..BLOCK], BLOCK).1, Err(LengthError::Short));
    // The array is whole but its padding is not.
    for end in [BLOCK + DATA.len(), whole.len() - 1] {
        assert_eq!(length_of(&whole[..end], end).1, Err(LengthError::Short));
        assert_eq!(
            length_of(&whole[..end], whole.len()).1,
            Err(LengthError::Short)
        );
    }
}

#[test]
fn long_data_is_refused_and_not_passed_on() {
    let mut long = delivery(GOOD);
    long.push(0);
    for size in [long.len(), long.len() - 1] {
        let (taken, result) = length_of(&long, size);
        assert_eq!(taken, DATA);
        assert_eq!(result, Err(LengthError::Long));
    }
    long.resize(3 * BLOCK, 0);
    assert_eq!(length_of(&long, long.len()).1, Err(LengthError::Long));
}

#[test]
fn a_size_that_differs_from_what_arrived_is_refused() {
    let whole = delivery(GOOD);
    assert_eq!(length_of(&whole, whole.len()), (DATA.to_vec(), Ok(())));
    for size in [whole.len() - 1, whole.len() + 1, 0] {
        assert_eq!(length_of(&whole, size).1, Err(LengthError::NotTheSize));
    }
}
