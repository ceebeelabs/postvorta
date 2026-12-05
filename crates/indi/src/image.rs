//! The image connection (ADR 0005): a second connection, on its own thread
//! with a blocking socket (ADR 0030), that asks for one camera's `CCD1` BLOB
//! and decodes it into a [`FrameSink`] as it arrives.
//!
//! The server also sends the camera's other messages here (docs/01-indi.md,
//! "Subscribing"). They are read and dropped. Nothing is shared with the
//! control connection, and nothing here can command a device.
//!
//! An image goes to the sink that [`ImageStream::expect`] armed, and otherwise
//! to one from [`UnclaimedImages`]. Which exposure an image belongs to is not
//! in the stream: whoever arms a sink must know that no earlier image is still
//! on its way.
//!
//! The buffers are fixed in size, whatever the size of the image: one for what
//! is read, one for what it decodes to and one tag.

mod base64;
mod tags;

use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use postvorta_model::{FrameSink, SinkError, UnclaimedImages};
use tokio::sync::oneshot;

use crate::client::ConnectError;
use crate::command::escape;
use base64::Base64;
use tags::{Tag, Tags};

/// The primary chip's image property.
const PROPERTY: &str = "CCD1";
/// The only format taken: FITS without compression.
const FORMAT: &str = ".fits";
/// The most bytes read at once, and so the most decoded at once.
const BUFFER: usize = 64 * 1024;
/// Names our `pingRequest`, so that its reply is known.
const PING: &str = "postvorta-image";

type Done = oneshot::Sender<Result<(), SinkError>>;

/// A sink waiting for the next image.
struct Armed {
    sink: Box<dyn FrameSink>,
    done: Done,
}

#[derive(Default)]
struct Slot {
    armed: Option<Armed>,
    /// Why nothing more will arrive.
    lost: Option<String>,
    /// The handle was dropped.
    closing: bool,
}

