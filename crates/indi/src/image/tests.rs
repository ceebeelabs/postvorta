//! The reader on hand-written streams, in the layout of INDI v2.2.6
//! (`libs/indicore/indiuserio.c` and the server's serialization). The values
//! are invented.

use std::io::{self, Read};
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

const DEVICE: &str = "A & B";

#[derive(Debug, Default)]
struct Log {
    begun: Vec<u64>,
    bytes: Vec<u8>,
    finished: u32,
    failed: Vec<String>,
}

#[derive(Clone, Default)]
struct Recorder {
    log: Arc<Mutex<Log>>,
    /// Which call returns an error.
    refuses: Option<&'static str>,
}

impl Recorder {
    fn result(&self, call: &'static str) -> Result<(), SinkError> {
        match self.refuses {
            Some(refused) if refused == call => Err(SinkError(format!("no {call}"))),
            _ => Ok(()),
        }
    }

    fn log(&self) -> MutexGuard<'_, Log> {
        self.log.lock().unwrap()
    }
}

impl FrameSink for Recorder {
    fn begin(&mut self, length: u64) -> Result<(), SinkError> {
        self.log().begun.push(length);
        self.result("begin")
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), SinkError> {
        self.log().bytes.extend_from_slice(bytes);
        self.result("write")
    }

    fn finish(&mut self) -> Result<(), SinkError> {
        self.log().finished += 1;
        self.result("finish")
    }

    fn fail(&mut self, reason: &str) {
        self.log().failed.push(reason.to_string());
    }
}

/// Hands each unclaimed image its own recorder.
#[derive(Default)]
struct Strays(Mutex<Vec<Recorder>>);

impl UnclaimedImages for Strays {
    fn sink(&self) -> Result<Box<dyn FrameSink>, SinkError> {
        let recorder = Recorder::default();
        self.0.lock().unwrap().push(recorder.clone());
        Ok(Box::new(recorder))
    }
}

struct Outcome {
    claimed: Recorder,
    result: Result<(), SinkError>,
    strays: Vec<Recorder>,
    lost: String,
}

/// Runs the reader over `stream`, `step` bytes at a time, with `claimed` armed.
fn read_into(stream: &str, step: usize, claimed: Recorder) -> Outcome {
    let strays = Arc::new(Strays::default());
    let shared = Shared {
        slot: Mutex::default(),
        unclaimed: strays.clone(),
    };
    let (done, mut delivery) = oneshot::channel();
    shared.lock().armed = Some(Armed {
        sink: Box::new(claimed.clone()),
        done,
    });
    let (ready, _answered) = mpsc::channel();
    let input = BufReader::with_capacity(step, stream.as_bytes());
    run(input, DEVICE, &shared, &ready);
    let lost = shared.lock().lost.clone().unwrap();
    let strays = strays.0.lock().unwrap().clone();
    Outcome {
        claimed,
        result: delivery.try_recv().unwrap(),
        strays,
        lost,
    }
}

fn read(stream: &str) -> Outcome {
    read_into(stream, BUFFER, Recorder::default())
}

fn element(size: &str, format: &str, content: &str) -> String {
    format!(
        "<setBLOBVector\n  device='A &amp; B'\n  name='CCD1'\n  state='Ok'\n>\n  \
         <oneBLOB\n    name='CCD1'\n    size='{size}'\n    format='{format}'>\n{content}\n  \
         </oneBLOB>\n</setBLOBVector>\n"
    )
}

/// `foobar`, on two lines.
fn good() -> String {
    element("6", ".fits", "Zm9v\nYmFy")
}

const CLOSED: &str = "the server closed the connection";

#[track_caller]
fn assert_delivered(outcome: &Outcome) {
    assert_eq!(outcome.result, Ok(()), "{}", outcome.lost);
    let log = outcome.claimed.log();
    assert_eq!(log.begun, [6]);
    assert_eq!(log.bytes, b"foobar");
    assert_eq!(log.finished, 1);
    assert!(log.failed.is_empty(), "{:?}", log.failed);
}

