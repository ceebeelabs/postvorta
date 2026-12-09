//! The server (ADR 0032; docs/07-architecture.md, section 6): the token and
//! its file, the login, and what is refused. The binary listens on a loopback
//! port chosen at start.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;

use common::*;

/// No endpoint has this path: a request that passes the checks finds
/// nothing there, 404.
const PROBE: &str = "GET /api/probe HTTP/1.1";
const LOGIN: &str = "POST /api/login HTTP/1.1";
const HOST: &str = "Host: localhost";

fn home() -> TempHome {
    let home = TempHome::new();
    home.configure(&home.serving_lines());
    home
}

/// What `postvorta token` prints, with `more` arguments.
fn token(home: &TempHome, more: &[&str]) -> String {
    let output = home.run(&[&["token"], more].concat());
    assert!(output.status.success(), "{}", stderr(&output));
    let printed = String::from_utf8(output.stdout).unwrap();
    let token = printed.strip_suffix('\n').unwrap().to_string();
    assert_eq!(token.len(), 32, "128 bits as hex");
    assert!(token.bytes().all(|b| b"0123456789abcdef".contains(&b)));
    token
}

fn bearer(token: &str) -> String {
    format!("Authorization: Bearer {token}")
}

/// A JSON string.
fn login_body(token: &str) -> String {
    format!("\"{token}\"")
}

fn mode(home: &TempHome) -> u32 {
    let file = home.support().join("token");
    fs::metadata(file).unwrap().permissions().mode() & 0o777
}

#[test]
fn the_token_is_kept_in_a_file_of_the_users_alone_and_rotated_on_request() {
    let home = TempHome::new();
    // No configuration is needed.
    let first = token(&home, &[]);
    assert_eq!(mode(&home), 0o600);
    assert_eq!(token(&home, &[]), first);
    let second = token(&home, &["--rotate"]);
    assert_ne!(second, first);
    assert_eq!(token(&home, &[]), second);
    assert_eq!(mode(&home), 0o600);
    // Nothing else is left beside it.
    let names: Vec<_> = fs::read_dir(home.support())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, ["token"]);
}

#[test]
fn a_token_file_that_cannot_be_trusted_is_refused_until_rotated() {
    let home = home();
    let good = token(&home, &[]);
    let file = home.support().join("token");
    for (text, mode) in [
        (good.clone(), 0o644),
        (good.clone(), 0o620),
        (String::new(), 0o600),
        (good[..31].to_string(), 0o600),
        ("x".repeat(32), 0o600),
    ] {
        fs::write(&file, &text).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
        for args in [&["token"][..], &[]] {
            let output = home.run(args);
            assert_eq!(output.status.code(), Some(1), "{text} {mode:o}");
            assert!(
                stderr(&output).contains("postvorta token --rotate"),
                "{}",
                stderr(&output)
            );
            assert!(output.stdout.is_empty());
        }
        // It is left as it was.
        assert_eq!(fs::read_to_string(&file).unwrap(), text);
    }
    let new = token(&home, &["--rotate"]);
    assert_ne!(new, good);
    assert_eq!(self::mode(&home), 0o600);
    home.serve(&[]);
}

#[test]
fn bearer_works_and_no_token_or_a_wrong_one_is_refused() {
    let home = home();
    // The core makes the token if there is none.
    let served = home.serve(&[]);
    assert!(served.address.ip().is_loopback());
    assert_eq!(mode(&home), 0o600);
    let token = token(&home, &[]);

    let right = bearer(&token);
    assert_eq!(served.send(&[PROBE, HOST, &right], "").status(), 404);
    let lower = format!("Authorization: bearer {token}");
    assert_eq!(served.send(&[PROBE, HOST, &lower], "").status(), 404);

    let answer = served.send(&[PROBE, HOST], "");
    assert_eq!(answer.status(), 401);
    assert_eq!(answer.header("www-authenticate"), Some("Bearer"));
    for wrong in [
        bearer(&"0".repeat(32)),
        bearer(&token[..31]),
        bearer(&format!("{token}0")),
        bearer(""),
        format!("Authorization: Basic {token}"),
        format!("Authorization: {token}"),
        format!("Cookie: postvorta_token={}", "0".repeat(32)),
        format!("Cookie: other={token}"),
    ] {
        let status = served.send(&[PROBE, HOST, &wrong], "").status();
        assert_eq!(status, 401, "{wrong}");
    }
    // A token in the URL is not looked at.
    let url = format!("GET /api/probe?token={token} HTTP/1.1");
    assert_eq!(served.send(&[&url, HOST], "").status(), 401);
    // Every path and method needs it, the login's other methods too. The
    // interface's own files do not (tests/interface.rs).
    for line in [
        "GET /api/login HTTP/1.1",
        "POST /api/stop HTTP/1.1",
        "OPTIONS /api/probe HTTP/1.1",
        "POST /api/login/ HTTP/1.1",
    ] {
        assert_eq!(served.send(&[line, HOST], "").status(), 401, "{line}");
    }
}

