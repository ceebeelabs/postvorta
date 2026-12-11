//! Is the device behind a name the one assigned to the role (ADR 0004)?
//!
//! Only the assigned name is ever connected or disconnected. Nothing here, and
//! none of its messages or journal text, repeats a serial.

use std::fmt;
use std::time::Duration;

use postvorta_model::{
    DeviceRole, ImagingRole, Intent, IntentJournal, JournalError, Link, Outcome, Reading, Serial,
    Step, StepId, StepResult, Why,
};
use tokio::time::Instant;

use crate::connection::{self, CONNECTION, wait_for, wait_on};
use crate::state::Value;
use crate::{Client, DeviceHandle, Snapshot};

/// What the ZWO camera and wheel drivers name the serial (docs/01-indi.md,
/// "Serial number").
const SERIAL: (&str, &str) = ("Serial Number", "SN");
/// The INDI base driver's description of itself, and the bits of its
/// interface number (`basedevice.h` at v2.2.6).
const DRIVER_INFO: (&str, &str) = ("DRIVER_INFO", "DRIVER_INTERFACE");
const TELESCOPE_INTERFACE: u32 = 1 << 0;
const CCD_INTERFACE: u32 = 1 << 1;
const FILTER_INTERFACE: u32 = 1 << 4;

/// What a role check needs, apart from the device's handle.
pub struct Assignment<'a> {
    pub role: ImagingRole,
    /// The serial recorded when the role was assigned; `None` if the device
    /// published none then.
    pub serial: Option<&'a Serial>,
    /// The operator's command that asked for the connection, if one did.
    pub command_id: Option<&'a str>,
    /// How long to wait for each report and each command.
    pub within: Duration,
}

/// The device is accepted for the role.
#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use]
pub struct Verified {
    /// To be shown to the operator.
    pub warning: Option<String>,
}

/// Why a device is not accepted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// The server did not list the device in time.
    NotListed,
    /// The driver does not describe a device of the role's kind, or it
    /// describes one that is also a mount.
    NotThisKind,
    /// Another device on the server has the same model name.
    SameModel,
    /// Whether the device is connected cannot be established.
    ConnectionUnknown,
    ConnectNotDone(Outcome),
    /// The device's properties did not arrive in time.
    NoReport,
    SerialUnreadable,
    SerialMismatch,
    /// A serial was assigned and the device publishes none.
    SerialMissing,
    /// The device publishes a serial and none was assigned.
    SerialNotAssigned,
    Journal(JournalError),
}

/// What was done to the device after the problem was found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Aftermath {
    /// No disconnect was sent.
    NotDisconnected,
    Disconnected,
    DisconnectNotDone(Outcome),
    /// The journal failed, before the disconnect (so that none was sent) or
    /// after it.
    JournalFailed(JournalError),
}

/// The role check failed: stop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoleStop {
    pub role: ImagingRole,
    pub problem: Problem,
    pub aftermath: Aftermath,
}

fn role_name(role: ImagingRole) -> &'static str {
    match role {
        ImagingRole::Camera => "camera",
        ImagingRole::FilterWheel => "filter wheel",
    }
}

fn why(outcome: &Outcome) -> &str {
    match outcome {
        Outcome::Done => "done",
        Outcome::Refused(why) | Outcome::Failed(why) | Outcome::Unknown(why) => why,
    }
}

