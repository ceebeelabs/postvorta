//! Mount state machine, motion gate, flip and tracking cutoff.
//!
//! No I/O of its own, and the only time is the injected [`Clock`]'s. The
//! [`MotionGate`] reaches the mount and the journal only through the traits
//! of `postvorta-model`.

mod cause;
mod cutoff;
mod gate;
mod pose;
mod state;

pub use cause::{Cause, Change, Contradiction, Ending, Item, Miss};
pub use cutoff::{
    Alert, ApprovalRefusal, Cutoff, JOURNAL_WAIT, NoRoom, Plan, PlanRefusal, Proposal,
};
pub use gate::{
    Attachment, ConnectPrompt, Deadlines, Executed, GotoRefusal, Guided, GuiderRefusal, MotionGate,
    NoGuider, Prediction, Refusal, StatePrompt, SyncData,
};
pub use state::{
    Clock, Limits, Motion, MountState, NotConfirmable, Phase, Prompt, Refused, Sent, State,
};
