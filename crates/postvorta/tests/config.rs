//! What the configuration takes and what it refuses (ADR 0036;
//! docs/07-architecture.md, section 10).

mod common;

use std::path::Path;
use std::time::Duration;

use common::TempHome;
use postvorta::config::{Config, ConfigError};

fn parse(home: &TempHome, rest: &str) -> Result<Config, ConfigError> {
    Config::parse(&format!("{}{rest}", home.data_root_line()))
}

/// The message of the refusal of `rest`.
fn refusal(rest: &str) -> String {
    let home = TempHome::new();
    parse(&home, rest).expect_err(rest).to_string()
}

#[test]
fn the_smallest_configuration_gets_the_documented_defaults_and_no_others() {
    let home = TempHome::new();
    let config = parse(&home, "").unwrap();
    assert_eq!(config.data_root, home.path().join("data"));
    assert_eq!(config.indi_address, "127.0.0.1:7624".parse().unwrap());
    assert_eq!(config.phd2.address, "127.0.0.1:4400".parse().unwrap());
    let settle = config.phd2.settle;
    assert_eq!(
        (settle.pixels, settle.time_seconds, settle.timeout_seconds),
        (1.5, 10.0, 60.0)
    );
    assert_eq!(config.phd2.dither_pixels, 3.0);
    assert_eq!(config.phd2.star_loss, Duration::from_secs(20));
    assert_eq!(config.meridian.exposure_margin, None);
    assert_eq!(
        config.solver.path.to_str(),
        Some("/usr/local/bin/astap_cli")
    );
    assert_eq!(
        config.solver.database_dir.to_str(),
        Some("/usr/local/opt/astap/")
    );
    assert_eq!(config.meridian.h_min, Duration::from_secs(300));

    assert_eq!(config.meridian.h_max, None);
    assert_eq!(config.meridian.h_end, None);
    assert_eq!(config.meridian.cutoff_lead, None);
    assert_eq!(config.listen, None);
    assert!(config.host_names.is_empty());
    assert_eq!(config.camera, None);
    assert_eq!(config.filter_wheel, None);
    assert_eq!(config.mount, None);
    assert_eq!(config.phd2.profile, None);
    assert_eq!(config.phd2.frame_size, None);
    assert_eq!(config.solver.database, None);
    assert_eq!(config.solver.field_height_degrees, None);
    assert_eq!(config.solver.focal_length_mm, None);
    assert_eq!(config.keep_awake, Path::new("/usr/bin/caffeinate"));
}

#[test]
fn the_example_file_is_read_and_sets_no_limit_and_no_lead() {
    let home = TempHome::new();
    let example = include_str!("../../../docs/config.example.toml");
    let data = home.path().join("data");
    let text = example.replace("/Volumes/Astro/Postvorta", data.to_str().unwrap());
    let config = Config::parse(&text).unwrap();
    assert_eq!(config.meridian.h_max, None);
    assert_eq!(config.meridian.h_end, None);
    assert_eq!(config.meridian.cutoff_lead, None);

    // With every commented key switched on, it is read too.
    let all: String = text
        .lines()
        .map(|line| {
            line.strip_prefix('#')
                .filter(|l| !l.starts_with(' '))
                .unwrap_or(line)
        })
        .map(|line| format!("{line}\n"))
        .collect();
    let config = Config::parse(&all).unwrap();
    assert!(config.meridian.h_max.is_some());
    assert!(config.meridian.h_end.is_some());
    assert!(config.meridian.cutoff_lead.is_some());
    assert!(config.mount_setup().unwrap().is_some());
    assert!(config.camera.unwrap().serial.is_some());
}

