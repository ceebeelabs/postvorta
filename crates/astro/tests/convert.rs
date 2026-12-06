//! Conversion tests. Sources of the expected values:
//!
//! * ERFA `Atci13` (IAU 2000/2006 astrometry, the same library through its
//!   own entry point): for a star without proper motion or parallax it gives
//!   the CIRS position; the right ascension minus the equation of origins
//!   (`eo`, which `Atci13` returns) is the equinox-based apparent place.
//!   It differs from `to_of_date` only by gravitational light deflection,
//!   at most a few milliarcseconds away from the Sun: tolerance 0.02".
//! * The general precession in right ascension, m + n sin(RA) tan(Dec) with
//!   m = 3.07496 s and n = 1.33621 s per Julian year at J2000 (Explanatory
//!   Supplement to the Astronomical Almanac), checked at a tolerance of 30",
//!   which covers nutation (up to 17") and aberration (up to 20.5").
//!
//! The Atci13 check also covers aberration: its effect (up to 20.5") is far
//! above the tolerance.

use erfars::astrometry::Atci13;
use postvorta_astro::{Error, Utc, to_j2000, to_of_date};
use postvorta_model::{Degrees, Hours, J2000, OfDate};

fn j2000(ra_hours: f64, dec: f64) -> J2000 {
    J2000::new(Hours::new(ra_hours).unwrap(), Degrees::new(dec).unwrap()).unwrap()
}

fn of_date(ra_hours: f64, dec: f64) -> OfDate {
    OfDate::new(Hours::new(ra_hours).unwrap(), Degrees::new(dec).unwrap()).unwrap()
}

fn at(y: i32, m: i32, d: i32, hh: i32, mm: i32) -> Utc {
    Utc::new(y, m, d, hh, mm, 0.0).unwrap()
}

/// Separation in arcseconds between two (RA hours, Dec degrees) pairs.
fn arcsec_between(a: (f64, f64), b: (f64, f64)) -> f64 {
    let (ra1, d1) = (a.0 * 15.0_f64.to_radians(), a.1.to_radians());
    let (ra2, d2) = (b.0 * 15.0_f64.to_radians(), b.1.to_radians());
    let v1 = [d1.cos() * ra1.cos(), d1.cos() * ra1.sin(), d1.sin()];
    let v2 = [d2.cos() * ra2.cos(), d2.cos() * ra2.sin(), d2.sin()];
    let c = [
        v1[1] * v2[2] - v1[2] * v2[1],
        v1[2] * v2[0] - v1[0] * v2[2],
        v1[0] * v2[1] - v1[1] * v2[0],
    ];
    let s = (c[0] * c[0] + c[1] * c[1] + c[2] * c[2]).sqrt();
    let d = v1[0] * v2[0] + v1[1] * v2[1] + v1[2] * v2[2];
    s.atan2(d).to_degrees() * 3600.0
}

fn pair(p: OfDate) -> (f64, f64) {
    (p.ra().get(), p.dec().get())
}

/// ERFA's apparent place by `Atci13`, as (RA hours, Dec degrees), for the UTC
/// time given as a Julian date pair taken through the same scales.
fn erfa_apparent(ra_h: f64, dec: f64, tt1: f64, tt2: f64) -> (f64, f64) {
    let (ri, di, eo) = Atci13(
        ra_h * 15.0_f64.to_radians(),
        dec.to_radians(),
        0.0,
        0.0,
        0.0,
        0.0,
        tt1,
        tt2,
    );
    let ra = (ri - eo).rem_euclid(std::f64::consts::TAU);
    (ra * 12.0 / std::f64::consts::PI, di.to_degrees())
}

/// Terrestrial Time as a two-part Julian date, for the dates used below,
/// computed independently of the crate: JD of 12:00 UTC plus the leap-second
/// offset (TT - UTC = 37 s + 32.184 s = 69.184 s from 2017 on).
fn tt_of(y: i32, m: i32, d: i32, hh: i32, mm: i32) -> (f64, f64) {
    let ((j1, j2), _) = erfars::calendar::Cal2jd(y, m, d).unwrap();
    (
        j1,
        j2 + (hh as f64 * 3600.0 + mm as f64 * 60.0 + 69.184) / 86400.0,
    )
}

#[test]
fn agrees_with_erfa_atci13_across_the_year() {
    let stars = [
        (0.0, 0.0),
        (5.5, -20.0),
        (12.3, 45.0),
        (18.6, 38.78),
        (23.9, -60.0),
        (14.0, 80.0),
        (2.0, 89.0),
        (9.0, -89.0),
    ];
    for (y, m, d) in [
        (2026, 1, 15),
        (2026, 4, 15),
        (2026, 7, 15),
        (2026, 10, 15),
        (2030, 12, 31),
    ] {
        let t = at(y, m, d, 3, 30);
        let (t1, t2) = tt_of(y, m, d, 3, 30);
        for (ra, dec) in stars {
            let want = erfa_apparent(ra, dec, t1, t2);
            let got = pair(to_of_date(j2000(ra, dec), t));
            let e = arcsec_between(got, want);
            assert!(e < 0.02, "{ra} h {dec}° on {y}-{m}-{d}: off by {e}\"");
        }
    }
}

