//! The writer thread's answer, as a future that needs no particular runtime.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, Waker};

use postvorta_model::JournalError;

#[derive(Default)]
struct State {
    result: Option<Result<(), JournalError>>,
    waker: Option<Waker>,
}

/// Resolves to `Ok` only once the record is written and synced.
pub struct Written(Arc<Mutex<State>>);

/// The writer's end. Dropped without an answer, it answers with an error.
pub(super) struct Reply(Arc<Mutex<State>>);

pub(super) fn pair() -> (Reply, Written) {
    let state = Arc::new(Mutex::new(State::default()));
    (Reply(state.clone()), Written(state))
}

impl Reply {
    pub fn send(self, result: Result<(), JournalError>) {
        self.set(result);
    }

    /// The first answer stands.
    fn set(&self, result: Result<(), JournalError>) {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if state.result.is_none() {
            state.result = Some(result);
            if let Some(waker) = state.waker.take() {
                waker.wake();
            }
        }
    }
}

impl Drop for Reply {
    fn drop(&mut self) {
        self.set(Err(JournalError("the journal writer stopped".into())));
    }
}

impl Future for Written {
    type Output = Result<(), JournalError>;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match &state.result {
            Some(result) => Poll::Ready(result.clone()),
            None => {
                state.waker = Some(context.waker().clone());
                Poll::Pending
            }
        }
    }
}