#[test]
fn login_sets_a_cookie_that_works() {
    let home = home();
    let served = home.serve(&[]);
    let token = token(&home, &[]);

    let answer = served.send(&[LOGIN, HOST], &login_body(&token));
    assert_eq!(answer.status(), 204, "{answer:?}");
    let set = answer.header("set-cookie").unwrap();
    let mut parts = set.split("; ");
    let pair = parts.next().unwrap();
    assert_eq!(pair, format!("postvorta_token={token}"));
    assert_eq!(
        parts.collect::<Vec<_>>(),
        // Once per browser (ADR 0032), so it outlives the browser.
        ["HttpOnly", "SameSite=Strict", "Path=/", "Max-Age=31536000"]
    );

    let cookie = format!("Cookie: other=1; {pair}");
    assert_eq!(served.send(&[PROBE, HOST, &cookie], "").status(), 404);
    // Another local server's cookie of the same name, sent first, does not
    // hide ours.
    let two = format!("Cookie: postvorta_token=old; {pair}");
    assert_eq!(served.send(&[PROBE, HOST, &two], "").status(), 404);

    for body in [
        login_body(&"0".repeat(32)),
        login_body(""),
        "\"".to_string(),
        format!("{{\"token\":\"{token}\"}}"),
        token.clone(),
        String::new(),
    ] {
        let answer = served.send(&[LOGIN, HOST], &body);
        assert_eq!(answer.status(), 401, "{body}");
        assert_eq!(answer.header("set-cookie"), None);
    }
}

#[test]
fn a_foreign_host_or_origin_is_refused_with_the_right_token() {
    let home = home();
    let served = home.serve(&[]);
    let token = token(&home, &[]);
    let right = bearer(&token);
    let body = login_body(&token);
    let port = served.address.port();

    for host in [
        format!("Host: 127.0.0.1:{port}"),
        format!("Host: localhost:{port}"),
        format!("Host: LocalHost:{port}"),
        "Host: [::1]".to_string(),
        format!("Host: [::1]:{port}"),
    ] {
        let status = served.send(&[PROBE, &host, &right], "").status();
        assert_eq!(status, 404, "{host}");
    }
    for host in [
        "Host: attacker.example",
        "Host: localhost.attacker.example",
        "Host: 127.0.0.1.attacker.example:80",
        "Host: attacker.example:127",
        "Host: localhost:http",
        "Host: localhost:",
        "Host: user@localhost",
        "Host: 192.0.2.1",
        "Host: ::1",
        "Host: ",
    ] {
        let status = served.send(&[PROBE, host, &right], "").status();
        assert_eq!(status, 403, "{host}");
        let login = served.send(&[LOGIN, host], &body);
        assert_eq!(login.status(), 403, "{host}");
        assert_eq!(login.header("set-cookie"), None);
    }
    // None, and two.
    assert_eq!(served.send(&[PROBE, &right], "").status(), 403);
    let two = [PROBE, HOST, "Host: attacker.example", &right];
    assert_eq!(served.send(&two, "").status(), 403);

    let host = format!("Host: localhost:{port}");
    let own = format!("Origin: http://localhost:{port}");
    assert_eq!(served.send(&[PROBE, &host, &own, &right], "").status(), 404);
    assert_eq!(served.send(&[LOGIN, &host, &own], &body).status(), 204);
    for origin in [
        "Origin: http://attacker.example".to_string(),
        "Origin: null".to_string(),
        // Another server on this Mac.
        "Origin: http://localhost:1".to_string(),
        "Origin: http://localhost".to_string(),
        format!("Origin: http://127.0.0.1:{port}"),
        format!("Origin: https://localhost:{port}"),
    ] {
        for line in [PROBE, "POST /api/probe HTTP/1.1"] {
            let status = served.send(&[line, &host, &origin, &right], "").status();
            assert_eq!(status, 403, "{origin}");
        }
        let login = served.send(&[LOGIN, &host, &origin], &body);
        assert_eq!(login.status(), 403, "{origin}");
        assert_eq!(login.header("set-cookie"), None);
    }
    let both = [PROBE, &host, &own, "Origin: null", &right];
    assert_eq!(served.send(&both, "").status(), 403);
}

