//! A camera that is not idle blocks a new exposure.

use postvorta_model::{CameraReport, IdleOrOk, Reading, Shown, Why};

fn camera(exposure_seconds: Reading<f64>) -> CameraReport {
    CameraReport {
        connection: Reading::Unknown(Why::NeverReported),
        serial: Reading::Unknown(Why::NeverReported),
        size: Reading::Unknown(Why::NeverReported),
        pixel_size: Reading::Unknown(Why::NeverReported),
        bayer: Reading::Unknown(Why::NeverReported),
        gain: Reading::Unknown(Why::NeverReported),
        offset: Reading::Unknown(Why::NeverReported),
        gain_range: None,
        exposure_range: None,
        offset_range: None,
        temperature_celsius: Reading::Unknown(Why::NeverReported),
        cooler: Reading::Unknown(Why::NeverReported),
        exposure_seconds,
        unattributed: Vec::new(),
    }
}

#[test]
fn an_idle_camera_may_expose() {
    for state in [IdleOrOk::Idle, IdleOrOk::Ok] {
        let report = camera(Reading::reported(0.0, state));
        assert!(report.ready_to_expose().is_ok());
    }
}

#[test]
fn a_busy_camera_blocks_a_new_exposure() {
    let blocked = camera(Reading::Busy(Shown::last(42.0)))
        .ready_to_expose()
        .unwrap_err();
    assert_eq!(
        blocked.to_string(),
        "the camera reports busy; last exposure value: 42"
    );
}

#[test]
fn an_alert_or_unknown_camera_blocks_too() {
    for (reading, told) in [
        (
            Reading::Alert(Shown::nothing()),
            "the camera reports alert; last exposure value: nothing reported",
        ),
        (
            Reading::Unknown(Why::ConnectionLost),
            "the camera's exposure state is unknown: the connection was lost",
        ),
    ] {
        let blocked = camera(reading).ready_to_expose().unwrap_err();
        assert_eq!(blocked.to_string(), told);
    }
}
