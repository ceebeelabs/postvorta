//! The calibration record's file. The records here are invented.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use postvorta_model::{CalibrationRecord, CalibrationStore, PierSide};
use postvorta_store::calibration::CalibrationFile;

struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "postvorta-calibration-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn file(&self) -> CalibrationFile {
        CalibrationFile::in_folder(&self.0)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn record(side: PierSide, data: &str) -> CalibrationRecord {
    CalibrationRecord {
        profile: "Guide".to_string(),
        pier_side: side,
        data: data.to_string(),
    }
}

#[test]
fn a_saved_record_is_read_back_replaced_and_removed() {
    let folder = Folder::new();
    assert_eq!(folder.file().load(), Ok(None));
    for saved in [
        record(PierSide::West, r#"{"calibrated":true,"xAngle":1.5}"#),
        record(PierSide::East, "other \" data\n"),
    ] {
        folder.file().save(&saved).unwrap();
        assert_eq!(folder.file().load(), Ok(Some(saved)));
    }
    folder.file().remove().unwrap();
    assert_eq!(folder.file().load(), Ok(None));
    // Having none is not an error.
    folder.file().remove().unwrap();
}

#[test]
fn what_cannot_be_read_is_an_error_and_not_a_record() {
    let folder = Folder::new();
    let path = folder.0.join("calibration.json");
    for bytes in [
        "",
        "{\"version\":1,\"profile\":\"Guide\"",
        r#"{"version":2,"profile":"Guide","pier_side":"west","data":"d"}"#,
        r#"{"version":1,"profile":"Guide","pier_side":"north","data":"d"}"#,
        r#"{"version":1,"profile":"Guide","pier_side":"west"}"#,
        r#"{"version":1,"profile":"Guide","pier_side":"west","data":"d","more":1}"#,
    ] {
        fs::write(&path, bytes).unwrap();
        assert!(folder.file().load().is_err(), "{bytes}");
    }
    // A new record replaces it.
    let saved = record(PierSide::West, "d");
    folder.file().save(&saved).unwrap();
    assert_eq!(folder.file().load(), Ok(Some(saved)));
}

#[test]
fn a_file_that_cannot_be_used_says_so() {
    let folder = Folder::new();
    // A folder where the file belongs.
    fs::create_dir(folder.0.join("calibration.json")).unwrap();
    assert!(folder.file().load().is_err());
    assert!(folder.file().save(&record(PierSide::West, "d")).is_err());
    assert!(folder.file().remove().is_err());
}

#[test]
fn a_part_left_by_a_stop_is_not_read() {
    let folder = Folder::new();
    let old = record(PierSide::West, "old");
    folder.file().save(&old).unwrap();
    fs::write(folder.0.join("calibration.json.part"), "{\"vers").unwrap();
    assert_eq!(folder.file().load(), Ok(Some(old)));
    let new = record(PierSide::East, "new");
    folder.file().save(&new).unwrap();
    assert_eq!(folder.file().load(), Ok(Some(new)));
}