/// What the handle and the thread share. The lock is never held while a sink
/// is called.
struct Shared {
    slot: Mutex<Slot>,
    unclaimed: Arc<dyn UnclaimedImages>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Slot> {
        // Every change is complete before anything that could panic.
        self.slot.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Why [`ImageStream::expect`] did not take a sink. The sink comes back, so
/// that the caller can fail it on a thread that may block.
pub struct Unarmed {
    pub sink: Box<dyn FrameSink>,
    pub reason: String,
}

/// How the delivery into an armed sink ends.
pub struct Delivery(oneshot::Receiver<Result<(), SinkError>>);

impl Delivery {
    /// `Ok` once the sink's `finish` returned `Ok`: the whole image, of the
    /// stated size, in an element that closed. It does not by itself mean that
    /// a frame is saved. This has no deadline of its own.
    pub async fn finished(self) -> Result<(), SinkError> {
        self.0.await.unwrap_or_else(|_| {
            Err(SinkError(
                "the sink was withdrawn or its thread stopped".to_string(),
            ))
        })
    }
}

/// One image connection. Dropping it closes the connection, which fails an
/// armed sink and a delivery that is under way. There is no automatic
/// reconnect.
pub struct ImageStream {
    shared: Arc<Shared>,
    socket: TcpStream,
}

impl ImageStream {
    /// Connects, enables the `CCD1` BLOB of `device` alone and waits, within
    /// `within`, for the server to answer a `pingRequest` sent after that, so
    /// that an exposure sent once this returns cannot be answered before the
    /// server knows to send its image here.
    ///
    /// This call blocks: keep it off an async executor's threads.
    pub fn open(
        server: SocketAddr,
        device: &str,
        unclaimed: Arc<dyn UnclaimedImages>,
        within: Duration,
    ) -> Result<Self, ConnectError> {
        let failed = |why: String| ConnectError(format!("cannot open the image connection: {why}"));
        let io = |e: std::io::Error| failed(e.to_string());
        let started = Instant::now();
        let left = || {
            within
                .checked_sub(started.elapsed())
                .filter(|left| !left.is_zero())
                .ok_or_else(|| failed("the deadline passed".to_string()))
        };
        let mut socket = TcpStream::connect_timeout(&server, left()?).map_err(io)?;
        let name = escape(device);
        let asking = format!(
            "<getProperties version='1.7' device='{name}'/>\n\
             <enableBLOB device='{name}' name='{PROPERTY}'>Only</enableBLOB>\n\
             <pingRequest uid='{PING}'/>\n"
        );
        socket.set_write_timeout(Some(left()?)).map_err(io)?;
        socket.write_all(asking.as_bytes()).map_err(io)?;

        let shared = Arc::new(Shared {
            slot: Mutex::default(),
            unclaimed,
        });
        let reading = socket.try_clone().map_err(io)?;
        let (ready, answered) = mpsc::channel();
        let device = device.to_string();
        let on_thread = Arc::clone(&shared);
        thread::Builder::new()
            .name("indi-image".to_string())
            .spawn(move || {
                let input = BufReader::with_capacity(BUFFER, &reading);
                run(input, &device, &on_thread, &ready);
                // The server must not go on queueing for a reader that is gone.
                let _ = reading.shutdown(Shutdown::Both);
            })
            .map_err(io)?;
        let stream = Self { shared, socket };
        if answered.recv_timeout(left()?).is_err() {
            let why = stream.lost_because();
            return Err(failed(why.unwrap_or_else(|| {
                "the server did not answer in time".to_string()
            })));
        }
        Ok(stream)
    }

    /// Arms `sink` for the next image to start. Refused if the connection is
    /// lost or a sink is already waiting.
    pub fn expect(&self, sink: Box<dyn FrameSink>) -> Result<Delivery, Unarmed> {
        let mut slot = self.shared.lock();
        let refused = if slot.lost.is_some() {
            Some("the image connection is lost")
        } else if slot.armed.is_some() {
            Some("a sink is already waiting for an image")
        } else {
            None
        };
        if let Some(reason) = refused {
            let reason = reason.to_string();
            return Err(Unarmed { sink, reason });
        }
        let (done, delivery) = oneshot::channel();
        slot.armed = Some(Armed { sink, done });
        Ok(Delivery(delivery))
    }

    /// Takes back a sink no image has started into. `None` if there is none:
    /// its delivery has begun or ended. An image that arrives later is
    /// unclaimed.
    pub fn withdraw(&self) -> Option<Box<dyn FrameSink>> {
        self.shared.lock().armed.take().map(|armed| armed.sink)
    }

    /// Why the connection was lost, if it was.
    pub fn lost_because(&self) -> Option<String> {
        self.shared.lock().lost.clone()
    }
}

impl Drop for ImageStream {
    fn drop(&mut self) {
        self.shared.lock().closing = true;
        // Wakes the thread, which fails what is left and ends.
        let _ = self.socket.shutdown(Shutdown::Both);
    }
}

/// One image on its way into a sink.
struct Image {
    /// `None` once the delivery has failed: the rest is read and dropped.
    sink: Option<Box<dyn FrameSink>>,
    /// `None` for an unclaimed image.
    done: Option<Done>,
    size: u64,
    received: u64,
    base64: Base64,
    decoded: Vec<u8>,
}

impl Image {
    fn answer(&mut self, result: Result<(), SinkError>) {
        if let Some(done) = self.done.take() {
            // The caller may have stopped waiting.
            let _ = done.send(result);
        }
    }

    /// A failure found here: the sink is told.
    fn fail(&mut self, why: &str) {
        if let Some(mut sink) = self.sink.take() {
            sink.fail(why);
            self.answer(Err(SinkError(why.to_string())));
        }
    }

    /// The sink's own failure: it is not called again.
    fn refused(&mut self, error: SinkError) {
        self.sink = None;
        self.answer(Err(error));
    }

    fn take(&mut self, content: &[u8]) {
        if self.sink.is_none() {
            return;
        }
        self.decoded.clear();
        if let Err(why) = self.base64.decode(content, &mut self.decoded) {
            return self.fail(why);
        }
        self.received += self.decoded.len() as u64;
        if self.received > self.size {
            return self.fail("the image is longer than its stated size");
        }
        if let Some(sink) = &mut self.sink
            && !self.decoded.is_empty()
            && let Err(error) = sink.write(&self.decoded)
        {
            self.refused(error);
        }
    }

    /// The element closed.
    fn finish(mut self) {
        if !self.base64.is_complete() {
            return self.fail("the image's base64 is cut off");
        }
        if self.received != self.size {
            return self.fail("the image is shorter than its stated size");
        }
        if let Some(mut sink) = self.sink.take() {
            let result = sink.finish();
            self.answer(result);
        }
    }
}

/// The sink for an image that is starting, already told of its size or of what
/// is wrong with it.
fn start(shared: &Shared, size: Option<u64>, format: Option<&str>) -> Option<Image> {
    // Its own statement: the lock is not held while a sink is made.
    let armed = shared.lock().armed.take();
    let (sink, done) = match armed {
        Some(Armed { sink, done }) => (sink, Some(done)),
        // Whoever refuses to give a sink knows that it did.
        None => (shared.unclaimed.sink().ok()?, None),
    };
    let mut image = Image {
        sink: Some(sink),
        done,
        size: size.unwrap_or(0),
        received: 0,
        base64: Base64::default(),
        // What one buffer of base64 and an unfinished group decode to.
        decoded: Vec::with_capacity(BUFFER / 4 * 3 + 3),
    };
    if size.is_none() {
        image.fail("the image's size could not be read");
    } else if format != Some(FORMAT) {
        image.fail("the image is not uncompressed FITS");
    } else if let Some(sink) = &mut image.sink
        && let Err(error) = sink.begin(image.size)
    {
        image.refused(error);
    }
    Some(image)
}

fn blank(text: &[u8]) -> bool {
    text.iter().all(u8::is_ascii_whitespace)
}

fn attribute<'a>(attributes: &'a [(String, String)], name: &str) -> Option<&'a str> {
    attributes
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v.as_str())
}

