//! A second writer on the same data is refused.
//!
//! On its own: starting a process while other tests hold locks could make one
//! of them look held for a moment longer.

mod common;

use std::process::Command;

use common::*;
use postvorta_store::{DataLock, LockError};

const SECOND_PROCESS_ROOT: &str = "POSTVORTA_TEST_LOCKED_ROOT";

#[test]
fn a_second_writer_is_refused() {
    let root = TempRoot::new();
    let journal = root.create(disk()).unwrap();
    assert!(matches!(
        DataLock::acquire(root.path()),
        Err(LockError::Held(_))
    ));

    // From another process too: this test binary, running the test below.
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "the_second_process", "--nocapture"])
        .env(SECOND_PROCESS_ROOT, root.path())
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&child.stdout);
    assert!(
        child.status.success() && said.contains("second writer refused"),
        "{said}"
    );

    // Closing the journal releases the data.
    drop(journal);
    drop(root.lock());
}

/// Does nothing unless `a_second_writer_is_refused` started it.
#[test]
fn the_second_process() {
    let Some(root) = std::env::var_os(SECOND_PROCESS_ROOT) else {
        return;
    };
    assert!(matches!(
        DataLock::acquire(root.as_ref()),
        Err(LockError::Held(_))
    ));
    println!("second writer refused");
}