#[test]
fn every_value_that_is_written_is_read() {
    let home = TempHome::new();
    let config = parse(
        &home,
        r#"
listen = "0.0.0.0:9000"
host_names = ["Mac.local", "192.0.2.7", "[2001:0DB8:0:0:0:0:0:7]"]
[camera]
device = "Test Camera"
serial = "TEST-SERIAL-1"
[filter_wheel]
device = "Test Wheel"
[mount]
device = "Test Mount"
[indi]
address = "127.0.0.1:1"
[phd2]
address = "[::1]:2"
profile = "Test profile"
frame_width = 1280
frame_height = 960
settle_pixels = 2
settle_time_seconds = 0
settle_timeout_seconds = 90
dither_pixels = 4.5
star_loss_seconds = 12
[solver]
path = "/opt/test/astap_cli"
database_dir = "/opt/test/db"
database = "d50"
field_height_degrees = 1.3
focal_length_mm = 500
[meridian]
h_min_seconds = 0
h_max_seconds = 1800
h_end_seconds = 5400
cutoff_lead_seconds = 90.5
exposure_margin_seconds = 15
"#,
    )
    .unwrap();
    assert_eq!(config.listen, Some("0.0.0.0:9000".parse().unwrap()));
    assert_eq!(
        config.host_names,
        ["mac.local", "192.0.2.7", "[2001:db8::7]"]
    );
    let camera = config.camera.as_ref().unwrap();
    assert_eq!(camera.device, "Test Camera");
    assert_eq!(camera.serial.as_ref().unwrap().expose(), "TEST-SERIAL-1");
    assert_eq!(config.filter_wheel.as_ref().unwrap().serial, None);
    assert_eq!(config.mount.as_ref().unwrap().device, "Test Mount");
    assert_eq!(config.indi_address.port(), 1);
    assert_eq!(config.phd2.address, "[::1]:2".parse().unwrap());
    assert_eq!(config.phd2.profile.as_deref(), Some("Test profile"));
    let size = config.phd2.frame_size.unwrap();
    assert_eq!((size.width, size.height), (1280, 960));
    assert_eq!(config.phd2.settle.pixels, 2.0);
    assert_eq!(config.phd2.settle.time_seconds, 0.0);
    assert_eq!(config.phd2.settle.timeout_seconds, 90.0);
    assert_eq!(config.phd2.dither_pixels, 4.5);
    assert_eq!(config.phd2.star_loss, Duration::from_secs(12));
    assert_eq!(config.exposure_margin().unwrap(), Duration::from_secs(15));
    assert_eq!(config.solver.database.as_deref(), Some("d50"));
    assert_eq!(config.solver.field_height_degrees, Some(1.3));
    assert_eq!(config.solver.focal_length_mm, Some(500.0));
    assert_eq!(config.meridian.h_min, Duration::ZERO);
    assert_eq!(config.meridian.h_max, Some(Duration::from_secs(1800)));
    assert_eq!(config.meridian.h_end, Some(Duration::from_secs(5400)));
    assert_eq!(
        config.meridian.cutoff_lead,
        Some(Duration::from_millis(90_500))
    );
}

#[test]
fn the_exposure_margin_has_no_default_and_is_asked_for_by_name() {
    let home = TempHome::new();
    let config = parse(&home, "").unwrap();
    let error = config.exposure_margin().unwrap_err().to_string();
    assert!(
        error.contains("meridian.exposure_margin_seconds"),
        "{error}"
    );
    assert!(error.contains("no default"), "{error}");
}

#[test]
fn minus_zero_is_zero() {
    let home = TempHome::new();
    let config = parse(&home, "[meridian]\nh_min_seconds = -0.0").unwrap();
    assert_eq!(config.meridian.h_min, Duration::ZERO);
}

#[test]
fn an_unknown_key_is_refused_by_name() {
    for (rest, name) in [
        ("data_rot = 'x'", "data_rot"),
        ("[camera]\ndevice = 'c'\nserail = 'x'", "camera.serail"),
        ("[guide_camera]\ndevice = 'g'", "guide_camera"),
        ("[meridian]\nh_max = 1", "meridian.h_max"),
        ("\"two\\nlines\" = 1", "two\\nlines"),
    ] {
        assert_eq!(refusal(rest), format!("`{name}`: unknown key"), "{rest}");
    }
}

#[test]
fn there_is_no_key_for_site_coordinates() {
    for key in ["latitude", "longitude", "elevation", "site_latitude"] {
        assert_eq!(
            refusal(&format!("{key} = 1.25")),
            format!("`{key}`: unknown key")
        );
    }
    assert_eq!(refusal("[site]\nlatitude = 1.25"), "`site`: unknown key");
}

