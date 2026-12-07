//! The mount's status, as the EQMod driver reports it (docs/02-mount.md,
//! section 5).
//!
//! The property names and states follow a reading of the INDI telescope base
//! class at v2.2.6 and of indi-eqmod at the v2.2.6 release of indi-3rdparty,
//! none of it run.

use postvorta_model::{
    Axis, Degrees, Hours, Motor, MountReport, MountStatus, NamedNumber, NoPulse, OfDate,
    OnCoordSet, Park, PierSide, Reading, SiderealTime, TargetPierSide, Tracking, Why,
};

use crate::state::{LightState, Property, Value, read};
use crate::{Client, Snapshot};

const PARK: &str = "TELESCOPE_PARK";
const TRACK: &str = "TELESCOPE_TRACK_STATE";
const PIER_SIDE: &str = "TELESCOPE_PIER_SIDE";
const POSITION: &str = "EQUATORIAL_EOD_COORD";
const SIDEREAL_TIME: &str = "TIME_LST";
const TARGET_PIER_SIDE: &str = "TARGETPIERSIDE";
const ON_COORD_SET: &str = "ON_COORD_SET";
const SYNC_POINTS: (&str, &str) = ("ALIGNCOUNT", "ALIGNCOUNT_POINTS");
const SYNC_DELTA: &str = "STANDARDSYNC";
const GUIDE_NS: &str = "TELESCOPE_TIMED_GUIDE_NS";
const GUIDE_WE: &str = "TELESCOPE_TIMED_GUIDE_WE";

/// Reads the mount. It holds no send handle, so it cannot command it.
pub struct IndiMountStatus {
    client: Client,
    device: String,
}

impl IndiMountStatus {
    pub fn new(client: Client, device: &str) -> Self {
        Self {
            client,
            device: device.to_string(),
        }
    }
}

impl MountStatus for IndiMountStatus {
    /// Every reading is taken from one snapshot.
    fn report(&self) -> MountReport {
        let snapshot = self.client.snapshot();
        let device = self.device.as_str();
        let sidereal_time = sidereal_time(&snapshot, device);
        MountReport {
            connection: snapshot.device_link(device),
            connection_losses: snapshot.connection_losses(device),
            park: snapshot.whole(device, PARK, |p| {
                chosen(p, &[("PARK", Park::Parked), ("UNPARK", Park::Unparked)])
            }),
            tracking: tracking(&snapshot, device),
            ra_axis: axis(&snapshot, device, "RA"),
            dec_axis: axis(&snapshot, device, "DE"),
            pier_side: snapshot.whole(device, PIER_SIDE, |p| {
                let sides = [("PIER_WEST", PierSide::West), ("PIER_EAST", PierSide::East)];
                chosen(p, &sides)
            }),
            position: position(&snapshot, device, &sidereal_time),
            sidereal_time,
            target_pier_side: snapshot.whole(device, TARGET_PIER_SIDE, |p| {
                let sides = [
                    ("AUTO", TargetPierSide::Auto),
                    ("PIER_WEST", TargetPierSide::West),
                    ("PIER_EAST", TargetPierSide::East),
                ];
                chosen(p, &sides)
            }),
            on_coord_set: snapshot.whole(device, ON_COORD_SET, |p| {
                let meanings = [
                    ("TRACK", OnCoordSet::Track),
                    ("SLEW", OnCoordSet::Slew),
                    ("SYNC", OnCoordSet::Sync),
                ];
                chosen(p, &meanings)
            }),
            sync_points: sync_points(&snapshot, device),
            sync_delta: snapshot.whole(device, SYNC_DELTA, all_numbers),
            guide_ns: snapshot.whole(device, GUIDE_NS, |_| Some(NoPulse)),
            guide_we: snapshot.whole(device, GUIDE_WE, |_| Some(NoPulse)),
        }
    }
}

/// What the one switch that is on stands for. `None` with none or several on,
/// with any member that cannot be read, or if the one on has no meaning here.
pub(crate) fn chosen<T: Copy>(property: &Property, meanings: &[(&str, T)]) -> Option<T> {
    let mut on = None;
    for (name, value) in &property.members {
        match value {
            Some(Value::Switch(false)) => {}
            Some(Value::Switch(true)) if on.is_none() => on = Some(name),
            _ => return None,
        }
    }
    let on = on?;
    meanings
        .iter()
        .find(|(member, _)| member == on)
        .map(|&(_, meaning)| meaning)
}

