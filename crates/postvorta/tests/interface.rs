//! The browser interface (ADR 0032, ADR 0033; docs/07-architecture.md,
//! section 7): what is served, and what the state holds for it. There are no
//! JavaScript tests: the script is looked at only as text, and the page is
//! walked through by hand.

mod common;
mod core_client;
mod rig;

use std::thread;
use std::time::Duration;

use common::{Answer, Served, TempHome};
use core_client::*;
use postvorta_testkit::indi::{CAMERA, FILTER_WHEEL, FakeIndiServer};
use rig::{CAMERA_SERIAL, WHEEL_SERIAL, fake};
use serde_json::{Value, json};

const HOST: &str = "Host: localhost";
const ASSETS: [(&str, &str); 3] = [
    ("/", "text/html; charset=utf-8"),
    ("/app.js", "text/javascript; charset=utf-8"),
    ("/style.css", "text/css; charset=utf-8"),
];

fn configuration(home: &TempHome, server: &FakeIndiServer) -> String {
    format!(
        "{}[camera]\ndevice = '{CAMERA}'\nserial = '{CAMERA_SERIAL}'\n\
         [filter_wheel]\ndevice = '{FILTER_WHEEL}'\nserial = '{WHEEL_SERIAL}'\n\
         [indi]\naddress = '{}'\n\
         [deadlines]\ncamera_connect_seconds = 5\ncamera_command_seconds = 5\n\
         cooler_command_seconds = 5\ncooling_wait_seconds = 5\n\
         exposure_start_seconds = 5\nexposure_download_seconds = 5\n\
         wheel_connect_seconds = 5\nfilter_change_seconds = 5\n",
        home.serving_lines(),
        server.address()
    )
}

fn start() -> Core {
    Core::start_with(fake(), configuration)
}

fn get(served: &Served, path: &str) -> Answer {
    served.send(&[&format!("GET {path} HTTP/1.1"), HOST], "")
}

fn body(answer: &Answer) -> &str {
    answer.0.split_once("\r\n\r\n").unwrap().1
}

#[test]
fn the_page_needs_no_token_holds_no_secret_and_may_load_only_from_here() {
    let core = start();
    for (path, kind) in ASSETS {
        let answer = get(&core.served, path);
        assert_eq!(answer.status(), 200, "{path}");
        assert_eq!(answer.header("content-type"), Some(kind), "{path}");
        assert_eq!(
            answer.header("content-security-policy"),
            Some(
                "default-src 'self'; base-uri 'none'; form-action 'none'; \
                 frame-ancestors 'none'; object-src 'none'"
            ),
            "{path}"
        );
        assert_eq!(answer.header("x-content-type-options"), Some("nosniff"));
        let text = body(&answer);
        for private in [&core.token, CAMERA_SERIAL, WHEEL_SERIAL, CAMERA] {
            assert!(!text.contains(private), "{path} holds {private}");
        }
        // Another name for this Mac is still refused.
        let line = format!("GET {path} HTTP/1.1");
        let foreign = core.served.send(&[&line, "Host: example.com"], "");
        assert_eq!(foreign.status(), 403, "{path}");
    }
    // Nothing else is exempt: not another method, nor another path.
    for line in [
        "POST / HTTP/1.1",
        "POST /app.js HTTP/1.1",
        "GET /index.html HTTP/1.1",
        "GET /app.js/ HTTP/1.1",
        "GET /api/events HTTP/1.1",
    ] {
        assert_eq!(core.served.send(&[line, HOST], "").status(), 401, "{line}");
    }
}

