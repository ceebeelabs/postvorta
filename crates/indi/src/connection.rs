//! Connecting and disconnecting a device, and waiting for what it reports.

use std::time::Duration;

use postvorta_model::{Link, Outcome};
use tokio::time::{Instant, timeout_at};

use crate::{Command, DeviceHandle, Snapshot};

/// The property and members of the INDI base driver.
pub(crate) const CONNECTION: &str = "CONNECTION";

/// The first snapshot that `done` accepts, the present one included. `None`
/// if the deadline passes or there is no connection to the server.
pub(crate) async fn wait_for(
    handle: &DeviceHandle,
    deadline: Instant,
    done: impl Fn(&Snapshot) -> bool,
) -> Option<Snapshot> {
    let mut changes = handle.client().changes();
    loop {
        changes.borrow_and_update();
        let snapshot = handle.client().snapshot();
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

/// The base driver answers a disconnect with Idle (docs/01-indi.md, "What the
/// camera reports"), which in general does not say that a command completed.
/// For this one it does if the device then reads disconnected.
pub(crate) async fn disconnect(handle: &DeviceHandle, within: Duration) -> Outcome {
    let command = Command::Switch(vec![("DISCONNECT".to_string(), true)]);
    let outcome = handle.send(CONNECTION, command, within).await;
    let link = handle.client().snapshot().device_link(handle.device());
    match (outcome, link.settled()) {
        (Outcome::Unknown(_), Some(Link::Disconnected)) => Outcome::Done,
        (outcome, _) => outcome,
    }
}
