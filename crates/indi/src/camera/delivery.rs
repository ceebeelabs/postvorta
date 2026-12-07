//! Waiting for an exposure to start and for its image, which the image
//! connection gives no deadline.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use postvorta_model::{FrameSink, Outcome, SinkError};
use tokio::time::{Instant, sleep, sleep_until};

use super::{EXPOSURE, IndiCamera, lock};
use crate::connection::wait_for;

const NO_IMAGE: &str = "no image arrived in time";

/// How far a delivery has got.
#[derive(Clone, Copy)]
struct State {
    started: bool,
    /// A call of the sink has not returned.
    in_sink: bool,
    /// The sink's `fail` has been called.
    failing: bool,
    moved: Instant,
}

#[derive(Clone)]
pub(super) struct Progress(Arc<Mutex<State>>);

impl Default for Progress {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(State {
            started: false,
            in_sink: false,
            failing: false,
            moved: Instant::now(),
        })))
    }
}

/// A sink that notes how far its delivery has got.
pub(super) struct Tracked {
    sink: Box<dyn FrameSink>,
    progress: Progress,
}

impl Tracked {
    pub fn new(sink: Box<dyn FrameSink>, progress: Progress) -> Self {
        Self { sink, progress }
    }

    fn call<T>(&mut self, call: impl FnOnce(&mut dyn FrameSink) -> T) -> T {
        {
            let mut state = lock(&self.progress.0);
            state.started = true;
            state.in_sink = true;
        }
        let result = call(self.sink.as_mut());
        let mut state = lock(&self.progress.0);
        state.in_sink = false;
        state.moved = Instant::now();
        result
    }
}

impl FrameSink for Tracked {
    fn begin(&mut self, length: u64) -> Result<(), SinkError> {
        self.call(|sink| sink.begin(length))
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), SinkError> {
        self.call(|sink| sink.write(bytes))
    }

    fn finish(&mut self) -> Result<(), SinkError> {
        self.call(|sink| sink.finish())
    }

    fn fail(&mut self, reason: &str) {
        {
            let mut state = lock(&self.progress.0);
            state.failing = true;
            state.moved = Instant::now();
        }
        self.sink.fail(reason);
    }
}

/// Fails a sink on a thread that may block.
pub(super) fn fail_aside(mut sink: Box<dyn FrameSink>, why: String) {
    thread::spawn(move || sink.fail(&why));
}

impl IndiCamera {
    /// What a delivery that ended makes of its exposure. One that failed
    /// before its image started leaves that image owed.
    pub(super) fn delivered(&self, result: Result<(), SinkError>, progress: &Progress) -> Outcome {
        if result.is_ok() || lock(&progress.0).started {
            self.settle();
        }
        match result {
            Ok(()) => Outcome::Done,
            Err(error) => {
                // A sink that panicked leaves the socket open until the
                // stream is dropped.
                self.close_images();
                Outcome::Failed(format!("the image was not delivered: {}", error.0))
            }
        }
    }

    /// Ends when an exposure sent at `sent` is overdue, saying which wait
    /// ran out. The camera acknowledges its start by reporting it Busy, or
    /// by its image beginning to arrive; an answer ends the wait too, and is
    /// the caller's to watch. From the acknowledgment the exposure has its
    /// own time and the download's deadline to be answered or delivered.
    pub(super) async fn overdue(
        &self,
        sent: Instant,
        exposure: Duration,
        progress: &Progress,
    ) -> &'static str {
        let start_by = sent + self.deadlines.start;
        let device = self.handle.device();
        let busy = wait_for(&self.handle, start_by, |s| {
            s.acknowledged(device, EXPOSURE.0)
        });
        if busy.await.is_none() {
            sleep_until(start_by).await;
            if !lock(&progress.0).started {
                return "the camera did not acknowledge the exposure's start in time";
            }
        }
        sleep(exposure + self.deadlines.download).await;
        NO_IMAGE
    }

    /// Waits for the image for as long as it keeps coming: the deadline for
    /// each step runs from `from` or from the sink's last call. The wait for
    /// an image not yet started also ends when an abort numbered above
    /// `sent_after` is confirmed.
    pub(super) async fn await_image(
        &self,
        mut finished: Pin<&mut impl Future<Output = Result<(), SinkError>>>,
        mut from: Instant,
        progress: &Progress,
        sent_after: u64,
    ) -> Outcome {
        let mut confirmed = self.confirmed.subscribe();
        let mut listening = true;
        // The stream had already taken the sink when its deadline passed.
        let mut taken = false;
        loop {
            let moved = lock(&progress.0).moved;
            let limit = from.max(moved) + self.deadlines.download;
            tokio::select! {
                biased;
                delivered = &mut finished => return self.delivered(delivered, progress),
                () = async {
                    // The sender lives as long as the camera.
                    let _ = confirmed.wait_for(|number| *number > sent_after).await;
                }, if listening => {
                    if self.withdraw("the exposure was aborted") {
                        self.settle();
                        return Outcome::Failed("the exposure was aborted".to_string());
                    }
                    // It has started: a whole one is still taken.
                    listening = false;
                    continue;
                }
                () = sleep_until(limit) => {}
            }
            let state = *lock(&progress.0);
            if from.max(state.moved) + self.deadlines.download > Instant::now() {
                continue;
            }
            if !state.started {
                if !state.failing && self.withdraw(NO_IMAGE) {
                    return Outcome::Unknown(NO_IMAGE.to_string());
                }
                // The stream has the sink: it gets one more deadline to call
                // it, unless it has already failed it.
                if !state.failing && !taken {
                    taken = true;
                    from = Instant::now();
                    continue;
                }
                // The image stays owed.
                self.close_images();
                return Outcome::Unknown(
                    "the delivery did not start, and its sink has not returned".to_string(),
                );
            } else if state.in_sink {
                // Closing the connection would not stop the sink's call.
                self.settle();
                return Outcome::Unknown(
                    "the image is still being taken in by its sink".to_string(),
                );
            } else {
                self.settle();
                self.close_images();
                return Outcome::Unknown(
                    "the image stopped arriving: the image connection was closed".to_string(),
                );
            }
        }
    }
}
