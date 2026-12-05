//! An intent journal that keeps what it is given, in memory.

// Each test file uses only part of this.
#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use postvorta_model::{Intent, IntentJournal, JournalError, Step, StepId, StepKind, StepResult};

type Hook = (StepKind, Box<dyn Fn() + Send + Sync>);

#[derive(Default)]
pub struct Journal {
    pub steps: Arc<Mutex<Vec<Step>>>,
    pub outcomes: Mutex<Vec<(StepId, StepResult, String)>>,
    /// The intent of this kind cannot be written.
    pub failing: Option<StepKind>,
    /// Runs when the intent of this kind is submitted, before any command.
    pub hook: Option<Hook>,
}

impl Journal {
    pub fn kinds(&self) -> Vec<StepKind> {
        self.steps.lock().unwrap().iter().map(Step::kind).collect()
    }

    pub fn results(&self) -> Vec<StepResult> {
        let outcomes = self.outcomes.lock().unwrap();
        outcomes.iter().map(|(_, result, _)| *result).collect()
    }

    /// Everything it was given, as text.
    pub fn text(&self) -> String {
        format!("{:?} {:?}", self.steps, self.outcomes)
    }
}

impl IntentJournal for Journal {
    fn step_intent(
        &self,
        intent: Intent,
    ) -> (
        StepId,
        impl Future<Output = Result<(), JournalError>> + Send,
    ) {
        let kind = intent.step.kind();
        let mut steps = self.steps.lock().unwrap();
        let written = if self.failing == Some(kind) {
            Err(JournalError("the disk is full".into()))
        } else {
            steps.push(intent.step);
            Ok(())
        };
        if let Some((at, hook)) = &self.hook
            && *at == kind
        {
            hook();
        }
        (StepId(steps.len() as u64), std::future::ready(written))
    }

    fn step_outcome(
        &self,
        step: StepId,
        result: StepResult,
        reported: &str,
    ) -> impl Future<Output = Result<(), JournalError>> + Send {
        self.outcomes
            .lock()
            .unwrap()
            .push((step, result, reported.to_string()));
        std::future::ready(Ok(()))
    }
}
