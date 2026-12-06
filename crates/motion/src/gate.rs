//! The motion gate (ADR 0029; docs/07-architecture.md, section 3).
//!
//! It owns the [`MountControl`], so no other code can command the mount. For
//! each command it checks the mount's state and the confirmation, writes the
//! intent and refuses if that fails, sends, and judges the end from what the
//! mount reports.
//!
//! The gate waits for nothing but its own command's answer and the journal:
//! it holds no lock across either, and an operator's [`MotionGate::stop`]
//! never waits for the journal or for another command.
//!
//! It has no go-to, flip, sync, park or unpark yet (issues P25 and later).

use std::fmt;
use std::future::{Future, poll_fn};
use std::pin::pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::task::Poll;
use std::time::Duration;

use postvorta_model::{
    DeviceRole, Intent, IntentJournal, JournalError, MountControl, MountReport, MountStatus,
    Outcome, Step, StepId, StepResult, Tracking,
};

use crate::{Clock, Limits, Motion, MountState, NotConfirmable, Phase, Prompt, Refused, State};

/// How long each command may take before the mount is unknown. No figure is
/// measured on hardware, so there is no default.
#[derive(Clone, Copy, Debug)]
pub struct Deadlines {
    pub tracking: Duration,
    pub stop: Duration,
}

/// Why a command was not sent.
#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The mount is unknown, or another command is in progress.
    Mount(Refused),
    /// Only an unknown mount is connected.
    NotUnknown,
    /// Another command of the gate has not ended.
    Busy,
    /// The intent could not be written and synced.
    Journal(JournalError),
    /// The operator's confirmation was answered or withdrawn: something
    /// happened after the question was asked.
    Withdrawn,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Mount(Refused::Unknown(cause)) => {
                write!(f, "the mount's state is unknown: {cause}")
            }
            Self::Mount(Refused::InProgress(phase)) => {
                write!(f, "a mount command is in progress ({phase:?})")
            }
            Self::NotUnknown => f.write_str("the mount's state is known"),
            Self::Busy => f.write_str("another mount command has not ended"),
            Self::Journal(error) => error.fmt(f),
            Self::Withdrawn => f.write_str("the confirmation is no longer valid"),
        }
    }
}

impl std::error::Error for Refusal {}

/// A command that was sent.
#[derive(Debug)]
#[must_use]
pub struct Executed {
    /// What the command's own answer said. For tracking it does not decide
    /// the end: the reports do ([`MotionGate::refresh`]).
    pub outcome: Outcome,
    /// The step. `None` only for a stop whose intent was not recorded.
    pub step: Option<StepId>,
    /// Whether the intent was recorded. It is always `Ok` except for a stop,
    /// which is sent with a journal that cannot be written.
    pub recorded: Result<(), JournalError>,
}

/// The operator's go-ahead to connect the mount driver, which is allowed
/// while the mount is unknown. Only the gate makes one, from
/// [`MotionGate::ask_connect`]; it can be used once, and not after anything
/// else has happened to the mount.
#[derive(Debug)]
#[must_use]
pub struct ConnectPrompt {
    gate: u64,
    epoch: u64,
}

/// The question to the operator whether the mount is as reported, from
/// [`MotionGate::ask_state`]. It is answered at most once, and only by the
/// gate that asked.
#[derive(Debug)]
#[must_use]
pub struct StatePrompt {
    gate: u64,
    prompt: Prompt,
}

/// Tells one gate from another, so that a question put to one is not
/// answered at another.
static GATES: AtomicU64 = AtomicU64::new(1);

/// A tracking command whose end the reports are to show.
struct Waiting {
    step: StepId,
    motion: Motion,
}

struct Inner<C> {
    state: MountState<C>,
    /// A command of the gate is between its check and its end.
    busy: bool,
    /// Counts what withdraws a [`ConnectPrompt`].
    epoch: u64,
    waiting: Vec<Waiting>,
}

/// Frees the gate for the next command when a command ends or is dropped.
struct Busy<'a, C>(&'a Mutex<Inner<C>>);

impl<C> Drop for Busy<'_, C> {
    fn drop(&mut self) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).busy = false;
    }
}

pub struct MotionGate<M, J, S, C> {
    control: M,
    journal: J,
    status: S,
    deadlines: Deadlines,
    id: u64,
    inner: Mutex<Inner<C>>,
}

