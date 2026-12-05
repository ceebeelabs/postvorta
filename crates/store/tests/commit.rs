//! The frame commit: what is on disk and in the journal after it saves a
//! frame, and after it refuses one.

mod common;

use std::fs;

use common::delivery::*;
use common::*;
use postvorta_fits::{Expected, HeaderReader, Kind, LengthError, Progress, Text};
use postvorta_model::FrameSink;
use postvorta_store::commit::{Cause, Saved};
use postvorta_store::fs::Disk;
use postvorta_store::journal::Entry;

#[test]
fn a_good_delivery_is_saved() {
    let root = TempRoot::new();
    let frames = frames(&root, Disk);
    let result = commit(&frames, 1, 1);
    assert_eq!(
        result,
        Ok(Saved {
            frame: frame(1),
            attempt: 1,
            path: saved(1),
        })
    );
    drop(frames);

    assert_eq!(files(&root.directory()), [saved(1), "journal.jsonl".into()]);
    let file = fs::read(root.directory().join(saved(1))).unwrap();
    let Ok(Progress::Header(found, rest)) = HeaderReader::new(file.len() as u64).read(&file) else {
        panic!("no header");
    };
    let (_, mut array) = found.check(&expected(1)).unwrap();
    assert_eq!(array.take(rest), data());
    array.finish().unwrap();
    assert_private(root.path());

    let entries = entries(&root);
    assert_eq!(kinds(&entries), ["commit_intent", "frame_saved"]);
    let Entry::CommitIntent {
        frame: intended,
        attempt,
        temporary_path,
        final_path,
        length,
        crc32,
        durations_ms,
    } = &entries[0]
    else {
        unreachable!();
    };
    assert_eq!((*intended, *attempt), (frame(1), 1));
    assert_eq!((temporary_path, final_path), (&part(1, 1), &saved(1)));
    // Of the finished file, `DATASUM` filled in.
    assert_eq!(*length, file.len() as u64);
    assert_eq!(*crc32, crc32fast::hash(&file));
    assert_eq!(
        durations_ms.keys().collect::<Vec<_>>(),
        ["folders", "sync", "validate", "write"]
    );
    let Entry::FrameSaved {
        recovered,
        durations_ms,
        ..
    } = &entries[1]
    else {
        unreachable!();
    };
    assert!(!recovered);
    assert_eq!(
        durations_ms.keys().collect::<Vec<_>>(),
        ["folder_sync", "rename"]
    );
}

/// A file longer than the part the checksum holds in memory, delivered in
/// chunks that do not match any boundary.
#[test]
fn the_checksum_of_a_longer_file_matches() {
    let root = TempRoot::new();
    let frames = frames(&root, Disk);
    for (number, chunk) in [(1, 1), (2, 7777)] {
        let (mut sink, result) = receive(&frames, number, 1);
        deliver(&mut sink, &delivery(), chunk).unwrap();
        result.wait().unwrap();
    }
    assert!(delivery().len() > 2 * 2880);
}

#[test]
fn a_dark_and_a_bias_go_in_their_folders() {
    for (kind, image_type, folder) in [
        (Kind::Dark, "'Dark Frame' ", "dark_300s_g139_o21_t-10/darks"),
        (Kind::Bias, "'Bias Frame' ", "bias_g139_o21_t-10/biases"),
    ] {
        let root = TempRoot::new();
        let frames = frames(&root, Disk);
        let wanted = Expected {
            kind,
            ..expected(1)
        };
        let mut bytes = delivery();
        let at = bytes
            .windows(13)
            .position(|w| w == b"'Light Frame'")
            .unwrap();
        bytes[at..at + 13].copy_from_slice(image_type.as_bytes());
        let (mut sink, result) = frames.receive(frame(1), 1, wanted).unwrap();
        deliver(&mut sink, &bytes, 1000).unwrap();
        assert_eq!(
            result.wait().unwrap().path,
            format!("{folder}/{}.fits", frame(1))
        );
        assert!(root.directory().join(folder).is_dir());
    }
}

#[test]
fn a_final_name_that_is_taken_is_never_replaced() {
    let root = TempRoot::new();
    let frames = frames(&root, Disk);
    fs::create_dir_all(root.directory().join(FOLDER)).unwrap();
    fs::write(root.directory().join(saved(1)), b"the old bytes").unwrap();

    let error = commit(&frames, 1, 1).unwrap_err();
    assert!(matches!(
        error.cause,
        Cause::Io {
            doing: "renaming the temporary file",
            kind: std::io::ErrorKind::AlreadyExists,
            ..
        }
    ));
    assert_eq!(error.kept, Some(part(1, 1)));
    drop(frames);

    assert_eq!(
        fs::read(root.directory().join(saved(1))).unwrap(),
        b"the old bytes"
    );
    assert!(root.directory().join(part(1, 1)).is_file());
    // Nothing follows `commit_intent`: restart judges the files.
    assert_eq!(kinds(&entries(&root)), ["commit_intent"]);
}

