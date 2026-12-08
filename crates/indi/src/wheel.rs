//! The filter wheel adapter.

use std::time::Duration;

use postvorta_model::{
    FilterWheel, FilterWheelReport, IdleOrOk, IntentJournal, Link, Outcome, Reading, Serial, Why,
};

use crate::connection;
use crate::roles::{self, Assignment, RoleStop, Verified, serial_reading};
use crate::state::{Property, Value};
use crate::{Client, Command, DeviceHandle, Snapshot};

/// The standard filter properties (`indifilterinterface.cpp` at v2.2.6).
const SLOT: (&str, &str) = ("FILTER_SLOT", "FILTER_SLOT_VALUE");
const NAMES: &str = "FILTER_NAME";
const NAME_PREFIX: &str = "FILTER_SLOT_NAME_";

/// How long each command of the wheel may take.
#[derive(Clone, Copy, Debug)]
pub struct WheelDeadlines {
    pub connect: Duration,
    pub select: Duration,
}

pub struct IndiFilterWheel {
    handle: DeviceHandle,
    deadlines: WheelDeadlines,
}

impl IndiFilterWheel {
    pub fn new(handle: DeviceHandle, deadlines: WheelDeadlines) -> Self {
        Self { handle, deadlines }
    }

    /// [`roles::verify`] for this wheel.
    pub async fn verify<J: IntentJournal>(
        &self,
        serial: Option<&Serial>,
        command_id: Option<&str>,
        journal: &J,
    ) -> Result<Verified, RoleStop> {
        let assignment = Assignment {
            role: postvorta_model::ImagingRole::FilterWheel,
            serial,
            command_id,
            within: self.deadlines.connect,
        };
        roles::verify(&self.handle, assignment, journal).await
    }

    fn snapshot(&self) -> Snapshot {
        self.handle.client().snapshot()
    }

    fn slot_names(&self, snapshot: &Snapshot) -> Reading<Vec<String>> {
        slot_names(snapshot, self.handle.device())
    }

    fn slot(&self, snapshot: &Snapshot) -> Reading<u32> {
        slot(snapshot, self.handle.device())
    }

    /// Why a slot must not be selected, as things are.
    fn refusal(&self, snapshot: &Snapshot, slot: u32) -> Option<String> {
        let device = self.handle.device();
        if snapshot.device_link(device).settled() != Some(&Link::Connected) {
            return Some("the filter wheel is not reported connected".to_string());
        }
        match self.slot(snapshot) {
            Reading::Busy(_) => return Some("the filter wheel is busy".to_string()),
            Reading::Unknown(_) => {
                return Some("the filter wheel has not reported a position".to_string());
            }
            Reading::Alert(_) | Reading::Settled(_) => {}
        }
        let names = self.slot_names(snapshot);
        let Some(names) = names.settled() else {
            return Some("the filter wheel's slots are unknown".to_string());
        };
        let Some(name) = (slot as usize)
            .checked_sub(1)
            .and_then(|index| names.get(index))
        else {
            return Some(format!("the filter wheel has no slot {slot}"));
        };
        name.trim().is_empty().then(|| {
            format!("filter slot {slot} has no name: set one in the filter wheel's driver")
        })
    }
}

fn slot_names(snapshot: &Snapshot, device: &str) -> Reading<Vec<String>> {
    snapshot.whole(device, NAMES, names_in_order)
}

/// The slot the wheel reports. A number that is no slot is not a value, and
/// nor is one in an Idle property: the driver framework starts it at Idle with
/// a made-up 1, and answers Ok once the wheel has said where it is.
fn slot(snapshot: &Snapshot, device: &str) -> Reading<u32> {
    let slots = slot_names(snapshot, device).settled().map(Vec::len);
    let reading = snapshot.member(device, SLOT.0, SLOT.1, |value| {
        let Value::Number(number) = value else {
            return None;
        };
        let whole = number.fract() == 0.0 && *number >= 1.0 && *number <= f64::from(u32::MAX);
        // Exact: a whole number in the range of the type.
        let slot = whole.then_some(*number as u32)?;
        slots
            .is_none_or(|slots| slot as usize <= slots)
            .then_some(slot)
    });
    match reading {
        Reading::Settled(settled) if settled.state() == IdleOrOk::Idle => {
            Reading::Unknown(Why::Unreadable)
        }
        other => other,
    }
}

fn report(snapshot: &Snapshot, device: &str) -> FilterWheelReport {
    FilterWheelReport {
        connection: snapshot.device_link(device),
        serial: serial_reading(snapshot, device),
        slot: slot(snapshot, device),
        slot_names: slot_names(snapshot, device),
    }
}

/// Reads the filter wheel. It holds no send handle, so it cannot command it.
pub struct IndiFilterWheelStatus {
    client: Client,
    device: String,
}

impl IndiFilterWheelStatus {
    pub fn new(client: Client, device: &str) -> Self {
        Self {
            client,
            device: device.to_string(),
        }
    }

    /// What [`FilterWheel::report`] says.
    pub fn report(&self) -> FilterWheelReport {
        report(&self.client.snapshot(), &self.device)
    }
}

/// The names of slots 1, 2 and so on, if every member is one of them.
fn names_in_order(property: &Property) -> Option<Vec<String>> {
    (1..=property.members.len())
        .map(
            |slot| match property.value(&format!("{NAME_PREFIX}{slot}"))? {
                Value::Text(name) => Some(name.clone()),
                _ => None,
            },
        )
        .collect::<Option<Vec<_>>>()
        .filter(|names| !names.is_empty())
}

impl FilterWheel for IndiFilterWheel {
    fn report(&self) -> FilterWheelReport {
        report(&self.snapshot(), self.handle.device())
    }

    async fn connect(&self) -> Outcome {
        connection::connect(&self.handle, self.deadlines.connect).await
    }

    async fn disconnect(&self) -> Outcome {
        connection::disconnect(&self.handle, self.deadlines.connect).await
    }

    /// `Done` only if the wheel answered Ok and then reports this slot.
    async fn select(&self, slot: u32) -> Outcome {
        if let Some(why) = self.refusal(&self.snapshot(), slot) {
            return Outcome::Refused(why);
        }
        let command = Command::Number(vec![(SLOT.1.to_string(), f64::from(slot))]);
        match self
            .handle
            .send(SLOT.0, command, self.deadlines.select)
            .await
        {
            Outcome::Done if self.slot(&self.snapshot()).settled() != Some(&slot) => {
                Outcome::Unknown(format!(
                    "the filter wheel answered Ok but does not report slot {slot}"
                ))
            }
            outcome => outcome,
        }
    }
}