/// The tracking switch. The driver leaves it Busy for as long as it is
/// tracking and never answers Ok, so Busy with tracking on says that tracking
/// is on and not that something is in progress. A command of this client's
/// that is still waiting reads busy as always.
fn tracking(snapshot: &Snapshot, device: &str) -> Reading<Tracking> {
    let mut property = match snapshot.property(device, TRACK) {
        Ok(property) => property.clone(),
        Err(why) => return Reading::Unknown(why),
    };
    let meanings = [("TRACK_ON", Tracking::On), ("TRACK_OFF", Tracking::Off)];
    let tracking = chosen(&property, &meanings);
    if property.state == Some(LightState::Busy) && tracking == Some(Tracking::On) {
        property.state = Some(LightState::Ok);
    }
    read(&property, tracking)
}

/// The status lights, where a light's state is its value. Ok is set and Busy
/// is not, so a running motor reads Ok and a stopped one Busy. The driver
/// shows an axis it has not initialized as Alert, with the other lights Idle:
/// neither is a value, and nor is Busy for `Initialized`, which the driver
/// does not send.
fn axis(snapshot: &Snapshot, device: &str, axis: &str) -> Axis {
    let property = format!("{axis}STATUS");
    let initialized = |state| (state == LightState::Ok).then_some(true);
    let motor = |state| match state {
        LightState::Ok => Some(Motor::Running),
        LightState::Busy => Some(Motor::Stopped),
        LightState::Idle | LightState::Alert => None,
    };
    Axis {
        initialized: light(
            snapshot,
            device,
            &property,
            &format!("{axis}Initialized"),
            initialized,
        ),
        motor: light(
            snapshot,
            device,
            &property,
            &format!("{axis}Running"),
            motor,
        ),
    }
}

/// One light as a value. An Alert light reads as an alert.
fn light<T>(
    snapshot: &Snapshot,
    device: &str,
    property: &str,
    member: &str,
    meaning: impl FnOnce(LightState) -> Option<T>,
) -> Reading<T> {
    let mut found = match snapshot.property(device, property) {
        Ok(found) if found.has_member(member) => found.clone(),
        Ok(_) => return Reading::Unknown(Why::NeverReported),
        Err(why) => return Reading::Unknown(why),
    };
    let state = match found.value(member) {
        Some(&Value::Light(state)) => Some(state),
        _ => None,
    };
    if state == Some(LightState::Alert) {
        found.state = state;
    }
    read(&found, state.and_then(meaning))
}

/// The driver answers Ok each time it works the time out. Before that the
/// property is Idle and holds a start value.
fn sidereal_time(snapshot: &Snapshot, device: &str) -> Reading<SiderealTime> {
    snapshot.whole(device, SIDEREAL_TIME, |property| {
        if property.state == Some(LightState::Idle) {
            return None;
        }
        let Value::Number(hours) = property.value("LST")? else {
            return None;
        };
        SiderealTime::new(Hours::new(*hours)?)
    })
}

/// The position is Idle while the mount is stopped, but also before the driver
/// has read the controller, when it holds a start value. The driver's poll
/// reports the sidereal time first, so an Idle position without one is not
/// taken as a value.
fn position(
    snapshot: &Snapshot,
    device: &str,
    sidereal_time: &Reading<SiderealTime>,
) -> Reading<OfDate> {
    let polled = sidereal_time.settled().is_some();
    snapshot.whole(device, POSITION, |property| {
        if property.state == Some(LightState::Idle) && !polled {
            return None;
        }
        let (Value::Number(ra), Value::Number(dec)) =
            (property.value("RA")?, property.value("DEC")?)
        else {
            return None;
        };
        OfDate::new(Hours::new(*ra)?, Degrees::new(*dec)?)
    })
}

fn sync_points(snapshot: &Snapshot, device: &str) -> Reading<u32> {
    snapshot.member(device, SYNC_POINTS.0, SYNC_POINTS.1, |value| {
        let Value::Number(number) = value else {
            return None;
        };
        let whole = number.fract() == 0.0 && (0.0..=f64::from(u32::MAX)).contains(number);
        // Exact: a whole number in the range of the type.
        whole.then_some(*number as u32)
    })
}

/// Every number of the property, under the driver's names.
fn all_numbers(property: &Property) -> Option<Vec<NamedNumber>> {
    property
        .members
        .iter()
        .map(|(name, value)| match value {
            Some(Value::Number(number)) => Some(NamedNumber {
                name: name.clone(),
                value: *number,
            }),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()
        .filter(|numbers| !numbers.is_empty())
}