#[test]
fn a_used_attempt_number_writes_over_nothing() {
    let root = TempRoot::new();
    let frames = frames(&root, Disk);
    fs::create_dir_all(root.directory().join(FOLDER)).unwrap();
    fs::write(root.directory().join(part(1, 1)), b"an earlier try").unwrap();

    let error = commit(&frames, 1, 1).unwrap_err();
    assert!(matches!(
        error.cause,
        Cause::Io {
            kind: std::io::ErrorKind::AlreadyExists,
            ..
        }
    ));
    assert_eq!(error.kept, None);
    assert_eq!(
        fs::read(root.directory().join(part(1, 1))).unwrap(),
        b"an earlier try"
    );
    // The next attempt is saved beside it.
    commit(&frames, 1, 2).unwrap();
    assert_eq!(
        fs::read(root.directory().join(part(1, 1))).unwrap(),
        b"an earlier try"
    );
}

#[test]
fn a_rejected_header_writes_no_file() {
    let root = TempRoot::new();
    let frames = frames(&root, Disk);
    let wanted = Expected {
        gain: 1,
        ..expected(1)
    };
    let (mut sink, result) = frames.receive(frame(1), 1, wanted).unwrap();
    assert!(deliver(&mut sink, &delivery(), 1000).is_err());
    // The camera's side may still report the failure; it is recorded once.
    sink.fail("the sink refused");
    let error = result.wait().unwrap_err();
    assert!(matches!(error.cause, Cause::Rejected(_)));
    drop((sink, frames));

    assert_eq!(files(root.path()).len(), 2); // the lock and the journal
    let entries = entries(&root);
    assert_eq!(kinds(&entries), ["frame_not_saved"]);
    let Entry::FrameNotSaved {
        reason, kept_path, ..
    } = &entries[0]
    else {
        unreachable!();
    };
    assert_eq!(reason, "GAIN differs from the request or the camera");
    assert_eq!(*kept_path, None);
}

#[test]
fn a_delivery_that_is_short_long_or_failed_keeps_its_file_unsaved() {
    let whole = delivery();
    // One data block short, with a declared size that matches.
    let short = whole[..whole.len() - 2880].to_vec();
    let long = [whole.clone(), vec![0; 2880]].concat();
    for (bytes, cause) in [(short, LengthError::Short), (long, LengthError::Long)] {
        let root = TempRoot::new();
        let frames = frames(&root, Disk);
        let (mut sink, result) = receive(&frames, 1, 1);
        assert!(deliver(&mut sink, &bytes, 1000).is_err());
        let error = result.wait().unwrap_err();
        assert_eq!(error.cause, Cause::Length(cause));
        assert_eq!(error.kept, Some(part(1, 1)));
        drop((sink, frames));
        assert!(root.directory().join(part(1, 1)).is_file());
        assert!(!root.directory().join(saved(1)).exists());
        assert_eq!(kinds(&entries(&root)), ["frame_not_saved"]);
    }

    let root = TempRoot::new();
    let frames = frames(&root, Disk);
    let (mut sink, result) = receive(&frames, 1, 1);
    sink.begin(whole.len() as u64).unwrap();
    sink.write(&whole[..HEADER + 100]).unwrap();
    sink.fail("the connection was lost");
    assert!(sink.finish().is_err());
    assert_eq!(
        result.wait().unwrap_err().cause,
        Cause::Delivery("the connection was lost".into())
    );
    drop((sink, frames));
    assert_eq!(
        fs::metadata(root.directory().join(part(1, 1)))
            .unwrap()
            .len(),
        2880 + 100
    );
    assert_eq!(kinds(&entries(&root)), ["frame_not_saved"]);
}

#[test]
fn a_delivery_that_ends_in_its_header_or_never_ends_saves_nothing() {
    let root = TempRoot::new();
    let frames = frames(&root, Disk);
    let (mut sink, result) = receive(&frames, 1, 1);
    sink.begin(delivery().len() as u64).unwrap();
    sink.write(&delivery()[..500]).unwrap();
    assert!(sink.finish().is_err());
    assert_eq!(
        result.wait().unwrap_err().cause,
        Cause::Length(LengthError::Short)
    );

    let (mut sink, result) = receive(&frames, 2, 1);
    sink.begin(delivery().len() as u64).unwrap();
    sink.write(&delivery()).unwrap();
    drop(sink);
    assert_eq!(result.wait().unwrap_err().cause, Cause::Abandoned);
    assert!(!root.directory().join(saved(2)).exists());
}

#[test]
fn a_frame_that_is_not_this_sessions_is_refused_before_the_exposure() {
    let root = TempRoot::new();
    let frames = frames(&root, Disk);
    let refused = |wanted: Expected| frames.receive(frame(1), 1, wanted).err().unwrap().cause;
    // The header would name another frame than the file.
    assert_eq!(refused(expected(2)), Cause::Request);
    let other = Expected {
        session_id: Text::new("s20000102T030000Z-000000").unwrap(),
        ..expected(1)
    };
    assert_eq!(refused(other), Cause::Request);
    let reserved = Expected {
        kind: Kind::Light {
            filter: None,
            object: Text::new("Quarantine").unwrap(),
        },
        ..expected(1)
    };
    assert!(matches!(refused(reserved), Cause::Name(_)));
}
