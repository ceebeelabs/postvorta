//! Reading a journal back: torn appends are repaired, anything else that is
//! wrong is refused with the file unchanged
//! (docs/06-session-journal.md, "Torn and damaged records").

mod common;

use std::fs;

use common::*;
use postvorta_model::{ImagingRole, Intent, IntentJournal, PierSide, Step};
use postvorta_store::fs::Disk;
use postvorta_store::journal::{
    CoverWord, Damage, Entry, Finding, FindingDecision, OpenError, RecordedPierSide, RecordedStep,
};
use postvorta_store::reconcile::{CenteredRecord, Cover, PauseRecord, Report, reconcile};

const FIXTURE: &[u8] = include_bytes!("fixtures/journal.jsonl");

/// Where the last record of the fixture starts.
fn last_record() -> usize {
    let body = &FIXTURE[..FIXTURE.len() - 1];
    body.iter().rposition(|&byte| byte == b'\n').unwrap() + 1
}

fn lines() -> Vec<Vec<u8>> {
    FIXTURE
        .split_inclusive(|&byte| byte == b'\n')
        .map(<[u8]>::to_vec)
        .collect()
}

/// A line with a checksum that matches `json`.
fn line(json: &str) -> Vec<u8> {
    format!("{:08x} {json}\n", crc32fast::hash(json.as_bytes())).into_bytes()
}

/// The fixture with line `number` (from 1) rewritten, its checksum made right.
fn rewritten(number: usize, from: &str, to: &str) -> Vec<u8> {
    let mut lines = lines();
    let text = String::from_utf8(lines[number - 1].clone()).unwrap();
    let json = &text[9..text.len() - 1];
    assert!(json.contains(from), "{from} is not in {json}");
    lines[number - 1] = line(&json.replacen(from, to, 1));
    lines.concat()
}

fn refused(bytes: &[u8], at_line: usize, expected: Damage) {
    let root = TempRoot::new();
    root.put(bytes);
    match root.open(disk()) {
        Err(OpenError::Damaged { line, damage, .. }) => {
            assert_eq!((line, damage), (at_line, expected));
        }
        Err(other) => panic!("expected {expected:?}, got {other}"),
        Ok(_) => panic!("expected {expected:?}, but it opened"),
    }
    assert_eq!(root.bytes(), bytes, "the journal was changed");
    assert_eq!(root.torn_copies(), 0);
}

#[test]
fn the_writer_makes_the_fixture() {
    use postvorta_model::StepResult;

    let root = TempRoot::new();
    let journal = root.create(disk()).unwrap();
    wait(journal.append(Entry::RunStarted {})).unwrap();
    let (step, written) = journal.step_intent(Intent {
        step: Step::Filter { slot: 2 },
        command_id: Some("command-1".into()),
        cutoff: false,
    });
    wait(written).unwrap();
    wait(journal.step_outcome(step, StepResult::Done, "slot 2")).unwrap();
    let (_, written) = journal.step_intent(Intent {
        step: dither(),
        command_id: None,
        cutoff: false,
    });
    wait(written).unwrap();
    assert_eq!(
        String::from_utf8(root.bytes()).unwrap(),
        String::from_utf8(FIXTURE.to_vec()).unwrap()
    );
}

#[test]
fn a_whole_journal_opens_unchanged() {
    let root = TempRoot::new();
    root.put(FIXTURE);
    let opened = root.open(disk()).unwrap();
    assert_eq!(opened.repaired, None);
    let numbers: Vec<u64> = opened.records.iter().map(|record| record.seq).collect();
    assert_eq!(numbers, [1, 2, 3, 4, 5]);
    assert_eq!(root.bytes(), FIXTURE);
    assert_eq!(root.torn_copies(), 0);
}

#[test]
fn a_cut_at_every_byte_of_the_last_record() {
    let start = last_record();

    // Cut before its first byte: nothing of it is there to repair.
    let root = TempRoot::new();
    root.put(&FIXTURE[..start]);
    let opened = root.open(disk()).unwrap();
    assert_eq!((opened.records.len(), opened.repaired), (4, None));

    // Every unfinished record is copied aside and cut off.
    for end in start + 1..FIXTURE.len() - 1 {
        let root = TempRoot::new();
        root.put(&FIXTURE[..end]);
        let opened = root
            .open(disk())
            .unwrap_or_else(|error| panic!("cut at {end}: {error}"));
        assert_eq!(opened.records.len(), 4, "cut at {end}");
        let repair = opened.repaired.expect("a repair");
        assert_eq!(repair.copy, root.directory().join("journal.torn-1"));
        assert_eq!(repair.bytes, end - start);
        assert_eq!(fs::read(&repair.copy).unwrap(), &FIXTURE[start..end]);
        assert_eq!(root.bytes(), &FIXTURE[..start], "cut at {end}");
    }

    // Only the newline missing.
    refused(&FIXTURE[..FIXTURE.len() - 1], 5, Damage::NewlineMissing);
}

