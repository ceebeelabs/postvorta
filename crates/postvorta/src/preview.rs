//! The preview of the last committed frame (ADR 0031; docs/07-architecture.md,
//! sections 4 and 5).
//!
//! It is made on a thread of its own from the committed file, one frame at a
//! time and the latest only: a frame submitted while another is being made
//! replaces any frame still waiting. [`Previews::submit`] never waits for the
//! thread, and [`Previews::shown`] never waits for more than a swap, so
//! neither the capture path nor a client can be held up by a slow preview.
//! The picture is held in memory and written nowhere.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;

use postvorta_fits::preview as reduce;

/// A frame to make a preview of.
struct Job {
    frame: String,
    path: PathBuf,
    /// The generation at submission; see [`Previews::clear`].
    generation: u64,
}

/// A made picture.
#[derive(Clone, Debug)]
pub(crate) struct Made {
    pub png: Arc<[u8]>,
    /// The frame is color; the picture is gray (ADR 0031).
    pub color: bool,
}

/// What is held of the last preview.
#[derive(Clone, Debug)]
pub(crate) struct Shown {
    pub frame: String,
    pub made: Result<Made, String>,
}

/// Makes a picture from the committed file at a path.
type Make = dyn Fn(&Path) -> Result<Made, String> + Send + Sync;

#[derive(Default)]
struct State {
    waiting: Option<Job>,
    closed: bool,
    /// Counts the clears; a picture made for an older one is dropped.
    generation: u64,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    held: Mutex<Option<Shown>>,
    make: Box<Make>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Ends the thread when the last handle is dropped.
struct Ends(Arc<Shared>);

impl Drop for Ends {
    fn drop(&mut self) {
        locked(&self.0.state).closed = true;
        self.0.wake.notify_all();
    }
}

/// A handle on the preview thread and what it holds. Clones share both.
#[derive(Clone)]
pub(crate) struct Previews(Arc<Ends>);

impl Previews {
    /// Starts the thread, which makes each picture with `make`.
    pub(crate) fn with(
        make: impl Fn(&Path) -> Result<Made, String> + Send + Sync + 'static,
    ) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::default(),
            wake: Condvar::new(),
            held: Mutex::new(None),
            make: Box::new(make),
        });
        let worker = shared.clone();
        let started = thread::Builder::new()
            .name("preview".into())
            .spawn(move || work(&worker));
        if let Err(error) = started {
            // No preview then; nothing else depends on it.
            *locked(&shared.held) = Some(Shown {
                frame: String::new(),
                made: Err(format!("the preview thread could not start: {error}")),
            });
        }
        Self(Arc::new(Ends(shared)))
    }

    /// The real one: gray, 8-bit PNG.
    pub(crate) fn new() -> Self {
        Self::with(make)
    }

    /// Asks for the preview of the committed file at `path`. Does not wait.
    pub(crate) fn submit(&self, frame: String, path: PathBuf) {
        let shared = &self.0.0;
        let mut state = locked(&shared.state);
        let generation = state.generation;
        state.waiting = Some(Job {
            frame,
            path,
            generation,
        });
        drop(state);
        shared.wake.notify_one();
    }

    /// Forgets the held preview and any frame waiting, for a session that
    /// opens: the last frame of the one before is not this session's. A
    /// picture still being made for an earlier frame is dropped when done.
    pub(crate) fn clear(&self) {
        let shared = &self.0.0;
        let mut state = locked(&shared.state);
        state.generation += 1;
        state.waiting = None;
        *locked(&shared.held) = None;
    }

    /// The last preview made, or why there is none for the last frame.
    pub(crate) fn shown(&self) -> Option<Shown> {
        locked(&self.0.0.held).clone()
    }

    /// The picture of `frame`, if it is the one held.
    pub(crate) fn png(&self, frame: &str) -> Option<Arc<[u8]>> {
        let shown = self.shown()?;
        match shown.made {
            Ok(made) if shown.frame == frame => Some(made.png),
            _ => None,
        }
    }
}

