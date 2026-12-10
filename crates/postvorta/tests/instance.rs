//! A second instance is refused.
//!
//! On its own: starting a process while other tests hold locks could make one
//! of them look held for a moment longer.

mod common;

use common::*;
use postvorta::{StartError, start};

#[test]
fn a_second_instance_is_refused() {
    let home = TempHome::new();
    home.configure(&home.serving_lines());
    let first = start(home.path(), None).unwrap();

    assert!(matches!(
        start(home.path(), None),
        Err(StartError::AlreadyRunning)
    ));
    // From another process, with another configuration file too: the lock is
    // the user's, not the file's.
    let other = home.path().join("other.toml");
    std::fs::write(&other, home.data_root_line()).unwrap();
    for args in [vec![], vec!["--config", other.to_str().unwrap()]] {
        let output = home.run(&args);
        assert_eq!(output.status.code(), Some(1));
        let said = stderr(&output);
        assert!(said.contains("another Postvorta is running"), "{said}");
        // A core killed while it started another program holds the lock for
        // that moment.
        assert!(said.contains("try again"), "{said}");
    }
    assert!(home.log_text().contains("another instance holds the lock"));

    // The token command is not a core: it needs no lock.
    let output = home.run(&["token"]);
    assert!(output.status.success(), "{}", stderr(&output));

    // The log belongs to the core that runs: a refused one does not move it,
    // however large it is.
    let log = home.logs().join("postvorta.log");
    std::fs::write(&log, "e".repeat(1 << 20)).unwrap();
    assert_eq!(home.run(&[]).status.code(), Some(1));
    assert!(std::fs::metadata(&log).unwrap().len() > 1 << 20);
    assert!(!home.logs().join("postvorta.log.1").exists());

    drop(first);
    home.serve(&[]);
}
