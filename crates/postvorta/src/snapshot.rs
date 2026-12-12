//! The state as clients are sent it: one whole snapshot, never a change to an
//! earlier one (ADR 0031; docs/07-architecture.md, section 5).
//!
//! A reading is sent with its state, so that a value cannot be shown without
//! it. Serial numbers are not sent.

use postvorta_core::sequence::FrameState;
use postvorta_model::{
    CameraReport, FilterWheelReport, FrameId, GuiderReport, IdleOrOk, InWords, MountReport,
    NumberRange, Reading, Why, for_operator,
};
use serde_json::{Value, json};

/// The version of the snapshot's form.
pub(crate) const VERSION: u32 = 1;

/// `text` as the interface is given it: without the marks of text from outside
/// and without any other control character.
pub(crate) fn plain_text(text: &str) -> String {
    for_operator(text).replace(char::is_control, " ")
}

/// [`plain_text`] for every string in `value`, whoever put it there. The
/// names of members are our own.
pub(crate) fn plain(value: &mut Value) {
    match value {
        Value::String(text) => {
            if text.contains(char::is_control) {
                *text = plain_text(text);
            }
        }
        Value::Array(values) => values.iter_mut().for_each(plain),
        Value::Object(members) => members.values_mut().for_each(plain),
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// One reading. `value` writes a settled value; a busy or alerting property
/// has at most the text of its last report.
fn reading<T: InWords>(reading: &Reading<T>, value: impl Fn(&T) -> Value) -> Value {
    match reading {
        Reading::Unknown(why) => json!({ "state": "unknown", "why": why_word(*why) }),
        Reading::Busy(last) => json!({ "state": "busy", "last": last.described() }),
        Reading::Alert(last) => json!({ "state": "alert", "last": last.described() }),
        Reading::Settled(settled) => {
            let property = match settled.state() {
                IdleOrOk::Idle => "idle",
                IdleOrOk::Ok => "ok",
            };
            json!({
                "state": "settled",
                "property": property,
                "value": reading.settled().map(value),
            })
        }
    }
}

fn why_word(why: Why) -> &'static str {
    match why {
        Why::NeverReported => "never_reported",
        Why::Deleted => "deleted",
        Why::Stale => "stale",
        Why::Unreadable => "unreadable",
        Why::ConnectionLost => "connection_lost",
    }
}

/// A value that is shown as its words.
fn word(value: &impl InWords) -> Value {
    Value::from(value.in_words())
}

/// The camera's readings; each is unknown, never reported, without a camera.
pub(crate) fn camera(report: Option<CameraReport>) -> Value {
    let report = report.unwrap_or_else(|| {
        let never = Why::NeverReported;
        CameraReport {
            connection: Reading::Unknown(never),
            serial: Reading::Unknown(never),
            size: Reading::Unknown(never),
            pixel_size: Reading::Unknown(never),
            bayer: Reading::Unknown(never),
            gain: Reading::Unknown(never),
            offset: Reading::Unknown(never),
            gain_range: None,
            exposure_range: None,
            offset_range: None,
            temperature_celsius: Reading::Unknown(never),
            cooler: Reading::Unknown(never),
            exposure_seconds: Reading::Unknown(never),
            unattributed: Vec::new(),
        }
    });
    let number = |n: &f64| json!(n);
    json!({
        "connection": reading(&report.connection, word),
        "size": reading(&report.size, |s| json!({ "width": s.width, "height": s.height })),
        "pixel_size": reading(&report.pixel_size, |p| json!({ "x_um": p.x_um, "y_um": p.y_um })),
        "bayer": reading(&report.bayer, |b| json!({
            "pattern": b.pattern, "x_offset": b.x_offset, "y_offset": b.y_offset,
        })),
        "gain": reading(&report.gain, number),
        "offset": reading(&report.offset, number),
        "temperature_celsius": reading(&report.temperature_celsius, number),
        "cooler": reading(&report.cooler, word),
        "exposure_seconds": reading(&report.exposure_seconds, number),
        "unattributed": report.unattributed,
    })
}

/// The ranges the camera reports for gain and offset, each `null` where there
/// is none. They are what a session start checks a plan against, and no
/// reading: the records of readings do not have them.
pub(crate) fn camera_ranges(report: Option<&CameraReport>) -> Value {
    let range = |range: Option<NumberRange>| {
        range.map_or(Value::Null, |r| json!({ "min": r.min, "max": r.max }))
    };
    json!({
        "gain": range(report.and_then(|report| report.gain_range)),
        "offset": range(report.and_then(|report| report.offset_range)),
    })
}

/// As [`camera`], for the wheel.
pub(crate) fn wheel(report: Option<FilterWheelReport>) -> Value {
    let report = report.unwrap_or_else(|| {
        let never = Why::NeverReported;
        FilterWheelReport {
            connection: Reading::Unknown(never),
            serial: Reading::Unknown(never),
            slot: Reading::Unknown(never),
            slot_names: Reading::Unknown(never),
        }
    });
    json!({
        "connection": reading(&report.connection, word),
        "slot": reading(&report.slot, |slot| json!(slot)),
        "slot_names": reading(&report.slot_names, |names| json!(names)),
    })
}

/// The mount's readings. A settled position carries, as `text`, the words the
/// mount-state prompt has it in.
pub(crate) fn mount(report: &MountReport) -> Value {
    json!({
        "connection": reading(&report.connection, word),
        "tracking": reading(&report.tracking, word),
        "park": reading(&report.park, word),
        "pier_side": reading(&report.pier_side, word),
        "position": reading(&report.position, |p| json!({
            "ra_hours": p.ra().get(), "dec_degrees": p.dec().get(), "text": p.in_words(),
        })),
        // Shown for the tests to wait on; nothing acts on it, and the journal
        // does not hold it.
        "sidereal_time": reading(&report.sidereal_time, |t| json!({"hours": t.hours().get()})),
    })
}

/// PHD2's readings. With `unread`, the connection has not read PHD2: what no
/// event of its own has said is not read there, rather than never reported.
pub(crate) fn guider(report: &GuiderReport, unread: bool) -> Value {
    let mut said = json!({
        "state": reading(&report.state, word),
        "equipment": reading(&report.equipment, word),
        "profile": reading(&report.profile, |name| json!(for_operator(name))),
    });
    if unread {
        for one in said
            .as_object_mut()
            .into_iter()
            .flat_map(|all| all.values_mut())
        {
            if one["why"] == why_word(Why::NeverReported) {
                one["why"] = json!("not_read_on_this_connection");
            }
        }
    }
    said
}

/// Every planned frame. `current` is the one being captured.
pub(crate) fn frames(states: &[(FrameId, FrameState)], current: Option<FrameId>) -> Value {
    states
        .iter()
        .map(|(frame, state)| {
            let (word, attempts, detail) = match state {
                FrameState::Saved => ("saved", None, None),
                FrameState::SavedNeedsAttention(why) => {
                    ("saved_needs_attention", None, Some(why.as_str()))
                }
                // Not saved until it is committed, whatever is going on.
                FrameState::NotTaken { attempts, last } if current == Some(*frame) => {
                    ("capturing", Some(*attempts), last.as_deref())
                }
                FrameState::NotTaken { attempts, last } => {
                    ("not_taken", Some(*attempts), last.as_deref())
                }
                FrameState::NeedsAttention(why) => ("needs_attention", None, Some(why.as_str())),
                FrameState::Skipped { attempts, last } => {
                    ("skipped", Some(*attempts), last.as_deref())
                }
            };
            json!({
                "id": frame.to_string(),
                "state": word,
                "attempts": attempts,
                "detail": detail.map(for_operator),
            })
        })
        .collect()
}

/// Whether other devices can reach the core: the listen address the operator
/// set is not loopback. The core speaks plain HTTP either way.
pub(crate) fn access(listen: Option<std::net::SocketAddr>) -> Value {
    json!({
        "reachable_from_network": listen.is_some_and(|address| !address.ip().is_loopback()),
        "transport": "http",
    })
}

/// The preview of the last frame, for the interface: which frame, and that
/// the picture is gray. A color frame says so, so that the picture is not
/// taken for its colors (ADR 0031). `None` until one has been made.
pub(crate) fn preview(shown: Option<crate::preview::Shown>) -> Value {
    let Some(shown) = shown else {
        return Value::Null;
    };
    match shown.made {
        Ok(made) => json!({
            "frame": shown.frame,
            "state": "ready",
            "gray": true,
            "color_frame": made.color,
        }),
        Err(why) => json!({ "frame": shown.frame, "state": "failed", "why": why }),
    }
}

#[cfg(test)]
mod tests {
    use postvorta_model::{CoolerState, Degrees, FrameSize, GuiderState, Hours, OfDate, Shown};

    use super::*;

    #[test]
    fn the_state_says_the_core_is_on_the_network_only_for_an_address_that_is_not_loopback() {
        let said = |listen: Option<&str>| access(listen.map(|text| text.parse().unwrap()));
        let network = |on: bool| json!({"reachable_from_network": on, "transport": "http"});
        for off in [None, Some("127.0.0.1:1"), Some("[::1]:1")] {
            assert_eq!(said(off), network(false), "{off:?}");
        }
        for on in ["0.0.0.0:1", "[::]:1", "192.0.2.1:1"] {
            assert_eq!(said(Some(on)), network(true), "{on}");
        }
    }

    #[test]
    fn a_value_is_never_sent_without_its_state() {
        let word = |c: &CoolerState| word(c);
        assert_eq!(
            reading(&Reading::Unknown(Why::Stale), word),
            json!({"state": "unknown", "why": "stale"})
        );
        assert_eq!(
            reading(&Reading::Busy(Shown::last(CoolerState::On)), word),
            json!({"state": "busy", "last": "on"})
        );
        assert_eq!(
            reading(&Reading::Alert(Shown::<CoolerState>::nothing()), word),
            json!({"state": "alert", "last": null})
        );
        assert_eq!(
            reading(&Reading::reported(CoolerState::Off, IdleOrOk::Idle), word),
            json!({"state": "settled", "property": "idle", "value": "off"})
        );
    }

    #[test]
    fn the_last_report_of_a_busy_property_is_in_words() {
        let at = OfDate::new(Hours::new(1.5).unwrap(), Degrees::new(2.0).unwrap()).unwrap();
        assert_eq!(
            reading(&Reading::Busy(Shown::last(at)), |_| Value::Null),
            json!({"state": "busy", "last": "RA 01h 30m 00s, Dec +02° 00′ 00″ of date"})
        );
        assert_eq!(
            reading(&Reading::Alert(Shown::last(GuiderState::LostLock)), word),
            json!({"state": "alert", "last": "lost lock"})
        );
        let size = FrameSize {
            width: 8,
            height: 6,
        };
        assert_eq!(
            reading(&Reading::Busy(Shown::last(size)), |_| Value::Null),
            json!({"state": "busy", "last": "width 8, height 6"})
        );
    }
}
