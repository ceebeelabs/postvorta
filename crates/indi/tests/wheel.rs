//! The filter wheel adapter against the fake INDI server.

mod common;

#[path = "common/journal.rs"]
mod journal;

use std::time::Duration;

use common::{LONG, runtime, unknown_because, until};
use journal::Journal;
use postvorta_indi::{Client, IndiFilterWheel, WheelDeadlines};
use postvorta_model::{
    FilterWheel, FilterWheelReport, Link, Outcome, Reading, Serial, StepKind, Why,
};
use postvorta_testkit::indi::{FILTER_WHEEL, FakeIndiServer, Kind, Member, Property, State};
use tokio::time::{Instant, sleep};

const SERIAL: &str = "EXAMPLE-WHEEL-0001";

struct Rig {
    server: FakeIndiServer,
    client: Client,
    wheel: IndiFilterWheel,
}

async fn unconnected() -> Rig {
    let server = FakeIndiServer::start().unwrap();
    server.set_serial(FILTER_WHEEL, Some(SERIAL));
    let (client, mut claims) = Client::new(server.address());
    client.connect(LONG).await.unwrap();
    until(&client, |s| {
        s.switch(FILTER_WHEEL, "CONNECTION", "CONNECT")
            .settled()
            .is_some()
    })
    .await;
    let deadlines = WheelDeadlines {
        connect: LONG,
        select: LONG,
    };
    Rig {
        wheel: IndiFilterWheel::new(claims.take(FILTER_WHEEL).unwrap(), deadlines),
        server,
        client,
    }
}

async fn reports(rig: &Rig, done: impl Fn(&FilterWheelReport) -> bool) -> FilterWheelReport {
    let deadline = Instant::now() + LONG;
    loop {
        let report = rig.wheel.report();
        if done(&report) {
            return report;
        }
        assert!(Instant::now() < deadline, "{report:?}");
        sleep(Duration::from_millis(5)).await;
    }
}

/// Connected, with the first report of the slot in.
async fn ready() -> Rig {
    let rig = unconnected().await;
    assert_eq!(rig.wheel.connect().await, Outcome::Done);
    reports(&rig, |r| {
        r.slot.settled().is_some() && r.serial.settled().is_some()
    })
    .await;
    rig
}

/// The slots the fake was told to move to.
fn selected(server: &FakeIndiServer) -> Vec<String> {
    server
        .received()
        .into_iter()
        .filter(|r| r.element.attribute("name") == Some("FILTER_SLOT"))
        .map(|r| r.element.children[0].text.clone())
        .collect()
}

fn names(server: &FakeIndiServer, names: &[&str]) {
    let members = names
        .iter()
        .enumerate()
        .map(|(i, name)| Member::new(&format!("FILTER_SLOT_NAME_{}", i + 1), name))
        .collect();
    server.define(Property::new(
        FILTER_WHEEL,
        "FILTER_NAME",
        Kind::Text,
        "rw",
        members,
    ));
}

fn refused(outcome: Outcome) -> String {
    match outcome {
        Outcome::Refused(why) => why,
        other => panic!("not refused: {other:?}"),
    }
}

#[test]
fn the_report_holds_what_the_wheel_reports() {
    runtime(async {
        let rig = unconnected().await;
        let before = rig.wheel.report();
        assert_eq!(before.connection.settled(), Some(&Link::Disconnected));
        unknown_because(before.slot, Why::NeverReported);
        unknown_because(before.slot_names, Why::NeverReported);
        unknown_because(before.serial, Why::NeverReported);

        assert_eq!(rig.wheel.connect().await, Outcome::Done);
        let report = reports(&rig, |r| r.slot.settled().is_some()).await;
        assert_eq!(report.connection.settled(), Some(&Link::Connected));
        assert_eq!(report.slot.settled(), Some(&1));
        assert_eq!(
            report.slot_names.settled().unwrap(),
            &["Red", "Green", "Blue"]
        );
        assert_eq!(
            report.serial.settled(),
            Some(&Serial::new(SERIAL.to_string()))
        );
        assert!(!format!("{report:?}").contains(SERIAL));
        assert!(!format!("{:?}", rig.client.snapshot()).contains(SERIAL));

        assert_eq!(rig.wheel.disconnect().await, Outcome::Done);
        let after = rig.wheel.report();
        assert_eq!(after.connection.settled(), Some(&Link::Disconnected));
        unknown_because(after.slot, Why::Deleted);
    });
}

/// Idle is what the driver framework holds before the wheel has said anything,
/// and a number that is no slot is not one.
#[test]
fn a_slot_that_was_not_read_or_does_not_exist_is_unknown() {
    runtime(async {
        let rig = ready().await;
        for (state, value) in [
            (State::Idle, "1"),
            (State::Ok, "0"),
            (State::Ok, "4"),
            (State::Ok, "1.5"),
        ] {
            let values = [("FILTER_SLOT_VALUE", value)];
            rig.server
                .update(FILTER_WHEEL, "FILTER_SLOT", state, &values);
            let report = reports(&rig, |r| r.slot.settled().is_none()).await;
            unknown_because(report.slot, Why::Unreadable);
            let values = [("FILTER_SLOT_VALUE", "2")];
            rig.server
                .update(FILTER_WHEEL, "FILTER_SLOT", State::Ok, &values);
            reports(&rig, |r| r.slot.settled() == Some(&2)).await;
        }
    });
}

