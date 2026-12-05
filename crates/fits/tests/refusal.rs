//! What the header model and the writer refuse, and what they leave behind.

use std::io::{self, Cursor, Seek, SeekFrom, Write};

use postvorta_fits::{
    DateObs, Header, HeaderError, Kind, RowOrder, Text, TextError, WriteError, Writer,
};

fn text(value: &str) -> Text {
    Text::new(value).unwrap()
}

fn header() -> Header {
    Header {
        width: 4,
        height: 2,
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
        bayer: None,
        instrument: text("Test Camera"),
        software_version: text("0.0.0"),
        frame_id: text("frame"),
        session_id: text("session"),
    }
}

#[test]
fn strings_over_68_characters_are_refused() {
    assert!(Text::new(&"x".repeat(68)).is_ok());
    assert_eq!(Text::new(&"x".repeat(69)), Err(TextError::TooLong));
    // A quote takes two characters of the card.
    assert!(Text::new(&format!("{}'", "x".repeat(66))).is_ok());
    assert_eq!(
        Text::new(&format!("{}'", "x".repeat(67))),
        Err(TextError::TooLong)
    );
}

#[test]
fn strings_that_are_not_printable_ascii_are_refused() {
    assert!(Text::new(" ~").is_ok());
    for bad in ["a\nb", "a\tb", "a\0b", "\u{1f}", "\u{7f}", "é", "Hα"] {
        assert_eq!(Text::new(bad), Err(TextError::NotPrintableAscii), "{bad:?}");
    }
}

/// Everything the writer left in the stream when it refused the header.
fn refused(header: &Header) -> HeaderError {
    let mut out = Cursor::new(Vec::new());
    let error = match Writer::new(&mut out, header) {
        Ok(_) => panic!("the header was accepted"),
        Err(WriteError::Header(error)) => error,
        Err(other) => panic!("{other}"),
    };
    assert!(out.into_inner().is_empty());
    error
}

#[test]
fn the_composed_software_name_must_fit() {
    // "Postvorta " is 10 of the 68 characters.
    let fits = Header {
        software_version: text(&"1".repeat(58)),
        ..header()
    };
    assert!(Writer::new(Cursor::new(Vec::new()), &fits).is_ok());
    let long = Header {
        software_version: text(&"1".repeat(59)),
        ..header()
    };
    assert_eq!(
        refused(&long),
        HeaderError::Text("SWCREATE", TextError::TooLong)
    );
}

#[test]
fn binning_other_than_one_is_refused() {
    let x = Header {
        x_binning: 2,
        ..header()
    };
    assert_eq!(refused(&x), HeaderError::Binning);
    let y = Header {
        y_binning: 0,
        ..header()
    };
    assert_eq!(refused(&y), HeaderError::Binning);
}

#[test]
fn an_empty_or_unaddressable_image_is_refused() {
    for (width, height) in [(0, 2), (4, 0), (u32::MAX, u32::MAX)] {
        let bad = Header {
            width,
            height,
            ..header()
        };
        assert_eq!(refused(&bad), HeaderError::Dimensions);
    }
}

#[test]
fn a_number_a_card_cannot_hold_is_refused_and_not_named_by_value() {
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 1e300, 1e-300] {
        let bad = Header {
            exposure_seconds: value,
            ..header()
        };
        assert_eq!(refused(&bad), HeaderError::Number("EXPTIME"));
        let bad = Header {
            focal_length_mm: Some(value),
            ..header()
        };
        assert_eq!(refused(&bad), HeaderError::Number("FOCALLEN"));
    }
    let message = HeaderError::Number("EXPTIME").to_string();
    assert!(message.contains("EXPTIME"), "{message}");
}

#[test]
fn only_a_real_utc_time_with_milliseconds_is_taken() {
    for good in [
        "2000-02-29T00:00:00.000",
        "2024-02-29T23:59:59.999",
        "2025-12-31T12:00:00.000",
    ] {
        assert!(DateObs::new(good).is_some(), "{good}");
    }
    for bad in [
        "",
        "2000-01-02",
        "2000-01-02T03:04:05",
        "2000-01-02T03:04:05.67",
        "2000-01-02T03:04:05.6789",
        "2000-01-02T03:04:05.678Z",
        "2000-01-02 03:04:05.678",
        "2000-01-02T03:04:05,678",
        "+000-01-02T03:04:05.678",
        "2000-1-002T03:04:05.678",
        "2000-00-02T03:04:05.678",
        "2000-13-02T03:04:05.678",
        "2000-01-00T03:04:05.678",
        "2000-04-31T03:04:05.678",
        "1900-02-29T03:04:05.678",
        "2000-01-02T24:00:00.000",
        "2000-01-02T03:60:05.678",
        "2000-01-02T03:04:60.000",
        "2000-01-02T03:04:05.67é",
    ] {
        assert!(DateObs::new(bad).is_none(), "{bad}");
    }
}

#[test]
fn data_may_arrive_in_any_pieces() {
    let data: Vec<u8> = (0..3000 * 2).map(|i| (i * 7 % 251) as u8).collect();
    let big = Header {
        width: 3000,
        height: 1,
        ..header()
    };
    let write = |piece: usize| {
        let mut writer = Writer::new(Cursor::new(Vec::new()), &big).unwrap();
        for part in data.chunks(piece) {
            writer.write(part).unwrap();
        }
        writer.finish().unwrap().into_inner()
    };
    let whole = write(data.len());
    // Header block, then 6000 bytes of data in three blocks.
    assert_eq!(whole.len(), 2880 * 4);
    assert_eq!(&whole[2880..2880 + data.len()], data);
    assert!(whole[2880 + data.len()..].iter().all(|&byte| byte == 0));
    for piece in [1, 3, 5, 2879] {
        assert_eq!(write(piece), whole, "pieces of {piece}");
    }
}

