//! The binary: where it reads and writes, what stops it, and what its logs
//! never hold.

mod common;

use std::fs;

use common::*;

#[test]
fn it_reads_the_default_file_and_logs_in_the_log_folder() {
    let home = TempHome::new();
    home.configure(&home.data_root_line());
    let output = home.run(&[]);
    assert!(output.status.success(), "{}", stderr(&output));
    let log = home.log_text();
    assert!(log.contains(" started, version "), "{log}");
    assert!(log.contains(" configuration read"), "{log}");
    assert!(home.support().join("instance.lock").is_file());
    // The data root is the operator's: nothing is put in it yet.
    assert_eq!(fs::read_dir(home.path().join("data")).unwrap().count(), 0);
}

#[test]
fn config_names_another_file() {
    let home = TempHome::new();
    home.configure("unknown_in_the_default_file = 1");
    let other = home.path().join("other.toml");
    fs::write(&other, home.data_root_line()).unwrap();
    let output = home.run(&["--config", other.to_str().unwrap()]);
    assert!(output.status.success(), "{}", stderr(&output));
}

#[test]
fn what_stops_startup_is_named() {
    let home = TempHome::new();
    // No file yet.
    let output = home.run(&[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("config.toml"),
        "{}",
        stderr(&output)
    );

    home.configure(&format!("{}colour = 1", home.data_root_line()));
    let output = home.run(&[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("`colour`: unknown key"),
        "{}",
        stderr(&output)
    );
    assert!(home.log_text().contains("`colour`: unknown key"));

    for args in [
        &["--listen", "x"][..],
        &["--config"],
        &["--config", "a", "--config", "b"],
    ] {
        let output = home.run(args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(stderr(&output).contains("usage:"), "{}", stderr(&output));
    }
}

/// Invented values of every kind a log never holds: a serial, a token, what
/// would become a FITS header value, a coordinate and a protocol message.
#[test]
fn logs_hold_no_private_value() {
    let home = TempHome::new();
    let secrets = [
        "TESTSERIAL5551",
        "TESTTOKEN5552",
        "TestCameraName5553",
        "1.2555554",
        "<setNumberVector5555",
    ];
    let [serial, token, name, coordinate, message] = secrets;
    let good = format!(
        "{}[camera]\ndevice = '{name}'\nserial = '{serial}'\n",
        home.data_root_line()
    );
    let bad = [
        format!("{good}[mount]\ndevice = 'm'\nserial = {serial}"),
        format!("{good}latitude = {coordinate}"),
        format!("{good}[site]\nlatitude = {coordinate}"),
        format!("{good}token = '{token}'"),
        format!("{good}[indi]\naddress = '{message}>'"),
        format!("{good}[meridian]\nh_max_seconds = '{message}>'"),
        format!("{good}[phd2]\nframe_width = '{serial}'"),
        format!("{good}{message}>"),
    ];
    let mut said = String::new();
    home.configure(&good);
    fs::write(home.support().join("token"), token).unwrap();
    let output = home.run(&[]);
    assert!(output.status.success(), "{}", stderr(&output));
    said += &String::from_utf8_lossy(&output.stdout);
    said += &stderr(&output);
    for text in bad {
        home.configure(&text);
        let output = home.run(&[]);
        assert_eq!(output.status.code(), Some(1), "{text}");
        said += &String::from_utf8_lossy(&output.stdout);
        said += &stderr(&output);
    }
    let log = home.log_text();
    assert_eq!(log.matches(" started, version ").count(), 9, "{log}");
    for secret in secrets {
        assert!(!log.contains(secret), "{secret} in the log:\n{log}");
        assert!(!said.contains(secret), "{secret} was printed:\n{said}");
    }
}