impl fmt::Display for RoleStop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let role = role_name(self.role);
        match &self.problem {
            Problem::NotListed => write!(f, "the {role} is not listed by the INDI server"),
            Problem::NotThisKind => write!(
                f,
                "the device assigned as the {role} does not describe itself as one"
            ),
            Problem::SameModel => write!(
                f,
                "another device has the same model name as the {role}, so which is which \
                 cannot be established"
            ),
            Problem::ConnectionUnknown => {
                write!(f, "whether the {role} is connected is unknown")
            }
            Problem::ConnectNotDone(outcome) => {
                write!(
                    f,
                    "connecting the {role} did not complete: {}",
                    why(outcome)
                )
            }
            Problem::NoReport => write!(f, "the {role} did not report its properties in time"),
            Problem::SerialUnreadable => write!(f, "the {role}'s serial cannot be read"),
            Problem::SerialMismatch => {
                write!(f, "the {role}'s serial does not match the assigned one")
            }
            Problem::SerialMissing => write!(
                f,
                "the {role} publishes no serial, and one was assigned to it"
            ),
            Problem::SerialNotAssigned => write!(
                f,
                "the {role} publishes a serial, and none was assigned to it"
            ),
            Problem::Journal(error) => write!(f, "the {role}: {error}"),
        }?;
        match &self.aftermath {
            Aftermath::NotDisconnected => Ok(()),
            Aftermath::Disconnected => write!(f, "; the {role} reported disconnected"),
            Aftermath::DisconnectNotDone(outcome) => {
                write!(f, "; disconnecting it did not complete: {}", why(outcome))
            }
            Aftermath::JournalFailed(error) => write!(f, "; while disconnecting it, {error}"),
        }
    }
}

impl std::error::Error for RoleStop {}

/// The model in a device name: the ZWO drivers add ` 1`, ` 2` and so on to
/// the model for a second device of it (docs/01-indi.md, "Names").
fn model(device: &str) -> &str {
    match device.rsplit_once(' ') {
        Some((model, number))
            if !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()) =>
        {
            model
        }
        _ => device,
    }
}

fn shares_model(snapshot: &Snapshot, device: &str) -> bool {
    snapshot.devices().is_ok_and(|devices| {
        devices
            .iter()
            .any(|other| other != device && model(other) == model(device))
    })
}

fn is_kind(snapshot: &Snapshot, device: &str, role: ImagingRole) -> bool {
    let wanted = match role {
        ImagingRole::Camera => CCD_INTERFACE,
        ImagingRole::FilterWheel => FILTER_INTERFACE,
    };
    snapshot
        .text(device, DRIVER_INFO.0, DRIVER_INFO.1)
        .settled()
        .and_then(|text| text.parse::<u32>().ok())
        .is_some_and(|bits| bits & wanted != 0 && bits & TELESCOPE_INTERFACE == 0)
}

/// The serial the device publishes now.
pub(crate) fn serial_reading(snapshot: &Snapshot, device: &str) -> Reading<Serial> {
    snapshot.member(device, SERIAL.0, SERIAL.1, |value| match value {
        Value::Text(text) if !text.is_empty() => Some(Serial::new(text.clone())),
        _ => None,
    })
}

/// `Ok(None)` if the connected device publishes no serial.
fn published(snapshot: &Snapshot, device: &str) -> Result<Option<Serial>, Problem> {
    match snapshot.property(device, SERIAL.0) {
        Err(Why::NeverReported | Why::Deleted) => return Ok(None),
        Err(_) => return Err(Problem::SerialUnreadable),
        Ok(property) => {
            if matches!(property.value(SERIAL.1), Some(Value::Text(text)) if text.is_empty()) {
                return Ok(None);
            }
        }
    }
    match serial_reading(snapshot, device).settled() {
        Some(serial) => Ok(Some(serial.clone())),
        None => Err(Problem::SerialUnreadable),
    }
}

/// Why a connected device that publishes `published` is not the assigned one.
fn mismatch(
    snapshot: &Snapshot,
    device: &str,
    assigned: Option<&Serial>,
    published: Option<&Serial>,
    by_name: bool,
) -> Option<Problem> {
    match (assigned, published) {
        (Some(assigned), Some(published)) if assigned != published => Some(Problem::SerialMismatch),
        (Some(_), None) => Some(Problem::SerialMissing),
        (None, Some(_)) => Some(Problem::SerialNotAssigned),
        // The list may have grown since the first look.
        _ if by_name && shares_model(snapshot, device) => Some(Problem::SameModel),
        _ => None,
    }
}

