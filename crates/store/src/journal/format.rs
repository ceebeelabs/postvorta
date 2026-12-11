//! Journal lines: writing them, and telling a torn append from damage
//! (docs/06-session-journal.md, "Torn and damaged records").

use std::fmt;
use std::ops::RangeInclusive;

use serde::Serialize;
use serde_json::Value;

use super::record::{Entry, Record, RecordedStep, TYPES};

/// A line carries the lowest version that has its content, so a reader that
/// knows only version 1 refuses exactly what it cannot read.
const FIRST_VERSION: u64 = 1;
/// Adds the `disconnect` step.
const DISCONNECT_VERSION: u64 = 2;
/// Adds the `finding_accepted` record.
const ACCEPTANCE_VERSION: u64 = 3;
/// Adds the `image_not_kept` record.
const UNCLAIMED_VERSION: u64 = 4;
/// Adds the `guiding_interrupted` record.
const GUIDING_VERSION: u64 = 5;
/// Adds the `sequence_paused` and `cover_confirmed` records.
const SEQUENCE_VERSION: u64 = 6;
/// Adds `stop_during_exposure` to `commit_intent`.
const STOP_VERSION: u64 = 7;
/// Adds `command_id` to `cover_confirmed`.
const COVER_COMMAND_VERSION: u64 = 8;
/// Adds the `target_centered` record.
const CENTERED_VERSION: u64 = 9;
/// Adds `pier_side` to the `exposure` step.
const PIER_SIDE_VERSION: u64 = 10;
/// Adds the `operator_answered` record.
const ANSWERED_VERSION: u64 = 11;
/// Adds the `lights_skipped` record.
const SKIPPED_VERSION: u64 = 12;
/// Adds `not_read_on_this_connection` as why a reading is unknown.
const NOT_READ_VERSION: u64 = 13;
/// Adds `choice` to `operator_answered`.
const CHOICE_VERSION: u64 = 14;
/// The version of every line of an answer log, which holds `operator_answered`
/// records only (ADR 0080). A session's journal refuses it.
pub(super) const ANSWER_LOG_VERSION: u64 = 15;

fn version(entry: &Entry) -> u64 {
    match entry {
        Entry::StepIntent {
            command: RecordedStep::Disconnect { .. },
            ..
        } => DISCONNECT_VERSION,
        Entry::StepIntent {
            command: RecordedStep::Exposure {
                pier_side: Some(_), ..
            },
            ..
        } => PIER_SIDE_VERSION,
        Entry::TargetCentered { .. } => CENTERED_VERSION,
        Entry::OperatorAnswered {
            choice: Some(_), ..
        } => CHOICE_VERSION,
        Entry::OperatorAnswered { readings, .. } if readings.has_not_read() => NOT_READ_VERSION,
        Entry::OperatorAnswered { .. } => ANSWERED_VERSION,
        Entry::LightsSkipped { .. } => SKIPPED_VERSION,
        Entry::FindingAccepted { .. } => ACCEPTANCE_VERSION,
        Entry::ImageNotKept { .. } => UNCLAIMED_VERSION,
        Entry::GuidingInterrupted { .. } => GUIDING_VERSION,
        Entry::CoverConfirmed {
            command_id: Some(_),
            ..
        } => COVER_COMMAND_VERSION,
        Entry::SequencePaused { .. } | Entry::CoverConfirmed { .. } => SEQUENCE_VERSION,
        Entry::CommitIntent {
            stop_during_exposure: true,
            ..
        } => STOP_VERSION,
        _ => FIRST_VERSION,
    }
}

/// Why a journal is refused. No variant carries a record's content.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Damage {
    /// A line that does not start with the CRC32 of its JSON.
    BadChecksum,
    /// A checksum that matches, on content that is not a record.
    NotARecord,
    UnknownVersion,
    UnknownType,
    /// `seq` does not follow the previous line.
    SequenceGap,
    /// A whole record without its newline.
    NewlineMissing,
    /// Zero bytes after the last newline.
    ZeroBytes,
}

impl fmt::Display for Damage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::BadChecksum => "the checksum does not match",
            Self::NotARecord => "the content is not a record",
            Self::UnknownVersion => "the format version is unknown",
            Self::UnknownType => "the record type is unknown",
            Self::SequenceGap => "the sequence number does not follow",
            Self::NewlineMissing => "the last record has no newline",
            Self::ZeroBytes => "there are zero bytes at the end",
        })
    }
}

