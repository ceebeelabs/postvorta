//! Session and frame IDs against ADR 0036: `s<UTC YYYYMMDDTHHMMSSZ>-<6 hex>`,
//! and for a frame the session ID, `-` and a number of at least 4 digits.

use postvorta_model::{FrameId, SessionId, UtcSecond};

fn session() -> SessionId {
    let start = UtcSecond::new(2026, 1, 2, 3, 4, 5).unwrap();
    SessionId::new(start, [0x00, 0xab, 0x9f])
}

#[test]
fn session_id_has_the_adr_form() {
    assert_eq!(session().to_string(), "s20260102T030405Z-00ab9f");
    assert_eq!("s20260102T030405Z-00ab9f".parse(), Ok(session()));
}

#[test]
fn frame_id_appends_at_least_four_digits() {
    for (number, suffix) in [
        (0, "0000"),
        (1, "0001"),
        (9999, "9999"),
        (10_000, "10000"),
        (u32::MAX, "4294967295"),
    ] {
        let id = FrameId::new(session(), number);
        let text = format!("s20260102T030405Z-00ab9f-{suffix}");
        assert_eq!(id.to_string(), text);
        assert_eq!(text.parse(), Ok(id));
        assert_eq!((id.session(), id.number()), (session(), number));
    }
}

/// docs/05-fits.md, section 6: letters, digits and `-`, at most 64 characters.
#[test]
fn the_longest_frame_id_meets_the_file_name_requirement() {
    let text = FrameId::new(session(), u32::MAX).to_string();
    assert!(text.len() <= 64);
    assert!(text.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
}

#[test]
fn other_spellings_of_a_session_id_are_refused() {
    for bad in [
        "",
        "20260102T030405Z-00ab9f",
        "S20260102T030405Z-00ab9f",
        "s20260102T030405-00ab9f",
        "s20260102t030405Z-00ab9f",
        "s20260102T030405Z-00AB9F",
        "s20260102T030405Z-00ab9",
        "s20260102T030405Z-00ab9f0",
        "s20260102T030405Z-00ab9g",
        "s20260102T030405Z00ab9f",
        "s2026010T030405Z-00ab9f",
        "s+0260102T030405Z-00ab9f",
        "s20261302T030405Z-00ab9f",
        "s20260102T240405Z-00ab9f",
        "s20260102T030405Z-00ab9f ",
        "s20260102T030405Z-00ab9f-0001",
        "s2026010é030405Z-00ab9f",
    ] {
        assert!(bad.parse::<SessionId>().is_err(), "{bad:?}");
    }
}

#[test]
fn other_spellings_of_a_frame_id_are_refused() {
    let session = "s20260102T030405Z-00ab9f";
    for suffix in [
        "",
        "-",
        "-1",
        "-001",
        "-00001",
        "-+001",
        "-000a",
        "-0001 ",
        "-0001-0002",
        "-4294967296",
        "0001",
    ] {
        let bad = format!("{session}{suffix}");
        assert!(bad.parse::<FrameId>().is_err(), "{bad:?}");
    }
}

#[test]
fn only_real_calendar_times_exist() {
    assert!(UtcSecond::new(2028, 2, 29, 23, 59, 59).is_some());
    assert!(UtcSecond::new(2000, 2, 29, 0, 0, 0).is_some());
    for (year, month, day, hour, minute, second) in [
        (2026, 2, 29, 0, 0, 0),
        (2100, 2, 29, 0, 0, 0),
        (2026, 4, 31, 0, 0, 0),
        (2026, 0, 1, 0, 0, 0),
        (2026, 1, 0, 0, 0, 0),
        (2026, 1, 1, 24, 0, 0),
        (2026, 1, 1, 0, 60, 0),
        (2026, 1, 1, 0, 0, 60),
        (10_000, 1, 1, 0, 0, 0),
    ] {
        assert!(UtcSecond::new(year, month, day, hour, minute, second).is_none());
    }
}

#[test]
fn ids_order_by_session_start_then_planned_number() {
    let later = SessionId::new(UtcSecond::new(2026, 1, 2, 3, 4, 6).unwrap(), [0; 3]);
    assert!(session() < later);
    assert!(FrameId::new(session(), 9999) < FrameId::new(session(), 10_000));
    assert!(FrameId::new(session(), 10_000) < FrameId::new(later, 1));
}
