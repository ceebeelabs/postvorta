//! The operator's Stop as the sequence sees it.
//!
//! Every press raises a count that is never lowered. A run of the sequence is
//! given the count at the time it was asked for, so a press after that is
//! seen, also one that came before the run began, and an earlier press does
//! not stop a run the operator asked for afterwards.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// The count of presses. Clones share it.
#[derive(Clone, Debug, Default)]
pub struct Presses {
    count: Arc<AtomicU64>,
    /// Set when the process is quitting: a run then starts nothing more,
    /// as after a press, but no press is counted, so the mount is not sent a
    /// Stop that nobody pressed.
    quitting: Arc<AtomicBool>,
}

impl Presses {
    /// As the default, with `quitting` as the flag of a process that quits.
    pub fn with_quit(quitting: Arc<AtomicBool>) -> Self {
        Self {
            count: Arc::default(),
            quitting,
        }
    }

    /// A press. It waits for nothing, and gives the press's number: the count
    /// with it.
    pub fn press(&self) -> u64 {
        self.count.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn count(&self) -> u64 {
        self.count.load(Ordering::SeqCst)
    }

    /// Whether Stop has been pressed since the count was `seen`.
    pub fn since(&self, seen: u64) -> StopSignal {
        StopSignal {
            presses: self.clone(),
            seen,
        }
    }
}

/// What one run of a sequence looks at. The default is never pressed.
#[derive(Clone, Debug, Default)]
pub struct StopSignal {
    presses: Presses,
    seen: u64,
}

impl StopSignal {
    /// Whether nothing more is to be started: Stop was pressed, or the process
    /// is quitting. What is under way is let finish.
    pub fn pressed(&self) -> bool {
        self.stop_pressed() || self.presses.quitting.load(Ordering::SeqCst)
    }

    /// Whether the operator pressed Stop, as `pressed` says it, without a
    /// quit.
    pub fn stop_pressed(&self) -> bool {
        self.presses.count() != self.seen
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_press_stops_what_was_asked_for_before_it_and_nothing_after() {
        let presses = Presses::default();
        let before = presses.since(presses.count());
        assert!(!before.pressed());
        assert_eq!(presses.press(), 1);
        assert!(before.pressed());
        assert!(!presses.since(presses.count()).pressed());
        assert!(!StopSignal::default().pressed());
    }

    #[test]
    fn a_quit_stops_what_starts_next_without_counting_a_press() {
        let quitting = Arc::new(AtomicBool::new(false));
        let presses = Presses::with_quit(quitting.clone());
        let run = presses.since(presses.count());
        assert!(!run.pressed());
        quitting.store(true, Ordering::SeqCst);
        assert!(run.pressed() && !run.stop_pressed());
        assert_eq!(presses.count(), 0);
    }
}
