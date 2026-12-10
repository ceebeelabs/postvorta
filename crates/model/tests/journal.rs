//! The step kinds of docs/06-session-journal.md, "Form".

use postvorta_model::{CoolerSetting, Degrees, DeviceRole, ExposureRequest, FrameId};
use postvorta_model::{FrameType, Hours, ImagingRole, OfDate, SessionId, Settle, Step, UtcSecond};

#[test]
fn every_step_has_the_journal_kind() {
    let session = SessionId::new(UtcSecond::new(2026, 1, 2, 3, 4, 5).unwrap(), [0; 3]);
    let target = OfDate::new(Hours::new(1.0).unwrap(), Degrees::new(2.0).unwrap()).unwrap();
    let settle = Settle {
        pixels: 1.5,
        time_seconds: 10.0,
        timeout_seconds: 60.0,
    };
    let steps = [
        (Step::Connect(DeviceRole::Mount), "connect"),
        (Step::Disconnect(ImagingRole::Camera), "disconnect"),
        (Step::Cooler(CoolerSetting::Off), "cooler"),
        (Step::Filter { slot: 1 }, "filter"),
        (
            Step::Exposure {
                frame: FrameId::new(session, 1),
                attempt: 1,
                request: ExposureRequest {
                    frame_type: FrameType::Light,
                    seconds: 60.0,
                    gain: 100,
                    offset: 10,
                },
                pier_side: None,
            },
            "exposure",
        ),
        (Step::Goto { target }, "goto"),
        (Step::Flip { target }, "flip"),
        (Step::TrackingOn, "tracking_on"),
        (Step::TrackingOff, "tracking_off"),
        (
            Step::Guide {
                settle,
                recalibrate: false,
            },
            "guide",
        ),
        (
            Step::Dither {
                amount_pixels: 3.0,
                settle,
            },
            "dither",
        ),
        (Step::GuideStop, "guide_stop"),
        (Step::Stop, "stop"),
    ];
    for (step, kind) in steps {
        assert_eq!(step.kind().as_str(), kind);
    }
}