#[test]
fn the_data_root_has_no_default() {
    let refused = |text: &str| Config::parse(text).expect_err(text).to_string();
    assert_eq!(refused(""), "`data_root`: is required and has no default");
    assert_eq!(refused("data_root = ''"), "`data_root`: must not be empty");
    assert_eq!(
        refused("data_root = 'relative/folder'"),
        "`data_root`: must be an absolute path"
    );
    let home = TempHome::new();
    let missing = home.path().join("missing");
    assert_eq!(
        refused(&format!("data_root = '{}'", missing.display())),
        "`data_root`: must be a folder that exists"
    );
    // It is not made on the way.
    assert!(!missing.exists());
    std::fs::write(home.path().join("file"), "").unwrap();
    assert_eq!(
        refused(&format!(
            "data_root = '{}'",
            home.path().join("file").display()
        )),
        "`data_root`: must be a folder that exists"
    );
}

#[test]
fn an_unreadable_value_is_refused_by_name() {
    for (rest, name) in [
        // Names: never empty.
        ("[camera]\ndevice = ''", "camera.device"),
        ("[camera]\ndevice = '  '", "camera.device"),
        ("[filter_wheel]\ndevice = ''", "filter_wheel.device"),
        ("[mount]\ndevice = ''", "mount.device"),
        ("[camera]\ndevice = 'c'\nserial = ''", "camera.serial"),
        ("[phd2]\nprofile = ''", "phd2.profile"),
        ("[solver]\ndatabase = ''", "solver.database"),
        // A role without a device.
        ("[camera]\nserial = 's'", "camera.device"),
        ("[mount]", "mount.device"),
        ("[keep_awake]\npath = 'caffeinate'", "keep_awake.path"),
        // Wrong types.
        ("camera = 'c'", "camera"),
        ("[[camera]]\ndevice = 'c'", "camera"),
        ("[camera]\ndevice = 1", "camera.device"),
        ("[meridian]\nh_max_seconds = '60'", "meridian.h_max_seconds"),
        // Addresses.
        ("listen = '127.0.0.1'", "listen"),
        // Host names: a name, not a URL, a port or a path.
        ("host_names = 'mac.local'", "host_names"),
        ("host_names = [1]", "host_names"),
        ("host_names = ['http://mac.local']", "host_names"),
        ("host_names = ['mac.local:8080']", "host_names"),
        ("host_names = ['mac.local/x']", "host_names"),
        ("host_names = ['']", "host_names"),
        ("host_names = [' mac.local']", "host_names"),
        ("host_names = ['mac..local']", "host_names"),
        ("host_names = ['-mac.local']", "host_names"),
        ("host_names = ['[mac]']", "host_names"),
        ("[indi]\naddress = 'localhost:7624'", "indi.address"),
        ("[indi]\naddress = '127.0.0.1:0'", "indi.address"),
        ("[phd2]\naddress = '192.0.2.1:4400'", "phd2.address"),
        // Numbers out of range.
        ("[meridian]\nh_min_seconds = -1", "meridian.h_min_seconds"),
        (
            "[meridian]\nh_max_seconds = 43200",
            "meridian.h_max_seconds",
        ),
        ("[meridian]\nh_max_seconds = nan", "meridian.h_max_seconds"),
        (
            "[meridian]\nh_end_seconds = 43200",
            "meridian.h_end_seconds",
        ),
        ("[meridian]\nh_end_seconds = -1", "meridian.h_end_seconds"),
        (
            "[meridian]\ncutoff_lead_seconds = 0",
            "meridian.cutoff_lead_seconds",
        ),
        (
            "[meridian]\ncutoff_lead_seconds = inf",
            "meridian.cutoff_lead_seconds",
        ),
        ("[phd2]\nsettle_pixels = 0", "phd2.settle_pixels"),
        (
            "[phd2]\nsettle_time_seconds = -1",
            "phd2.settle_time_seconds",
        ),
        (
            "[phd2]\nsettle_timeout_seconds = 0",
            "phd2.settle_timeout_seconds",
        ),
        ("[phd2]\ndither_pixels = 0", "phd2.dither_pixels"),
        (
            "[phd2]\nframe_width = 0\nframe_height = 1",
            "phd2.frame_width",
        ),
        ("[phd2]\nframe_width = 1", "phd2.frame_height"),
        ("[phd2]\nframe_height = 1", "phd2.frame_width"),
        ("[solver]\npath = 'astap_cli'", "solver.path"),
        ("[solver]\ndatabase_dir = ''", "solver.database_dir"),
        (
            "[solver]\nfield_height_degrees = 180",
            "solver.field_height_degrees",
        ),
        ("[solver]\nfocal_length_mm = 0", "solver.focal_length_mm"),
    ] {
        let message = refusal(rest);
        assert!(
            message.starts_with(&format!("`{name}`: ")),
            "{rest}: {message}"
        );
    }
}

