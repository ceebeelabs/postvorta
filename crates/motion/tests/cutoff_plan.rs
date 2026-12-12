//! The settings of the tracking cutoff and the time budget before it
//! (ADR 0011; docs/02-mount.md, "Time budget"). Nothing here is measured on
//! a rig: the figures are made up to show the rules.

use std::time::Duration;

use postvorta_model::{Degrees, HourAngle, Hours, OfDate, SiderealTime};
use postvorta_motion::{ApprovalRefusal, JOURNAL_WAIT, NoRoom, PlanRefusal, Proposal, SecondSide};

fn secs(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

/// `H` of an hour-angle given in hours: sidereal time `h`, target at zero.
fn at(hours: f64) -> HourAngle {
    let lst = SiderealTime::new(Hours::new(hours.rem_euclid(24.0)).unwrap()).unwrap();
    let target = OfDate::new(Hours::new(0.0).unwrap(), Degrees::new(0.0).unwrap()).unwrap();
    HourAngle::new(lst, target)
}

/// A first side's limit 20 minutes after the meridian and a second side's an
/// hour after it, a 1 minute lead, 5 minutes to start the flip, and a 5 second
/// hold.
fn proposal() -> Proposal {
    new(300, Some(1200), Some(3600), Some(60)).unwrap()
}

/// All in seconds, with a hold of 5.
fn new(
    h_min: u64,
    h_max: Option<u64>,
    h_end: Option<u64>,
    lead: Option<u64>,
) -> Result<Proposal, PlanRefusal> {
    Proposal::new(
        secs(h_min),
        h_max.map(secs),
        h_end.map(secs),
        lead.map(secs),
        secs(5),
    )
}

#[test]
fn there_is_no_default_for_h_max_h_end_or_the_lead() {
    for (h_max, h_end, lead, refusal) in [
        (None, Some(3600), Some(60), PlanRefusal::NoHMax),
        (Some(1200), Some(3600), None, PlanRefusal::NoLead),
        (Some(1200), None, Some(60), PlanRefusal::NoHEnd),
    ] {
        assert_eq!(new(300, h_max, h_end, lead).unwrap_err(), refusal);
    }
    // All missing: the first is named, and nothing is made.
    assert!(new(300, None, None, None).is_err());
}

#[test]
fn h_min_has_to_be_earlier_than_h_max_minus_the_lead() {
    // H_max - L = 1140 s.
    assert!(new(1139, Some(1200), Some(3600), Some(60)).is_ok());
    for h_min in [1140, 1141, 1200, 3000] {
        let refused = new(h_min, Some(1200), Some(3600), Some(60)).unwrap_err();
        assert!(
            matches!(refused, PlanRefusal::HMinNotBeforeCutoff { .. }),
            "{refused:?}"
        );
    }
    // A lead as long as H_max starts the cutoff at the meridian or before.
    let refused = new(0, Some(60), Some(3600), Some(60)).unwrap_err();
    assert!(matches!(
        refused,
        PlanRefusal::HMinNotBeforeCutoff { .. } | PlanRefusal::LeadTooShort { .. }
    ));
}

#[test]
fn h_end_minus_the_lead_has_to_be_later_than_h_max_and_h_end_below_12_hours() {
    // H_max = 1200 s and L = 60 s: H_end has to be above 1260 s.
    assert!(new(300, Some(1200), Some(1261), Some(60)).is_ok());
    for h_end in [0, 59, 1200, 1259, 1260] {
        let refused = new(300, Some(1200), Some(h_end), Some(60)).unwrap_err();
        assert_eq!(
            refused,
            PlanRefusal::HEndNotAfterHMax {
                h_end: secs(h_end),
                h_max: secs(1200),
                lead: secs(60)
            }
        );
    }
    assert!(new(300, Some(1200), Some(43_199), Some(60)).is_ok());
    for h_end in [43_200, 90_000] {
        assert_eq!(
            new(300, Some(1200), Some(h_end), Some(60)).unwrap_err(),
            PlanRefusal::HEndTooLate { h_end: secs(h_end) }
        );
    }
}

#[test]
fn a_lead_that_cannot_hold_the_waits_is_refused() {
    // Two journal waits and the hold have to fit in the lead.
    let needed = JOURNAL_WAIT * 2 + secs(5);
    let with = |lead| {
        Proposal::new(
            secs(0),
            Some(secs(1200)),
            Some(secs(3600)),
            Some(lead),
            secs(5),
        )
    };
    assert!(with(needed + secs(1)).is_ok());
    assert_eq!(
        with(needed).unwrap_err(),
        PlanRefusal::LeadTooShort { needed }
    );
}

#[test]
fn both_limits_have_to_be_approved_as_shown_and_nothing_else_is_approved() {
    let proposal = proposal();
    assert_eq!(proposal.h_max(), secs(1200));
    assert_eq!(proposal.h_end(), secs(3600));
    assert_eq!(
        proposal.approve(secs(1199), secs(3600)).unwrap_err(),
        ApprovalRefusal::Different {
            shown: secs(1200),
            approved: secs(1199)
        }
    );
    assert_eq!(
        proposal.approve(secs(1200), secs(3601)).unwrap_err(),
        ApprovalRefusal::DifferentHEnd {
            shown: secs(3600),
            approved: secs(3601)
        }
    );
    let plan = proposal.approve(secs(1200), secs(3600)).unwrap();
    assert_eq!(plan.h_max(), secs(1200));
    assert_eq!(plan.h_end(), secs(3600));
    assert_eq!(plan.lead(), secs(60));
    assert_eq!(plan.h_min(), secs(300));
}

#[test]
fn the_time_left_is_the_hour_angle_to_h_max_minus_the_lead() {
    let plan = proposal().approve(secs(1200), secs(3600)).unwrap();
    // H = -0.5 h; the cutoff starts at H = 1140 s = 0.31667 h: 0.81667 h away,
    // at 3590 s for each hour.
    let left = plan.time_before_cutoff(at(-0.5)).unwrap();
    let expected = (1140.0 / 3600.0 + 0.5) * 3590.0;
    assert!((left.as_secs_f64() - expected).abs() < 0.01, "{left:?}");
    // At and beyond the start of the cutoff there is nothing left.
    assert_eq!(plan.time_before_cutoff(at(0.32)), None);
    assert!(plan.time_before_cutoff(at(0.31)).is_some());
    assert_eq!(plan.time_before_cutoff(at(0.5)), None);
    // Half a day before is half a day away, not wrapped.
    assert!(plan.time_before_cutoff(at(-11.9)).unwrap() > secs(40_000));
}

#[test]
fn an_exposure_starts_only_if_it_and_the_margin_fit() {
    let plan = proposal().approve(secs(1200), secs(3600)).unwrap();
    // 0.31667 h - (-0.1 h) = 0.41667 h = 1495.8 s left.
    let h = at(-0.1);
    let left = plan.time_before_cutoff(h).unwrap();
    assert!((left.as_secs_f64() - 1495.8).abs() < 0.1, "{left:?}");
    let margin = secs(10);
    assert!(plan.fits(h, secs(1485), margin).is_ok());
    // Exactly the time left is allowed; a moment more is not.
    assert!(plan.fits(h, left - margin, margin).is_ok());
    let refused = plan
        .fits(h, left - margin + Duration::from_millis(1), margin)
        .unwrap_err();
    assert!(matches!(refused, NoRoom::Short { .. }), "{refused:?}");
    // With nothing left, not even a very short exposure.
    let late = plan.fits(at(0.4), Duration::from_millis(10), Duration::ZERO);
    assert_eq!(late.unwrap_err(), NoRoom::None);
}

/// What is said of a watched second side, at `h` hours of hour angle.
fn watched(h: f64, h_end: u64, left: Option<Duration>) -> String {
    SecondSide::Watched {
        hour_angle: at(h),
        h_end: secs(h_end),
        left,
    }
    .to_string()
}

#[test]
fn the_second_side_is_said_in_hours_and_minutes() {
    assert_eq!(
        watched(0.5009, 3600, Some(secs(1731))),
        "on the second side at hour angle 0 h 30 min, with the limit at 1 h 00 min: the cutoff \
         begins in 0 h 28 min"
    );
    // The hour angle is rounded to the nearest minute and carries into the
    // hour; the limit and the time left are never said to be later or longer
    // than they are.
    assert_eq!(
        watched(0.9999, 5459, Some(secs(3659))),
        "on the second side at hour angle 1 h 00 min, with the limit at 1 h 30 min: the cutoff \
         begins in 1 h 00 min"
    );
}

#[test]
fn an_hour_angle_before_the_meridian_keeps_its_sign() {
    let said = watched(-0.25, 3600, None);
    assert!(said.contains("hour angle -0 h 15 min,"), "{said}");
    // What rounds to nothing has none.
    let said = watched(-0.001, 3600, None);
    assert!(said.contains("hour angle 0 h 00 min,"), "{said}");
}

#[test]
fn the_last_minute_and_a_due_cutoff_are_not_said_as_no_time_left() {
    let said = watched(0.9, 3600, Some(secs(60)));
    assert!(said.ends_with("the cutoff begins in 0 h 01 min"), "{said}");
    let said = watched(0.9, 3600, Some(Duration::from_millis(59_999)));
    assert!(
        said.ends_with("the cutoff begins in less than 1 min"),
        "{said}"
    );
    let said = watched(0.9, 3600, None);
    assert!(said.ends_with("the cutoff is due"), "{said}");
}