#[test]
fn an_earlier_torn_copy_is_kept_and_appending_goes_on() {
    let start = last_record();
    let root = TempRoot::new();
    root.put(&FIXTURE[..start + 20]);
    fs::write(root.directory().join("journal.torn-1"), b"earlier").unwrap();

    let opened = root.open(disk()).unwrap();
    let copy = opened.repaired.unwrap().copy;
    assert_eq!(copy, root.directory().join("journal.torn-2"));
    assert_eq!(
        fs::read(root.directory().join("journal.torn-1")).unwrap(),
        b"earlier"
    );
    wait(opened.journal.append(Entry::RunStarted {})).unwrap();
    drop(opened.journal);

    let again = root.open(disk()).unwrap();
    assert_eq!(again.repaired, None);
    let last = again.records.last().unwrap();
    assert_eq!((last.seq, last.run.as_str()), (5, "run-2"));
    assert_eq!(last.entry, Entry::RunStarted {});
}

#[test]
fn a_bad_checksum_on_the_final_line_is_refused() {
    let mut bytes = FIXTURE.to_vec();
    let start = last_record();
    bytes[start] = if bytes[start] == b'0' { b'1' } else { b'0' };
    refused(&bytes, 5, Damage::BadChecksum);
}

#[test]
fn zero_bytes_at_the_end_are_refused() {
    let mut after_newline = FIXTURE.to_vec();
    after_newline.extend([0; 16]);
    refused(&after_newline, 6, Damage::ZeroBytes);

    let mut inside_an_unfinished_record = FIXTURE[..last_record() + 20].to_vec();
    inside_an_unfinished_record.extend([0; 16]);
    refused(&inside_an_unfinished_record, 5, Damage::ZeroBytes);

    let mut ending_in_a_newline = FIXTURE.to_vec();
    ending_in_a_newline.extend(b"\0\0\0\0\n");
    refused(&ending_in_a_newline, 6, Damage::BadChecksum);
}

#[test]
fn damage_in_the_middle_is_refused_even_before_a_torn_tail() {
    let mut lines = lines();
    lines[2][20] ^= 1;
    let bytes = lines.concat();
    refused(&bytes, 3, Damage::BadChecksum);
    refused(&bytes[..bytes.len() - 10], 3, Damage::BadChecksum);
}

#[test]
fn a_sequence_gap_is_refused() {
    let mut missing = lines();
    missing.remove(2);
    refused(&missing.concat(), 3, Damage::SequenceGap);

    let mut repeated = lines();
    repeated.insert(2, repeated[1].clone());
    refused(&repeated.concat(), 3, Damage::SequenceGap);

    refused(&lines()[1..].concat(), 1, Damage::SequenceGap);
}

#[test]
fn an_unknown_version_or_type_is_refused() {
    for number in [1, 5] {
        let bytes = rewritten(number, "\"v\":1", "\"v\":15");
        refused(&bytes, number, Damage::UnknownVersion);
    }
    let bytes = rewritten(5, "step_intent", "step_wish");
    refused(&bytes, 5, Damage::UnknownType);
    let bytes = rewritten(2, "run_started", "run_resumed");
    refused(&bytes, 2, Damage::UnknownType);
}

/// The fixture, version 1, with a disconnect appended by the writer.
fn with_a_disconnect(role: ImagingRole) -> (TempRoot, Vec<u8>) {
    let root = TempRoot::new();
    root.put(FIXTURE);
    let opened = root.open(disk()).unwrap();
    let (_, written) = opened.journal.step_intent(Intent {
        step: Step::Disconnect(role),
        command_id: None,
        cutoff: false,
    });
    wait(written).unwrap();
    drop(opened.journal);
    let bytes = root.bytes();
    (root, bytes)
}

#[test]
fn a_disconnect_is_a_version_2_record_in_a_version_1_journal() {
    for (role, name) in [
        (ImagingRole::Camera, "camera"),
        (ImagingRole::FilterWheel, "filter_wheel"),
    ] {
        let (root, bytes) = with_a_disconnect(role);
        assert_eq!(&bytes[..FIXTURE.len()], FIXTURE, "version 1 was rewritten");
        let added = String::from_utf8(bytes[FIXTURE.len()..].to_vec()).unwrap();
        assert!(added[9..].starts_with("{\"v\":2,\"seq\":6,"), "{added}");
        let command = format!("\"command\":{{\"kind\":\"disconnect\",\"role\":\"{name}\"}}");
        assert!(added.contains(&command), "{added}");
        assert_eq!(root.open(disk()).unwrap().records.len(), 6);
    }
}

#[test]
fn a_disconnect_under_version_1_or_of_the_mount_is_refused() {
    let (_root, bytes) = with_a_disconnect(ImagingRole::Camera);
    let added = String::from_utf8(bytes[FIXTURE.len()..].to_vec()).unwrap();
    let json = &added[9..added.len() - 1];
    for (from, to) in [
        ("\"v\":2", "\"v\":1"),
        ("\"camera\"", "\"mount\""),
        ("\"camera\"", "\"guider\""),
    ] {
        let mut changed = FIXTURE.to_vec();
        changed.extend(line(&json.replacen(from, to, 1)));
        refused(&changed, 6, Damage::NotARecord);
    }
}

