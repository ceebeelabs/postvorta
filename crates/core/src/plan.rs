//! The plan of a linear sequence: light, dark and bias blocks, and the
//! cooling the operator wants.
//!
//! The plan is written to the journal's `session_started` record as JSON, so
//! it holds only what the sequence needs: target names and their J2000
//! positions, filter slots, exposure settings, counts, how often to dither
//! and the cooling target. It has no field for a
//! site's coordinates or a device's serial number, and [`Plan::from_json`]
//! refuses a field it does not know, so none can be carried in.
//!
//! Every frame's ID is assigned from the plan when the session starts, in the
//! order of the blocks (docs/06-session-journal.md, "Form").

use std::fmt;

use postvorta_model::{Degrees, FrameId, Hours, J2000, SessionId};
use postvorta_store::folders::{self, NameError};
use serde_json::{Map, Value, json};

use crate::capture::{Shot, Subject};

/// The tolerance used when the operator gives none: 1 degree Celsius. A
/// choice, not a measurement.
pub const DEFAULT_TOLERANCE_CELSIUS: f64 = 1.0;

/// How many light frames pass between dithers when the plan does not say.
pub const DEFAULT_DITHER_EVERY: u32 = 1;

/// The operator's cooling target. Exposures wait for a settled temperature
/// within `tolerance_celsius` of `target_celsius`. How long the wait may take
/// is a deadline from the configuration, not part of the plan.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cooling {
    pub target_celsius: f64,
    pub tolerance_celsius: f64,
}

impl Cooling {
    /// The default tolerance.
    pub fn to(target_celsius: f64) -> Self {
        Self {
            target_celsius,
            tolerance_celsius: DEFAULT_TOLERANCE_CELSIUS,
        }
    }
}

/// One block of frames, all taken with the same settings.
#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    Light {
        target: String,
        /// Where the target is, J2000 (ADR 0013). `None` for a sequence that
        /// does not point the mount; one that does needs it.
        position: Option<J2000>,
        /// A dither follows every this many light frames of the block, before
        /// the next light of the same target; 0 sends none.
        dither_every: u32,
        /// `None` on a rig with no filter wheel.
        filter_slot: Option<u32>,
        seconds: f64,
        count: u32,
        gain: i32,
        offset: i32,
    },
    Dark {
        seconds: f64,
        count: u32,
        gain: i32,
        offset: i32,
    },
    /// `seconds` is the camera's shortest exposure time, which the base
    /// driver takes whatever is asked. The delivered header must agree with
    /// it, or the frame is quarantined.
    Bias {
        seconds: f64,
        count: u32,
        gain: i32,
        offset: i32,
    },
}

impl Block {
    pub fn count(&self) -> u32 {
        match self {
            Self::Light { count, .. } | Self::Dark { count, .. } | Self::Bias { count, .. } => {
                *count
            }
        }
    }

    /// Whether the telescope or the camera must be covered for it.
    pub fn needs_cover(&self) -> bool {
        !matches!(self, Self::Light { .. })
    }

    /// What the operator is told it is.
    pub fn describe(&self) -> String {
        match self {
            Self::Light {
                target,
                filter_slot,
                seconds,
                count,
                ..
            } => match filter_slot {
                Some(slot) => {
                    format!("{count} lights of {target}, filter slot {slot}, {seconds} s")
                }
                None => format!("{count} lights of {target}, no filter, {seconds} s"),
            },
            Self::Dark { seconds, count, .. } => format!("{count} darks of {seconds} s"),
            Self::Bias { count, .. } => format!("{count} bias frames"),
        }
    }
}

/// Why a plan cannot be run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanError(pub String);

impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the plan cannot be run: {}", self.0)
    }
}

impl std::error::Error for PlanError {}

fn refuse<T>(why: impl Into<String>) -> Result<T, PlanError> {
    Err(PlanError(why.into()))
}

/// The blocks, in order, and the cooling.
#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    pub cooling: Option<Cooling>,
    pub blocks: Vec<Block>,
}