#[test]
fn precession_rate_matches_the_published_constants() {
    // Star at RA 6 h, Dec 20°, 25 years after J2000, mid-year.
    let (ra, dec) = (6.0_f64, 20.0_f64);
    let years = 25.5;
    let m = 3.07496 / 3600.0; // hours per year
    let n = 1.33621 / 3600.0;
    let dra = (m + n * (ra * 15.0_f64.to_radians()).sin() * dec.to_radians().tan()) * years;
    let got = to_of_date(j2000(ra, dec), at(2025, 7, 1, 0, 0));
    let diff = (got.ra().get() - ra - dra) * 15.0 * 3600.0 * dec.to_radians().cos();
    assert!(diff.abs() < 30.0, "RA differs by {diff}\" from the rate");
}

#[test]
fn round_trips_to_a_microarcsecond() {
    let stars = [
        (0.0, 0.0),
        (23.999_999, 0.0),
        (12.0, 89.999),
        (6.0, -89.999),
        (0.0, 89.0),
        (11.9, 10.0),
    ];
    for t in [
        at(2026, 3, 1, 0, 0),
        at(2035, 9, 9, 23, 59),
        at(2001, 1, 1, 12, 0),
    ] {
        for (ra, dec) in stars {
            let p = j2000(ra, dec);
            let back = to_j2000(to_of_date(p, t), t);
            let e = arcsec_between(
                (p.ra().get(), p.dec().get()),
                (back.ra().get(), back.dec().get()),
            );
            assert!(e < 1e-6, "{ra} h {dec}°: round trip off by {e}\"");
            let q = of_date(ra, dec);
            let back = to_of_date(to_j2000(q, t), t);
            let e = arcsec_between(pair(q), pair(back));
            assert!(e < 1e-6, "{ra} h {dec}° of date: round trip off by {e}\"");
        }
    }
}

#[test]
fn the_zero_hour_wrap_stays_in_range() {
    let t = at(2026, 6, 1, 0, 0);
    // Just below 24 h in J2000 precesses past 24 h of date.
    let a = to_of_date(j2000(23.99, 0.0), t);
    assert!(
        a.ra().get() < 0.03,
        "expected a wrap to near 0 h, got {}",
        a.ra().get()
    );
    // Just above 0 h in J2000 stays near 0 h of date and never goes negative.
    let b = to_of_date(j2000(0.0, 0.0), t);
    assert!((0.0..24.0).contains(&b.ra().get()));
    // The inverse wraps the other way.
    let c = to_j2000(of_date(0.0, 0.0), t);
    assert!(
        c.ra().get() > 23.9,
        "expected a wrap to near 24 h, got {}",
        c.ra().get()
    );
}

#[test]
fn near_the_poles_declination_stays_within_range() {
    let t = at(2026, 6, 1, 0, 0);
    for dec in [90.0, -90.0] {
        let p = to_of_date(j2000(7.0, dec), t);
        assert!(p.dec().get().abs() <= 90.0);
        assert!(p.dec().get().abs() > 89.0);
    }
}

#[test]
fn an_impossible_time_is_refused() {
    assert!(matches!(
        Utc::new(2026, 2, 30, 0, 0, 0.0),
        Err(Error::BadTime(_))
    ));
    assert!(matches!(
        Utc::new(2026, 13, 1, 0, 0, 0.0),
        Err(Error::BadTime(_))
    ));
    assert!(matches!(
        Utc::new(2026, 1, 1, 25, 0, 0.0),
        Err(Error::BadTime(_))
    ));
    assert!(matches!(
        Utc::new(2026, 1, 1, 0, 0, f64::NAN),
        Err(Error::BadTime(_))
    ));
}

#[test]
fn seconds_past_the_end_of_the_day_are_refused_but_a_leap_second_is_not() {
    // No leap second at the end of 2026-01-01: 60 s would be 00:01:00.
    assert!(matches!(
        Utc::new(2026, 1, 1, 0, 0, 60.0),
        Err(Error::BadTime(_))
    ));
    assert!(matches!(
        Utc::new(2026, 1, 1, 23, 59, 60.0),
        Err(Error::BadTime(_))
    ));
    assert!(matches!(
        Utc::new(2026, 1, 1, 0, 0, -1.0),
        Err(Error::BadTime(_))
    ));
    // 2016-12-31 ended with a leap second, so 23:59:60 is a real instant.
    assert!(Utc::new(2016, 12, 31, 23, 59, 60.0).is_ok());
    assert!(Utc::new(2016, 12, 31, 23, 59, 59.5).is_ok());
}

#[test]
fn a_unix_time_is_the_utc_calendar_time_it_names() {
    // The caller reads the clock; the crate only maps the count of seconds.
    assert_eq!(Utc::from_unix(0, 0), Utc::new(1970, 1, 1, 0, 0, 0.0));
    assert_eq!(
        Utc::from_unix(951_782_400, 0),
        Utc::new(2000, 2, 29, 0, 0, 0.0)
    );
    assert_eq!(
        Utc::from_unix(1_700_000_000, 500_000_000),
        Utc::new(2023, 11, 14, 22, 13, 20.5)
    );
    assert_eq!(
        Utc::from_unix(1_700_000_000, 0),
        Utc::new(2023, 11, 14, 22, 13, 20.0)
    );
    // Before 1970 still has a calendar date.
    assert_eq!(Utc::from_unix(-1, 0), Utc::new(1969, 12, 31, 23, 59, 59.0));
}

#[test]
fn a_unix_time_with_a_nanosecond_count_of_a_second_or_more_is_refused() {
    assert!(Utc::from_unix(0, 1_000_000_000).is_err());
}
