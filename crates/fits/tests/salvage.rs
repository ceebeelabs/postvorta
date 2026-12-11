//! A header of the values that passed, for the pixels of an image that is
//! kept but is not a frame (docs/05-fits.md, section 4).
//!
//! Origin of every fixture here: written by hand from docs/05-fits.md. All
//! values are invented; no byte comes from a camera, a driver or another
//! program's file. How a real driver spells each value is not checked.

use std::io::Cursor;

use postvorta_fits::{
    Bayer, BayerPattern, Compared, Delivered, Expected, Fault, HeaderReader, Kind, Problem,
    Progress, Reading, Salvage, Source, Text, Writer,
};

const BLOCK: usize = 2880;

/// 4 x 2 pixels, as delivered.
const DATA: [u8; 16] = [
    0x80, 0x00, 0x80, 0x01, 0x80, 0x02, 0x80, 0x03, //
    0x7f, 0xff, 0x00, 0x00, 0x92, 0x34, 0x81, 0x00,
];

/// The cards of a color light frame that passes every check, and one invented
/// card that must reach no file.
const GOOD: &[&str] = &[
    "SIMPLE  =                    T",
    "SITELAT = 'zz-invented-lat'",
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

/// `GOOD` with the card of `keyword` replaced, or dropped for `None`.
fn with(keyword: &str, card: Option<&str>) -> Vec<String> {
    let name = format!("{keyword:<8}");
    let mut cards: Vec<String> = GOOD.iter().map(|&card| card.to_owned()).collect();
    let at = cards
        .iter()
        .position(|card| card.starts_with(&name))
        .unwrap();
    match card {
        Some(card) => cards[at] = card.to_owned(),
        None => {
            cards.remove(at);
        }
    }
    cards
}

fn delivery(cards: &[impl AsRef<str>]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for card in cards.iter().map(AsRef::as_ref).chain(["END"]) {
        bytes.extend_from_slice(card.as_bytes());
        bytes.resize(bytes.len().next_multiple_of(80), b' ');
    }
    bytes.resize(bytes.len().next_multiple_of(BLOCK), b' ');
    bytes.extend_from_slice(&DATA);
    bytes.resize(bytes.len().next_multiple_of(BLOCK), 0);
    bytes
}

fn header_of(bytes: &[u8]) -> (Delivered, &[u8]) {
    match HeaderReader::new(bytes.len() as u64).read(bytes).unwrap() {
        Progress::Header(delivered, rest) => (delivered, rest),
        Progress::More(_) => panic!("the header did not end"),
    }
}

/// What a salvage of `cards` makes: the file, and the faults.
fn kept(
    cards: &[impl AsRef<str>],
    source: Source<'_>,
) -> Result<(Vec<u8>, Vec<Fault>), Vec<Fault>> {
    let bytes = delivery(cards);
    let (delivered, rest) = header_of(&bytes);
    let Salvage {
        header,
        mut data,
        faults,
    } = delivered
        .salvage(source)
        .map_err(|rejected| rejected.faults().to_vec())?;
    let mut out = Cursor::new(Vec::new());
    let mut writer = Writer::partial(&mut out, &header).unwrap();
    writer.write(data.take(rest)).unwrap();
    data.finish().unwrap();
    writer.finish().unwrap();
    Ok((out.into_inner(), faults))
}

/// The cards of a written file's header, without their padding.
fn cards(file: &[u8]) -> Vec<String> {
    file[..BLOCK]
        .chunks(80)
        .map(|card| {
            String::from_utf8(card.to_vec())
                .unwrap()
                .trim_end()
                .to_owned()
        })
        .take_while(|card| card != "END")
        .collect()
}

fn card<'a>(cards: &'a [String], keyword: &str) -> Option<&'a str> {
    let name = format!("{keyword:<8}= ");
    cards
        .iter()
        .find(|card| card.starts_with(&name))
        .map(|card| card[10..].trim())
}

fn unclaimed<'a>(software: &'a Text, session: &'a Text) -> Source<'a> {
    Source::Unclaimed {
        software_version: software,
        session_id: session,
    }
}