impl Plan {
    /// Refuses a plan that cannot be run. It looks at nothing outside the
    /// plan; [`Plan::check_names`] looks at the folders too.
    pub fn check(&self) -> Result<(), PlanError> {
        if self.blocks.is_empty() {
            return refuse("it has no block");
        }
        if let Some(cooling) = &self.cooling {
            if !cooling.target_celsius.is_finite() {
                return refuse("the cooling target is not a finite number");
            }
            if !(cooling.tolerance_celsius.is_finite() && cooling.tolerance_celsius > 0.0) {
                return refuse("the cooling tolerance must be a number above zero");
            }
        }
        let mut frames: u64 = 0;
        for (index, block) in self.blocks.iter().enumerate() {
            let at = index + 1;
            let (seconds, count) = match block {
                Block::Light {
                    target,
                    filter_slot,
                    seconds,
                    count,
                    ..
                } => {
                    if target.trim().is_empty() {
                        return refuse(format!("block {at} has an empty target name"));
                    }
                    if *filter_slot == Some(0) {
                        return refuse(format!("block {at} names filter slot 0; slots start at 1"));
                    }
                    (*seconds, *count)
                }
                Block::Dark { seconds, count, .. } | Block::Bias { seconds, count, .. } => {
                    (*seconds, *count)
                }
            };
            if !(seconds.is_finite() && seconds > 0.0) {
                return refuse(format!("block {at} needs an exposure time above zero"));
            }
            if count == 0 {
                return refuse(format!("block {at} has no frames"));
            }
            frames += u64::from(count);
        }
        for (index, block) in self.blocks.iter().enumerate() {
            let Block::Light {
                target, position, ..
            } = block
            else {
                continue;
            };
            if self.blocks[..index].iter().any(|earlier| {
                matches!(earlier, Block::Light { target: name, position: other, .. }
                    if name == target && other != position)
            }) {
                return refuse(format!(
                    "block {} gives {target} another position than an earlier block",
                    index + 1
                ));
            }
        }
        if frames > u64::from(u32::MAX) {
            return refuse("it has too many frames");
        }
        Ok(())
    }

    /// Refuses a plan that names a filter, for a rig that has no wheel: a
    /// filter cannot be selected, and the frames would be filed under none.
    pub fn check_without_wheel(&self) -> Result<(), PlanError> {
        for (index, block) in self.blocks.iter().enumerate() {
            if let Block::Light {
                filter_slot: Some(slot),
                ..
            } = block
            {
                return refuse(format!(
                    "block {} names filter slot {slot}, and this rig has no filter wheel",
                    index + 1
                ));
            }
        }
        Ok(())
    }

