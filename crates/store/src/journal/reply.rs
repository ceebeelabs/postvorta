//! A worker's answer, as a future that needs no particular runtime.

use std::future::Future;
use std::pin::{Pin, pin};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};

use postvorta_model::JournalError;

struct State<T> {
    result: Option<T>,
    waker: Option<Waker>,
}

/// Resolves once the answer is given.
pub struct Pending<T>(Arc<Mutex<State<T>>>);

/// Resolves to `Ok` only once the record is written and synced.
pub type Written = Pending<Result<(), JournalError>>;

/// The answering end. Dropped without an answer, it gives `unanswered`.
pub(crate) struct Reply<T> {
    state: Arc<Mutex<State<T>>>,
    unanswered: fn() -> T,
}

pub(crate) fn pair<T>(unanswered: fn() -> T) -> (Reply<T>, Pending<T>) {
    let state = Arc::new(Mutex::new(State {
        result: None,
        waker: None,
    }));
    let reply = Reply {
        state: state.clone(),
        unanswered,
    };
    (reply, Pending(state))
}

impl<T> Reply<T> {
    pub fn send(self, result: T) {
        self.set(result);
    }

    /// The first answer stands.
    fn set(&self, result: T) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.result.is_none() {
            state.result = Some(result);
            if let Some(waker) = state.waker.take() {
                waker.wake();
            }
        }
    }
}

impl<T> Drop for Reply<T> {
    fn drop(&mut self) {
        self.set((self.unanswered)());
    }
}

impl<T: Clone> Future for Pending<T> {
    type Output = T;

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

struct Unpark(Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

impl<T: Clone> Pending<T> {
    /// Blocks until the answer is given; not for an async executor's thread.
    pub fn wait(self) -> T {
        let waker = Waker::from(Arc::new(Unpark(thread::current())));
        let mut context = Context::from_waker(&waker);
        let mut pending = pin!(self);
        loop {
            match pending.as_mut().poll(&mut context) {
                Poll::Ready(result) => return result,
                Poll::Pending => thread::park(),
            }
        }
    }
}