#[test]
fn rotation_ends_the_old_token_while_the_core_runs() {
    let home = home();
    let served = home.serve(&[]);
    let old = token(&home, &[]);
    let new = token(&home, &["--rotate"]);

    let cookie = format!("Cookie: postvorta_token={old}");
    for header in [bearer(&old), cookie] {
        assert_eq!(served.send(&[PROBE, HOST, &header], "").status(), 401);
    }
    let login = served.send(&[LOGIN, HOST], &login_body(&old));
    assert_eq!(login.status(), 401);
    assert_eq!(served.send(&[PROBE, HOST, &bearer(&new)], "").status(), 404);

    // A file that stops being private stops every request.
    let file = home.support().join("token");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(served.send(&[PROBE, HOST, &bearer(&new)], "").status(), 500);
    let login = served.send(&[LOGIN, HOST], &login_body(&new));
    assert_eq!(login.status(), 500);
}

#[test]
fn the_token_is_in_no_log_and_no_startup_message() {
    let home = home();
    let served = home.serve(&[]);
    let token = token(&home, &[]);
    served.send(&[PROBE, HOST, &bearer(&token)], "");
    served.send(&[LOGIN, HOST], &login_body(&token));
    served.send(&[PROBE, "Host: attacker.example", &bearer(&token)], "");
    let address = served.address;
    let said = served.stop();
    assert!(said.contains("postvorta token"), "{said}");
    assert!(!said.contains(&token), "{said}");
    let log = home.log_text();
    assert!(log.contains(&format!(" listening on {address}\n")), "{log}");
    assert!(!log.contains(&token), "{log}");
}

/// Nothing here binds beyond loopback: an address that is refused is refused
/// before any bind, and what the network case says is checked in the library's
/// tests of the decision (`server.rs`).
#[test]
fn an_address_that_names_no_device_stops_before_it_binds_without_host_names() {
    let home = TempHome::new();
    for listen in ["0.0.0.0:0", "[::]:0"] {
        home.configure(&format!("{}listen = '{listen}'", home.data_root_line()));
        let output = home.run(&[]);
        assert_eq!(output.status.code(), Some(1), "{listen}");
        assert!(
            stderr(&output).contains("set `host_names`"),
            "{}",
            stderr(&output)
        );
        // The command line is refused the same way.
        home.configure(&home.data_root_line());
        let output = home.run(&["--listen", listen]);
        assert_eq!(output.status.code(), Some(1), "{listen}");
        assert!(
            stderr(&output).contains("set `host_names`"),
            "{}",
            stderr(&output)
        );
    }
    assert!(home.log_text().contains("`host_names` is not set"));
}

#[test]
fn loopback_is_said_to_be_this_mac_only_and_the_command_line_wins_over_the_file() {
    let home = TempHome::new();
    // The file names a port that is taken: the command line's is used.
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    home.configure(&format!(
        "{}listen = '{}'\n",
        home.data_root_line(),
        taken.local_addr().unwrap()
    ));
    let served = home.serve(&["--listen", "127.0.0.1:0"]);
    assert_ne!(served.address, taken.local_addr().unwrap());
    let address = served.address;
    let said = served.stop();
    assert!(said.contains("reachable from this Mac only"), "{said}");
    assert!(!said.contains("network"), "{said}");
    // No `host_names`: nothing to warn of.
    assert!(!said.contains("warning"), "{said}");
    let log = home.log_text();
    assert!(log.contains(&format!(" listening on {address}\n")), "{log}");
    assert!(!log.contains("network"), "{log}");
    assert!(!log.contains("host_names"), "{log}");
}

#[test]
fn host_names_on_loopback_is_said_once_at_startup_and_in_the_log() {
    let home = TempHome::new();
    home.configure(&format!(
        "{}host_names = ['mac.local']\n",
        home.serving_lines()
    ));
    let served = home.serve(&[]);
    let said = served.stop();
    let warning = "only `listen` or `--listen` opens the core to other devices";
    assert_eq!(said.matches(warning).count(), 1, "{said}");
    assert!(said.contains("`host_names` is set"), "{said}");
    let log = home.log_text();
    assert_eq!(log.matches(warning).count(), 1, "{log}");
}