#[test]
fn data_that_fills_a_block_gets_no_padding() {
    let one_block = Header {
        width: 1440,
        height: 1,
        ..header()
    };
    let mut writer = Writer::new(Cursor::new(Vec::new()), &one_block).unwrap();
    writer.write(&[0xff; 2880]).unwrap();
    let bytes = writer.finish().unwrap().into_inner();
    assert_eq!(bytes.len(), 5760);
    // 720 words of all ones: a ones' complement sum of all ones.
    let card = format!("{:<80}", "DATASUM = '4294967295'");
    assert!(bytes.chunks(80).any(|found| found == card.as_bytes()));
}

#[test]
fn the_header_comes_first_with_a_blank_checksum() {
    let mut out = Cursor::new(Vec::new());
    // The writer is left unfinished, as by a transfer that stops.
    {
        let mut writer = Writer::new(&mut out, &header()).unwrap();
        writer.write(&[1, 2, 3]).unwrap();
    }
    let bytes = out.into_inner();
    assert_eq!(bytes.len(), 2880 + 3);
    let card = format!("{:<80}", "DATASUM = '          '");
    assert!(bytes.chunks(80).any(|found| found == card.as_bytes()));
}

#[test]
fn a_file_that_starts_partway_into_a_stream_patches_its_own_checksum() {
    let mut alone = Writer::new(Cursor::new(Vec::new()), &header()).unwrap();
    alone.write(&[9; 16]).unwrap();
    let alone = alone.finish().unwrap().into_inner();

    let mut out = Cursor::new(b"before".to_vec());
    out.seek(SeekFrom::End(0)).unwrap();
    let mut writer = Writer::new(out, &header()).unwrap();
    writer.write(&[9; 16]).unwrap();
    let mut out = writer.finish().unwrap();
    assert_eq!(out.position(), 6 + 5760);
    out.write_all(b"after").unwrap();
    assert_eq!(out.into_inner(), [b"before", &alone[..], b"after"].concat());
}

#[test]
fn extra_data_is_not_written_and_ends_the_file() {
    let mut out = Cursor::new(Vec::new());
    let mut writer = Writer::new(&mut out, &header()).unwrap();
    writer.write(&[1; 10]).unwrap();
    assert!(matches!(
        writer.write(&[2; 7]),
        Err(WriteError::TooMuchData)
    ));
    assert!(matches!(writer.write(&[2; 6]), Err(WriteError::Failed)));
    assert!(matches!(writer.finish(), Err(WriteError::Failed)));
    assert_eq!(out.into_inner().len(), 2880 + 10);
}

#[test]
fn short_data_does_not_finish() {
    let mut out = Cursor::new(Vec::new());
    let mut writer = Writer::new(&mut out, &header()).unwrap();
    writer.write(&[1; 15]).unwrap();
    assert!(matches!(writer.finish(), Err(WriteError::TooLittleData)));
    assert_eq!(out.into_inner().len(), 2880 + 15);
}

/// A stream that fails one chosen operation.
struct Failing {
    inner: Cursor<Vec<u8>>,
    /// Writes left before one fails.
    writes: usize,
    seek: bool,
    flush: bool,
}

impl Write for Failing {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.writes == 0 {
            self.writes = usize::MAX;
            return Err(io::Error::other("write"));
        }
        self.writes -= 1;
        self.inner.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.flush {
            Err(io::Error::other("flush"))
        } else {
            Ok(())
        }
    }
}

impl Seek for Failing {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        // Asking for the position moves nothing and is let through.
        if self.seek && to != SeekFrom::Current(0) {
            Err(io::Error::other("seek"))
        } else {
            self.inner.seek(to)
        }
    }
}

fn failing() -> Failing {
    Failing {
        inner: Cursor::new(Vec::new()),
        writes: usize::MAX,
        seek: false,
        flush: false,
    }
}

#[test]
fn an_error_from_the_stream_is_never_reported_as_a_finished_file() {
    let out = Failing {
        writes: 0,
        ..failing()
    };
    assert!(matches!(
        Writer::new(out, &header()),
        Err(WriteError::Io(_))
    ));

    // The header is write 1; the data is write 2.
    let out = Failing {
        writes: 1,
        ..failing()
    };
    let mut writer = Writer::new(out, &header()).unwrap();
    assert!(matches!(writer.write(&[0; 16]), Err(WriteError::Io(_))));
    assert!(matches!(writer.write(&[0; 16]), Err(WriteError::Failed)));
    assert!(matches!(writer.finish(), Err(WriteError::Failed)));

    // Then the padding is write 3 and the checksum card write 4.
    for writes in [2, 3] {
        let out = Failing {
            writes,
            ..failing()
        };
        let mut writer = Writer::new(out, &header()).unwrap();
        writer.write(&[0; 16]).unwrap();
        assert!(matches!(writer.finish(), Err(WriteError::Io(_))));
    }

    for out in [
        Failing {
            seek: true,
            ..failing()
        },
        Failing {
            flush: true,
            ..failing()
        },
    ] {
        let mut writer = Writer::new(out, &header()).unwrap();
        writer.write(&[0; 16]).unwrap();
        assert!(matches!(writer.finish(), Err(WriteError::Io(_))));
    }
}
