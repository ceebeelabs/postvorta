//! Runs the page's script tests, `page.test.js`, so that `cargo test` covers
//! them too (ADR 0072). Node must be installed.

use std::path::Path;
use std::process::Command;

#[test]
fn the_page_script_tests_pass() {
    let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/page.test.js");
    let run = Command::new("node")
        .arg("--test")
        .arg(&tests)
        .output()
        .unwrap_or_else(|error| {
            panic!("could not run node, which the page's script tests need: {error}")
        });
    assert!(
        run.status.success(),
        "node --test ended with {}\n{}{}",
        run.status,
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr),
    );
}
