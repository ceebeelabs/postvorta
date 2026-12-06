//! What the camera does with its commands.

use std::time::{Duration, Instant};

use super::super::property::State;
use super::{Action, Inner, Job};

/// How long the camera takes to reach a new temperature.
pub const COOL_TIME: Duration = Duration::from_millis(100);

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
        self.jobs.push(Job {
            due: Instant::now() + COOL_TIME,
            device: device.to_string(),
            name: "CCD_TEMPERATURE".to_string(),
            action: Action::TemperatureReached(target.to_string()),
        });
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