#[track_caller]
fn assert_failed(outcome: &Outcome, because: &str) {
    let error = outcome.result.clone().unwrap_err();
    assert!(error.0.contains(because), "{error:?}");
    let log = outcome.claimed.log();
    assert_eq!(log.finished, 0);
    assert_eq!(log.failed.len(), 1, "{:?}", log.failed);
    assert!(log.failed[0].contains(because), "{:?}", log.failed);
}

#[test]
fn an_image_is_found_among_other_messages_however_the_bytes_are_split() {
    let others = "<?xml version='1.0'?>\n<!-- <setBLOBVector ' -->\n\
        <pingReply uid='x'/>\n\
        <setNumberVector device='A &amp; B' name='CCD_TEMPERATURE' state='Ok'>\n  \
        <oneNumber name='V'>\n -10\n  </oneNumber>\n</setNumberVector>\n\
        <message device='A &amp; B' message='x > y \"<'/>\n\
        <setBLOBVector device='A &amp; B' name='CCD2'><oneBLOB name='CCD2' size='3' \
        format='.fits'>Zm9v</oneBLOB></setBLOBVector>\n\
        <setBLOBVector device='Other' name='CCD1'><oneBLOB name='CCD1' size='3' \
        format='.fits'>Zm9v</oneBLOB></setBLOBVector>\n";
    // Another property's and another device's images are dropped as well.
    let stream = format!("{others}{}<delProperty device='A &amp; B'/>\n", good());
    for step in 1..100 {
        let outcome = read_into(&stream, step, Recorder::default());
        assert_delivered(&outcome);
        assert!(outcome.strays.is_empty());
        assert_eq!(outcome.lost, CLOSED);
    }
}

#[test]
fn line_breaks_and_enclen_are_not_needed() {
    assert_delivered(&read(&element("6", ".fits", "Zm9vYmFy")));
    // The server prints double quotes; `enclen` is not read.
    assert_delivered(&read(
        "<setBLOBVector device=\"A &amp; B\" name=\"CCD1\"><oneBLOB name=\"CCD1\" size=\"6\" \
         enclen=\"999\" format=\".fits\">Zm9vYmFy</oneBLOB></setBLOBVector>",
    ));
}

#[test]
fn a_stream_that_ends_anywhere_before_the_vector_closes_fails_the_sink() {
    let whole = good();
    let closed = whole.trim_end().len();
    for end in 0..closed {
        let outcome = read(&whole[..end]);
        let log = outcome.claimed.log();
        assert!(outcome.result.is_err(), "{end}");
        assert_eq!((log.finished, log.failed.len()), (0, 1), "{end}");
    }
    assert_delivered(&read(&whole[..closed]));
}

#[test]
fn a_wrong_size_or_content_fails_the_sink_and_the_next_image_is_read() {
    for (size, format, content, because) in [
        ("7", ".fits", "Zm9vYmFy", "shorter than its stated size"),
        ("5", ".fits", "Zm9vYmFy", "longer than its stated size"),
        ("-1", ".fits", "Zm9vYmFy", "size could not be read"),
        ("many", ".fits", "Zm9vYmFy", "size could not be read"),
        ("6", ".fits.fz", "Zm9vYmFy", "not uncompressed FITS"),
        ("6", ".fits.z", "Zm9vYmFy", "not uncompressed FITS"),
        ("6", ".fits", "Zm9vYm!y", "not base64"),
        ("6", ".fits", "Zm9vYmFyZ", "cut off"),
        ("6", ".fits", "", "shorter than its stated size"),
    ] {
        let stream = element(size, format, content) + &good();
        for step in [1, 7, BUFFER] {
            let outcome = read_into(&stream, step, Recorder::default());
            assert_failed(&outcome, because);
            // The element closed, so the stream goes on.
            assert_eq!(outcome.lost, CLOSED);
            assert_eq!(outcome.strays.len(), 1);
            assert_eq!(outcome.strays[0].log().bytes, b"foobar");
            assert_eq!(outcome.strays[0].log().finished, 1);
        }
    }
}

#[test]
fn a_longer_image_never_reaches_the_sink_past_its_size() {
    for step in 1..20 {
        let outcome = read_into(
            &element("5", ".fits", "Zm9vYmFy"),
            step,
            Recorder::default(),
        );
        assert!(outcome.claimed.log().bytes.len() <= 5);
    }
}

