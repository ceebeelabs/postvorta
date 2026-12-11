//! The client against exact bytes, for what the fake server never says.
//!
//! The messages are written by hand in the layout that
//! `libs/indicore/indiuserio.c` of INDI v2.2.6 prints, with invented device
//! and property names. They are not captured from any server or driver.

mod common;

use std::time::Duration;

use common::{LONG, runtime, unknown_because, until};
use postvorta_indi::{Client, Command, DeviceHandle, LightState, Snapshot};
use postvorta_model::{IdleOrOk, Outcome, Reading, Why};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const DEVICE: &str = "Fake Device";
const SHORT: Duration = Duration::from_millis(200);

/// The server's end of one connection.
struct Peer(TcpStream);

impl Peer {
    async fn say(&mut self, bytes: &str) {
        self.0.write_all(bytes.as_bytes()).await.unwrap();
        self.0.flush().await.unwrap();
    }

    /// Reads until `text` has arrived and returns all that was read.
    async fn hear(&mut self, text: &str) -> String {
        let mut heard = Vec::new();
        let mut chunk = [0; 4096];
        while !String::from_utf8_lossy(&heard).contains(text) {
            let count = tokio::time::timeout(LONG, self.0.read(&mut chunk))
                .await
                .expect("nothing arrived")
                .unwrap();
            assert!(count > 0, "closed before {text}");
            heard.extend_from_slice(&chunk[..count]);
        }
        String::from_utf8(heard).unwrap()
    }
}

async fn connected() -> (Client, DeviceHandle, Peer) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (client, mut claims) = Client::new(listener.local_addr().unwrap());
    let handle = claims.take(DEVICE).unwrap();
    client.connect(LONG).await.unwrap();
    let mut peer = Peer(listener.accept().await.unwrap().0);
    peer.hear("<getProperties version='1.7'/>\n").await;
    (client, handle, peer)
}

const NUMBERS: &str = "<defNumberVector\n  device='Fake Device'\n  name='PAIR'\n  state='Ok'\n  perm='rw'\n  timeout='60'\n>\n  <defNumber\n    name='FIRST'\n    format='%g'\n    min='0'\n    max='0'\n    step='0'>\n      1.5\n  </defNumber>\n  <defNumber\n    name='SECOND'\n    format='%g'\n    min='0'\n    max='0'\n    step='0'>\n      -2\n  </defNumber>\n</defNumberVector>\n";

const LIGHTS: &str = "<defLightVector\n  device='Fake Device'\n  name='LIGHTS'\n  state='Idle'\n>\n  <defLight\n    name='ONE'>\n      Alert\n  </defLight>\n</defLightVector>\n";

fn set(state: &str, members: &str) -> String {
    format!(
        "<setNumberVector\n  device='Fake Device'\n  name='PAIR'\n  {state}\n>\n{members}</setNumberVector>\n"
    )
}

fn one(name: &str, value: &str) -> String {
    format!("  <oneNumber name='{name}'>\n      {value}\n  </oneNumber>\n")
}

fn pair(first: f64, second: f64) -> Command {
    Command::Number(vec![("FIRST".into(), first), ("SECOND".into(), second)])
}

fn first(snapshot: &Snapshot) -> Reading<f64> {
    snapshot.number(DEVICE, "PAIR", "FIRST")
}

fn second(snapshot: &Snapshot) -> Reading<f64> {
    snapshot.number(DEVICE, "PAIR", "SECOND")
}

/// Waits until what was said before has been taken in.
async fn caught_up(client: &Client, peer: &mut Peer, marker: &str) {
    peer.say(&format!(
        "<defTextVector device='Fake Device' name='{marker}' state='Idle' perm='ro'>\
         <defText name='M'>x</defText></defTextVector>\n"
    ))
    .await;
    until(client, |s| s.text(DEVICE, marker, "M").settled().is_some()).await;
}

#[test]
fn split_messages_and_unknown_elements_are_taken_in() {
    runtime(async {
        let (client, _, mut peer) = connected().await;
        let stream = format!(
            "<?xml version='1.0'?>\n<somethingNew device='Fake Device' name='PAIR'><deep><er/></deep></somethingNew>\n\
             <message device='Fake Device' message='hello'/>\n{NUMBERS}{LIGHTS}"
        );
        for piece in stream.as_bytes().chunks(7) {
            peer.0.write_all(piece).await.unwrap();
            peer.0.flush().await.unwrap();
            tokio::task::yield_now().await;
        }
        caught_up(&client, &mut peer, "END").await;
        let snapshot = client.snapshot();
        assert_eq!(first(&snapshot).settled(), Some(&1.5));
        assert_eq!(second(&snapshot).settled(), Some(&-2.0));
        // A light's own state is the value, apart from the vector's.
        assert_eq!(
            snapshot.light(DEVICE, "LIGHTS", "ONE").settled(),
            Some(&LightState::Alert)
        );
        unknown_because(snapshot.number(DEVICE, "PAIR", "THIRD"), Why::NeverReported);
        unknown_because(snapshot.text(DEVICE, "PAIR", "FIRST"), Why::Unreadable);
    });
}

