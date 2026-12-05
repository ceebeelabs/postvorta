//! What the client's tests share.

// Each test file uses only part of this.
#![allow(dead_code)]

use std::fmt::Debug;
use std::time::Duration;

use postvorta_indi::{Client, Snapshot};
use postvorta_model::{Reading, Why};
use tokio::time::{Instant, sleep};

/// Long enough that only a fault reaches it.
pub const LONG: Duration = Duration::from_secs(10);

pub fn runtime<F: Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}

pub async fn until(client: &Client, done: impl Fn(&Snapshot) -> bool) {
    let deadline = Instant::now() + LONG;
    while !done(&client.snapshot()) {
        assert!(Instant::now() < deadline, "{:#?}", client.snapshot());
        sleep(Duration::from_millis(5)).await;
    }
}

#[track_caller]
pub fn unknown_because<T: Debug>(reading: Reading<T>, expected: Why) {
    assert!(
        matches!(reading, Reading::Unknown(why) if why == expected),
        "{reading:?}, not {expected:?}"
    );
}