#[test]
fn a_host_name_that_is_configured_is_not_taken_without_the_token() {
    let home = TempHome::new();
    home.configure(&format!(
        "{}host_names = ['mac.local']\n",
        home.serving_lines()
    ));
    let served = home.serve(&[]);
    let token = token(&home, &[]);
    let probe = |host: &str, more: &[&str]| {
        served
            .send(&[&[PROBE, host][..], more].concat(), "")
            .status()
    };
    assert_eq!(probe("Host: mac.local", &[&bearer(&token)]), 404);
    assert_eq!(probe("Host: mac.local", &[]), 401);
    assert_eq!(probe("Host: other.local", &[&bearer(&token)]), 403);
}

#[test]
fn a_port_that_is_taken_stops_startup() {
    let home = TempHome::new();
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = taken.local_addr().unwrap();
    home.configure(&format!("{}listen = '{address}'", home.data_root_line()));
    let output = home.run(&[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains(&format!("could not listen on {address}")),
        "{}",
        stderr(&output)
    );
}

/// An access control list grants access that the mode does not show. These
/// run on macOS only, where `chmod +a` sets one.
#[cfg(target_os = "macos")]
mod access_control_lists {
    use std::path::Path;
    use std::process::Command;

    use super::*;

    fn run(program: &str, args: &[&str], path: &Path) -> String {
        let output = Command::new(program).args(args).arg(path).output().unwrap();
        assert!(output.status.success(), "{}", stderr(&output));
        String::from_utf8(output.stdout).unwrap()
    }

    fn grant(entry: &str, path: &Path) {
        run("/bin/chmod", &["+a", entry], path);
    }

    /// The entries of the file's list.
    fn entries(path: &Path) -> Vec<String> {
        let listed = run("/bin/ls", &["-le"], path);
        listed.lines().skip(1).map(str::to_string).collect()
    }

    #[test]
    fn a_token_file_that_a_list_opens_to_others_is_refused_until_rotated() {
        let home = home();
        let served = home.serve(&[]);
        let old = token(&home, &[]);
        let file = home.support().join("token");
        let status = |token: &str| served.send(&[PROBE, HOST, &bearer(token)], "").status();

        // An entry that only denies takes nothing from the file's privacy.
        grant("everyone deny writeextattr", &file);
        assert_eq!(token(&home, &[]), old);
        assert_eq!(status(&old), 404);

        grant("everyone allow read", &file);
        assert_eq!(mode(&home), 0o600);
        assert_eq!(status(&old), 500);
        let login = served.send(&[LOGIN, HOST], &login_body(&old));
        assert_eq!(login.status(), 500);
        let output = home.run(&["token"]);
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        assert!(
            stderr(&output).contains("postvorta token --rotate"),
            "{}",
            stderr(&output)
        );

        let new = token(&home, &["--rotate"]);
        assert_eq!(entries(&file), Vec::<String>::new());
        assert_eq!(status(&new), 404);

        // Through a link, it is the list of the file that is read.
        let elsewhere = home.path().join("elsewhere");
        fs::rename(&file, &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &file).unwrap();
        assert_eq!(status(&new), 404);
        grant("everyone allow read", &elsewhere);
        assert_eq!(status(&new), 500);
    }

    #[test]
    fn a_new_token_file_inherits_nothing_from_its_folder() {
        let home = home();
        fs::create_dir_all(home.support()).unwrap();
        grant(
            "everyone allow read,list,search,file_inherit,directory_inherit",
            &home.support(),
        );
        // The folder does pass the grant on.
        let other = home.support().join("other");
        fs::write(&other, "").unwrap();
        assert_ne!(entries(&other), Vec::<String>::new());
        fs::remove_file(other).unwrap();

        let file = home.support().join("token");
        // Made by the command, replaced by it, and made by the core.
        token(&home, &[]);
        assert_eq!(entries(&file), Vec::<String>::new());
        token(&home, &["--rotate"]);
        assert_eq!(entries(&file), Vec::<String>::new());
        fs::remove_file(&file).unwrap();
        home.serve(&[]);
        assert_eq!(entries(&file), Vec::<String>::new());
    }
}