#[test]
fn a_delivery_that_passes_is_salvaged_as_the_whole_header() {
    let wanted = expected();
    let (salvaged, faults) = kept(GOOD, Source::Request(&wanted)).unwrap();
    assert_eq!(faults, []);

    let bytes = delivery(GOOD);
    let (delivered, rest) = header_of(&bytes);
    let (header, mut data) = delivered.check(&wanted).unwrap();
    let mut out = Cursor::new(Vec::new());
    let mut writer = Writer::new(&mut out, &header).unwrap();
    writer.write(data.take(rest)).unwrap();
    writer.finish().unwrap();
    assert_eq!(salvaged, out.into_inner());
}

#[test]
fn a_value_that_failed_is_left_out_and_the_rest_is_kept() {
    // The gain disagrees and the exposure time cannot be read.
    let mut changed = with("GAIN", Some("GAIN    =                  140"));
    changed[10] = "EXPTIME = 'soon'".to_owned();
    let wanted = expected();
    let (file, faults) = kept(&changed, Source::Request(&wanted)).unwrap();
    assert_eq!(
        faults,
        [
            Fault {
                keyword: "EXPTIME",
                problem: Problem::Unreadable
            },
            Fault {
                keyword: "GAIN",
                problem: Problem::Mismatch(Some(Compared {
                    expected: Reading::Whole(139),
                    delivered: Some(Reading::real(140.0)),
                })),
            },
        ]
    );
    let written = cards(&file);
    assert_eq!(card(&written, "GAIN"), None);
    assert_eq!(card(&written, "EXPTIME"), None);
    assert_eq!(card(&written, "OFFSET"), Some("21"));
    assert_eq!(card(&written, "IMAGETYP"), Some("'Light Frame'"));
    assert_eq!(card(&written, "OBJECT"), Some("'Test Target'"));
    assert_eq!(
        card(&written, "PVFRAME"),
        Some("'s20000102T030000Z-0a1b2c-0001'")
    );
    // The pixels as they were delivered.
    assert_eq!(&file[BLOCK..BLOCK + DATA.len()], DATA);
    assert_eq!(file.len(), 2 * BLOCK);
}

#[test]
fn a_kind_of_frame_that_failed_takes_the_requests_filter_and_target_with_it() {
    let changed = with("IMAGETYP", Some("IMAGETYP= 'Dark Frame'"));
    let wanted = expected();
    let (file, faults) = kept(&changed, Source::Request(&wanted)).unwrap();
    assert_eq!(
        faults,
        [Fault {
            keyword: "IMAGETYP",
            problem: Problem::Mismatch(Some(Compared {
                expected: Reading::Name("Light Frame"),
                delivered: Some(Reading::Name("Dark Frame")),
            })),
        }]
    );
    let written = cards(&file);
    for keyword in ["IMAGETYP", "FILTER", "OBJECT"] {
        assert_eq!(card(&written, keyword), None, "{keyword}");
    }
}

#[test]
fn a_size_that_differs_from_the_request_is_written_as_delivered() {
    // 4 x 2 is what the data holds; the camera was asked for 5 x 2.
    let wanted = Expected {
        width: 5,
        ..expected()
    };
    let (file, faults) = kept(GOOD, Source::Request(&wanted)).unwrap();
    assert_eq!(
        faults,
        [Fault {
            keyword: "NAXIS1",
            problem: Problem::Mismatch(Some(Compared {
                expected: Reading::Whole(5),
                delivered: Some(Reading::Whole(4)),
            })),
        }]
    );
    let written = cards(&file);
    assert_eq!(card(&written, "NAXIS1"), Some("4"));
    assert_eq!(card(&written, "NAXIS2"), Some("2"));
}