/// The page's words: no tags, and one space between each.
fn words(html: &str) -> String {
    let mut text = String::new();
    let mut tag = false;
    for character in html.chars() {
        match character {
            '<' => tag = true,
            '>' => tag = false,
            other if !tag => text.push(other),
            _ => {}
        }
    }
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn the_page_states_each_limitation_before_the_start_form() {
    let core = start();
    let answer = get(&core.served, "/");
    let page = body(&answer);
    let said = words(page);
    for statement in [
        "Supervised only. If the Mac sleeps, loses power or crashes, Postvorta cannot act. \
         Assume nothing else stops the mount; the driver's horizon limits are not protection.",
        "A laptop must stay open and on mains power. Closing the lid still puts it to sleep.",
        "Verified with Siril only. Not tested with WBPP.",
        "Verified on one rig at most. Only equipment in the hardware table (docs/hardware.md) \
         has been run on real hardware.",
        "Cameras that cannot be told apart. Postvorta stops; two connected cameras of one \
         model are unsupported, even with different serials.",
        "Plain HTTP. Anyone who can capture the traffic can use the token. Use a trusted \
         network only, and never forward it to the internet.",
        "Extra tabs on one device can stall",
        "A decision stays in the journal. If the files later return to the state it \
         described",
        "it applies again without a new stop. A decision is checked against the report in \
         hand, so it has effect only while the files still match it.",
    ] {
        assert!(said.contains(statement), "not in the page: {statement}");
    }
    // Enter in a field of the plan must not start a session.
    assert!(page.contains("<button id=\"start\" type=\"button\">"));
    assert!(!page[page.find("id=\"plan\"").unwrap()..].contains("type=\"submit\""));
    let limits = page.find("id=\"limits\"").unwrap();
    assert!(limits < page.find("id=\"plan\"").unwrap());
    // They are seen without logging in: that part is not hidden.
    assert!(page.contains("<section id=\"limits\">"));
}

/// The page says the hardware table is empty. When a row is added, change the
/// page.
#[test]
fn the_page_is_right_about_the_hardware_table() {
    let core = start();
    let answer = get(&core.served, "/");
    let table = include_str!("../../../docs/hardware.md");
    // The heading row and the rule under it.
    let rows = table.lines().filter(|line| line.starts_with('|')).count();
    assert_eq!(
        words(body(&answer)).contains("The table has no entry yet."),
        rows == 2
    );
}

#[test]
fn the_script_inserts_only_text_and_makes_ids_from_the_secure_source() {
    let core = start();
    let answer = get(&core.served, "/app.js");
    let script = body(&answer);
    for markup in [
        "innerHTML",
        "outerHTML",
        "insertAdjacentHTML",
        "document.write",
        "createContextualFragment",
        "DOMParser",
        "eval(",
        "Function(",
        "Math.random",
        "randomUUID",
    ] {
        assert!(!script.contains(markup), "{markup}");
    }
    assert!(script.contains("crypto.getRandomValues("));
}

/// A double tap on one prompt's button must not answer the next prompt unread.
/// As text only: this does not run the script.
/// The picture is labeled gray, and a color frame says it is color. As text
/// only: this does not run the script.
#[test]
fn the_page_labels_the_preview_as_gray() {
    let core = start();
    let script = get(&core.served, "/app.js");
    let script = body(&script);
    assert!(script.contains("shown in gray: the frame is color"));
    assert!(script.contains("Gray preview of"));
    let page = get(&core.served, "/");
    assert!(body(&page).contains("id=\"preview\""));
}

/// A stream that goes quiet is shown as stale, and nothing is sent from it.
/// As text only: this does not run the script.
#[test]
fn the_script_marks_a_quiet_stream_stale_and_sends_nothing_from_it() {
    let core = start();
    let answer = get(&core.served, "/app.js");
    let script = body(&answer);
    for line in [
        "const STALE_MS = 15000;",
        "source.addEventListener(\"alive\", heard);",
        "const off = !connected || stale || sending;",
        "setInterval(checkStale, 1000);",
        "The view is STALE",
    ] {
        assert!(script.contains(line), "not in the script: {line}");
    }
}

/// The header says whether the core is reachable from the network, whichever
/// it is. As text only: this does not run the script.
#[test]
fn the_header_says_whether_the_core_is_reachable_from_the_network() {
    let core = start();
    let page = get(&core.served, "/");
    let page = body(&page);
    let header = page.split("</header>").next().unwrap();
    assert!(header.contains("id=\"reach\""), "{header}");
    let script = get(&core.served, "/app.js");
    let script = body(&script);
    for line in [
        "draw(\"reach\", network, () => {",
        "Reachable from the network, over plain HTTP.",
        "Reachable from this Mac only.",
    ] {
        assert!(script.contains(line), "not in the script: {line}");
    }
}

/// A stopped capture path stays on the page with its reason and the restart,
/// and Start and Resume are off while it is shown. As text only: this does
/// not run the script.
#[test]
fn the_script_shows_a_stopped_capture_path_and_keeps_start_and_resume_off() {
    let core = start();
    let answer = get(&core.served, "/app.js");
    let script = body(&answer);
    for line in [
        "pathStopped = state.capture_path?.stopped === true;",
        "draw(\"alerts\", [state.capture_path, network,",
        "if (state.capture_path?.stopped) {",
        "The capture path has stopped: ${state.capture_path.why}.",
        "restart Postvorta to go on.",
        "for (const id of [\"resume\", \"start\"]) byId(id).disabled = off || pathStopped;",
    ] {
        assert!(script.contains(line), "not in the script: {line}");
    }
    // Stop is never among the buttons that this turns off.
    assert!(!script.contains("byId(\"stop\").disabled"));
}

#[test]
fn the_script_holds_back_a_new_prompts_button() {
    let core = start();
    let answer = get(&core.served, "/app.js");
    let script = body(&answer);
    for line in [
        "const PROMPT_DELAY_MS = 1000;",
        // Being connected or idle does not make it active early.
        "for (const button of answerButtons) button.disabled = off || button.isNew;",
        "button.isNew = true;",
        "setTimeout(() => {\n    button.isNew = false;\n    enable();\n  }, PROMPT_DELAY_MS);",
    ] {
        assert!(script.contains(line), "not in the script: {line}");
    }
}

/// RA and Dec may be typed as decimals or as sexagesimal, and are sent as
/// numbers. As text only: this does not run the script.
#[test]
fn the_script_reads_sexagesimal_and_decimal_positions() {
    let core = start();
    let answer = get(&core.served, "/app.js");
    let script = body(&answer);
    for line in [
        "function coordinate(text, what, hours) {",
        "if (!/[\\s:]/.test(typed)) return number(typed, what, false);",
        "ra_hours: coordinate(text(\"ra\"), `${at}, RA`, true),",
        "dec_degrees: coordinate(text(\"dec\"), `${at}, Dec`, false),",
        "has minutes or seconds of 60 or more",
    ] {
        assert!(script.contains(line), "not in the script: {line}");
    }
}

#[test]
fn the_state_gives_the_instrume_value_before_a_session() {
    let core = start();
    assert_eq!(core.state()["instrume"], CAMERA);
}

/// Every string in `value` that holds a control character.
fn controls(value: &Value, found: &mut Vec<String>) {
    match value {
        Value::String(text) if text.chars().any(char::is_control) => found.push(text.clone()),
        Value::Array(values) => values.iter().for_each(|v| controls(v, found)),
        Value::Object(map) => map.values().for_each(|v| controls(v, found)),
        _ => {}
    }
}

#[test]
fn no_control_character_reaches_the_json() {
    let core = start();
    let none = |value: &Value| {
        let mut found = Vec::new();
        controls(value, &mut found);
        assert!(found.is_empty(), "{found:?}");
    };
    // In a refusal, from the command itself.
    let plan = json!({"cooling": null, "blocks": [], "a\u{2}b\u{7}": 1});
    let (status, said) = core.command("start", json!({"plan": plan}));
    assert_eq!(status, 400, "{said}");
    assert!(said["reason"].as_str().unwrap().contains("ab"), "{said}");
    none(&said);
    // In a pause and a message, from a device's name.
    core.start_plan(
        json!([{"type": "dark", "seconds": 0.05, "count": 1, "gain": 139,
        "offset": 21}]),
    );
    let state = core.until_status("paused");
    let cover = prompt_of(&state, "cover").to_owned();
    core.server.add_filter_wheel("Odd\tWheel\u{7f}Name");
    thread::sleep(Duration::from_millis(200));
    core.done("confirm", json!({"prompt_id": cover}));
    let state = core.until("the change", |state| {
        state["pause"]["kind"] == "devices_changed"
    });
    let reason = state["pause"]["reason"].as_str().unwrap();
    assert!(reason.contains("Odd Wheel Name"), "{reason:?}");
    none(&state);
}