#[test]
fn a_file_that_is_not_toml_is_refused_by_line_and_known_key() {
    // The data root line is line 1.
    assert_eq!(
        refusal("[meridian]\nh_max_seconds = soon"),
        "line 3, `meridian.h_max_seconds`: cannot be read as TOML"
    );
    assert_eq!(
        refusal("[camera]\ndevice = 'c'\ndevice = 'd'"),
        "line 4, `camera.device`: cannot be read as TOML"
    );
    // Dotted and quoted spellings of a known key name it too.
    for (rest, name) in [
        ("camera.device = soon", "camera.device"),
        ("camera . \"device\" = soon", "camera.device"),
        ("'listen' = soon", "listen"),
        (
            "[\"meridian\"]\n'h_max_seconds' = soon",
            "meridian.h_max_seconds",
        ),
    ] {
        let line = 1 + rest.lines().count();
        assert_eq!(
            refusal(rest),
            format!("line {line}, `{name}`: cannot be read as TOML"),
            "{rest}"
        );
    }
    // One quoted key with a dot in it is not the dotted key.
    assert_eq!(
        refusal("\"camera.device\" = soon"),
        "line 2: cannot be read as TOML"
    );
    // What is not a known key is not repeated: it may be a value.
    assert_eq!(
        refusal("TEST-SERIAL-1 = = 2"),
        "line 2: cannot be read as TOML"
    );
}

/// ADR 0089: whatever its value, the key is refused, not read and ignored.
#[test]
fn a_mount_serial_is_refused_by_name_and_a_mount_without_one_loads() {
    let home = TempHome::new();
    let config = parse(&home, "[mount]\ndevice = 'm'").unwrap();
    assert_eq!(config.mount.unwrap().device, "m");

    for rest in [
        "[mount]\ndevice = 'm'\nserial = 'TEST-SERIAL-1'",
        "[mount]\ndevice = 'm'\nserial = ''",
        "[mount]\ndevice = 'm'\nserial = 1",
        "[mount]\nserial = 'TEST-SERIAL-1'",
        "mount.device = 'm'\nmount.serial = 'TEST-SERIAL-1'",
    ] {
        assert_eq!(
            refusal(rest),
            "`mount.serial`: cannot be set: the mount is identified by its device name only",
            "{rest}"
        );
    }
}

#[test]
fn a_refusal_never_repeats_a_value() {
    for rest in [
        "[camera]\ndevice = 'c'\nserial = 91827364",
        "[camera]\ndevice = 'c'\nserial = '91827364",
        "[camera]\ndevice = 'c'\nserial = 91827364x",
        "[camera]\ndevice = '''\n91827364 = ''' = 1",
        "listen = '91827364'",
        "latitude = 9.1827364",
    ] {
        let message = refusal(rest);
        assert!(!message.contains("9182"), "{rest}: {message}");
        assert!(!message.contains("9.18"), "{rest}: {message}");
    }
}

const STEP_KEYS: [&str; 8] = [
    "camera_connect_seconds",
    "camera_command_seconds",
    "cooler_command_seconds",
    "cooling_wait_seconds",
    "exposure_start_seconds",
    "exposure_download_seconds",
    "wheel_connect_seconds",
    "filter_change_seconds",
];

/// A `[deadlines]` table with every key but `left_out`.
fn deadlines_without(left_out: &str) -> String {
    let mut text = String::from("[deadlines]\n");
    for (at, key) in STEP_KEYS.iter().enumerate() {
        if *key != left_out {
            text += &format!("{key} = {}\n", at + 1);
        }
    }
    text
}

const WHEEL: &str = "[filter_wheel]\ndevice = 'Example Wheel'\n";
const NO_WHEEL: &str = "[filter_wheel]\nnone = true\n";

#[test]
fn a_file_with_no_deadlines_reads_and_the_first_one_needed_is_named_when_a_sequence_starts() {
    let home = TempHome::new();
    let config = parse(&home, WHEEL).unwrap();
    let error = config.step_deadlines().unwrap_err().to_string();
    assert!(
        error.contains("deadlines.camera_connect_seconds"),
        "{error}"
    );
    assert!(error.contains("no default"), "{error}");
}