/// A `finding_accepted` as it is written after the fixture's five records.
const ACCEPTANCE: &str = "{\"v\":3,\"seq\":6,\"at\":\"2026-01-02T03:04:10.000Z\",\
    \"run\":\"run-2\",\"type\":\"finding_accepted\",\
    \"frame\":\"s20260102T030405Z-000000-0001\",\"attempt\":1,\
    \"finding\":\"lost_after_validation\",\"decision\":\"frame_gone\",\
    \"command_id\":\"command-2\"}";

#[test]
fn an_accepted_finding_is_a_version_3_record() {
    let mut bytes = FIXTURE.to_vec();
    bytes.extend(line(ACCEPTANCE));
    let root = TempRoot::new();
    root.put(&bytes);
    let opened = root.open(disk()).unwrap();
    assert_eq!(
        opened.records[5].entry,
        Entry::FindingAccepted {
            frame: frame(1),
            attempt: 1,
            finding: Finding::LostAfterValidation,
            decision: FindingDecision::FrameGone,
            command_id: "command-2".into(),
        }
    );
    for (from, to) in [
        ("\"v\":3", "\"v\":2"),
        ("\"v\":3", "\"v\":1"),
        ("frame_gone", "frame_back"),
        ("lost_after_validation", "found"),
    ] {
        let mut changed = FIXTURE.to_vec();
        changed.extend(line(&ACCEPTANCE.replacen(from, to, 1)));
        refused(&changed, 6, Damage::NotARecord);
    }
}

/// An `image_not_kept` as it is written after the fixture's five records.
/// Written by hand from the format in `docs/06-session-journal.md`.
const NOT_KEPT: &str = "{\"v\":4,\"seq\":6,\"at\":\"2026-01-02T03:04:10.000Z\",\
    \"run\":\"run-2\",\"type\":\"image_not_kept\",\
    \"reason\":\"the delivery failed: invented\",\
    \"kept_path\":\"unclaimed/image-0001.part\"}";

#[test]
fn an_image_not_kept_is_a_version_4_record() {
    let mut bytes = FIXTURE.to_vec();
    bytes.extend(line(NOT_KEPT));
    let root = TempRoot::new();
    root.put(&bytes);
    let opened = root.open(disk()).unwrap();
    assert_eq!(
        opened.records[5].entry,
        Entry::ImageNotKept {
            reason: "the delivery failed: invented".into(),
            kept_path: Some("unclaimed/image-0001.part".into()),
        }
    );
    drop(opened);
    // Without a path, and not under an older version, or with a field added.
    let without = NOT_KEPT.replacen(",\"kept_path\":\"unclaimed/image-0001.part\"", "", 1);
    let mut bytes = FIXTURE.to_vec();
    bytes.extend(line(&without));
    root.put(&bytes);
    let opened = root.open(disk()).unwrap();
    assert_eq!(
        opened.records[5].entry,
        Entry::ImageNotKept {
            reason: "the delivery failed: invented".into(),
            kept_path: None,
        }
    );
    drop(opened);
    for (from, to) in [
        ("\"v\":4", "\"v\":3"),
        ("\"v\":4", "\"v\":1"),
        ("\"reason\"", "\"extra\":1,\"reason\""),
    ] {
        let mut changed = FIXTURE.to_vec();
        changed.extend(line(&NOT_KEPT.replacen(from, to, 1)));
        refused(&changed, 6, Damage::NotARecord);
    }
}

/// A `guiding_interrupted` as it is written after the fixture's five records.
/// Written by hand from the format in `docs/06-session-journal.md`.
const INTERRUPTED: &str = "{\"v\":5,\"seq\":6,\"at\":\"2026-01-02T03:04:10.000Z\",\
    \"run\":\"run-2\",\"type\":\"guiding_interrupted\",\
    \"frame\":\"s20260102T030405Z-000000-0001\",\"attempt\":1,\
    \"reason\":\"invented\",\"pauses\":true}";

#[test]
fn an_interrupted_guiding_is_a_version_5_record() {
    let mut bytes = FIXTURE.to_vec();
    bytes.extend(line(INTERRUPTED));
    let root = TempRoot::new();
    root.put(&bytes);
    let opened = root.open(disk()).unwrap();
    assert_eq!(
        opened.records[5].entry,
        Entry::GuidingInterrupted {
            frame: frame(1),
            attempt: 1,
            reason: "invented".into(),
            pauses: true,
        }
    );
    drop(opened);
    for (from, to) in [
        ("\"v\":5", "\"v\":4"),
        ("\"v\":5", "\"v\":1"),
        (",\"pauses\":true", ""),
        ("\"reason\"", "\"extra\":1,\"reason\""),
    ] {
        let mut changed = FIXTURE.to_vec();
        changed.extend(line(&INTERRUPTED.replacen(from, to, 1)));
        refused(&changed, 6, Damage::NotARecord);
    }
}

/// A version 6 record after the fixture's five, written by hand from the
/// format in `docs/06-session-journal.md`.
fn sixth_version(seq: u64, rest: &str) -> String {
    format!(
        "{{\"v\":6,\"seq\":{seq},\"at\":\"2026-01-02T03:04:{seq:02}.000Z\",\"run\":\"run-2\",{rest}}}"
    )
}

