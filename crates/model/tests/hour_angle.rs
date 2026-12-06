//! Hour angle against docs/02-mount.md, "Trigger and sides".

use postvorta_model::{Degrees, HourAngle, Hours, OfDate, PierSide, SiderealTime};

/// `H` in hours for a sidereal time and a right ascension, both in hours.
fn h(lst: f64, ra: f64) -> f64 {
    let lst = SiderealTime::new(Hours::new(lst).unwrap()).unwrap();
    let target = OfDate::new(Hours::new(ra).unwrap(), Degrees::new(0.0).unwrap()).unwrap();
    HourAngle::new(lst, target).hours().get()
}

fn hm(hours: f64, minutes: f64) -> f64 {
    hours + minutes / 60.0
}

fn close(a: f64, b: f64) {
    assert!((a - b).abs() < 1e-9, "{a} is not {b}");
}

#[test]
fn six_minutes_past_the_meridian_across_zero_hours() {
    close(h(hm(0.0, 5.0), hm(23.0, 59.0)), hm(0.0, 6.0));
}

#[test]
fn six_minutes_before_the_meridian_across_zero_hours() {
    close(h(hm(23.0, 59.0), hm(0.0, 5.0)), -hm(0.0, 6.0));
}

#[test]
fn negative_is_before_the_meridian_and_positive_past_it() {
    close(h(5.0, 6.0), -1.0);
    close(h(6.0, 5.0), 1.0);
    close(h(6.0, 6.0), 0.0);
}

#[test]
fn twelve_hours_either_way_is_minus_twelve() {
    close(h(12.0, 0.0), -12.0);
    close(h(0.0, 12.0), -12.0);
    close(h(18.0, 6.0), -12.0);
}

#[test]
fn just_inside_each_end_keeps_its_sign() {
    let second = 1.0 / 3600.0;
    close(h(12.0 - second, 0.0), 12.0 - second);
    close(h(12.0 + second, 0.0), -12.0 + second);
    close(h(0.0, 12.0 - second), -12.0 + second);
    close(h(0.0, 12.0 + second), 12.0 - second);
}

/// A difference a rounding error beyond -12 h must not come out as +12 h,
/// which is outside the range.
#[test]
fn a_rounding_error_never_reaches_plus_twelve() {
    let value = h(0.0, 12.0_f64.next_up());
    assert!((-12.0..12.0).contains(&value), "{value}");
}

#[test]
fn right_ascension_and_sidereal_time_are_from_zero_up_to_24_hours() {
    let dec = Degrees::new(0.0).unwrap();
    for bad in [-0.001, 24.0] {
        let hours = Hours::new(bad).unwrap();
        assert!(SiderealTime::new(hours).is_none());
        assert!(OfDate::new(hours, dec).is_none());
    }
}

fn side(lst: f64, ra: f64) -> PierSide {
    let lst = SiderealTime::new(Hours::new(lst).unwrap()).unwrap();
    let target = OfDate::new(Hours::new(ra).unwrap(), Degrees::new(0.0).unwrap()).unwrap();
    HourAngle::new(lst, target).driver_side()
}

#[test]
fn the_driver_picks_east_past_the_meridian_and_west_before_it_and_at_it() {
    assert_eq!(side(5.0, 6.0), PierSide::West);
    assert_eq!(side(6.0, 6.0), PierSide::West);
    assert_eq!(side(6.0, 5.0), PierSide::East);
    // Across zero hours.
    assert_eq!(side(hm(0.0, 5.0), hm(23.0, 59.0)), PierSide::East);
    assert_eq!(side(hm(23.0, 59.0), hm(0.0, 5.0)), PierSide::West);
}
