//! Mount state machine, motion gate, flip and tracking cutoff.
//!
//! Pure: no I/O, and the only time is the injected [`Clock`]'s.

mod cause;
mod pose;
mod state;

pub use cause::{Cause, Change, Contradiction, Ending, Item};
pub use state::{
    Clock, Limits, Motion, MountState, NotConfirmable, Phase, Prompt, Refused, Sent, State,
};