fn work(shared: &Shared) {
    loop {
        let job = {
            let mut state = locked(&shared.state);
            loop {
                if state.closed {
                    return;
                }
                if let Some(job) = state.waiting.take() {
                    break job;
                }
                state = shared
                    .wake
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };
        let made = (shared.make)(&job.path);
        // The state lock is held through publication, and `clear` takes the
        // locks in the same order, so a clear cannot fall between the check
        // and the swap.
        let state = locked(&shared.state);
        let mut held = locked(&shared.held);
        if job.generation == state.generation {
            *held = Some(Shown {
                frame: job.frame,
                made,
            });
        }
    }
}

/// Reads the committed file at `path`, reduces and stretches it, and encodes
/// the PNG. The file is only read.
fn make(path: &Path) -> Result<Made, String> {
    let bytes =
        std::fs::read(path).map_err(|error| format!("the frame cannot be read: {error}"))?;
    let preview = reduce(&bytes).map_err(|error| error.to_string())?;
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, preview.width, preview.height);
    encoder.set_color(png::ColorType::Grayscale);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder
        .write_header()
        .map_err(|error| format!("the PNG could not be written: {error}"))?;
    writer
        .write_image_data(&preview.pixels)
        .map_err(|error| format!("the PNG could not be written: {error}"))?;
    writer
        .finish()
        .map_err(|error| format!("the PNG could not be written: {error}"))?;
    Ok(Made {
        png: png.into(),
        color: preview.color,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use super::*;

    /// The block means of the frame in `crates/fits/tests/preview.rs`.
    const MEANS: [u16; 8] = [1000, 1010, 990, 1000, 1005, 995, 1000, 5000];
    /// What `crates/fits/tests/preview.rs` works out for them.
    const PIXELS: [u8; 8] = [64, 84, 38, 64, 75, 51, 64, 251];

    /// A 16 × 8 file of the shape Postvorta writes, as far as the preview
    /// reads it, from invented values: the header's cards padded to 80
    /// bytes, then the data, big-endian and offset by 32768, in whole blocks.
    fn frame(pattern: Option<&str>) -> Vec<u8> {
        let mut cards = vec![
            "SIMPLE  =                    T".to_owned(),
            "BITPIX  =                   16".to_owned(),
            "NAXIS   =                    2".to_owned(),
            "NAXIS1  =                   16".to_owned(),
            "NAXIS2  =                    8".to_owned(),
            "BZERO   =                32768".to_owned(),
            "BSCALE  =                    1".to_owned(),
        ];
        cards.extend(pattern.map(|name| format!("BAYERPAT= '{name}'")));
        cards.push("END".to_owned());
        let mut bytes = Vec::new();
        for card in cards {
            bytes.extend_from_slice(format!("{card:<80}").as_bytes());
        }
        bytes.resize(2880, b' ');
        for y in 0..8_usize {
            for x in 0..16_usize {
                let value = i32::from(MEANS[y / 4 * 4 + x / 4]) - 32768;
                bytes.extend_from_slice(&(value as i16).to_be_bytes());
            }
        }
        bytes.resize(5760, 0);
        bytes
    }

    fn decode(png: &[u8]) -> (png::OutputInfo, Vec<u8>) {
        let mut reader = png::Decoder::new(std::io::Cursor::new(png))
            .read_info()
            .unwrap();
        let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut pixels).unwrap();
        pixels.truncate(info.buffer_size());
        (info, pixels)
    }

    fn written(name: &str, bytes: &[u8]) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("postvorta-preview-{name}-{}", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        path
    }

    /// Origin of `tests/fixtures/preview-golden.png`: made by this code from
    /// [`frame`] and kept. Its pixels are [`PIXELS`], whose median byte and
    /// one other were worked out by hand in the `fits` crate's test; the
    /// test compares what is decoded from it and from a new one, so a change
    /// of the PNG encoder's bytes alone does not fail it.
    #[test]
    fn the_preview_is_a_golden_gray_png() {
        let path = written("golden", &frame(None));
        let made = make(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(!made.color);
        let (info, pixels) = decode(&made.png);
        assert_eq!((info.width, info.height), (4, 2));
        assert_eq!(info.color_type, png::ColorType::Grayscale);
        assert_eq!(info.bit_depth, png::BitDepth::Eight);
        assert_eq!(pixels, PIXELS);

        let golden = include_bytes!("../tests/fixtures/preview-golden.png");
        let (info, pixels) = decode(golden);
        assert_eq!((info.width, info.height), (4, 2));
        assert_eq!(info.color_type, png::ColorType::Grayscale);
        assert_eq!(info.bit_depth, png::BitDepth::Eight);
        assert_eq!(pixels, PIXELS);
    }

    #[test]
    fn a_color_frame_is_a_gray_png_that_says_it_is_color() {
        let path = written("color", &frame(Some("RGGB")));
        let made = make(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(made.color);
        let (info, pixels) = decode(&made.png);
        assert_eq!(info.color_type, png::ColorType::Grayscale);
        assert_eq!(pixels, PIXELS);
    }

    #[test]
    fn the_file_is_only_read() {
        let bytes = frame(None);
        let path = written("read", &bytes);
        make(&path).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_file_that_cannot_be_read_says_so() {
        let missing = std::env::temp_dir().join("postvorta-preview-missing");
        let said = make(&missing).unwrap_err();
        assert!(said.starts_with("the frame cannot be read"), "{said}");
    }

    fn until(what: &str, done: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < end, "{what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// A slow preview holds nothing up: asking for more, and looking at what
    /// is held, take no time while one is being made, and only the latest of
    /// the frames that came meanwhile is made.
    #[test]
    fn a_slow_preview_never_holds_up_the_asker_and_only_the_latest_is_made() {
        let (started, begun) = mpsc::channel::<String>();
        let (release, held) = mpsc::channel::<()>();
        let held = Mutex::new(held);
        let previews = Previews::with(move |path| {
            started.send(path.display().to_string()).unwrap();
            held.lock().unwrap().recv().unwrap();
            Ok(Made {
                png: Arc::from(path.display().to_string().into_bytes()),
                color: false,
            })
        });
        previews.submit("f1".into(), "one".into());
        assert_eq!(begun.recv_timeout(Duration::from_secs(20)).unwrap(), "one");

        // The thread is now stuck in the first. Nothing here waits for it.
        let before = Instant::now();
        for number in 2..=100 {
            previews.submit(format!("f{number}"), format!("n{number}").into());
            assert!(previews.shown().is_none());
        }
        assert!(before.elapsed() < Duration::from_secs(2));

        release.send(()).unwrap();
        // The first is made, then only the last that came.
        assert_eq!(begun.recv_timeout(Duration::from_secs(20)).unwrap(), "n100");
        release.send(()).unwrap();
        until("the latest is held", || previews.png("f100").is_some());
        assert_eq!(&*previews.png("f100").unwrap(), b"n100");
        assert!(previews.png("f1").is_none());
        assert!(begun.try_recv().is_err());
    }

    #[test]
    fn a_cleared_preview_is_gone_and_one_in_the_making_is_dropped() {
        let (started, begun) = mpsc::channel::<()>();
        let (release, held) = mpsc::channel::<()>();
        let held = Mutex::new(held);
        let previews = Previews::with(move |_| {
            started.send(()).unwrap();
            held.lock().unwrap().recv().unwrap();
            Ok(Made {
                png: Arc::from(b"x".to_vec()),
                color: false,
            })
        });
        previews.submit("old".into(), "x".into());
        begun.recv_timeout(Duration::from_secs(20)).unwrap();
        previews.clear();
        release.send(()).unwrap();
        previews.submit("new".into(), "y".into());
        begun.recv_timeout(Duration::from_secs(20)).unwrap();
        release.send(()).unwrap();
        until("the new one is held", || previews.png("new").is_some());
        assert!(previews.png("old").is_none());
        previews.clear();
        assert!(previews.shown().is_none());
    }

    #[test]
    fn a_failed_preview_is_held_as_failed_for_that_frame() {
        let previews = Previews::with(|_| Err("no".to_owned()));
        previews.submit("f1".into(), "x".into());
        until("the failure is held", || previews.shown().is_some());
        let shown = previews.shown().unwrap();
        assert_eq!(
            (shown.frame.as_str(), shown.made.unwrap_err().as_str()),
            ("f1", "no")
        );
        assert!(previews.png("f1").is_none());
    }
}