impl<M, J, S, C> MotionGate<M, J, S, C>
where
    M: MountControl,
    J: IntentJournal,
    S: MountStatus,
    C: Clock,
{
    /// The mount is unknown until the operator confirms it.
    pub fn new(
        control: M,
        journal: J,
        status: S,
        clock: C,
        limits: Limits,
        deadlines: Deadlines,
    ) -> Self {
        Self {
            control,
            journal,
            status,
            deadlines,
            id: GATES.fetch_add(1, Ordering::Relaxed),
            inner: Mutex::new(Inner {
                state: MountState::new(clock, limits),
                busy: false,
                epoch: 0,
                waiting: Vec::new(),
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner<C>> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn observe(&self) {
        let report: MountReport = self.status.report();
        self.lock().state.observe(&report);
    }

    /// The state now.
    pub fn state(&self) -> State {
        self.observe();
        self.lock().state.state()
    }

    /// Takes in the mount's report and records the end of each tracking
    /// command that its reports have settled. Call it at every change of the
    /// report, and at least as often as the shortest command deadline, so that
    /// a deadline that passes is noticed.
    pub async fn refresh(&self) -> Result<(), JournalError> {
        self.observe();
        let settled = {
            let mut inner = self.lock();
            let state = inner.state.state();
            let mut settled = Vec::new();
            let mut waiting = Vec::new();
            for one in std::mem::take(&mut inner.waiting) {
                let end = match (&state, one.motion) {
                    (State::Known(Phase::Tracking), Motion::TrackingOn)
                    | (State::Known(Phase::Stopped), Motion::TrackingOff) => {
                        Some((StepResult::Done, "the reports show it".to_string()))
                    }
                    (State::Unknown(cause), _) => Some((
                        StepResult::Unknown,
                        format!("the mount is unknown: {cause}"),
                    )),
                    _ => None,
                };
                match end {
                    Some((result, reported)) => settled.push((one.step, result, reported)),
                    None => waiting.push(one),
                }
            }
            inner.waiting = waiting;
            settled
        };
        let mut first = Ok(());
        for (step, result, reported) in settled {
            let written = self.journal.step_outcome(step, result, &reported).await;
            first = first.and(written);
        }
        first
    }

    /// The mount's connection to the server or the device was lost. Call it
    /// for every loss, also one that a report does not show because it is over
    /// before the next.
    pub fn connection_lost(&self) {
        let mut inner = self.lock();
        inner.epoch += 1;
        inner.state.connection_lost();
    }

    /// The question to the operator whether the mount is as reported.
    pub fn ask_state(&self) -> Result<StatePrompt, NotConfirmable> {
        self.observe();
        let prompt = self.lock().state.ask()?;
        Ok(StatePrompt {
            gate: self.id,
            prompt,
        })
    }

    /// The operator looked at the mount and says it is as reported.
    pub fn confirm_state(&self, prompt: StatePrompt) -> Result<(), NotConfirmable> {
        if prompt.gate != self.id {
            return Err(NotConfirmable::Changed);
        }
        self.observe();
        let mut inner = self.lock();
        inner.epoch += 1;
        inner.state.confirm(prompt.prompt)
    }

    /// The question whether to connect the mount driver. Only an unknown
    /// mount has one: a known mount is connected.
    pub fn ask_connect(&self) -> Result<ConnectPrompt, Refusal> {
        self.observe();
        let mut inner = self.lock();
        match inner.state.state() {
            State::Unknown(_) => Ok(ConnectPrompt {
                gate: self.id,
                epoch: inner.epoch,
            }),
            State::Known(_) => Err(Refusal::NotUnknown),
        }
    }

    /// Connects the mount driver, once the operator has said to. The state
    /// stays unknown: it is for the operator to confirm from the reports
    /// that follow. Whether connecting changes tracking is not verified.
    pub async fn connect(
        &self,
        confirmation: ConnectPrompt,
        command_id: Option<&str>,
    ) -> Result<Executed, Refusal> {
        self.observe();
        let _busy = {
            let mut inner = self.lock();
            if confirmation.gate != self.id || confirmation.epoch != inner.epoch {
                return Err(Refusal::Withdrawn);
            }
            if !matches!(inner.state.state(), State::Unknown(_)) {
                return Err(Refusal::NotUnknown);
            }
            self.take(&mut inner)?
        };
        let step = Step::Connect(DeviceRole::Mount);
        let id = self.write_intent(step, command_id).await?;
        // Something may have happened while the intent was written.
        self.observe();
        let withdrawn = {
            let mut inner = self.lock();
            let withdrawn = confirmation.gate != self.id || confirmation.epoch != inner.epoch;
            if !withdrawn {
                inner.epoch += 1;
            }
            withdrawn
        };
        if withdrawn {
            self.not_sent(id, "the confirmation was withdrawn").await;
            return Err(Refusal::Withdrawn);
        }
        let outcome = self.control.connect().await;
        // Nothing of the state is changed: only reports make it known.
        self.record(id, &outcome).await;
        Ok(Executed {
            outcome,
            step: Some(id),
            recorded: Ok(()),
        })
    }

    /// Tracking on or off. The command's answer does not end it: the mount's
    /// reports do, within the deadline (the EQMod driver answers tracking on
    /// with Busy and never Ok).
    pub async fn set_tracking(
        &self,
        tracking: Tracking,
        command_id: Option<&str>,
    ) -> Result<Executed, Refusal> {
        let (motion, step) = match tracking {
            Tracking::On => (Motion::TrackingOn, Step::TrackingOn),
            Tracking::Off => (Motion::TrackingOff, Step::TrackingOff),
        };
        let within = self.deadlines.tracking;
        let _busy = self.allowed()?;
        let id = self.write_intent(step, command_id).await?;
        self.observe();
        let begun = {
            let mut inner = self.lock();
            let begun = inner.state.begin(motion, within);
            if begun.is_ok() {
                inner.epoch += 1;
            }
            begun
        };
        let sent = match begun {
            Ok(sent) => sent,
            Err(refused) => {
                self.not_sent(id, "the mount's state changed before it was sent")
                    .await;
                return Err(Refusal::Mount(refused));
            }
        };
        let outcome = self.control.set_tracking(tracking).await;
        let ended = matches!(outcome, Outcome::Failed(_) | Outcome::Refused(_));
        {
            let mut inner = self.lock();
            inner.state.ended(sent, &outcome);
            if !ended {
                inner.waiting.push(Waiting { step: id, motion });
            }
        }
        if ended {
            self.record(id, &outcome).await;
        }
        Ok(Executed {
            outcome,
            step: Some(id),
            recorded: Ok(()),
        })
    }

    /// The operator's Stop. It is sent in any state, whatever another command
    /// is doing and whether or not the journal can be written, and leaves an
    /// unknown mount unknown.
    ///
    /// Only an operator's press may call it: the state machine cannot tell
    /// who asked.
    pub async fn stop(&self, command_id: Option<&str>) -> Executed {
        self.observe();
        let sent = {
            let mut inner = self.lock();
            inner.epoch += 1;
            let sent = inner.state.begin(Motion::Stop, self.deadlines.stop);
            sent.unwrap_or_else(|_| unreachable!("a stop is never refused"))
        };
        let intent = Intent {
            step: Step::Stop,
            command_id: command_id.map(str::to_owned),
            cutoff: false,
        };
        // The record is queued before the message. The journal is polled
        // along with the abort and not waited for after it.
        let (id, written) = self.journal.step_intent(intent);
        let mut written = pin!(written);
        let mut recorded = None;
        let mut abort = pin!(self.control.abort());
        let outcome = poll_fn(|cx| {
            if recorded.is_none()
                && let Poll::Ready(result) = written.as_mut().poll(cx)
            {
                recorded = Some(result);
            }
            abort.as_mut().poll(cx)
        })
        .await;
        self.lock().state.ended(sent, &outcome);
        let recorded = recorded.unwrap_or_else(|| {
            Err(JournalError(
                "the record had not been written when the abort ended".to_string(),
            ))
        });
        if recorded.is_ok() {
            // Submitted now and not waited for: a stalled journal does not
            // hold the operator's Stop.
            let (result, reported) = describe(&outcome);
            drop(self.journal.step_outcome(id, result, &reported));
        }
        Executed {
            outcome,
            step: Some(id),
            recorded,
        }
    }

    /// Checks that a command that changes what the mount does may be sent, and
    /// takes the gate for it.
    fn allowed(&self) -> Result<Busy<'_, C>, Refusal> {
        self.observe();
        let mut inner = self.lock();
        match inner.state.state() {
            State::Unknown(cause) => Err(Refusal::Mount(Refused::Unknown(cause))),
            State::Known(Phase::Stopped | Phase::Tracking) => self.take(&mut inner),
            State::Known(phase) => Err(Refusal::Mount(Refused::InProgress(phase))),
        }
    }

    fn take<'a>(&'a self, inner: &mut Inner<C>) -> Result<Busy<'a, C>, Refusal> {
        if inner.busy {
            return Err(Refusal::Busy);
        }
        inner.busy = true;
        Ok(Busy(&self.inner))
    }

    /// The step is recorded and synced, or the command is refused.
    async fn write_intent(&self, step: Step, command_id: Option<&str>) -> Result<StepId, Refusal> {
        let intent = Intent {
            step,
            command_id: command_id.map(str::to_owned),
            cutoff: false,
        };
        let (id, written) = self.journal.step_intent(intent);
        written.await.map_err(Refusal::Journal)?;
        Ok(id)
    }

    /// Ends a step whose intent was written and whose command was not sent.
    async fn not_sent(&self, step: StepId, why: &str) {
        let reported = format!("not sent: {why}");
        // If this cannot be written either, the step stays dangling, which
        // only asks the operator more.
        let _ = self
            .journal
            .step_outcome(step, StepResult::Failed, &reported)
            .await;
    }

    async fn record(&self, step: StepId, outcome: &Outcome) {
        let (result, reported) = describe(outcome);
        // A journal that cannot be written refuses the next command's intent.
        let _ = self.journal.step_outcome(step, result, &reported).await;
    }
}

fn describe(outcome: &Outcome) -> (StepResult, String) {
    match outcome {
        Outcome::Done => (StepResult::Done, "done".to_string()),
        Outcome::Refused(why) => (StepResult::Failed, format!("refused: {why}")),
        Outcome::Failed(why) => (StepResult::Failed, format!("failed: {why}")),
        Outcome::Unknown(why) => (StepResult::Unknown, format!("unknown: {why}")),
    }
}