#[test]
fn a_pause_and_a_cover_word_are_version_6_records() {
    let paused = sixth_version(6, "\"type\":\"sequence_paused\",\"reason\":\"invented\"");
    let covered = sixth_version(
        7,
        "\"type\":\"cover_confirmed\",\"block\":2,\"cover\":\"on\"",
    );
    let mut bytes = FIXTURE.to_vec();
    bytes.extend(line(&paused));
    bytes.extend(line(&covered));
    let root = TempRoot::new();
    root.put(&bytes);
    let opened = root.open(disk()).unwrap();
    assert_eq!(
        opened.records[5].entry,
        Entry::SequencePaused {
            reason: "invented".into()
        }
    );
    assert_eq!(
        opened.records[6].entry,
        Entry::CoverConfirmed {
            block: 2,
            cover: CoverWord::On,
            command_id: None,
        }
    );
    drop(opened);
    for (record, from, to) in [
        (&paused, "\"v\":6", "\"v\":5"),
        (&paused, "\"reason\"", "\"extra\":1,\"reason\""),
        (&paused, ",\"reason\":\"invented\"", ""),
    ] {
        let mut changed = FIXTURE.to_vec();
        changed.extend(line(&record.replacen(from, to, 1)));
        refused(&changed, 6, Damage::NotARecord);
    }
    for (from, to) in [("\"v\":6", "\"v\":1"), ("\"on\"", "\"ajar\"")] {
        let mut changed = FIXTURE.to_vec();
        changed.extend(line(&paused));
        changed.extend(line(&covered.replacen(from, to, 1)));
        refused(&changed, 7, Damage::NotARecord);
    }
}

#[test]
fn a_cover_word_carries_its_command_id_from_version_8() {
    let rest = "\"type\":\"cover_confirmed\",\"block\":2,\"cover\":\"off\",\"command_id\":\"c-1\"";
    let eighth = |v: u64| sixth_version(6, rest).replacen("\"v\":6", &format!("\"v\":{v}"), 1);
    let mut bytes = FIXTURE.to_vec();
    bytes.extend(line(&eighth(8)));
    let root = TempRoot::new();
    root.put(&bytes);
    let opened = root.open(disk()).unwrap();
    assert_eq!(
        opened.records[5].entry,
        Entry::CoverConfirmed {
            block: 2,
            cover: CoverWord::Off,
            command_id: Some("c-1".into()),
        }
    );
    drop(opened);
    // Content of version 8 under an older number is refused, and so is a
    // number nobody has defined yet.
    for v in [6, 7] {
        let mut changed = FIXTURE.to_vec();
        changed.extend(line(&eighth(v)));
        refused(&changed, 6, Damage::NotARecord);
    }
    let mut changed = FIXTURE.to_vec();
    changed.extend(line(&eighth(15)));
    refused(&changed, 6, Damage::UnknownVersion);
}

/// What reconcile derives from the fixture with these records after it.
fn derived(records: &[&str]) -> Report {
    let mut bytes = FIXTURE.to_vec();
    for (index, rest) in records.iter().enumerate() {
        bytes.extend(line(&sixth_version(6 + index as u64, rest)));
    }
    let root = TempRoot::new();
    root.put(&bytes);
    reconcile(root.open(disk()).unwrap(), &Disk).unwrap().1
}

#[test]
fn the_last_pause_and_the_cover_are_what_the_records_settle() {
    const ON: &str = "\"type\":\"cover_confirmed\",\"block\":1,\"cover\":\"on\"";
    const OFF: &str = "\"type\":\"cover_confirmed\",\"block\":2,\"cover\":\"off\"";
    let dark = "\"type\":\"step_intent\",\"step\":3,\"command\":{\"kind\":\"exposure\",\
        \"frame\":\"s20260102T030405Z-000000-0001\",\"attempt\":1,\"frame_type\":\"dark\",\
        \"seconds\":1.0,\"gain\":1,\"offset\":1}";
    let light = dark.replace("\"dark\"", "\"light\"");

    // An older journal settles nothing, and has no pause.
    let old = derived(&[]);
    assert_eq!((old.cover, old.last_pause), (Cover::NotKnown, None));
    assert_eq!(derived(&[dark]).cover, Cover::NotKnown);
    assert_eq!(derived(&[ON]).cover, Cover::On);
    assert_eq!(derived(&[ON, dark]).cover, Cover::On);
    assert_eq!(derived(&[ON, dark, OFF]).cover, Cover::Off);
    assert_eq!(derived(&[OFF, &light]).cover, Cover::Off);
    // A dark with no "on" before it contradicts the "off".
    assert_eq!(derived(&[OFF, dark]).cover, Cover::NotKnown);

    let report = derived(&[
        "\"type\":\"sequence_paused\",\"reason\":\"first\"",
        "\"type\":\"sequence_paused\",\"reason\":\"second\"",
    ]);
    assert_eq!(
        report.last_pause,
        Some(PauseRecord {
            at: "2026-01-02T03:04:07.000Z".into(),
            reason: "second".into(),
        })
    );
    assert!(!report.must_stop());
}