    /// The dark and bias blocks that match no light block, for the operator to
    /// confirm. A dark matches a light block with its exposure time, gain and
    /// offset, all three; a bias one with its gain and offset. `None` where
    /// every one matches, and for a plan with no light block, which is not
    /// checked.
    pub fn calibration_mismatch(&self) -> Option<String> {
        let mut pairs: Vec<(i32, i32)> = Vec::new();
        let mut exposures: Vec<f64> = Vec::new();
        let mut settings: Vec<(f64, (i32, i32))> = Vec::new();
        for block in &self.blocks {
            if let Block::Light {
                seconds,
                gain,
                offset,
                ..
            } = block
            {
                if !pairs.contains(&(*gain, *offset)) {
                    pairs.push((*gain, *offset));
                }
                if !exposures.contains(seconds) {
                    exposures.push(*seconds);
                }
                if !settings.contains(&(*seconds, (*gain, *offset))) {
                    settings.push((*seconds, (*gain, *offset)));
                }
            }
        }
        if pairs.is_empty() {
            return None;
        }
        let pair = |(gain, offset): (i32, i32)| format!("gain {gain} and offset {offset}");
        let both =
            |seconds: f64, values| format!("an exposure of {seconds} s with {}", pair(values));
        let mut found = Vec::new();
        // What the lights' values are given for: a pair, an exposure, or a
        // dark whose two are each some light's but not the same light's.
        let (mut wrong_pair, mut wrong_exposure, mut apart) = (false, false, false);
        for (index, block) in self.blocks.iter().enumerate() {
            let (kind, gain, offset, seconds) = match block {
                Block::Light { .. } => continue,
                Block::Dark {
                    seconds,
                    gain,
                    offset,
                    ..
                } => ("dark", *gain, *offset, Some(*seconds)),
                Block::Bias { gain, offset, .. } => ("bias", *gain, *offset, None),
            };
            let at = index + 1;
            let known_pair = pairs.contains(&(gain, offset));
            if !known_pair {
                found.push(format!("block {at} ({kind}) has {}", pair((gain, offset))));
                wrong_pair = true;
            }
            let Some(seconds) = seconds else {
                continue;
            };
            if !exposures.contains(&seconds) {
                found.push(format!(
                    "block {at} ({kind}) has an exposure of {seconds} s"
                ));
                wrong_exposure = true;
            } else if known_pair && !settings.contains(&(seconds, (gain, offset))) {
                found.push(format!(
                    "block {at} ({kind}) has {}",
                    both(seconds, (gain, offset))
                ));
                apart = true;
            }
        }
        if found.is_empty() {
            return None;
        }
        let mut lights = Vec::new();
        if apart {
            // Each light's three values together, which says the rest too.
            let settings: Vec<String> = settings
                .into_iter()
                .map(|(seconds, values)| both(seconds, values))
                .collect();
            lights.push(settings.join(", or "));
        } else {
            if wrong_pair {
                let pairs: Vec<String> = pairs.into_iter().map(pair).collect();
                lights.push(pairs.join(", or "));
            }
            if wrong_exposure {
                let exposures: Vec<String> = exposures.iter().map(|s| format!("{s} s")).collect();
                lights.push(format!("an exposure of {}", exposures.join(" or ")));
            }
        }
        Some(format!(
            "these calibration blocks match no light block of the plan: {}. The light blocks \
             have {}.",
            found.join("; "),
            lights.join("; and ")
        ))
    }

    /// The targets the plan names, each once.
    pub fn targets(&self) -> Vec<&str> {
        let mut found: Vec<&str> = Vec::new();
        for block in &self.blocks {
            if let Block::Light { target, .. } = block
                && !found.contains(&target.as_str())
            {
                found.push(target);
            }
        }
        found
    }

    /// The filter slots the plan uses, each once, in order.
    pub fn slots(&self) -> Vec<u32> {
        let mut found = Vec::new();
        for block in &self.blocks {
            if let Block::Light {
                filter_slot: Some(slot),
                ..
            } = block
                && !found.contains(slot)
            {
                found.push(*slot);
            }
        }
        found
    }

    /// The store's check of the folder names, which has to be made before a
    /// session starts (ADR 0021): it refuses an empty name, a target named
    /// like a folder the session uses (`quarantine`, `unclaimed`, a journal
    /// file), and two names that map to the same folder. `filters` are the
    /// names the wheel reports for the slots the plan uses.
    pub fn check_names(&self, filters: &[&str]) -> Result<(), PlanError> {
        // A target folder next to the calibration folders (`dark_<exp>s_...`,
        // `bias_...`) must not be mistaken for one: refused by its prefix, in
        // any letter case, which is broader than their pattern (ADR 0087).
        for target in self.targets() {
            let lower = target.to_ascii_lowercase();
            if lower.starts_with("dark_") || lower.starts_with("bias_") {
                return refuse(format!(
                    "the target \"{target}\" is named like a calibration folder"
                ));
            }
        }
        folders::check_names(&self.targets(), filters).map_err(|error: NameError| {
            PlanError(format!("a name does not make a folder of its own: {error}"))
        })
    }

    /// The temperature written to the frames of this plan.
    fn set_temperature(&self) -> Option<f64> {
        self.cooling.map(|cooling| cooling.target_celsius)
    }

