//! Connecting and disconnecting a device, and waiting for what it reports.

use std::time::Duration;

use postvorta_model::{Link, Outcome};
use tokio::time::{Instant, timeout_at};

use crate::{Client, Command, DeviceHandle, Snapshot};

/// The property and members of the INDI base driver.
pub(crate) const CONNECTION: &str = "CONNECTION";

/// The first snapshot that `done` accepts, the present one included. `None`
/// if the deadline passes or there is no connection to the server.
pub(crate) async fn wait_for(
    handle: &DeviceHandle,
    deadline: Instant,
    done: impl Fn(&Snapshot) -> bool,
) -> Option<Snapshot> {
    wait_on(handle.client(), deadline, done).await
}

/// [`wait_for`] for a reader, which holds no handle.
pub(crate) async fn wait_on(
    client: &Client,
    deadline: Instant,
    done: impl Fn(&Snapshot) -> bool,
) -> Option<Snapshot> {
    let mut changes = client.changes();
    loop {
        changes.borrow_and_update();
        let snapshot = client.snapshot();
        if !snapshot.is_connected() {
            return None;
        }
        if done(&snapshot) {
            return Some(snapshot);
        }
        if !matches!(timeout_at(deadline, changes.changed()).await, Ok(Ok(()))) {
            return None;
        }
    }
}

pub(crate) async fn connect(handle: &DeviceHandle, within: Duration) -> Outcome {
    let command = Command::Switch(vec![("CONNECT".to_string(), true)]);
    handle.send(CONNECTION, command, within).await
}

/// `Done` only if the device then reads disconnected: the protocol does not
/// say which command an answer belongs to, so an Ok can be the answer to
/// another client's.
///
/// The base driver answers a disconnect with Idle (docs/01-indi.md, "What the
/// camera reports"), which in general does not say that a command completed.
/// For this one it does if the device reads disconnected.
pub(crate) async fn disconnect(handle: &DeviceHandle, within: Duration) -> Outcome {
    let command = Command::Switch(vec![("DISCONNECT".to_string(), true)]);
    let outcome = handle.send(CONNECTION, command, within).await;
    let link = handle.client().snapshot().device_link(handle.device());
    let disconnected = link.settled() == Some(&Link::Disconnected);
    match outcome {
        Outcome::Done | Outcome::Unknown(_) if disconnected => Outcome::Done,
        Outcome::Done => Outcome::Unknown(
            "the device answered Ok but does not report that it is disconnected".to_string(),
        ),
        outcome => outcome,
    }
}