const CENTERED: &str = "\"type\":\"target_centered\",\"target\":\"M 31\",\"ra_hours\":0.712,\
    \"dec_degrees\":41.27,\"mount_ra_hours\":0.72,\"mount_dec_degrees\":41.3";

/// A record of the version given, after the fixture's five.
fn of_version(v: u64, seq: u64, rest: &str) -> String {
    sixth_version(seq, rest).replacen("\"v\":6", &format!("\"v\":{v}"), 1)
}

#[test]
fn a_centered_target_is_a_version_9_record() {
    let mut bytes = FIXTURE.to_vec();
    bytes.extend(line(&of_version(9, 6, CENTERED)));
    let root = TempRoot::new();
    root.put(&bytes);
    let opened = root.open(disk()).unwrap();
    assert_eq!(
        opened.records[5].entry,
        Entry::TargetCentered {
            target: "M 31".into(),
            ra_hours: 0.712,
            dec_degrees: 41.27,
            mount_ra_hours: 0.72,
            mount_dec_degrees: 41.3,
        }
    );
    drop(opened);
    // Older numbers, a field the reader does not know and a missing one.
    for record in [
        of_version(8, 6, CENTERED),
        of_version(
            9,
            6,
            &CENTERED.replacen("\"target\"", "\"extra\":1,\"target\"", 1),
        ),
        of_version(
            9,
            6,
            &CENTERED.replacen(",\"mount_dec_degrees\":41.3", "", 1),
        ),
    ] {
        let mut changed = FIXTURE.to_vec();
        changed.extend(line(&record));
        refused(&changed, 6, Damage::NotARecord);
    }
}

/// What reconcile derives from the fixture with these records after it, the
/// first of them of version 9.
fn derived_ninth(records: &[&str]) -> Report {
    let mut bytes = FIXTURE.to_vec();
    for (index, rest) in records.iter().enumerate() {
        bytes.extend(line(&of_version(9, 6 + index as u64, rest)));
    }
    let root = TempRoot::new();
    root.put(&bytes);
    reconcile(root.open(disk()).unwrap(), &Disk).unwrap().1
}

#[test]
fn a_centered_target_stands_until_something_moves_the_mount() {
    let step = |kind: &str| {
        format!("\"type\":\"step_intent\",\"step\":9,\"command\":{{\"kind\":\"{kind}\"}}")
    };
    let goto = "\"type\":\"step_intent\",\"step\":9,\"command\":{\"kind\":\"goto\",\
        \"ra_hours\":1.0,\"dec_degrees\":2.0}";
    let expected = CenteredRecord {
        target: "M 31".into(),
        ra_hours: 0.712,
        dec_degrees: 41.27,
        mount_ra_hours: 0.72,
        mount_dec_degrees: 41.3,
    };
    assert_eq!(derived_ninth(&[]).centered, None);
    assert_eq!(derived_ninth(&[CENTERED]).centered, Some(expected.clone()));
    // Guiding commands do not move the mount.
    let guide_stop = step("guide_stop");
    assert_eq!(
        derived_ninth(&[CENTERED, &guide_stop]).centered,
        Some(expected.clone())
    );
    for moved in [
        goto.to_owned(),
        goto.replace("\"goto\"", "\"flip\""),
        step("tracking_on"),
        step("tracking_off"),
        step("stop"),
    ] {
        assert_eq!(derived_ninth(&[CENTERED, &moved]).centered, None, "{moved}");
    }
    // A later centering is the one that counts.
    let later = CENTERED.replace("M 31", "M 33");
    assert_eq!(
        derived_ninth(&[CENTERED, goto, &later])
            .centered
            .map(|c| c.target),
        Some("M 33".to_owned())
    );
}

/// A light exposure's intent, with the pier side given.
fn light_intent(step: u64, number: u32, frame_type: &str, side: &str) -> String {
    format!(
        "\"type\":\"step_intent\",\"step\":{step},\"command\":{{\"kind\":\"exposure\",\
         \"frame\":\"s20260102T030405Z-000000-{number:04}\",\"attempt\":1,\
         \"frame_type\":\"{frame_type}\",\"seconds\":1.0,\"gain\":1,\"offset\":1{side}}}"
    )
}

const EAST: &str = ",\"pier_side\":\"east\"";
const WEST: &str = ",\"pier_side\":\"west\"";

#[test]
fn an_exposure_with_a_pier_side_is_a_version_10_record() {
    let east = light_intent(3, 2, "light", EAST);
    let mut bytes = FIXTURE.to_vec();
    bytes.extend(line(&of_version(10, 6, &east)));
    let root = TempRoot::new();
    root.put(&bytes);
    let opened = root.open(disk()).unwrap();
    assert!(matches!(
        opened.records[5].entry,
        Entry::StepIntent {
            command: RecordedStep::Exposure {
                pier_side: Some(RecordedPierSide::East),
                ..
            },
            ..
        }
    ));
    drop(opened);
    // An older number, and a side the reader does not know.
    for record in [
        of_version(9, 6, &east),
        of_version(10, 6, &east.replace("\"east\"", "\"unknown\"")),
    ] {
        let mut changed = FIXTURE.to_vec();
        changed.extend(line(&record));
        refused(&changed, 6, Damage::NotARecord);
    }
}

