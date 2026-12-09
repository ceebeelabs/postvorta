//! The binary: where it reads and writes, what stops it, and what its logs
//! never hold.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;

use common::*;

#[test]
fn it_reads_the_default_file_and_logs_in_the_log_folder() {
    let home = TempHome::new();
    home.configure(&home.serving_lines());
    home.serve(&[]).stop();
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
    fs::write(&other, home.serving_lines()).unwrap();
    home.serve(&["--config", other.to_str().unwrap()]);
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
    // The log does not repeat a name it does not know.
    let log = home.log_text();
    assert!(
        log.contains(" stopped: configuration: unknown key\n"),
        "{log}"
    );
    assert!(!log.contains("colour"), "{log}");

    for args in [
        &["--listen", "x"][..],
        &["--listen", "8080"],
        &["--listen"],
        &["--listen", "127.0.0.1:1", "--listen", "127.0.0.1:2"],
        &["--listen", "localhost:8080"],
        &["--config"],
        &["--config", "a", "--config", "b"],
        &["--rotate"],
        &["token", "--rotat"],
        &["token", "--rotate", "x"],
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
        home.serving_lines()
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
    // A token file that cannot be used stops it; one that can does not.
    let file = home.support().join("token");
    fs::write(&file, token).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    let output = home.run(&[]);
    assert_eq!(output.status.code(), Some(1));
    said += &String::from_utf8_lossy(&output.stdout);
    said += &stderr(&output);
    let usable = "5552".repeat(8);
    fs::write(&file, &usable).unwrap();
    said += &home.serve(&[]).stop();
    assert!(!said.contains(&usable), "{said}");
    for text in bad {
        home.configure(&text);
        let output = home.run(&[]);
        assert_eq!(output.status.code(), Some(1), "{text}");
        said += &String::from_utf8_lossy(&output.stdout);
        said += &stderr(&output);
    }
    let log = home.log_text();
    assert_eq!(log.matches(" started, version ").count(), 10, "{log}");
    assert!(!log.contains(&usable), "{log}");
    for secret in secrets {
        assert!(!log.contains(secret), "{secret} in the log:\n{log}");
        assert!(!said.contains(secret), "{secret} was printed:\n{said}");
    }
}

/// An unknown key's name is the operator's text, and could be a private value
/// in the wrong place. The terminal names it; the log never does.
#[test]
fn private_text_used_as_an_unknown_key_is_not_logged() {
    let home = TempHome::new();
    let root = home.data_root_line();
    let private = "TESTSERIAL5551";
    for (text, said, logged) in [
        (
            format!("{root}{private} = 1"),
            format!("`{private}`: unknown key"),
            "unknown key",
        ),
        (
            format!("{root}[{private}]"),
            format!("`{private}`: unknown key"),
            "unknown key",
        ),
        (
            format!("{root}[camera]\ndevice = 'c'\n{private} = 1"),
            format!("`camera.{private}`: unknown key"),
            "unknown key in `camera`",
        ),
    ] {
        let _ = fs::remove_dir_all(home.logs());
        home.configure(&text);
        let output = home.run(&[]);
        assert_eq!(output.status.code(), Some(1), "{text}");
        assert!(stderr(&output).contains(&said), "{}", stderr(&output));
        let log = home.log_text();
        let end = format!(" stopped: configuration: {logged}\n");
        assert!(log.ends_with(&end), "{text}: {log}");
        assert!(!log.contains(private), "{text}: {log}");
    }
}