/// The record as a line, newline included. `None` if the reader would not
/// give back the same record: a number that is not finite, for one.
pub(super) fn encode(record: &Record) -> Option<Vec<u8>> {
    encode_at(record, version(&record.entry))
}

/// As [`encode`], with the line's version given.
pub(super) fn encode_at(record: &Record, v: u64) -> Option<Vec<u8>> {
    #[derive(Serialize)]
    struct Line<'a> {
        v: u64,
        seq: u64,
        at: &'a str,
        run: &'a str,
        #[serde(flatten)]
        entry: &'a Entry,
    }
    let json = serde_json::to_vec(&Line {
        v,
        seq: record.seq,
        at: &record.at,
        run: &record.run,
        entry: &record.entry,
    })
    .ok()?;
    let mut line = format!("{:08x} ", crc32fast::hash(&json)).into_bytes();
    line.extend_from_slice(&json);
    if decode_in(&line, v..=v).as_ref() != Ok(record) {
        return None;
    }
    line.push(b'\n');
    Some(line)
}

/// The JSON of a line, without its newline, whose checksum matches.
fn checked(line: &[u8]) -> Option<&[u8]> {
    let (crc, rest) = line.split_at_checked(8)?;
    let json = rest.strip_prefix(b" ")?;
    // `from_str_radix` alone would accept a sign.
    if !crc.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let crc = u32::from_str_radix(std::str::from_utf8(crc).ok()?, 16).ok()?;
    (!json.is_empty() && crc32fast::hash(json) == crc).then_some(json)
}

fn decode_in(line: &[u8], versions: RangeInclusive<u64>) -> Result<Record, Damage> {
    let json = checked(line).ok_or(Damage::BadChecksum)?;
    let Ok(Value::Object(mut fields)) = serde_json::from_slice(json) else {
        return Err(Damage::NotARecord);
    };
    let v = match fields.remove("v").and_then(|v| v.as_u64()) {
        Some(v) if versions.contains(&v) => v,
        Some(_) => return Err(Damage::UnknownVersion),
        None => return Err(Damage::NotARecord),
    };
    match fields.get("type").and_then(Value::as_str) {
        Some(name) if TYPES.contains(&name) => {}
        Some(_) => return Err(Damage::UnknownType),
        None => return Err(Damage::NotARecord),
    }
    let seq = fields.remove("seq").and_then(|seq| seq.as_u64());
    let mut text = |name| match fields.remove(name) {
        Some(Value::String(text)) => Some(text),
        _ => None,
    };
    let (Some(seq), Some(at), Some(run)) = (seq, text("at"), text("run")) else {
        return Err(Damage::NotARecord);
    };
    let entry = serde_json::from_value(Value::Object(fields)).map_err(|_| Damage::NotARecord)?;
    if v < version(&entry) {
        return Err(Damage::NotARecord);
    }
    Ok(Record {
        seq,
        at,
        run,
        entry,
    })
}

/// A journal with nothing wrong beyond, possibly, an unfinished last record.
pub(super) struct Parsed {
    pub records: Vec<Record>,
    /// The length of the valid records. Any bytes after it are a torn append.
    pub valid_length: usize,
}

/// The line number, from 1, and what is wrong with it.
pub(super) fn parse(bytes: &[u8]) -> Result<Parsed, (usize, Damage)> {
    parse_in(bytes, FIRST_VERSION..=CHOICE_VERSION)
}

/// As [`parse`], for lines of these versions only.
pub(super) fn parse_in(
    bytes: &[u8],
    versions: RangeInclusive<u64>,
) -> Result<Parsed, (usize, Damage)> {
    let mut records = Vec::new();
    let mut valid_length = 0;
    for line in bytes.split_inclusive(|&byte| byte == b'\n') {
        let number = records.len() + 1;
        let Some(line) = line.strip_suffix(b"\n") else {
            // Only the last piece can lack a newline.
            if line.contains(&0) {
                return Err((number, Damage::ZeroBytes));
            }
            if checked(line).is_some() {
                return Err((number, Damage::NewlineMissing));
            }
            break;
        };
        let record = decode_in(line, versions.clone()).map_err(|damage| (number, damage))?;
        if record.seq != number as u64 {
            return Err((number, Damage::SequenceGap));
        }
        records.push(record);
        valid_length += line.len() + 1;
    }
    Ok(Parsed {
        records,
        valid_length,
    })
}