#[test]
fn reconcile_gives_each_light_exposure_with_its_side_in_the_journals_order() {
    let records = [
        light_intent(3, 2, "light", EAST),
        light_intent(4, 3, "dark", ""),
        light_intent(5, 4, "light", WEST),
        light_intent(6, 5, "light", ""),
    ];
    let mut bytes = FIXTURE.to_vec();
    for (index, rest) in records.iter().enumerate() {
        bytes.extend(line(&of_version(10, 6 + index as u64, rest)));
    }
    let root = TempRoot::new();
    root.put(&bytes);
    let report = reconcile(root.open(disk()).unwrap(), &Disk).unwrap().1;
    let sides: Vec<_> = report
        .light_sides
        .iter()
        .map(|(frame, side)| (frame.to_string(), *side))
        .collect();
    let frame = |number: u32| format!("s20260102T030405Z-000000-{number:04}");
    assert_eq!(
        sides,
        [
            (frame(2), Some(PierSide::East)),
            (frame(4), Some(PierSide::West)),
            (frame(5), None),
        ]
    );
}

#[test]
fn a_record_that_is_not_version_1_to_the_letter_is_refused() {
    let cases = [
        (5, "\"v\":1,", ""),
        (5, "\"seq\":5,", ""),
        (5, "\"run\":\"run-1\",", ""),
        (5, "\"kind\":\"dither\"", "\"kind\":\"wobble\""),
        (5, "\"step\":2", "\"step\":2,\"extra\":1"),
        (5, "\"pixels\":1.5", "\"pixels\":1.5,\"extra\":1"),
        (5, "\"amount_pixels\":3.0", "\"amount_pixels\":null"),
        (2, "\"type\"", "\"extra\":1,\"type\""),
        (1, "-0001\"", "-1\""),
        (4, "\"done\"", "\"finished\""),
    ];
    for (number, from, to) in cases {
        refused(&rewritten(number, from, to), number, Damage::NotARecord);
    }

    let mut garbage = FIXTURE.to_vec();
    garbage.extend(line("not json"));
    refused(&garbage, 6, Damage::NotARecord);
}

#[test]
fn a_journal_with_no_record_never_started() {
    let root = TempRoot::new();
    root.put(b"");
    match root.open(disk()) {
        Err(OpenError::NeverStarted { repaired, .. }) => assert_eq!(repaired, None),
        _ => panic!("expected a session that never started"),
    }

    root.put(&FIXTURE[..30]);
    match root.open(disk()) {
        Err(OpenError::NeverStarted { repaired, .. }) => {
            assert_eq!(repaired.unwrap().bytes, 30);
        }
        _ => panic!("expected a session that never started"),
    }
    assert_eq!(root.bytes(), b"");
}

/// An answer with an unknown, a busy, an alerting and a settled reading.
const ANSWERED: &str = "\"type\":\"operator_answered\",\"prompt\":\"mount_state\",\
    \"command_id\":\"c-1\",\"readings\":{\"mount\":{\
    \"connection\":{\"state\":\"settled\",\"property\":\"ok\",\"value\":\"connected\"},\
    \"tracking\":{\"state\":\"busy\",\"last\":\"On\"},\
    \"park\":{\"state\":\"alert\"},\
    \"pier_side\":{\"state\":\"unknown\",\"why\":\"never_reported\"},\
    \"sync_points\":{\"state\":\"settled\",\"property\":\"ok\",\"value\":0},\
    \"sync_delta\":{\"state\":\"unknown\",\"why\":\"deleted\"}},\
    \"camera\":{\"connection\":{\"state\":\"unknown\",\"why\":\"stale\"},\
    \"cooler\":{\"state\":\"unknown\",\"why\":\"unreadable\"},\
    \"temperature_celsius\":{\"state\":\"unknown\",\"why\":\"connection_lost\"},\
    \"exposure_seconds\":{\"state\":\"busy\"}}}";

#[test]
fn an_operators_answer_is_a_version_11_record_that_decides_nothing() {
    let mut bytes = FIXTURE.to_vec();
    bytes.extend(line(&of_version(11, 6, ANSWERED)));
    let root = TempRoot::new();
    root.put(&bytes);
    let report = reconcile(root.open(disk()).unwrap(), &Disk).unwrap().1;
    // It is listed and shown, and changes nothing else of the report.
    let [answer] = report.answers.as_slice() else {
        panic!("{:?}", report.answers);
    };
    assert_eq!(
        (answer.prompt.as_str(), answer.command_id.as_str()),
        ("mount_state", "c-1")
    );
    assert_eq!(
        answer.to_string(),
        "the operator's answer to the mount state prompt was accepted at \
         2026-01-02T03:04:06.000Z with these readings: mount: connection connected, tracking \
         busy (last On), park in alert, pier side unknown (never reported), position \
         not recorded, sync points 0, sync delta unknown (deleted); \
         camera: connection unknown (stale), cooler unknown (unreadable), temperature in C \
         unknown (connection lost), exposure in s busy"
    );
    let mut without = report.clone();
    without.answers.clear();
    assert_eq!(without, derived(&[]));
    assert!(!report.must_stop());

    // An older number, a number nobody has defined, and a member that is not
    // one of the record's.
    for (from, to, damage) in [
        ("\"v\":11", "\"v\":10", Damage::NotARecord),
        ("\"v\":11", "\"v\":15", Damage::UnknownVersion),
        (
            "\"camera\":{",
            "\"camera\":{\"serial\":\"x\",",
            Damage::NotARecord,
        ),
        (
            "\"park\":{",
            "\"park\":{\"value\":\"parked\",",
            Damage::NotARecord,
        ),
    ] {
        let mut changed = FIXTURE.to_vec();
        changed.extend(line(&of_version(11, 6, ANSWERED).replacen(from, to, 1)));
        refused(&changed, 6, damage);
    }
}