    /// Every frame of the plan, with its ID, in order. The IDs are numbered
    /// from 1 in the order of the blocks, so the same plan gives the same IDs.
    pub fn shots(&self, session: SessionId) -> Vec<(usize, Shot)> {
        let mut number: u32 = 0;
        let mut shots = Vec::new();
        for (index, block) in self.blocks.iter().enumerate() {
            for _ in 0..block.count() {
                number += 1;
                let frame = FrameId::new(session, number);
                let (subject, seconds, gain, offset) = match block {
                    Block::Light {
                        target,
                        filter_slot,
                        seconds,
                        gain,
                        offset,
                        ..
                    } => (
                        Subject::Light {
                            target: target.clone(),
                            filter_slot: *filter_slot,
                        },
                        *seconds,
                        *gain,
                        *offset,
                    ),
                    Block::Dark {
                        seconds,
                        gain,
                        offset,
                        ..
                    } => (Subject::Dark, *seconds, *gain, *offset),
                    Block::Bias {
                        seconds,
                        gain,
                        offset,
                        ..
                    } => (Subject::Bias, *seconds, *gain, *offset),
                };
                shots.push((
                    index,
                    Shot {
                        frame,
                        subject,
                        seconds,
                        gain,
                        offset,
                        set_temperature_celsius: self.set_temperature(),
                    },
                ));
            }
        }
        shots
    }

    /// The plan as the journal records it. These are the only keys.
    pub fn to_json(&self) -> Value {
        let blocks: Vec<Value> = self
            .blocks
            .iter()
            .map(|block| match block {
                Block::Light {
                    target,
                    position,
                    dither_every,
                    filter_slot,
                    seconds,
                    count,
                    gain,
                    offset,
                } => {
                    let mut block = json!({
                        "type": "light", "target": target, "filter_slot": filter_slot,
                        "seconds": seconds, "count": count, "gain": gain, "offset": offset,
                        "dither_every": dither_every,
                    });
                    if let Some(position) = position {
                        block["position"] = json!({
                            "ra_hours": position.ra().get(),
                            "dec_degrees": position.dec().get(),
                        });
                    }
                    block
                }
                Block::Dark {
                    seconds,
                    count,
                    gain,
                    offset,
                } => json!({
                    "type": "dark", "seconds": seconds, "count": count, "gain": gain,
                    "offset": offset,
                }),
                Block::Bias {
                    seconds,
                    count,
                    gain,
                    offset,
                } => json!({
                    "type": "bias", "seconds": seconds, "count": count, "gain": gain,
                    "offset": offset,
                }),
            })
            .collect();
        let cooling = self.cooling.map(|cooling| {
            json!({
                "target_celsius": cooling.target_celsius,
                "tolerance_celsius": cooling.tolerance_celsius,
            })
        });
        json!({ "cooling": cooling, "blocks": blocks })
    }

