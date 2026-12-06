//! A delivered light frame, and what the commit is told to expect of it.
//!
//! Origin: written by hand from docs/05-fits.md. All values are invented,
//! the site keywords' included; no byte comes from a camera, a driver or
//! another program's file.

use std::fs;
use std::path::Path;
use std::sync::Arc;

use postvorta_fits::{Expected, Kind, Text};
use postvorta_model::{FrameSink, SinkError};
use postvorta_store::commit::{Commit, Frames, Incoming, NotSaved};
use postvorta_store::fs::FileSystem;
use postvorta_store::journal::Entry;

use super::{TempRoot, disk, frame, session};

pub const WIDTH: usize = 60;
pub const HEIGHT: usize = 40;
const BLOCK: usize = 2880;

/// Where a delivery's header ends.
pub const HEADER: usize = BLOCK;

/// The site keywords and values that must never reach the disk.
pub const PRIVATE: [&str; 4] = ["SITELAT", "SITELONG", "zz-invented-lat", "zz-invented-lon"];

/// A delivery whose pixels cannot be read: 8 bits to a pixel.
pub fn unreadable_delivery() -> Vec<u8> {
    let mut bytes = delivery();
    let at = bytes
        .windows(8)
        .position(|window| window == b"BITPIX  ")
        .unwrap();
    bytes[at..at + 30].copy_from_slice(b"BITPIX  =                    8");
    bytes
}

/// The pixels as delivered: two blocks, the second not full.
pub fn data() -> Vec<u8> {
    (0..WIDTH * HEIGHT * 2).map(|i| (i % 251) as u8).collect()
}

/// A whole delivered file. The site cards come first, so that a stop inside
/// the header comes after them.
pub fn delivery() -> Vec<u8> {
    delivery_with_gain(139)
}

/// As [`delivery`], with a gain that differs from what [`expected`] asks for
/// unless it is 139: the pixels can be read, and the header fails a check.
pub fn delivery_with_gain(gain: i32) -> Vec<u8> {
    let gain = format!("GAIN    = {gain:>20}");
    let cards = [
        "SIMPLE  =                    T",
        "SITELAT = 'zz-invented-lat'",
        "SITELONG= 'zz-invented-lon'",
        "BITPIX  =                   16",
        "NAXIS   =                    2",
        "NAXIS1  =                   60",
        "NAXIS2  =                   40",
        "BZERO   =                32768",
        "BSCALE  =                    1",
        "ROWORDER= 'TOP-DOWN'",
        "INSTRUME= 'Test Camera'",
        "EXPTIME =                300.0",
        "XBINNING=                    1",
        "YBINNING=                    1",
        "IMAGETYP= 'Light Frame'",
        "DATE-OBS= '2000-01-02T03:04:05.678'",
        gain.as_str(),
        "OFFSET  =                   21",
        "END",
    ];
    let mut bytes: Vec<u8> = cards
        .iter()
        .flat_map(|card| format!("{card:<80}").into_bytes())
        .collect();
    bytes.resize(HEADER, b' ');
    bytes.extend(data());
    bytes.resize(bytes.len().next_multiple_of(BLOCK), 0);
    bytes
}

fn text(value: &str) -> Text {
    Text::new(value).unwrap()
}

pub fn expected(number: u32) -> Expected {
    Expected {
        kind: Kind::Light {
            filter: Some(text("L")),
            object: text("Test Target"),
        },
        exposure_seconds: 300.0,
        gain: 139,
        offset: 21,
        width: WIDTH as u32,
        height: HEIGHT as u32,
        bayer: None,
        set_temperature_celsius: Some(-10.0),
        software_version: text("0.0.0"),
        frame_id: text(&frame(number).to_string()),
        session_id: text(&session().to_string()),
    }
}

/// The folder of `expected`, below the session directory.
pub const FOLDER: &str = "Test-Target/L/lights";

pub fn part(number: u32, attempt: u32) -> String {
    format!("{FOLDER}/{}.a{attempt}.part", frame(number))
}

pub fn saved(number: u32) -> String {
    format!("{FOLDER}/{}.fits", frame(number))
}

/// A new session on the real disk, and the commit using `files`.
pub fn frames(root: &TempRoot, files: impl FileSystem + 'static) -> Arc<Frames> {
    let journal = root.create(disk()).unwrap();
    Frames::new(Arc::new(journal), Box::new(files))
}

pub fn receive(frames: &Arc<Frames>, number: u32, attempt: u32) -> (Incoming, Commit) {
    frames
        .receive(frame(number), attempt, expected(number))
        .unwrap()
}

/// Sends `bytes` as a whole delivery, `chunk` bytes at a time.
pub fn deliver(sink: &mut Incoming, bytes: &[u8], chunk: usize) -> Result<(), SinkError> {
    sink.begin(bytes.len() as u64)?;
    for part in bytes.chunks(chunk) {
        sink.write(part)?;
    }
    sink.finish()
}

/// Delivers a good frame and returns the commit's result.
pub fn commit(
    frames: &Arc<Frames>,
    number: u32,
    attempt: u32,
) -> Result<postvorta_store::commit::Saved, NotSaved> {
    let (mut sink, result) = receive(frames, number, attempt);
    let _ = deliver(&mut sink, &delivery(), 1000);
    result.wait()
}

/// The records after `session_started`.
pub fn entries(root: &TempRoot) -> Vec<Entry> {
    let opened = root.open(disk()).unwrap();
    opened
        .records
        .into_iter()
        .skip(1)
        .map(|record| record.entry)
        .collect()
}

pub fn kinds(entries: &[Entry]) -> Vec<&'static str> {
    entries
        .iter()
        .map(|entry| match entry {
            Entry::StepIntent { .. } => "step_intent",
            Entry::CommitIntent { .. } => "commit_intent",
            Entry::FrameSaved { .. } => "frame_saved",
            Entry::FrameNotSaved { .. } => "frame_not_saved",
            _ => "other",
        })
        .collect()
}

/// Every file below `directory`, relative to it, sorted.
pub fn files(directory: &Path) -> Vec<String> {
    fn walk(root: &Path, directory: &Path, found: &mut Vec<String>) {
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, found);
            } else {
                let relative = path.strip_prefix(root).unwrap();
                found.push(relative.to_str().unwrap().to_owned());
            }
        }
    }
    let mut found = Vec::new();
    walk(directory, directory, &mut found);
    found.sort();
    found
}

/// No file under the data root holds any of the private strings.
pub fn assert_private(root: &Path) {
    for name in files(root) {
        let bytes = fs::read(root.join(&name)).unwrap();
        for private in PRIVATE {
            let found = bytes
                .windows(private.len())
                .any(|window| window == private.as_bytes());
            assert!(!found, "{name} holds {private}");
        }
    }
}