/// Waits up to `within` for the server to list `device`, and returns what the
/// client then holds. It only reads. `Ok(None)` where the connection was lost
/// before that could be established.
///
/// The error is the stop [`verify`] would end in, where the server has not
/// listed the device within `within`, so that the caller need not wait that
/// long for it again.
pub async fn read_listed(
    client: &Client,
    device: &str,
    role: ImagingRole,
    within: Duration,
) -> Result<Option<Snapshot>, RoleStop> {
    let listed = |s: &Snapshot| {
        s.property(device, CONNECTION).is_ok() && s.property(device, DRIVER_INFO.0).is_ok()
    };
    let snapshot = wait_on(client, Instant::now() + within, listed).await;
    // A lost connection ends the wait early and says nothing of the list.
    if snapshot.is_none() && client.snapshot().is_connected() {
        return Err(RoleStop {
            role,
            problem: Problem::NotListed,
            aftermath: Aftermath::NotDisconnected,
        });
    }
    Ok(snapshot)
}

/// Whether `device` already reports itself connected and passes the checks of
/// [`verify`] for the role. It only asks the server for properties: nothing is
/// connected, disconnected or journaled. `Ok(false)` also where that cannot be
/// established within `within`. After `Ok(true)`, the client's snapshot holds
/// every property the device had defined when it was last asked.
///
/// The error is that of [`read_listed`].
pub async fn reads_as_assigned(
    client: &Client,
    device: &str,
    role: ImagingRole,
    assigned: Option<&Serial>,
    within: Duration,
) -> Result<bool, RoleStop> {
    let deadline = || Instant::now() + within;
    let connected = |s: &Snapshot| s.device_link(device).settled() == Some(&Link::Connected);
    let Some(snapshot) = read_listed(client, device, role, within).await? else {
        return Ok(false);
    };
    let by_name = role == ImagingRole::Camera || assigned.is_none();
    if !connected(&snapshot) || !is_kind(&snapshot, device, role) {
        return Ok(false);
    }
    // As in `verify`: once the later request is answered, a property that is
    // not there was not published.
    let before = client.snapshot().definitions;
    if !client.ask_again(device, within) {
        return Ok(false);
    }
    let again = |s: &Snapshot| {
        s.property(device, CONNECTION)
            .is_ok_and(|p| p.defined > before)
    };
    let Some(snapshot) = wait_on(client, deadline(), again).await else {
        return Ok(false);
    };
    Ok(connected(&snapshot)
        && published(&snapshot, device).is_ok_and(|published| {
            mismatch(&snapshot, device, assigned, published.as_ref(), by_name).is_none()
        }))
}