    /// Reads a plan, refusing a field it does not know and a value of the
    /// wrong type. It does not [`check`](Plan::check) the plan.
    pub fn from_json(value: &Value) -> Result<Self, PlanError> {
        let top = object(value, "the plan", &["cooling", "blocks"])?;
        let cooling = match top.get("cooling") {
            None | Some(Value::Null) => None,
            Some(value) => {
                let cooling = object(
                    value,
                    "the cooling",
                    &["target_celsius", "tolerance_celsius"],
                )?;
                Some(Cooling {
                    target_celsius: number(cooling, "target_celsius")?,
                    tolerance_celsius: number(cooling, "tolerance_celsius")?,
                })
            }
        };
        let Some(Value::Array(listed)) = top.get("blocks") else {
            return refuse("blocks is not a list");
        };
        let mut blocks = Vec::new();
        for value in listed {
            let block = object(
                value,
                "a block",
                &[
                    "type",
                    "target",
                    "filter_slot",
                    "seconds",
                    "count",
                    "gain",
                    "offset",
                    "position",
                    "dither_every",
                ],
            )?;
            let (seconds, count) = (number(block, "seconds")?, whole(block, "count")?);
            let (gain, offset) = (whole(block, "gain")?, whole(block, "offset")?);
            let count = u32::try_from(count).map_err(|_| PlanError("count is too big".into()))?;
            let (gain, offset) = (small(gain)?, small(offset)?);
            blocks.push(match block.get("type").and_then(Value::as_str) {
                Some("light") => Block::Light {
                    target: match block.get("target") {
                        Some(Value::String(name)) => name.clone(),
                        _ => return refuse("a light block needs a target name"),
                    },
                    filter_slot: match block.get("filter_slot") {
                        None | Some(Value::Null) => None,
                        Some(_) => Some(
                            u32::try_from(whole(block, "filter_slot")?)
                                .map_err(|_| PlanError("filter_slot is too big".into()))?,
                        ),
                    },
                    position: match block.get("position") {
                        None | Some(Value::Null) => None,
                        Some(value) => Some(position(value)?),
                    },
                    dither_every: match block.get("dither_every") {
                        None => DEFAULT_DITHER_EVERY,
                        Some(_) => u32::try_from(whole(block, "dither_every")?)
                            .map_err(|_| PlanError("dither_every is not a count".into()))?,
                    },
                    seconds,
                    count,
                    gain,
                    offset,
                },
                Some(kind @ ("dark" | "bias")) => {
                    if ["target", "filter_slot", "position", "dither_every"]
                        .iter()
                        .any(|key| block.contains_key(*key))
                    {
                        return refuse(format!(
                            "a {kind} block has no target, position, filter or dither"
                        ));
                    }
                    if kind == "dark" {
                        Block::Dark {
                            seconds,
                            count,
                            gain,
                            offset,
                        }
                    } else {
                        Block::Bias {
                            seconds,
                            count,
                            gain,
                            offset,
                        }
                    }
                }
                _ => return refuse("a block's type is light, dark or bias"),
            });
        }
        Ok(Self { cooling, blocks })
    }
}

fn object<'a>(
    value: &'a Value,
    what: &str,
    allowed: &[&str],
) -> Result<&'a Map<String, Value>, PlanError> {
    let Value::Object(map) = value else {
        return refuse(format!("{what} is not an object"));
    };
    match map.keys().find(|key| !allowed.contains(&key.as_str())) {
        Some(key) => refuse(format!("{what} has a field the plan does not have: {key}")),
        None => Ok(map),
    }
}

fn position(value: &Value) -> Result<J2000, PlanError> {
    let map = object(value, "a position", &["ra_hours", "dec_degrees"])?;
    let (ra, dec) = (number(map, "ra_hours")?, number(map, "dec_degrees")?);
    Hours::new(ra)
        .zip(Degrees::new(dec))
        .and_then(|(ra, dec)| J2000::new(ra, dec))
        .ok_or_else(|| PlanError("a position is not on the sky".to_owned()))
}

fn number(map: &Map<String, Value>, key: &str) -> Result<f64, PlanError> {
    map.get(key)
        .and_then(Value::as_f64)
        .ok_or_else(|| PlanError(format!("{key} is missing or not a number")))
}

fn whole(map: &Map<String, Value>, key: &str) -> Result<i64, PlanError> {
    map.get(key)
        .and_then(Value::as_i64)
        .ok_or_else(|| PlanError(format!("{key} is missing or not a whole number")))
}

