//! A harness for the bench checks (docs/06-session-journal.md, "Bench
//! checks"): it commits synthetic frames in a loop, into a session of its own
//! under a directory the operator chooses, through the real frame commit. It
//! talks to no device. The journal holds each frame's step durations.

use std::ffi::OsString;
use std::future::Future;
use std::path::PathBuf;
use std::pin::pin;
use std::process::ExitCode;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};
use std::time::{SystemTime, UNIX_EPOCH};

use postvorta_fits::{Expected, Kind, Text};
use postvorta_model::{ExposureRequest, FrameId, FrameSink, FrameType, Intent, IntentJournal};
use postvorta_model::{SessionId, SinkError, Step, UtcSecond};
use postvorta_store::DataLock;
use postvorta_store::commit::{Frames, Incoming};
use postvorta_store::fs::Disk;
use postvorta_store::journal::{Entry, Environment, Journal, SessionStart, utc};

const USAGE: &str = "usage: commit-harness <directory> --count <frames> --width <pixels> \
                     --height <pixels> [--no-preflight]";
const BLOCK: u64 = 2880;
const EXPOSURE_SECONDS: f64 = 1.0;

struct Options {
    directory: PathBuf,
    count: u32,
    width: u32,
    height: u32,
    preflight: bool,
}

/// `None` for arguments that are not understood.
fn options(mut args: impl Iterator<Item = OsString>) -> Option<Options> {
    let directory = PathBuf::from(args.next()?);
    let (mut count, mut width, mut height, mut preflight) = (None, None, None, true);
    while let Some(flag) = args.next() {
        let into = match flag.to_str()? {
            "--count" => &mut count,
            "--width" => &mut width,
            "--height" => &mut height,
            "--no-preflight" => {
                preflight = false;
                continue;
            }
            _ => return None,
        };
        let value: u32 = args.next()?.to_str()?.parse().ok()?;
        if value == 0 || into.replace(value).is_some() {
            return None;
        }
    }
    Some(Options {
        directory,
        count: count?,
        width: width?,
        height: height?,
        preflight,
    })
}

/// The time now, as the journal writes it.
fn now() -> Result<String, String> {
    utc(SystemTime::now()).ok_or_else(|| "the clock reads an impossible time".to_owned())
}

fn session_id() -> Result<SessionId, String> {
    let text = now()?;
    let number = |from: usize, to: usize| text.get(from..to)?.parse::<u16>().ok();
    let two = |from| u8::try_from(number(from, from + 2)?).ok();
    let start = || {
        UtcSecond::new(
            number(0, 4)?,
            two(5)?,
            two(8)?,
            two(11)?,
            two(14)?,
            two(17)?,
        )
    };
    let start = start().ok_or("the clock reads an impossible time")?;
    // Tells two runs of the same second apart; nothing rests on its quality.
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.subsec_nanos());
    let [_, a, b, c] = (nanos ^ std::process::id()).to_be_bytes();
    Ok(SessionId::new(start, [a, b, c]))
}

struct Unpark(Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

fn wait<F: Future>(future: F) -> F::Output {
    let waker = Waker::from(Arc::new(Unpark(thread::current())));
    let mut context = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(output) => return output,
            Poll::Pending => thread::park(),
        }
    }
}

fn text(value: &str) -> Result<Text, String> {
    Text::new(value).map_err(|error| error.to_string())
}

fn expected(options: &Options, frame: FrameId) -> Result<Expected, String> {
    Ok(Expected {
        kind: Kind::Light {
            filter: Some(text("L")?),
            object: text("Harness")?,
        },
        exposure_seconds: EXPOSURE_SECONDS,
        gain: 0,
        offset: 0,
        width: options.width,
        height: options.height,
        bayer: None,
        set_temperature_celsius: None,
        software_version: text(env!("CARGO_PKG_VERSION"))?,
        frame_id: text(&frame.to_string())?,
        session_id: text(&frame.session().to_string())?,
    })
}