#[test]
fn a_select_is_busy_and_then_settled() {
    runtime(async {
        let rig = ready().await;
        let select = rig.wheel.select(3);
        let watch = async {
            let busy = reports(&rig, |r| matches!(r.slot, Reading::Busy(_))).await;
            assert_eq!(busy.slot.settled(), None);
        };
        let (outcome, ()) = tokio::join!(select, watch);
        assert_eq!(outcome, Outcome::Done);
        assert_eq!(rig.wheel.report().slot.settled(), Some(&3));
        assert_eq!(selected(&rig.server), ["3"]);
    });
}

#[test]
fn a_select_the_wheel_fails_reads_alert() {
    runtime(async {
        let rig = ready().await;
        rig.server.alert_next(FILTER_WHEEL, "FILTER_SLOT");
        assert!(matches!(rig.wheel.select(2).await, Outcome::Failed(_)));
        assert!(matches!(rig.wheel.report().slot, Reading::Alert(_)));
        // The operator may try again.
        assert_eq!(rig.wheel.select(2).await, Outcome::Done);
    });
}

#[test]
fn an_ok_at_another_slot_is_not_done() {
    runtime(async {
        let rig = ready().await;
        rig.server.stick_filter(FILTER_WHEEL);
        assert!(matches!(rig.wheel.select(2).await, Outcome::Unknown(_)));
        assert_eq!(rig.wheel.report().slot.settled(), Some(&1));
    });
}

#[test]
fn an_unknown_slot_is_refused_and_nothing_is_sent() {
    runtime(async {
        let rig = ready().await;
        for slot in [0, 4, u32::MAX] {
            let why = refused(rig.wheel.select(slot).await);
            assert!(why.contains(&format!("no slot {slot}")), "{why}");
        }
        // Without names there are no known slots.
        rig.server.delete(FILTER_WHEEL, Some("FILTER_NAME"));
        reports(&rig, |r| r.slot_names.settled().is_none()).await;
        refused(rig.wheel.select(1).await);
        assert!(selected(&rig.server).is_empty());
    });
}

#[test]
fn a_blank_slot_name_stops_that_slot_and_says_which() {
    for blank in ["", "   "] {
        runtime(async {
            let rig = ready().await;
            names(&rig.server, &["Red", blank, "Blue"]);
            reports(&rig, |r| {
                r.slot_names
                    .settled()
                    .is_some_and(|n| n[1].trim().is_empty())
            })
            .await;
            let why = refused(rig.wheel.select(2).await);
            assert!(why.contains("slot 2"), "{why}");
            assert!(selected(&rig.server).is_empty());
            assert_eq!(rig.wheel.select(3).await, Outcome::Done);
        });
    }
}

#[test]
fn a_wheel_that_is_busy_disconnected_or_out_of_reach_gets_no_select() {
    runtime(async {
        let rig = unconnected().await;
        refused(rig.wheel.select(2).await);

        assert_eq!(rig.wheel.connect().await, Outcome::Done);
        reports(&rig, |r| r.slot.settled().is_some()).await;
        rig.server
            .update(FILTER_WHEEL, "FILTER_SLOT", State::Busy, &[]);
        reports(&rig, |r| matches!(r.slot, Reading::Busy(_))).await;
        refused(rig.wheel.select(2).await);

        rig.server.drop_connections();
        reports(&rig, |r| r.connection.settled().is_none()).await;
        refused(rig.wheel.select(2).await);
        assert!(selected(&rig.server).is_empty());
    });
}

/// A first position report must not be taken as the answer to a move that was
/// asked while no position was known.
#[test]
fn a_wheel_that_has_not_reported_a_position_gets_no_select() {
    runtime(async {
        let rig = ready().await;
        // Idle is what the driver holds before the wheel has said where it is.
        let values = [("FILTER_SLOT_VALUE", "1")];
        rig.server
            .update(FILTER_WHEEL, "FILTER_SLOT", State::Idle, &values);
        let report = reports(&rig, |r| r.slot.settled().is_none()).await;
        unknown_because(report.slot, Why::Unreadable);
        let why = refused(rig.wheel.select(2).await);
        assert!(why.contains("has not reported a position"), "{why}");
        assert!(selected(&rig.server).is_empty());

        // Once it reports, a select goes through.
        let values = [("FILTER_SLOT_VALUE", "1")];
        rig.server
            .update(FILTER_WHEEL, "FILTER_SLOT", State::Ok, &values);
        reports(&rig, |r| r.slot.settled() == Some(&1)).await;
        assert_eq!(rig.wheel.select(2).await, Outcome::Done);
    });
}

#[test]
fn the_wheel_verifies_its_own_role() {
    runtime(async {
        let rig = unconnected().await;
        let journal = Journal::default();
        let serial = Serial::new(SERIAL.to_string());
        let verified = rig.wheel.verify(Some(&serial), None, &journal).await;
        assert_eq!(verified.unwrap().warning, None);
        assert_eq!(journal.kinds(), [StepKind::Connect]);
    });
}