/// [`ANSWERED`] of a tracking mount, with the position that a record written
/// before ADR 0068 can hold.
fn answered_while_tracking() -> String {
    ANSWERED
        .replacen(
            "{\"state\":\"busy\",\"last\":\"On\"}",
            "{\"state\":\"settled\",\"property\":\"ok\",\"value\":\"on\"}",
            1,
        )
        .replacen(
            "\"sync_points\"",
            "\"position\":{\"state\":\"settled\",\"property\":\"idle\",\
             \"value\":{\"ra_hours\":1.5,\"dec_degrees\":20.0}},\"sync_points\"",
            1,
        )
}

#[test]
fn a_recorded_position_is_shown() {
    let mut bytes = FIXTURE.to_vec();
    bytes.extend(line(&of_version(11, 6, &answered_while_tracking())));
    let root = TempRoot::new();
    root.put(&bytes);
    let report = reconcile(root.open(disk()).unwrap(), &Disk).unwrap().1;
    let shown = report.answers[0].to_string();
    assert!(
        shown.contains("tracking on, ")
            && shown.contains("position RA 01h 30m 00s, Dec +20° 00′ 00″ of date"),
        "{shown}"
    );
}

#[test]
fn the_writer_writes_an_answer_as_it_is_read() {
    for answered in [ANSWERED.to_owned(), answered_while_tracking()] {
        written_as_read(11, &answered);
    }
}

/// A record of `version` is read, and written again under that version.
fn written_as_read(version: u64, answered: &str) {
    let mut bytes = FIXTURE.to_vec();
    bytes.extend(line(&of_version(version, 6, answered)));
    let root = TempRoot::new();
    root.put(&bytes);
    let entry = root.open(disk()).unwrap().records.pop().unwrap().entry;

    let root = TempRoot::new();
    root.put(FIXTURE);
    let opened = root.open(disk()).unwrap();
    wait(opened.journal.append(entry.clone())).unwrap();
    drop(opened);
    let written = String::from_utf8(root.bytes()).unwrap();
    assert!(
        written
            .lines()
            .last()
            .unwrap()
            .contains(&format!("{{\"v\":{version},")),
        "{written}"
    );
    assert_eq!(
        root.open(disk()).unwrap().records.pop().unwrap().entry,
        entry
    );
}

/// Every reading an answer's record can hold, as a member of `readings`.
const EVERY_READING: [(&str, &[&str]); 4] = [
    (
        "mount",
        &[
            "connection",
            "tracking",
            "park",
            "pier_side",
            "position",
            "sync_points",
            "sync_delta",
        ],
    ),
    (
        "camera",
        &[
            "connection",
            "cooler",
            "temperature_celsius",
            "exposure_seconds",
        ],
    ),
    ("filter_wheel", &["connection", "slot"]),
    ("guider", &["state", "equipment"]),
];

/// An `operator_answered` whose readings are never reported, but for the one
/// that is not read on this connection.
fn answered_not_read(device: &str, name: &str) -> String {
    let readings: Vec<String> = EVERY_READING
        .iter()
        .map(|(of, names)| {
            let members: Vec<String> = names
                .iter()
                .map(|member| {
                    let why = if (*of, *member) == (device, name) {
                        "not_read_on_this_connection"
                    } else {
                        "never_reported"
                    };
                    format!("\"{member}\":{{\"state\":\"unknown\",\"why\":\"{why}\"}}")
                })
                .collect();
            format!("\"{of}\":{{{}}}", members.join(","))
        })
        .collect();
    format!(
        "\"type\":\"operator_answered\",\"prompt\":\"recalibration\",\
         \"command_id\":\"c-1\",\"readings\":{{{}}}",
        readings.join(",")
    )
}

#[test]
fn a_reading_not_read_on_this_connection_makes_the_record_version_13() {
    for (device, names) in EVERY_READING {
        for name in names {
            let answered = answered_not_read(device, name);
            written_as_read(13, &answered);

            // An older reader's version cannot hold the word.
            for older in [11, 12] {
                let mut bytes = FIXTURE.to_vec();
                bytes.extend(line(&of_version(older, 6, &answered)));
                refused(&bytes, 6, Damage::NotARecord);
            }
        }
    }
    let mut bytes = FIXTURE.to_vec();
    bytes.extend(line(&of_version(
        13,
        6,
        &answered_not_read("guider", "equipment"),
    )));
    let root = TempRoot::new();
    root.put(&bytes);
    let report = reconcile(root.open(disk()).unwrap(), &Disk).unwrap().1;
    let shown = report.answers[0].to_string();
    assert!(
        shown.ends_with("equipment unknown (not read on this connection)"),
        "{shown}"
    );
}