/// Checks that the device behind `handle` is the one assigned to the role,
/// connecting it if it is not connected.
///
/// Every connect and disconnect has its intent journaled before it is sent.
/// A mismatch disconnects the device. Anything that cannot be established
/// stops with nothing further sent. The caller must not call this to repeat a
/// connect whose outcome is unknown without the operator's confirmation
/// (ADR 0008).
pub async fn verify<J: IntentJournal>(
    handle: &DeviceHandle,
    assignment: Assignment<'_>,
    journal: &J,
) -> Result<Verified, RoleStop> {
    let Assignment {
        role,
        serial: assigned,
        command_id,
        within,
    } = assignment;
    let device = handle.device();
    let stop = |problem| RoleStop {
        role,
        problem,
        aftermath: Aftermath::NotDisconnected,
    };
    let deadline = || Instant::now() + within;

    let listed = |s: &Snapshot| {
        s.property(device, CONNECTION).is_ok() && s.property(device, DRIVER_INFO.0).is_ok()
    };
    let snapshot = wait_for(handle, deadline(), listed)
        .await
        .ok_or_else(|| stop(Problem::NotListed))?;
    if !is_kind(&snapshot, device, role) {
        return Err(stop(Problem::NotThisKind));
    }
    // Two cameras of a model are unsupported, whatever their serials. A wheel
    // with a serial can be told apart by it.
    let by_name = role == ImagingRole::Camera || assigned.is_none();
    if by_name && shares_model(&snapshot, device) {
        return Err(stop(Problem::SameModel));
    }

    let link = snapshot.device_link(device);
    match (&link, link.settled()) {
        (_, Some(Link::Connected)) => {}
        // Disconnected, or a failure the operator is trying again.
        (_, Some(Link::Disconnected)) | (Reading::Alert(_), _) => {
            let (step, written) = journal.step_intent(Intent {
                step: Step::Connect(DeviceRole::from(role)),
                command_id: command_id.map(str::to_string),
                cutoff: false,
            });
            written.await.map_err(|e| stop(Problem::Journal(e)))?;
            let outcome = connection::connect(handle, within).await;
            let reported = match &outcome {
                Outcome::Done => format!("the {} reported connected", role_name(role)),
                other => why(other).to_string(),
            };
            record(journal, step, &outcome, &reported)
                .await
                .map_err(|e| stop(Problem::Journal(e)))?;
            if outcome != Outcome::Done {
                return Err(stop(Problem::ConnectNotDone(outcome)));
            }
        }
        _ => return Err(stop(Problem::ConnectionUnknown)),
    }

    // The driver answers Ok before it defines the connected device's
    // properties, the serial among them (`DefaultDevice` at v2.2.6). It takes
    // one message at a time, so once it has answered a later request, all of
    // them have arrived and a serial that is not there was not published.
    let before = handle.client().snapshot().definitions;
    if !handle.ask_again(within) {
        return Err(stop(Problem::NoReport));
    }
    let snapshot = wait_for(handle, deadline(), |s| {
        s.property(device, CONNECTION)
            .is_ok_and(|p| p.defined > before)
    })
    .await
    .ok_or_else(|| stop(Problem::NoReport))?;
    if snapshot.device_link(device).settled() != Some(&Link::Connected) {
        return Err(stop(Problem::ConnectionUnknown));
    }

    let published = published(&snapshot, device).map_err(stop)?;
    let Some(problem) = mismatch(&snapshot, device, assigned, published.as_ref(), by_name) else {
        return Ok(Verified {
            warning: published.is_none().then(|| {
                format!(
                    "the {} publishes no serial: it is accepted by its name alone",
                    role_name(role)
                )
            }),
        });
    };

    let mut stopped = stop(problem);
    let (step, written) = journal.step_intent(Intent {
        step: Step::Disconnect(role),
        command_id: command_id.map(str::to_string),
        cutoff: false,
    });
    if let Err(error) = written.await {
        stopped.aftermath = Aftermath::JournalFailed(error);
        return Err(stopped);
    }
    let outcome = connection::disconnect(handle, within).await;
    stopped.aftermath = match &outcome {
        Outcome::Done => Aftermath::Disconnected,
        other => Aftermath::DisconnectNotDone(other.clone()),
    };
    if let Err(error) = record(journal, step, &outcome, &stopped.to_string()).await {
        stopped.aftermath = Aftermath::JournalFailed(error);
    }
    Err(stopped)
}

async fn record<J: IntentJournal>(
    journal: &J,
    step: StepId,
    outcome: &Outcome,
    reported: &str,
) -> Result<(), JournalError> {
    let result = match outcome {
        Outcome::Done => StepResult::Done,
        // A refused command was not sent.
        Outcome::Refused(_) | Outcome::Failed(_) => StepResult::Failed,
        Outcome::Unknown(_) => StepResult::Unknown,
    };
    journal.step_outcome(step, result, reported).await
}

#[cfg(test)]
mod tests {
    use super::model;

    #[test]
    fn only_a_trailing_number_is_not_part_of_the_model() {
        for (device, expected) in [
            ("ZWO CCD 120MM Mini", "ZWO CCD 120MM Mini"),
            ("ZWO CCD 120MM Mini 1", "ZWO CCD 120MM Mini"),
            ("ZWO CCD 1600MM Pro 12", "ZWO CCD 1600MM Pro"),
            ("ZWO EFW 1", "ZWO EFW"),
            ("ZWO EFW", "ZWO EFW"),
            ("Camera 2x", "Camera 2x"),
            ("Camera ", "Camera "),
        ] {
            assert_eq!(model(device), expected, "{device}");
        }
    }
}
