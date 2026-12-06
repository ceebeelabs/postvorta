//! Offsets on the sphere. Expected values are exact geometry: a one-degree
//! step along a meridian changes only declination; at 60° declination a
//! one-degree step east changes right ascension by about 2 degrees of RA
//! angle (1 / cos 60°) less the curvature of the great circle.

use postvorta_astro::{Error, Offset, displace, offset, separation};
use postvorta_model::{Degrees, Hours, J2000};

fn p(ra_hours: f64, dec: f64) -> J2000 {
    J2000::new(Hours::new(ra_hours).unwrap(), Degrees::new(dec).unwrap()).unwrap()
}

fn off(bearing: f64, distance: f64) -> Offset {
    Offset {
        bearing: Degrees::new(bearing).unwrap(),
        distance: Degrees::new(distance).unwrap(),
    }
}

#[test]
fn separation_of_known_pairs() {
    assert!((separation(p(0.0, 0.0), p(6.0, 0.0)).get() - 90.0).abs() < 1e-9);
    assert!((separation(p(0.0, 90.0), p(5.0, 0.0)).get() - 90.0).abs() < 1e-9);
    assert!((separation(p(0.0, 10.0), p(12.0, -10.0)).get() - 180.0).abs() < 1e-9);
    assert_eq!(separation(p(3.0, 4.0), p(3.0, 4.0)).get(), 0.0);
}

#[test]
fn separation_across_the_zero_hour_is_small() {
    // 23.9999 h and 0.0001 h are 0.0002 h = 0.003 degrees apart at the equator,
    // where raw subtraction would give almost 24 h.
    let s = separation(p(23.9999, 0.0), p(0.0001, 0.0)).get();
    assert!((s - 0.003).abs() < 1e-9, "{s}");
}

#[test]
fn offset_north_and_east() {
    let o = offset(p(5.0, 10.0), p(5.0, 11.0)).unwrap();
    assert!(
        o.bearing.get().min(360.0 - o.bearing.get()) < 1e-9
            && (o.distance.get() - 1.0).abs() < 1e-9
    );
    let o = offset(p(5.0, 0.0), p(5.0 + 1.0 / 15.0, 0.0)).unwrap();
    assert!((o.bearing.get() - 90.0).abs() < 1e-9 && (o.distance.get() - 1.0).abs() < 1e-9);
    let o = offset(p(5.0, 0.0), p(5.0, -1.0)).unwrap();
    assert!((o.bearing.get() - 180.0).abs() < 1e-9);
    let o = offset(p(5.0, 0.0), p(5.0 - 1.0 / 15.0, 0.0)).unwrap();
    assert!((o.bearing.get() - 270.0).abs() < 1e-9);
}

#[test]
fn offset_across_the_zero_hour_goes_east_not_round_the_sky() {
    let o = offset(p(23.9999, 0.0), p(0.0001, 0.0)).unwrap();
    assert!((o.bearing.get() - 90.0).abs() < 1e-9);
    assert!((o.distance.get() - 0.003).abs() < 1e-9);
}

#[test]
fn displace_undoes_offset() {
    for (a, b) in [
        (p(0.0, 0.0), p(0.01, 0.2)),
        (p(23.99, 85.0), p(0.01, 86.0)),
        (p(12.0, -89.0), p(3.0, -88.5)),
        (p(1.0, 20.0), p(13.0, -20.0)),
    ] {
        let o = offset(a, b).unwrap();
        let c = displace(a, o).unwrap();
        let e = separation(b, c).get() * 3600.0;
        assert!(e < 1e-6, "off by {e}\"");
    }
}

#[test]
fn the_offset_applies_at_another_place_by_bearing_and_distance() {
    // A correction measured at one place is applied at the starting point of
    // the next go-to: bearing and distance carry over, not the RA difference.
    let o = offset(p(5.0, 60.0), p(5.0, 60.5)).unwrap();
    let moved = displace(p(20.0, -30.0), o).unwrap();
    assert!((moved.dec().get() - -29.5).abs() < 1e-9);
    assert!((moved.ra().get() - 20.0).abs() < 1e-9);
}

#[test]
fn displace_wraps_right_ascension() {
    let r = displace(p(23.9999, 0.0), off(90.0, 0.03)).unwrap();
    assert!((0.0..24.0).contains(&r.ra().get()));
    assert!(r.ra().get() < 0.01, "{}", r.ra().get());
}

#[test]
fn the_bearing_at_a_pole_is_refused_not_guessed() {
    assert_eq!(offset(p(0.0, 90.0), p(1.0, 80.0)), Err(Error::AtPole));
    assert_eq!(displace(p(0.0, -90.0), off(10.0, 1.0)), Err(Error::AtPole));
    // No movement needs no bearing.
    assert!(displace(p(0.0, 90.0), off(0.0, 0.0)).is_ok());
    assert!(offset(p(0.0, 90.0), p(0.0, 90.0)).is_ok());
}
