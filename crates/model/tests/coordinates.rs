//! Ranges of the coordinate types. That the two frames cannot be mixed is a
//! compile-fail test in `src/coords.rs`.

use postvorta_model::{Degrees, Hours, J2000, OfDate};

#[test]
fn units_are_finite() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(Hours::new(bad).is_none());
        assert!(Degrees::new(bad).is_none());
    }
}

#[test]
fn coordinates_keep_what_they_were_given() {
    let ra = Hours::new(5.5).unwrap();
    let dec = Degrees::new(-5.25).unwrap();
    let j2000 = J2000::new(ra, dec).unwrap();
    assert_eq!((j2000.ra(), j2000.dec()), (ra, dec));
    let of_date = OfDate::new(ra, dec).unwrap();
    assert_eq!((of_date.ra(), of_date.dec()), (ra, dec));
}

#[test]
fn declination_stops_at_the_poles() {
    let ra = Hours::new(0.0).unwrap();
    for (dec, valid) in [
        (90.0, true),
        (-90.0, true),
        (90.001, false),
        (-90.001, false),
    ] {
        let dec = Degrees::new(dec).unwrap();
        assert_eq!(J2000::new(ra, dec).is_some(), valid);
        assert_eq!(OfDate::new(ra, dec).is_some(), valid);
    }
}

#[test]
fn a_position_of_date_is_written_to_the_whole_second() {
    let said = |ra, dec| {
        OfDate::new(Hours::new(ra).unwrap(), Degrees::new(dec).unwrap())
            .unwrap()
            .to_string()
    };
    for (ra, dec, text) in [
        (
            11.032532474279535,
            90.0,
            "RA 11h 01m 57s, Dec +90° 00′ 00″ of date",
        ),
        (5.5, -5.3951, "RA 05h 30m 00s, Dec -05° 23′ 42″ of date"),
        // The sign of a declination under one degree is kept.
        (0.0, -0.5, "RA 00h 00m 00s, Dec -00° 30′ 00″ of date"),
        // One that rounds to zero has none to keep.
        (0.0, -0.0001, "RA 00h 00m 00s, Dec +00° 00′ 00″ of date"),
        // Rounding carries: no part reads 60, and right ascension no 24 h.
        (
            11.99999,
            9.99999,
            "RA 12h 00m 00s, Dec +10° 00′ 00″ of date",
        ),
        (23.99999, -90.0, "RA 00h 00m 00s, Dec -90° 00′ 00″ of date"),
    ] {
        assert_eq!(said(ra, dec), text);
    }
}