/// Sends a synthetic delivery: one header block, then a repeating pattern
/// padded to whole blocks, a piece at a time.
fn deliver(sink: &mut Incoming, options: &Options) -> Result<(), SinkError> {
    let too_large = || SinkError("the frame is too large".to_owned());
    let data = (u64::from(options.width) * u64::from(options.height))
        .checked_mul(2)
        .ok_or_else(too_large)?;
    let padded = data.checked_next_multiple_of(BLOCK).ok_or_else(too_large)?;
    let date = now().map_err(SinkError)?;
    let cards = [
        "SIMPLE  =                    T".to_owned(),
        "BITPIX  =                   16".to_owned(),
        "NAXIS   =                    2".to_owned(),
        format!("NAXIS1  = {:>20}", options.width),
        format!("NAXIS2  = {:>20}", options.height),
        "BZERO   =                32768".to_owned(),
        "BSCALE  =                    1".to_owned(),
        "ROWORDER= 'TOP-DOWN'".to_owned(),
        "INSTRUME= 'Synthetic'".to_owned(),
        format!("EXPTIME = {EXPOSURE_SECONDS:>20.1}"),
        "XBINNING=                    1".to_owned(),
        "YBINNING=                    1".to_owned(),
        "IMAGETYP= 'Light Frame'".to_owned(),
        format!("DATE-OBS= '{}'", date.trim_end_matches('Z')),
        "GAIN    =                    0".to_owned(),
        "OFFSET  =                    0".to_owned(),
        "END".to_owned(),
    ];
    let mut header: Vec<u8> = cards
        .iter()
        .flat_map(|card| format!("{card:<80}").into_bytes())
        .collect();
    header.resize(BLOCK as usize, b' ');

    sink.begin(padded.checked_add(BLOCK).ok_or_else(too_large)?)?;
    sink.write(&header)?;
    let pattern: Vec<u8> = (0..1 << 16).map(|i| (i % 251) as u8).collect();
    let zeros = vec![0; BLOCK as usize];
    for (bytes, mut left) in [(&pattern, data), (&zeros, padded - data)] {
        while left > 0 {
            let count = left.min(bytes.len() as u64);
            // At most the length of `bytes`, so it fits in `usize`.
            sink.write(&bytes[..count as usize])?;
            left -= count;
        }
    }
    sink.finish()
}

fn run(options: &Options) -> Result<(), String> {
    let session = session_id()?;
    let lock = DataLock::acquire(&options.directory).map_err(|error| error.to_string())?;
    let start = SessionStart {
        plan: serde_json::json!({
            "harness": true,
            "width": options.width,
            "height": options.height,
            "count": options.count,
            "preflight": options.preflight,
        }),
        frames: (1..=options.count)
            .map(|number| FrameId::new(session, number))
            .collect(),
    };
    let journal = Journal::create(
        lock,
        Environment::default(),
        session,
        "harness".to_owned(),
        start,
    )
    .map_err(|error| error.to_string())?;
    let journal = Arc::new(journal);
    println!(
        "the start-up probe passed; session {}",
        journal.directory().display()
    );
    let frames = if options.preflight {
        Frames::new(journal.clone(), Box::new(Disk))
    } else {
        println!("the free-space preflight is disabled");
        Frames::without_preflight(journal.clone(), Box::new(Disk))
    };

    for number in 1..=options.count {
        let frame = FrameId::new(session, number);
        // The order of the protocol: the preflight, the intent, the exposure.
        let (mut sink, commit) = frames
            .receive(frame, 1, expected(options, frame)?)
            .map_err(|error| format!("frame {number}: {error}"))?;
        let (_, written) = journal.step_intent(Intent {
            step: Step::Exposure {
                frame,
                attempt: 1,
                request: ExposureRequest {
                    frame_type: FrameType::Light,
                    seconds: EXPOSURE_SECONDS,
                    gain: 0,
                    offset: 0,
                },
                pier_side: None,
            },
            command_id: None,
            cutoff: false,
        });
        wait(written).map_err(|error| format!("frame {number}: {error}"))?;
        // A refusal here also answers `commit`, which says more.
        let delivered = deliver(&mut sink, options);
        drop(sink);
        let saved = commit.wait().map_err(|error| {
            let kind = match &error.cause {
                postvorta_store::commit::Cause::Io { kind, .. } => format!(" ({kind:?})"),
                _ => String::new(),
            };
            format!("frame {number}: {error}{kind}")
        })?;
        delivered.map_err(|error| format!("frame {number}: {}", error.0))?;
        println!("saved {}", saved.path);
    }
    journal
        .append(Entry::SessionEnded {
            reason: "the harness finished".to_owned(),
        })
        .wait()
        .map_err(|error| error.to_string())
}

fn main() -> ExitCode {
    let Some(options) = options(std::env::args_os().skip(1)) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    match run(&options) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("commit-harness: {error}");
            ExitCode::FAILURE
        }
    }
}