#[test]
fn updates_change_only_what_they_carry() {
    runtime(async {
        let (client, _, mut peer) = connected().await;
        peer.say(NUMBERS).await;
        // No state: the state stays. An unknown member changes nothing, and
        // neither does another client's command echoed by the server.
        peer.say(&set("", &(one("FIRST", "3") + &one("OTHER", "9"))))
            .await;
        peer.say(&format!(
            "<newNumberVector device='Fake Device' name='PAIR'>\n{}</newNumberVector>\n",
            one("SECOND", "7")
        ))
        .await;
        caught_up(&client, &mut peer, "A").await;
        let snapshot = client.snapshot();
        assert_eq!(first(&snapshot).settled(), Some(&3.0));
        assert_eq!(second(&snapshot).settled(), Some(&-2.0));
        assert!(matches!(
            first(&snapshot),
            Reading::Settled(s) if s.state() == IdleOrOk::Ok
        ));

        // A value that is not a number, then one that is not finite.
        for (marker, odd) in [("B", "12:30"), ("C", "nan")] {
            peer.say(&set("state='Idle'", &one("FIRST", odd))).await;
            caught_up(&client, &mut peer, marker).await;
            unknown_because(first(&client.snapshot()), Why::Unreadable);
            assert_eq!(second(&client.snapshot()).settled(), Some(&-2.0));
        }

        // A state that is not one of the four.
        peer.say(&set("state='Fine'", &one("FIRST", "4"))).await;
        caught_up(&client, &mut peer, "D").await;
        unknown_because(second(&client.snapshot()), Why::Unreadable);

        // Busy keeps the last report for show only.
        peer.say(&set("state='Busy'", "")).await;
        caught_up(&client, &mut peer, "E").await;
        assert!(matches!(
            first(&client.snapshot()),
            Reading::Busy(shown) if shown.to_string() == "4"
        ));

        // An update of the wrong kind contradicts the definition.
        peer.say("<setTextVector device='Fake Device' name='PAIR' state='Ok'/>\n")
            .await;
        caught_up(&client, &mut peer, "F").await;
        unknown_because(first(&client.snapshot()), Why::Unreadable);
    });
}

#[test]
fn only_a_final_answer_ends_a_command() {
    runtime(async {
        let (client, handle, mut peer) = connected().await;
        peer.say(NUMBERS).await;
        caught_up(&client, &mut peer, "A").await;

        let answer = tokio::spawn(handle.send("PAIR", pair(5.0, 6.0), LONG));
        let heard = peer.hear("</newNumberVector>\n").await;
        assert_eq!(
            heard,
            "<newNumberVector device='Fake Device' name='PAIR'>\n  \
             <oneNumber name='FIRST'>5</oneNumber>\n  \
             <oneNumber name='SECOND'>6</oneNumber>\n</newNumberVector>\n"
        );
        // A repeated definition, an update without a state and a Busy one.
        peer.say(NUMBERS).await;
        peer.say(&set("", &one("FIRST", "5"))).await;
        peer.say(&set("state='Busy'", "")).await;
        caught_up(&client, &mut peer, "B").await;
        assert!(!answer.is_finished());
        assert!(matches!(first(&client.snapshot()), Reading::Busy(_)));
        // The values differ from those asked for; they are not compared.
        peer.say(&set("state='Ok'", &one("FIRST", "4.9"))).await;
        assert_eq!(answer.await.unwrap(), Outcome::Done);

        let answer = handle.send("PAIR", pair(1.0, 2.0), LONG);
        peer.hear("</newNumberVector>\n").await;
        peer.say(&set("state='Idle'", "")).await;
        let outcome = answer.await;
        assert!(matches!(outcome, Outcome::Unknown(_)), "{outcome:?}");
    });
}