#[test]
fn every_deadline_is_read_from_its_key_and_a_missing_one_is_named() {
    let home = TempHome::new();
    let all = parse(&home, &format!("{WHEEL}{}", deadlines_without("")))
        .unwrap()
        .step_deadlines()
        .unwrap();
    let seconds = |n| Duration::from_secs(n);
    assert_eq!(
        (
            all.camera_connect,
            all.camera_command,
            all.cooler_command,
            all.cooling_wait,
            all.exposure_start,
            all.exposure_download
        ),
        (
            seconds(1),
            seconds(2),
            seconds(3),
            seconds(4),
            seconds(5),
            seconds(6)
        )
    );
    let wheel = all.wheel.unwrap();
    assert_eq!(
        (wheel.connect, wheel.filter_change),
        (seconds(7), seconds(8))
    );
    for key in STEP_KEYS {
        let text = format!("{WHEEL}{}", deadlines_without(key));
        let error = parse(&home, &text).unwrap().step_deadlines().unwrap_err();
        assert!(
            error.to_string().contains(&format!("deadlines.{key}")),
            "{error}"
        );
    }
}

#[test]
fn the_key_that_bounded_the_start_and_the_download_together_is_refused_by_name() {
    let message = refusal("[deadlines]\nexposure_overrun_seconds = 60");
    assert!(
        message.contains("deadlines.exposure_overrun_seconds"),
        "{message}"
    );
}

#[test]
fn a_rig_with_no_wheel_needs_no_wheel_deadline_but_the_others() {
    let home = TempHome::new();
    for key in ["wheel_connect_seconds", "filter_change_seconds"] {
        let text = format!("{NO_WHEEL}{}", deadlines_without(key));
        let config = parse(&home, &text).unwrap();
        assert!(config.no_filter_wheel && config.filter_wheel.is_none());
        assert!(config.step_deadlines().unwrap().wheel.is_none());
    }
    let text = format!("{NO_WHEEL}{}", deadlines_without("cooling_wait_seconds"));
    let error = parse(&home, &text).unwrap().step_deadlines().unwrap_err();
    assert!(error.to_string().contains("deadlines.cooling_wait_seconds"));
}

#[test]
fn no_wheel_named_is_not_the_same_as_none() {
    let home = TempHome::new();
    let config = parse(&home, &deadlines_without("")).unwrap();
    assert!(!config.no_filter_wheel && config.filter_wheel.is_none());
    let error = config.step_deadlines().unwrap_err().to_string();
    assert!(
        error.contains("filter_wheel.device") && error.contains("none = true"),
        "{error}"
    );
}

#[test]
fn none_is_refused_beside_a_device_or_a_serial_and_must_be_a_boolean() {
    for (rest, key) in [
        (
            "[filter_wheel]\nnone = true\ndevice = 'W'",
            "filter_wheel.none",
        ),
        (
            "[filter_wheel]\nnone = true\nserial = 'W'",
            "filter_wheel.none",
        ),
        ("[filter_wheel]\nnone = 'yes'", "filter_wheel.none"),
    ] {
        let error = refusal(rest);
        assert!(error.contains(key), "{rest}: {error}");
        assert!(!error.contains("'W'") && !error.contains("yes"), "{error}");
    }
    // `none = false` leaves a device required, as before.
    assert!(refusal("[filter_wheel]\nnone = false").contains("filter_wheel.device"));
    let home = TempHome::new();
    let config = parse(&home, "[filter_wheel]\nnone = false\ndevice = 'W'").unwrap();
    assert!(!config.no_filter_wheel && config.filter_wheel.is_some());
}

#[test]
fn a_deadline_must_be_a_time_above_zero() {
    for value in ["0", "-1", "'ten'", "1e300", "nan"] {
        let error = refusal(&format!("[deadlines]\ncooling_wait_seconds = {value}"));
        assert!(
            error.contains("deadlines.cooling_wait_seconds"),
            "{value}: {error}"
        );
    }
    assert!(refusal("[deadlines]\nfilter_wait = 3").contains("unknown key"));
    // ADR 0040: the wait for the temperature is at most 15 minutes.
    let home = TempHome::new();
    assert!(parse(&home, "[deadlines]\ncooling_wait_seconds = 900").is_ok());
    assert!(refusal("[deadlines]\ncooling_wait_seconds = 901").contains("15 minutes"));
}