#[test]
fn a_stream_that_cannot_be_followed_fails_the_sink_and_ends() {
    let open = "<setBLOBVector device='A &amp; B' name='CCD1'>";
    let blob = "<oneBLOB name='CCD1' size='6' format='.fits'>Zm9vYmFy</oneBLOB>";
    for broken in [
        // Cut off, with the next message straight after.
        format!("{open}<oneBLOB name='CCD1' size='6' format='.fits'>Zm9v<setNumberVector>"),
        format!("{open}{blob}{blob}</setBLOBVector>"),
        format!("{open}{blob}text</setBLOBVector>"),
        format!("{open}{blob}</oneBLOB>"),
        format!("{open}<oneBLOB name='Other' size='6' format='.fits'>Zm9vYmFy</oneBLOB>"),
        format!("{open}<oneBLOB name='CCD1' size='0' format='.fits'>Zm9vYmFy</oneBLOB>"),
        format!("<setNumberVector device='A &amp; B'>{}", good()),
        "<a></b>".to_string(),
        "</a>".to_string(),
        "stray".to_string(),
        "<![CDATA[x]]>".to_string(),
        "<a x=1/>".to_string(),
        format!("<a x='{}'/>", "x".repeat(tags::MAX_TAG)),
    ] {
        // Followed by a good image, which must not be taken.
        let outcome = read(&(broken.clone() + &good()));
        assert!(outcome.result.is_err(), "{broken}");
        assert_eq!(outcome.claimed.log().finished, 0, "{broken}");
        assert_eq!(outcome.claimed.log().failed.len(), 1, "{broken}");
        assert!(outcome.strays.is_empty(), "{broken}");
        assert_ne!(outcome.lost, CLOSED, "{broken}");
    }
}

#[test]
fn a_vector_of_size_zero_is_not_an_image() {
    let state = "<setBLOBVector device='A &amp; B' name='CCD1' state='Alert'>\
        <oneBLOB name='CCD1' size='0' enclen='0' format='.fits'>\n</oneBLOB></setBLOBVector>\n\
        <setBLOBVector device='A &amp; B' name='CCD1' state='Alert'></setBLOBVector>\n";
    let outcome = read(&(state.to_string() + &good()));
    assert_delivered(&outcome);
    assert!(outcome.strays.is_empty());
}

#[test]
fn a_sink_that_returns_an_error_is_not_called_again() {
    for (call, bytes, finished) in [("begin", 0, 0), ("write", 3, 0), ("finish", 6, 1)] {
        let claimed = Recorder {
            refuses: Some(call),
            ..Recorder::default()
        };
        // Four bytes at a time, so that a second write would follow.
        let outcome = read_into(&(good() + &good()), 4, claimed);
        assert_eq!(outcome.result, Err(SinkError(format!("no {call}"))));
        let log = outcome.claimed.log();
        assert!(log.bytes.len() <= bytes, "{call} {:?}", log.bytes);
        assert_eq!(log.finished, finished, "{call}");
        assert!(log.failed.is_empty(), "{call}");
        assert_eq!(outcome.strays[0].log().bytes, b"foobar");
    }
}

/// A BLOB vector of `groups` times three bytes, made as it is read, counting
/// what has been taken from it.
struct Endless {
    head: &'static [u8],
    left: usize,
    tail: &'static [u8],
    taken: Arc<AtomicUsize>,
}

impl Read for Endless {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let count = if !self.head.is_empty() {
            self.head.read(out)?
        } else if self.left > 0 {
            let count = out.len().min(self.left);
            for (i, byte) in out[..count].iter_mut().enumerate() {
                *byte = b"QUJD"[(4 - self.left % 4 + i) % 4];
            }
            self.left -= count;
            count
        } else {
            self.tail.read(out)?
        };
        self.taken.fetch_add(count, Ordering::SeqCst);
        Ok(count)
    }
}

/// Checks at each write how far the reader is ahead of the sink.
struct Watching {
    taken: Arc<AtomicUsize>,
    /// Total bytes, the largest write and the furthest the reader got ahead.
    seen: Arc<Mutex<(usize, usize, usize)>>,
}

