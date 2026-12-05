//! Only a settled reading yields a value. What must not compile is tested in
//! `src/reading.rs`.

use postvorta_model::{IdleOrOk, Reading, Shown, Why};

#[test]
fn a_settled_reading_yields_its_value_and_state() {
    for state in [IdleOrOk::Idle, IdleOrOk::Ok] {
        let reading = Reading::reported(7, state);
        assert_eq!(reading.settled(), Some(&7));
        let Reading::Settled(settled) = reading else {
            panic!("not settled");
        };
        assert_eq!(settled.state(), state);
    }
}

#[test]
fn no_other_reading_yields_a_value() {
    for reading in [
        Reading::Unknown(Why::ConnectionLost),
        Reading::Busy(Shown::last(7)),
        Reading::Alert(Shown::last(7)),
        Reading::Busy(Shown::nothing()),
        Reading::<i32>::Alert(Shown::nothing()),
    ] {
        assert_eq!(reading.settled(), None, "{reading:?}");
    }
}

#[test]
fn a_last_report_can_be_displayed() {
    assert_eq!(Shown::last(7).to_string(), "7");
    assert_eq!(Shown::<i32>::nothing().to_string(), "nothing reported");
}