/// The next tag where no character data belongs.
fn bare<R: BufRead>(tags: &mut Tags<R>) -> Result<Option<Tag>, String> {
    let mut stray = false;
    let tag = tags.next(&mut |text| stray |= !blank(text))?;
    if stray {
        return Err("character data where none belongs".to_string());
    }
    Ok(tag)
}

fn ended_inside() -> String {
    "the stream ended inside an element".to_string()
}

/// Reads and drops the rest of an element called `name`.
fn skip<R: BufRead>(tags: &mut Tags<R>, name: &str) -> Result<(), String> {
    let mut depth = 1_u64;
    loop {
        match tags.next(&mut |_| {})?.ok_or_else(ended_inside)? {
            // It would mean that an element before it never closed.
            Tag::Start { name, .. } if name == "setBLOBVector" => {
                return Err("an image inside another element".to_string());
            }
            Tag::Start { empty, .. } => depth += u64::from(!empty),
            Tag::End(end) => {
                depth -= 1;
                if depth == 0 {
                    return if end == name {
                        Ok(())
                    } else {
                        Err("an end tag does not match".to_string())
                    };
                }
            }
        }
    }
}

/// The inside of the camera's `setBLOBVector`. `image` holds the delivery until
/// the vector has closed, so that the caller can fail it.
fn vector<R: BufRead>(
    tags: &mut Tags<R>,
    shared: &Shared,
    image: &mut Option<Image>,
) -> Result<(), String> {
    let mut member = false;
    loop {
        match bare(tags)?.ok_or_else(ended_inside)? {
            Tag::Start {
                name,
                attributes,
                empty,
            } if name == "oneBLOB"
                && attribute(&attributes, "name") == Some(PROPERTY)
                && !member =>
            {
                member = true;
                let size = attribute(&attributes, "size").and_then(|s| s.parse::<u64>().ok());
                // A size of zero carries no image, only the vector's state.
                if size != Some(0) {
                    *image = start(shared, size, attribute(&attributes, "format"));
                }
                if empty {
                    continue;
                }
                let mut stray = false;
                let end = tags.next(&mut |content| match image {
                    Some(image) => image.take(content),
                    // Dropped: there is no sink, or no image was announced.
                    None => stray |= size == Some(0) && !blank(content),
                })?;
                if stray || end.ok_or_else(ended_inside)? != Tag::End("oneBLOB".to_string()) {
                    return Err("a BLOB is not as it was announced".to_string());
                }
            }
            Tag::End(name) if name == "setBLOBVector" => {
                if let Some(image) = image.take() {
                    image.finish();
                }
                return Ok(());
            }
            _ => return Err("an image vector holds something unexpected".to_string()),
        }
    }
}

/// Reads until the stream ends or cannot be followed, and says why.
fn follow<R: BufRead>(
    input: R,
    device: &str,
    shared: &Shared,
    ready: &mpsc::Sender<()>,
    image: &mut Option<Image>,
) -> Result<std::convert::Infallible, String> {
    let mut tags = Tags::new(input);
    loop {
        let tag = bare(&mut tags)?.ok_or("the server closed the connection")?;
        let Tag::Start {
            name,
            attributes,
            empty,
        } = tag
        else {
            return Err("an end tag without its start".to_string());
        };
        if name == "pingReply" && attribute(&attributes, "uid") == Some(PING) {
            // Nobody waits any more if `open` gave up.
            let _ = ready.send(());
        }
        if empty {
            continue;
        }
        if name == "setBLOBVector"
            && attribute(&attributes, "device") == Some(device)
            && attribute(&attributes, "name") == Some(PROPERTY)
        {
            vector(&mut tags, shared, image)?;
        } else {
            skip(&mut tags, &name)?;
        }
    }
}

/// The thread's work. However it ends, no sink is left waiting.
fn run<R: BufRead>(input: R, device: &str, shared: &Shared, ready: &mpsc::Sender<()>) {
    /// Marks the connection lost even if a sink panics.
    struct Ended<'a>(&'a Shared);
    impl Drop for Ended<'_> {
        fn drop(&mut self) {
            let mut slot = self.0.lock();
            slot.lost
                .get_or_insert_with(|| "the image thread stopped".to_string());
            slot.armed = None;
        }
    }
    let _ended = Ended(shared);

    let mut image = None;
    let Err(why) = follow(input, device, shared, ready, &mut image);
    let (why, armed) = {
        let mut slot = shared.lock();
        let why = if slot.closing {
            "the image connection was closed".to_string()
        } else {
            why
        };
        slot.lost = Some(why.clone());
        (why, slot.armed.take())
    };
    if let Some(mut image) = image {
        image.fail(&why);
    }
    if let Some(Armed { mut sink, done }) = armed {
        sink.fail(&why);
        let _ = done.send(Err(SinkError(why)));
    }
}

#[cfg(test)]
mod tests;