#[test]
fn a_choice_is_shown_with_the_answer() {
    for (choice, said) in CHOICES.iter().zip([
        "expected pier side east",
        "expected pier side west",
        "frame to take again s20260102T030405Z-0a0b0c-0001",
        "tracking cutoff at 600.1 s past the meridian on the first side of the pier and 3600 s \
         on the second",
    ]) {
        let mut bytes = FIXTURE.to_vec();
        let answered = format!("{ANSWERED},\"choice\":{choice}");
        bytes.extend(line(&of_version(14, 6, &answered)));
        let root = TempRoot::new();
        root.put(&bytes);
        let report = reconcile(root.open(disk()).unwrap(), &Disk).unwrap().1;
        let shown = report.answers[0].to_string();
        let said = format!("accepted at 2026-01-02T03:04:06.000Z, choosing {said}, with these ");
        assert!(shown.contains(&said), "{shown}");
    }
}

/// Every choice an answer's record can hold (issue #416).
const CHOICES: [&str; 4] = [
    "{\"expected_pier_side\":\"east\"}",
    "{\"expected_pier_side\":\"west\"}",
    "{\"retake_frame\":\"s20260102T030405Z-0a0b0c-0001\"}",
    "{\"cutoff_limits\":{\"h_max_seconds\":600.1,\"h_end_seconds\":3600.0}}",
];

#[test]
fn a_choice_makes_the_record_version_14() {
    let with = |choice: &str| format!("{ANSWERED},\"choice\":{choice}");
    for choice in CHOICES {
        let answered = with(choice);
        written_as_read(14, &answered);
        // An older reader's version cannot hold it.
        for older in [11, 12, 13] {
            let mut bytes = FIXTURE.to_vec();
            bytes.extend(line(&of_version(older, 6, &answered)));
            refused(&bytes, 6, Damage::NotARecord);
        }
    }
    // A choice nobody has defined, one with a member too many or too few, a
    // side that is neither, and two choices in one.
    for choice in [
        "{\"expected_pier_side\":\"north\"}",
        "{\"retake_frame\":\"x\"}",
        "{\"other\":1}",
        "{\"cutoff_limits\":{\"h_max_seconds\":600.0}}",
        "{\"cutoff_limits\":{\"h_max_seconds\":600.0,\"h_end_seconds\":3600.0,\"x\":1}}",
        "{\"expected_pier_side\":\"east\",\"retake_frame\":\"s20260102T030405Z-0a0b0c-0001\"}",
    ] {
        let mut bytes = FIXTURE.to_vec();
        bytes.extend(line(&of_version(14, 6, &with(choice))));
        refused(&bytes, 6, Damage::NotARecord);
    }
}

const SKIPPED: &str = "\"type\":\"lights_skipped\",\
    \"frames\":[\"s20260102T030405Z-0a0b0c-0001\"],\"command_id\":\"c-1\"";

#[test]
fn skipped_lights_are_a_version_12_record_that_decides_nothing() {
    let mut bytes = FIXTURE.to_vec();
    bytes.extend(line(&of_version(12, 6, SKIPPED)));
    let root = TempRoot::new();
    root.put(&bytes);
    let opened = root.open(disk()).unwrap();
    let entry = opened.records[5].entry.clone();
    let Entry::LightsSkipped { frames, command_id } = &entry else {
        panic!("{entry:?}");
    };
    assert_eq!(command_id, "c-1");
    assert_eq!(frames.len(), 1);
    // Reconcile gives the frames, to be told to the operator, and is
    // otherwise as if nothing had been skipped (ADR 0070).
    let expected = Report {
        skipped_lights: frames.iter().copied().collect(),
        ..derived(&[])
    };
    assert_eq!(reconcile(opened, &Disk).unwrap().1, expected);

    // The writer writes it as it is read.
    let root = TempRoot::new();
    root.put(FIXTURE);
    let opened = root.open(disk()).unwrap();
    wait(opened.journal.append(entry.clone())).unwrap();
    drop(opened);
    let written = String::from_utf8(root.bytes()).unwrap();
    assert!(
        written.lines().last().unwrap().contains("{\"v\":12,"),
        "{written}"
    );
    assert_eq!(
        root.open(disk()).unwrap().records.pop().unwrap().entry,
        entry
    );

    for (from, to) in [
        ("\"v\":12", "\"v\":11"),
        ("\"command_id\"", "\"extra\":1,\"command_id\""),
        (",\"command_id\":\"c-1\"", ""),
    ] {
        let mut changed = FIXTURE.to_vec();
        changed.extend(line(&of_version(12, 6, SKIPPED).replacen(from, to, 1)));
        refused(&changed, 6, Damage::NotARecord);
    }
}
