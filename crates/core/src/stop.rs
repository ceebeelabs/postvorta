//! The operator's Stop as the sequence sees it.
//!
//! Every press raises a count that is never lowered. A run of the sequence is
//! given the count at the time it was asked for, so a press after that is
//! seen, also one that came before the run began, and an earlier press does
//! not stop a run the operator asked for afterwards.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// The count of presses. Clones share it.
#[derive(Clone, Debug, Default)]
pub struct Presses(Arc<AtomicU64>);

impl Presses {
    /// A press. It waits for nothing.
    pub fn press(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }

    pub fn count(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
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
    pub fn pressed(&self) -> bool {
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
        presses.press();
        assert!(before.pressed());
        assert!(!presses.since(presses.count()).pressed());
        assert!(!StopSignal::default().pressed());
    }
}
