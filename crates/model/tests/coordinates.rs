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
