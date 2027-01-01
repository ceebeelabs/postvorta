//! What the camera does with its commands.
//!
//! A temperature target is answered as the ZWO driver did on the bench
//! (docs/01-indi.md, "Cooling"): Busy at once with the cooler on, Busy for
//! the whole cooldown with the reading moving in steps of 0.5 °C, and Ok
//! only when the reading is at the target.

use std::time::{Duration, Instant};

use super::super::property::State;
use super::{Action, Inner, Job};

/// How long the camera takes to reach a new temperature, unless a test set
/// a time for each degree.
pub const COOL_TIME: Duration = Duration::from_millis(100);

/// The reading of the ZWO driver moves in steps of this many degrees.
const STEP: f64 = 0.5;

impl Inner {
    pub(super) fn abort_exposure(&mut self, device: &str) {
        self.cancel(device, "CCD_EXPOSURE");
        self.cancel(device, "CCD1");
        self.update(device, "CCD_ABORT_EXPOSURE", State::Ok, &[("ABORT", "Off")]);
        let values = [("CCD_EXPOSURE_VALUE", "0")];
        self.update(device, "CCD_EXPOSURE", State::Idle, &values);
    }

    fn value(&mut self, device: &str, name: &str, member: &str) -> Option<String> {
        let property = self.find(device, name)?;
        let found = property.members.iter().find(|m| m.name == member)?;
        Some(found.value.clone())
    }

    pub(super) fn cool(&mut self, device: &str, values: &[(&str, &str)]) {
        let Some(&(member, value)) = values.first() else {
            return;
        };
        let Some(target) = self.in_range(device, "CCD_TEMPERATURE", value) else {
            self.update(device, "CCD_TEMPERATURE", State::Alert, &[]);
            return;
        };
        self.cancel(device, "CCD_TEMPERATURE");
        let on = self.value(device, "CCD_COOLER", "COOLER_ON").as_deref() == Some("On");
        let now = self
            .value(device, "CCD_TEMPERATURE", member)
            .and_then(|v| v.parse::<f64>().ok());
        if on && now == Some(target) {
            self.update(device, "CCD_TEMPERATURE", State::Ok, &[]);
            return;
        }
        let cooling = [("COOLER_ON", "On"), ("COOLER_OFF", "Off")];
        self.update(device, "CCD_COOLER", State::Busy, &cooling);
        self.update(device, "CCD_TEMPERATURE", State::Busy, &[]);
        let now = now.unwrap_or(target);
        self.cool_step_at(device, now, target);
    }

    /// The step that follows a reading of `now`, due after its share of the
    /// time the cooldown takes.
    fn cool_step_at(&mut self, device: &str, now: f64, target: f64) {
        let steps = ((now - target).abs() / STEP).ceil().max(1.0);
        let pause = match self.cool_per_degree {
            Some(per_degree) => per_degree.mul_f64(STEP),
            // The whole cooldown takes `COOL_TIME`.
            None => COOL_TIME.div_f64(steps),
        };
        let floor = self.cooler_floor;
        self.jobs.push(Job {
            due: Instant::now() + pause,
            device: device.to_string(),
            name: "CCD_TEMPERATURE".to_string(),
            action: Action::CoolStep { now, target, floor },
        });
    }

    /// One step of the cooldown: a Busy update with the reading 0.5 °C
    /// nearer, or Ok at the target. Short of a floor the reading stops.
    pub(super) fn cool_step(&mut self, device: &str, now: f64, target: f64, floor: Option<f64>) {
        let goal = floor.map_or(target, |floor| target.max(floor));
        let next = if (goal - now).abs() <= STEP {
            goal
        } else {
            now + STEP.copysign(goal - now)
        };
        let values = [("CCD_TEMPERATURE_VALUE", next.to_string())];
        let values = [(values[0].0, values[0].1.as_str())];
        if next == target {
            self.update(device, "CCD_TEMPERATURE", State::Ok, &values);
        } else if next == goal {
            // Stopped short of the target: Busy, and nothing more.
            self.update(device, "CCD_TEMPERATURE", State::Busy, &values);
        } else {
            self.update(device, "CCD_TEMPERATURE", State::Busy, &values);
            self.cool_step_at(device, next, target);
        }
    }

    pub(super) fn switch_cooler(&mut self, device: &str, values: &[(&str, &str)]) {
        let on = values.contains(&("COOLER_ON", "On"));
        let (state, members) = if on {
            (State::Busy, [("COOLER_ON", "On"), ("COOLER_OFF", "Off")])
        } else {
            (State::Idle, [("COOLER_ON", "Off"), ("COOLER_OFF", "On")])
        };
        // A temperature still on its way is never reached with the cooler off.
        if !on {
            self.cancel(device, "CCD_TEMPERATURE");
        }
        self.update(device, "CCD_COOLER", state, &members);
    }

    pub(super) fn set_controls(&mut self, device: &str, values: &[(&str, &str)]) {
        let Some(property) = self.find(device, "CCD_CONTROLS") else {
            return;
        };
        let in_range = values.iter().all(|(name, value)| {
            property.members.iter().any(|m| {
                let (min, max, _) = m.range;
                m.name == *name && value.parse().is_ok_and(|v| (min..=max).contains(&v))
            })
        });
        if in_range {
            self.update(device, "CCD_CONTROLS", State::Ok, values);
        } else {
            self.update(device, "CCD_CONTROLS", State::Alert, &[]);
        }
    }
}