#[test]
fn pixels_that_cannot_be_read_are_not_salvaged() {
    for (keyword, card) in [
        ("BITPIX", "BITPIX  =                    8"),
        ("NAXIS", "NAXIS   =                    3"),
        ("BZERO", "BZERO   =                    0"),
        ("BSCALE", "BSCALE  =                  2.0"),
        ("BLANK", "BLANK   =                    0"),
        ("NAXIS1", "NAXIS1  =                    0"),
    ] {
        let mut cards = with(
            if keyword == "BLANK" { "BZERO" } else { keyword },
            Some(card),
        );
        if keyword == "BLANK" {
            cards.push(card.to_owned());
        }
        let wanted = expected();
        let bytes = delivery(&cards);
        let (delivered, _) = header_of(&bytes);
        assert!(
            delivered.salvage(Source::Request(&wanted)).is_err(),
            "{keyword}"
        );
    }
    // A missing size.
    let bytes = delivery(&with("NAXIS2", None));
    let (delivered, _) = header_of(&bytes);
    assert!(delivered.salvage(Source::Request(&expected())).is_err());
}

#[test]
fn an_unclaimed_image_has_no_frame_and_no_value_from_a_request() {
    let (software, session) = (text("0.0.0"), text("s20000102T030000Z-0a1b2c"));
    let (file, faults) = kept(GOOD, unclaimed(&software, &session)).unwrap();
    assert_eq!(faults, []);
    let written = cards(&file);
    for keyword in ["PVFRAME", "OBJECT", "FILTER", "SET-TEMP", "SITELAT"] {
        assert_eq!(card(&written, keyword), None, "{keyword}");
    }
    assert_eq!(
        card(&written, "PVSESSN"),
        Some("'s20000102T030000Z-0a1b2c'")
    );
    assert_eq!(card(&written, "SWCREATE"), Some("'Postvorta 0.0.0'"));
    // What the delivery said, since there is no request to differ from.
    assert_eq!(card(&written, "IMAGETYP"), Some("'Light Frame'"));
    assert_eq!(card(&written, "GAIN"), Some("139"));
    assert_eq!(card(&written, "OFFSET"), Some("21"));
    assert_eq!(card(&written, "BAYERPAT"), Some("'RGGB    '"));
    assert_eq!(card(&written, "YBAYROFF"), Some("1"));
    assert_eq!(&file[BLOCK..BLOCK + DATA.len()], DATA);
}

#[test]
fn an_unclaimed_image_leaves_out_what_cannot_be_read() {
    let (software, session) = (text("0.0.0"), text("s20000102T030000Z-0a1b2c"));
    // A gain with a fraction, a kind of frame Postvorta does not store, no
    // observation time and half a color filter array.
    let mut changed = with("GAIN", Some("GAIN    =                  1.5"));
    changed.retain(|card| !card.starts_with("DATE-OBS") && !card.starts_with("XBAYROFF"));
    changed.retain(|card| !card.starts_with("IMAGETYP"));
    changed.push("IMAGETYP= 'Flat Frame'".to_owned());
    let (file, faults) = kept(&changed, unclaimed(&software, &session)).unwrap();
    let keywords: Vec<_> = faults.iter().map(|fault| fault.keyword).collect();
    assert_eq!(
        keywords,
        ["IMAGETYP", "GAIN", "DATE-OBS", "XBAYROFF"],
        "{faults:?}"
    );
    let written = cards(&file);
    for keyword in [
        "IMAGETYP", "GAIN", "DATE-OBS", "TIMESYS", "BAYERPAT", "YBAYROFF",
    ] {
        assert_eq!(card(&written, keyword), None, "{keyword}");
    }
    assert_eq!(card(&written, "OFFSET"), Some("21"));
}

#[test]
fn nothing_private_reaches_a_kept_file() {
    let (software, session) = (text("0.0.0"), text("s20000102T030000Z-0a1b2c"));
    let wanted = expected();
    for source in [Source::Request(&wanted), unclaimed(&software, &session)] {
        let (file, _) = kept(GOOD, source).unwrap();
        let holds = |part: &str| file.windows(part.len()).any(|w| w == part.as_bytes());
        let found = holds("zz") || holds("SITELAT");
        assert!(!found);
    }
}