fn small(value: i64) -> Result<i32, PlanError> {
    i32::try_from(value).map_err(|_| PlanError("a whole number is too big".to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use postvorta_model::UtcSecond;
    use std::collections::BTreeSet;

    fn light(target: &str) -> Block {
        Block::Light {
            target: target.to_owned(),
            position: None,
            dither_every: DEFAULT_DITHER_EVERY,
            filter_slot: Some(1),
            seconds: 60.0,
            count: 2,
            gain: 100,
            offset: 10,
        }
    }

    fn plan(blocks: Vec<Block>) -> Plan {
        Plan {
            cooling: Some(Cooling::to(-10.0)),
            blocks,
        }
    }

    fn full() -> Plan {
        plan(vec![
            light("M31"),
            Block::Dark {
                seconds: 60.0,
                count: 1,
                gain: 100,
                offset: 10,
            },
            Block::Bias {
                seconds: 0.001,
                count: 1,
                gain: 100,
                offset: 10,
            },
        ])
    }

    fn refused(plan: &Plan) -> String {
        plan.check().unwrap_err().to_string()
    }

    #[test]
    fn dark_and_bias_blocks_that_match_no_light_are_named_with_the_lights_values() {
        let dark = |seconds, gain, offset| Block::Dark {
            seconds,
            count: 1,
            gain,
            offset,
        };
        let bias = |gain, offset| Block::Bias {
            seconds: 0.001,
            count: 1,
            gain,
            offset,
        };
        let mut second = light("M31");
        if let Block::Light {
            seconds,
            gain,
            offset,
            ..
        } = &mut second
        {
            (*seconds, *gain, *offset) = (30.0, 0, 20);
        }
        let lights = || vec![light("M31"), second.clone()];
        let mismatch = |more: Vec<Block>| {
            let mut blocks = lights();
            blocks.extend(more);
            plan(blocks).calibration_mismatch()
        };
        assert_eq!(full().calibration_mismatch(), None);
        // A dark may match any one of the lights; a bias only on the pair.
        assert_eq!(
            mismatch(vec![dark(60.0, 100, 10), dark(30.0, 0, 20), bias(0, 20)]),
            None
        );
        // The exposure of one light and the pair of another match neither.
        assert_eq!(
            mismatch(vec![dark(30.0, 100, 10)]).unwrap(),
            "these calibration blocks match no light block of the plan: block 3 (dark) has \
             an exposure of 30 s with gain 100 and offset 10. The light blocks have an \
             exposure of 60 s with gain 100 and offset 10, or an exposure of 30 s with gain \
             0 and offset 20."
        );
        // Beside such a block, the others are still told what is wrong with
        // them, and the lights' values are given once, together.
        assert_eq!(
            mismatch(vec![dark(60.0, 0, 20), bias(100, 20), dark(5.0, 100, 10)]).unwrap(),
            "these calibration blocks match no light block of the plan: block 3 (dark) has \
             an exposure of 60 s with gain 0 and offset 20; block 4 (bias) has gain 100 and \
             offset 20; block 5 (dark) has an exposure of 5 s. The light blocks have an \
             exposure of 60 s with gain 100 and offset 10, or an exposure of 30 s with gain \
             0 and offset 20."
        );
        // A pair is compared whole: each half of this one is some light's.
        assert_eq!(
            mismatch(vec![bias(100, 20)]).unwrap(),
            "these calibration blocks match no light block of the plan: block 3 (bias) has \
             gain 100 and offset 20. The light blocks have gain 100 and offset 10, or gain 0 \
             and offset 20."
        );
        assert_eq!(
            mismatch(vec![dark(60.0, 100, 10), dark(5.0, 10, 100)]).unwrap(),
            "these calibration blocks match no light block of the plan: block 4 (dark) has \
             gain 10 and offset 100; block 4 (dark) has an exposure of 5 s. The light blocks \
             have gain 100 and offset 10, or gain 0 and offset 20; and an exposure of 60 s \
             or 30 s."
        );
        let without_lights = plan(vec![dark(5.0, 1, 2), bias(3, 4)]);
        assert_eq!(without_lights.calibration_mismatch(), None);
    }

    #[test]
    fn the_json_has_only_the_plans_own_keys_and_reads_back() {
        let plan = full();
        let json = plan.to_json();
        let mut keys = BTreeSet::new();
        fn walk(value: &Value, keys: &mut BTreeSet<String>) {
            match value {
                Value::Object(map) => {
                    for (key, inner) in map {
                        keys.insert(key.clone());
                        walk(inner, keys);
                    }
                }
                Value::Array(list) => list.iter().for_each(|inner| walk(inner, keys)),
                _ => {}
            }
        }
        walk(&json, &mut keys);
        let allowed = [
            "cooling",
            "blocks",
            "target_celsius",
            "tolerance_celsius",
            "timeout_seconds",
            "type",
            "target",
            "filter_slot",
            "seconds",
            "count",
            "gain",
            "offset",
            "dither_every",
            "position",
            "ra_hours",
            "dec_degrees",
        ];
        assert!(
            keys.iter().all(|key| allowed.contains(&key.as_str())),
            "{keys:?}"
        );
        assert_eq!(Plan::from_json(&json).unwrap(), plan);
    }

    #[test]
    fn a_field_that_could_carry_a_site_or_a_serial_is_refused() {
        for extra in [
            "site_latitude",
            "latitude",
            "longitude",
            "serial",
            "device_serial",
        ] {
            let mut json = full().to_json();
            json["blocks"][0][extra] = Value::from("x");
            assert!(Plan::from_json(&json).is_err(), "{extra}");
            let mut json = full().to_json();
            json[extra] = Value::from("x");
            assert!(Plan::from_json(&json).is_err(), "{extra}");
            let mut json = full().to_json();
            json["cooling"][extra] = Value::from("x");
            assert!(Plan::from_json(&json).is_err(), "{extra}");
        }
    }

    #[test]
    fn a_plan_naming_a_filter_is_refused_for_a_rig_with_no_wheel() {
        let mut plan = full();
        plan.blocks = vec![light("M31")];
        let error = plan.check_without_wheel().unwrap_err().to_string();
        assert!(
            error.contains("block 1") && error.contains("no filter wheel"),
            "{error}"
        );
        if let Block::Light { filter_slot, .. } = &mut plan.blocks[0] {
            *filter_slot = None;
        }
        assert!(plan.check_without_wheel().is_ok());
    }

    #[test]
    fn a_plan_that_cannot_run_is_refused() {
        assert!(refused(&plan(vec![])).contains("no block"));
        assert!(refused(&plan(vec![light("")])).contains("empty target"));
        assert!(refused(&plan(vec![light("   ")])).contains("empty target"));
        assert!(refused(&plan(vec![light("\t \n")])).contains("empty target"));
        let mut zero = plan(vec![light("M31")]);
        if let Block::Light { count, .. } = &mut zero.blocks[0] {
            *count = 0;
        }
        assert!(refused(&zero).contains("no frames"));
        for seconds in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            let mut bad = plan(vec![light("M31")]);
            if let Block::Light { seconds: s, .. } = &mut bad.blocks[0] {
                *s = seconds;
            }
            assert!(refused(&bad).contains("exposure time"), "{seconds}");
        }
        let mut slot = plan(vec![light("M31")]);
        if let Block::Light { filter_slot, .. } = &mut slot.blocks[0] {
            *filter_slot = Some(0);
        }
        assert!(refused(&slot).contains("slot 0"));
        assert!(full().check().is_ok());
    }

    #[test]
    fn the_tolerance_defaults_to_one_and_the_plan_carries_no_wait() {
        let mut plan = full();
        assert_eq!(plan.cooling.unwrap().tolerance_celsius, 1.0);
        assert!(!plan.to_json().to_string().contains("timeout"));
        let cooling = plan.cooling.as_mut().unwrap();
        cooling.tolerance_celsius = 0.0;
        assert!(refused(&plan).contains("tolerance"));
        let cooling = plan.cooling.as_mut().unwrap();
        cooling.tolerance_celsius = 1.0;
        cooling.target_celsius = f64::NAN;
        assert!(refused(&plan).contains("target"));
    }

    #[test]
    fn folder_names_are_checked_before_a_session_starts() {
        let named = |target: &str| plan(vec![light(target)]);
        for reserved in ["quarantine", "Unclaimed", "journal.jsonl"] {
            assert!(named(reserved).check_names(&["Ha"]).is_err(), "{reserved}");
        }
        for calibration in [
            "dark_60s_g100_o10_t-10",
            "Bias_g100_o10_t-10",
            "dark_sky",
            "Bias_notes",
        ] {
            assert!(
                named(calibration).check_names(&["Ha"]).is_err(),
                "{calibration}"
            );
        }
        // Only the prefix with its underscore is refused (ADR 0087).
        for plain in ["darkroom", "bias", "Dark", "my_dark_sky", "M31 dark_"] {
            assert!(named(plain).check_names(&["Ha"]).is_ok(), "{plain}");
        }
        assert!(named("M31").check_names(&["Ha", "ha"]).is_err());
        let two = plan(vec![light("M 31"), light("M-31")]);
        assert!(two.check_names(&["Ha"]).is_err());
        assert!(named("M31").check_names(&["Ha", "OIII"]).is_ok());
    }

    fn at(ra: f64, dec: f64) -> Option<J2000> {
        J2000::new(Hours::new(ra).unwrap(), Degrees::new(dec).unwrap())
    }

    #[test]
    fn dithering_defaults_to_every_frame_and_zero_is_kept() {
        let mut json = full().to_json();
        let block = json["blocks"][0].as_object_mut().unwrap();
        block.remove("dither_every");
        let read = Plan::from_json(&json).unwrap();
        assert!(matches!(
            read.blocks[0],
            Block::Light {
                dither_every: 1,
                ..
            }
        ));
        for every in [0, 3] {
            let mut json = full().to_json();
            json["blocks"][0]["dither_every"] = Value::from(every);
            let read = Plan::from_json(&json).unwrap();
            assert!(matches!(read.blocks[0], Block::Light { dither_every, .. }
                if dither_every == every));
        }
        for bad in [Value::from(-1), Value::from(1.5), Value::Null] {
            let mut json = full().to_json();
            json["blocks"][0]["dither_every"] = bad.clone();
            assert!(Plan::from_json(&json).is_err(), "{bad}");
        }
        let mut json = full().to_json();
        json["blocks"][1]["dither_every"] = Value::from(1);
        assert!(Plan::from_json(&json).is_err(), "a dark does not dither");
    }

    #[test]
    fn a_position_reads_back_and_a_target_has_one() {
        let mut plan = plan(vec![light("M31"), light("M31")]);
        for block in &mut plan.blocks {
            if let Block::Light { position, .. } = block {
                *position = at(0.712, 41.27);
            }
        }
        assert!(plan.check().is_ok());
        assert_eq!(Plan::from_json(&plan.to_json()).unwrap(), plan);
        let mut json = plan.to_json();
        json["blocks"][0]["position"]["latitude"] = Value::from(1);
        assert!(Plan::from_json(&json).is_err());
        let mut json = plan.to_json();
        json["blocks"][0]["position"]["dec_degrees"] = Value::from(91);
        assert!(Plan::from_json(&json).is_err());
        if let Block::Light { position, .. } = &mut plan.blocks[1] {
            *position = at(1.0, 41.27);
        }
        assert!(refused(&plan).contains("another position"));
    }

    #[test]
    fn frame_ids_are_assigned_in_order_from_the_plan_alone() {
        let session = SessionId::new(UtcSecond::new(2026, 1, 2, 3, 4, 5).unwrap(), [1, 2, 3]);
        let shots = full().shots(session);
        let numbers: Vec<u32> = shots.iter().map(|(_, shot)| shot.frame.number()).collect();
        assert_eq!(numbers, [1, 2, 3, 4]);
        let blocks: Vec<usize> = shots.iter().map(|(block, _)| *block).collect();
        assert_eq!(blocks, [0, 0, 1, 2]);
        assert_eq!(full().shots(session), shots);
        // The cooling target is written to every frame.
        assert!(
            shots
                .iter()
                .all(|(_, s)| s.set_temperature_celsius == Some(-10.0))
        );
    }
}