#[test]
fn after_a_deadline_only_the_device_makes_the_property_readable_again() {
    runtime(async {
        let (client, handle, mut peer) = connected().await;
        peer.say(NUMBERS).await;
        caught_up(&client, &mut peer, "A").await;

        // Busy, then nothing: the device's Busy stands.
        let answer = handle.send("PAIR", pair(1.0, 2.0), SHORT);
        peer.say(&set("state='Busy'", "")).await;
        let outcome = answer.await;
        assert!(matches!(outcome, Outcome::Unknown(_)), "{outcome:?}");
        assert!(matches!(first(&client.snapshot()), Reading::Busy(_)));

        // A late answer is a report like any other.
        peer.say(&set("state='Ok'", "")).await;
        caught_up(&client, &mut peer, "B").await;
        assert!(first(&client.snapshot()).settled().is_some());

        // No answer at all is stale until the device reports it again.
        let outcome = handle.send("PAIR", pair(1.0, 2.0), SHORT).await;
        assert!(matches!(outcome, Outcome::Unknown(_)), "{outcome:?}");
        unknown_because(first(&client.snapshot()), Why::Stale);
        peer.say(NUMBERS).await;
        caught_up(&client, &mut peer, "C").await;
        assert_eq!(first(&client.snapshot()).settled(), Some(&1.5));

        // The unanswered command still cannot be told from the next one.
        let answer = handle.send("PAIR", pair(1.0, 2.0), LONG);
        peer.say(&set("state='Ok'", "")).await;
        let outcome = answer.await;
        assert!(matches!(outcome, Outcome::Unknown(_)), "{outcome:?}");
        caught_up(&client, &mut peer, "D").await;
        let answer = handle.send("PAIR", pair(1.0, 2.0), LONG);
        peer.say(&set("state='Ok'", "")).await;
        let outcome = answer.await;
        assert!(matches!(outcome, Outcome::Unknown(_)), "{outcome:?}");
    });
}

#[test]
fn a_broken_stream_loses_the_connection() {
    runtime(async {
        let (client, _, mut peer) = connected().await;
        peer.say(NUMBERS).await;
        caught_up(&client, &mut peer, "A").await;
        peer.say("<setNumberVector></mismatched>").await;
        until(&client, |s| !s.is_connected()).await;
        unknown_because(first(&client.snapshot()), Why::ConnectionLost);
        // The client closed its side.
        let mut rest = [0; 16];
        let read = tokio::time::timeout(LONG, peer.0.read(&mut rest)).await;
        assert!(matches!(read, Ok(Ok(0) | Err(_))));
    });
}

/// A server that stops reading must not get a command long after its
/// deadline, when the caller has already been told the outcome is unknown.
#[test]
fn a_write_that_misses_its_deadline_drops_the_connection_and_what_was_queued() {
    runtime(async {
        let (client, handle, mut peer) = connected().await;
        peer.say(
            "<defTextVector device='Fake Device' name='NOTE' state='Idle' perm='rw'>\
             <defText name='M'>x</defText></defTextVector>\n",
        )
        .await;
        peer.say(NUMBERS).await;
        caught_up(&client, &mut peer, "A").await;
        // More than the socket buffers hold, and nobody reads.
        let long = "x".repeat(64 * 1024 * 1024);
        let text = handle.send("NOTE", Command::Text(vec![("M".into(), long)]), SHORT);
        let queued = handle.send("PAIR", pair(1.0, 2.0), SHORT);
        for outcome in [text.await, queued.await] {
            assert!(matches!(outcome, Outcome::Unknown(_)), "{outcome:?}");
        }
        until(&client, |s| !s.is_connected()).await;
        let mut all = Vec::new();
        let _ = tokio::time::timeout(LONG, peer.0.read_to_end(&mut all))
            .await
            .expect("the connection stayed open");
        assert!(!String::from_utf8_lossy(&all).contains("newNumberVector"));
    });
}

#[test]
fn a_reply_after_the_deadline_is_unknown_however_late_it_is_awaited() {
    runtime(async {
        let (client, handle, mut peer) = connected().await;
        peer.say(NUMBERS).await;
        caught_up(&client, &mut peer, "A").await;

        for (marker, state) in [("B", "Ok"), ("C", "Alert")] {
            // Not polled until the reply is in.
            let answer = handle.send("PAIR", pair(1.0, 2.0), SHORT);
            peer.hear("</newNumberVector>\n").await;
            tokio::time::sleep(SHORT * 2).await;
            peer.say(&set(&format!("state='{state}'"), &one("FIRST", "8")))
                .await;
            caught_up(&client, &mut peer, marker).await;
            let outcome = answer.await;
            assert!(matches!(outcome, Outcome::Unknown(_)), "{outcome:?}");
            // The late report is still taken in.
            assert!(!matches!(first(&client.snapshot()), Reading::Unknown(_)));
        }

        // In time is Done, however late it is awaited.
        let answer = handle.send("PAIR", pair(1.0, 2.0), SHORT);
        peer.hear("</newNumberVector>\n").await;
        peer.say(&set("state='Ok'", "")).await;
        caught_up(&client, &mut peer, "D").await;
        tokio::time::sleep(SHORT * 2).await;
        assert_eq!(answer.await, Outcome::Done);
    });
}