impl FrameSink for Watching {
    fn begin(&mut self, _: u64) -> Result<(), SinkError> {
        Ok(())
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), SinkError> {
        assert!(bytes.iter().all(|b| b"ABC".contains(b)));
        let mut seen = self.seen.lock().unwrap();
        seen.0 += bytes.len();
        seen.1 = seen.1.max(bytes.len());
        let ahead = self.taken.load(Ordering::SeqCst) - seen.0 / 3 * 4;
        seen.2 = seen.2.max(ahead);
        Ok(())
    }

    fn finish(&mut self) -> Result<(), SinkError> {
        Ok(())
    }

    fn fail(&mut self, reason: &str) {
        panic!("{reason}");
    }
}

#[test]
fn what_is_held_does_not_grow_with_the_image() {
    const HEAD: &[u8] = b"<setBLOBVector device='A &amp; B' name='CCD1'>\
        <oneBLOB name='CCD1' size='100663296' format='.fits'>";
    const GROUPS: usize = 100_663_296 / 3;
    let taken = Arc::new(AtomicUsize::new(0));
    let seen = Arc::new(Mutex::new((0, 0, 0)));
    let shared = Shared {
        slot: Mutex::default(),
        unclaimed: Arc::new(Strays::default()),
    };
    let (done, mut delivery) = oneshot::channel();
    shared.lock().armed = Some(Armed {
        sink: Box::new(Watching {
            taken: taken.clone(),
            seen: seen.clone(),
        }),
        done,
    });
    let input = Endless {
        head: HEAD,
        left: GROUPS * 4,
        tail: b"</oneBLOB></setBLOBVector>",
        taken,
    };
    let (ready, _answered) = mpsc::channel();
    run(
        BufReader::with_capacity(BUFFER, input),
        DEVICE,
        &shared,
        &ready,
    );
    assert_eq!(delivery.try_recv().unwrap(), Ok(()));
    let (total, largest, ahead) = *seen.lock().unwrap();
    assert_eq!(total, GROUPS * 3);
    assert!(largest <= BUFFER / 4 * 3 + 3, "{largest}");
    assert!(ahead <= BUFFER + HEAD.len(), "{ahead}");
}

#[test]
fn an_unclaimed_image_nobody_takes_is_dropped_and_the_stream_goes_on() {
    #[derive(Default)]
    struct Refuses(AtomicUsize);
    impl UnclaimedImages for Refuses {
        fn sink(&self) -> Result<Box<dyn FrameSink>, SinkError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Err(SinkError("nowhere to keep it".to_string()))
        }
    }
    let unclaimed = Arc::new(Refuses::default());
    let shared = Shared {
        slot: Mutex::default(),
        unclaimed: unclaimed.clone(),
    };
    let (ready, _answered) = mpsc::channel();
    run((good() + &good()).as_bytes(), DEVICE, &shared, &ready);
    assert_eq!(unclaimed.0.load(Ordering::SeqCst), 2);
    assert_eq!(shared.lock().lost.as_deref(), Some(CLOSED));
}

#[test]
fn a_sink_that_panics_leaves_nothing_waiting() {
    struct Panics;
    impl FrameSink for Panics {
        fn begin(&mut self, _: u64) -> Result<(), SinkError> {
            panic!("on purpose");
        }
        fn write(&mut self, _: &[u8]) -> Result<(), SinkError> {
            Ok(())
        }
        fn finish(&mut self) -> Result<(), SinkError> {
            Ok(())
        }
        fn fail(&mut self, _: &str) {}
    }
    let shared = Arc::new(Shared {
        slot: Mutex::default(),
        unclaimed: Arc::new(Strays::default()),
    });
    let (done, mut delivery) = oneshot::channel();
    shared.lock().armed = Some(Armed {
        sink: Box::new(Panics),
        done,
    });
    let on_thread = Arc::clone(&shared);
    let reader = thread::spawn(move || {
        let (ready, _answered) = mpsc::channel();
        run(good().as_bytes(), DEVICE, &on_thread, &ready);
    });
    assert!(reader.join().is_err());
    assert!(delivery.try_recv().is_err());
    assert!(shared.lock().lost.is_some());
}
