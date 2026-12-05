//! Folder names (docs/05-fits.md, section 6; ADR 0021).

mod common;

use common::delivery::expected;
use postvorta_fits::{Expected, Kind, Text};
use postvorta_store::folders::{NameError, check_names, destination};

fn light(target: &str, filter: Option<&str>) -> Result<Vec<String>, NameError> {
    destination(&Expected {
        kind: Kind::Light {
            filter: filter.map(|name| Text::new(name).unwrap()),
            object: Text::new(target).unwrap(),
        },
        ..expected(1)
    })
}

#[test]
fn other_characters_become_hyphens() {
    assert_eq!(
        light("M 31/_a.b", Some("H-alpha (3nm)")).unwrap(),
        ["M-31-_a.b", "H-alpha--3nm-", "lights"]
    );
    assert_eq!(light("..x.", None).unwrap(), ["--x.", "nofilter", "lights"]);
    assert_eq!(light("..", Some(".")).unwrap(), ["--", "-", "lights"]);
    assert_eq!(light("", None), Err(NameError::Empty));
    assert_eq!(light("M31", Some("")), Err(NameError::Empty));
}

#[test]
fn calibration_folders_name_their_settings() {
    let of = |kind, seconds, set| {
        destination(&Expected {
            kind,
            exposure_seconds: seconds,
            set_temperature_celsius: set,
            ..expected(1)
        })
    };
    assert_eq!(
        of(Kind::Dark, 0.5, None).unwrap(),
        ["dark_0.5s_g139_o21_tnone", "darks"]
    );
    assert_eq!(
        of(Kind::Bias, 0.001, Some(-0.0)).unwrap(),
        ["bias_g139_o21_t0", "biases"]
    );
    assert_eq!(of(Kind::Dark, f64::NAN, None), Err(NameError::Number));
}

#[test]
fn reserved_target_names_are_refused() {
    for name in [
        "quarantine",
        "Quarantine",
        "UNCLAIMED",
        "journal.jsonl",
        "Journal torn",
        "journal.torn-1",
    ] {
        let refused = name != "Journal torn";
        assert_eq!(
            check_names(&[name], &[]) == Err(NameError::Reserved(name.into())),
            refused,
            "{name}"
        );
        assert_eq!(light(name, None).is_err(), refused, "{name}");
    }
    // Only a target takes a folder of the session directory.
    check_names(&["journal", "quarantine 2"], &["quarantine"]).unwrap();
}

#[test]
fn names_that_share_a_folder_are_refused() {
    let collision = |a: &str, b: &str| Err(NameError::Collision(a.into(), b.into()));
    assert_eq!(
        check_names(&["M 31", "M-31"], &[]),
        collision("M 31", "M-31")
    );
    assert_eq!(check_names(&["m31", "M31"], &[]), collision("m31", "M31"));
    assert_eq!(check_names(&[], &["L/1", "L 1"]), collision("L/1", "L 1"));
    // One name used twice is one folder, and targets and filters are apart.
    check_names(&["M31", "M31", "L"], &["L", "R"]).unwrap();
}