#[test]
fn after_commands_overlap_no_later_one_succeeds_until_a_new_connection() {
    runtime(async {
        let (client, handle, mut peer) = connected().await;
        peer.say(NUMBERS).await;
        caught_up(&client, &mut peer, "A").await;
        let unknown = |outcome: Outcome| {
            assert!(matches!(outcome, Outcome::Unknown(_)), "{outcome:?}");
        };

        let a = handle.send("PAIR", pair(1.0, 1.0), LONG);
        let b = handle.send("PAIR", pair(2.0, 2.0), LONG);
        // The first command's reply.
        peer.say(&set("state='Ok'", "")).await;
        caught_up(&client, &mut peer, "B").await;
        let c = handle.send("PAIR", pair(3.0, 3.0), LONG);
        // The second's, which must not pass for the third's.
        peer.say(&set("state='Ok'", "")).await;
        caught_up(&client, &mut peer, "C").await;
        for answer in [a, b, c] {
            unknown(answer.await);
        }
        // The third's: the replies cannot be counted.
        peer.say(&set("state='Ok'", "")).await;
        caught_up(&client, &mut peer, "D").await;
        let d = handle.send("PAIR", pair(4.0, 4.0), LONG);
        peer.say(&set("state='Ok'", "")).await;
        unknown(d.await);

        // Deleting and redefining the property does not settle it either.
        peer.say("<delProperty device='Fake Device' name='PAIR'/>\n")
            .await;
        peer.say(NUMBERS).await;
        caught_up(&client, &mut peer, "E").await;
        let e = handle.send("PAIR", pair(5.0, 5.0), LONG);
        peer.say(&set("state='Ok'", "")).await;
        unknown(e.await);
    });
}

/// The first command is never known to have been answered, so a later Ok may
/// be its reply.
#[test]
fn a_command_left_unanswered_by_a_deletion_or_an_unreadable_reply_still_counts() {
    let delete = "<delProperty device='Fake Device' name='PAIR'/>\n".to_string() + NUMBERS;
    for reply in [delete, set("state='Fine'", "")] {
        runtime(async {
            let (client, handle, mut peer) = connected().await;
            peer.say(NUMBERS).await;
            caught_up(&client, &mut peer, "A").await;

            let a = handle.send("PAIR", pair(1.0, 1.0), LONG);
            peer.say(&reply).await;
            let outcome = a.await;
            assert!(matches!(outcome, Outcome::Unknown(_)), "{outcome:?}");
            caught_up(&client, &mut peer, "B").await;

            let b = handle.send("PAIR", pair(2.0, 2.0), LONG);
            peer.say(&set("state='Ok'", "")).await;
            let outcome = b.await;
            assert!(matches!(outcome, Outcome::Unknown(_)), "{outcome:?}");
        });
    }
}

/// The range of a member of PAIR, as its two ends.
fn range(snapshot: &Snapshot, member: &str) -> Option<(f64, f64)> {
    let found = snapshot.range(DEVICE, "PAIR", member);
    found.map(|r| (r.min, r.max))
}

/// A number's range is its `min` and `max`; equal ends, which `indiapi.h`
/// says are ignored, and an end that cannot be read are no range. An update
/// that carries them (`IUUserIOUpdateMinMax`) replaces it.
#[test]
fn a_range_is_what_the_definition_or_a_later_update_says() {
    runtime(async {
        let (client, _handle, mut peer) = connected().await;
        let definition = NUMBERS.replacen("max='0'", "max='600'", 1);
        peer.say(&definition).await;
        until(&client, |s| first(s).settled().is_some()).await;
        let snapshot = client.snapshot();
        assert_eq!(range(&snapshot, "FIRST"), Some((0.0, 600.0)));
        assert_eq!(range(&snapshot, "SECOND"), None);
        assert_eq!(range(&snapshot, "THIRD"), None);

        let ranged = "  <oneNumber name='SECOND'\n    min='-5'\n    max='5'\n    step='1'\n  >\n      -2\n  </oneNumber>\n";
        let unread = "  <oneNumber name='FIRST' min='0' max='many'>\n      3\n  </oneNumber>\n";
        peer.say(&set("state='Ok'", &format!("{unread}{ranged}")))
            .await;
        until(&client, |s| first(s).settled() == Some(&3.0)).await;
        let snapshot = client.snapshot();
        assert_eq!(range(&snapshot, "FIRST"), None);
        assert_eq!(range(&snapshot, "SECOND"), Some((-5.0, 5.0)));

        // An update with no range leaves it.
        peer.say(&set("state='Ok'", &one("SECOND", "4"))).await;
        until(&client, |s| second(s).settled() == Some(&4.0)).await;
        let snapshot = client.snapshot();
        assert_eq!(range(&snapshot, "SECOND"), Some((-5.0, 5.0)));
    });
}