/// Every key a session with a mount needs, as a table and its lines.
const MOUNT_KEYS: &[(&str, &[&str])] = &[
    (
        "mount",
        &[
            "device = 'Test Mount'",
            "connect_seconds = 1",
            "goto_seconds = 2",
            "slew_seconds = 3",
            "tracking_seconds = 4",
            "abort_seconds = 5",
            "settle_seconds = 6",
            "status_timeout_seconds = 7",
            "position_jump_degrees = 0.5",
            "arrival_degrees = 0.05",
            "meridian_margin_hours = 0.1",
        ],
    ),
    (
        "phd2",
        &[
            "profile = 'Guide'",
            "frame_width = 1280",
            "frame_height = 960",
            "camera = 'Test Guide Camera'",
            "mount = 'Test Guide Mount'",
            "read_seconds = 1",
            "connect_seconds = 2",
            "stop_seconds = 3",
            "poll_seconds = 4",
            "settle_margin_seconds = 5",
            "calibration_seconds = 6",
        ],
    ),
    (
        "centering",
        &[
            "tolerance_degrees = 0.05",
            "max_attempts = 3",
            "exposure_seconds = 5",
            "gain = 100",
            "offset = 10",
        ],
    ),
    (
        "meridian",
        &[
            "h_max_seconds = 900",
            "h_end_seconds = 3600",
            "cutoff_lead_seconds = 60",
            "exposure_margin_seconds = 10",
        ],
    ),
];

fn mount_keys_without(left_out: (&str, &str)) -> String {
    let mut text = String::new();
    for (table, lines) in MOUNT_KEYS {
        text.push_str(&format!("[{table}]\n"));
        for line in *lines {
            let key = line.split(' ').next().unwrap();
            // The frame's two sizes are set together or not at all.
            let both = left_out.1 == "frame_width" && key == "frame_height";
            if *table != left_out.0 || (key != left_out.1 && !both) {
                text.push_str(line);
                text.push('\n');
            }
        }
    }
    text
}

#[test]
fn every_key_of_a_mount_is_required_and_named_when_missing() {
    let home = TempHome::new();
    let whole = parse(&home, &mount_keys_without(("", ""))).unwrap();
    let setup = whole.mount_setup().unwrap().unwrap();
    assert_eq!(setup.device, "Test Mount");
    assert_eq!(setup.deadlines.slew, Duration::from_secs(3));
    assert_eq!(setup.settle, Duration::from_secs(6));
    assert_eq!(setup.expected.camera, "Test Guide Camera");
    assert_eq!(setup.expected.mount, "Test Guide Mount");
    assert_eq!(setup.guider.calibration, Duration::from_secs(6));
    assert_eq!(setup.centering.max_attempts, 3);
    assert_eq!(setup.centering.exposure.gain, 100);

    for (table, lines) in MOUNT_KEYS {
        for line in *lines {
            let key = line.split(' ').next().unwrap();
            // Without its device the table is refused at startup, and the
            // frame's height has the width's refusal.
            if key == "device" || key == "frame_height" {
                continue;
            }
            let config = parse(&home, &mount_keys_without((table, key))).unwrap();
            let error = config.mount_setup().unwrap_err().to_string();
            assert_eq!(
                error,
                format!("`{table}.{key}`: is required and has no default")
            );
        }
    }
}

#[test]
fn without_a_mount_none_of_its_keys_is_asked_for() {
    let home = TempHome::new();
    assert!(parse(&home, "").unwrap().mount_setup().unwrap().is_none());
}

#[test]
fn a_figure_of_the_mount_that_cannot_be_used_is_refused_by_name() {
    for (rest, name) in [
        (
            "[mount]\ndevice = 'm'\nslew_seconds = 0",
            "mount.slew_seconds",
        ),
        (
            "[mount]\ndevice = 'm'\narrival_degrees = 181",
            "mount.arrival_degrees",
        ),
        (
            "[mount]\ndevice = 'm'\nmeridian_margin_hours = 12",
            "mount.meridian_margin_hours",
        ),
        ("[centering]\nmax_attempts = 0", "centering.max_attempts"),
        ("[centering]\ngain = 1.5", "centering.gain"),
        ("[phd2]\ncamera = ''", "phd2.camera"),
    ] {
        assert!(refusal(rest).starts_with(&format!("`{name}`: ")), "{rest}");
    }
}
