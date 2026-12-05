//! A temporary home folder, so no test touches the real one.
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU32, Ordering};

pub struct TempHome(PathBuf);

impl TempHome {
    pub fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!(
            "postvorta-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(path.join("data")).unwrap();
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn support(&self) -> PathBuf {
        self.0.join("Library/Application Support/Postvorta")
    }

    pub fn logs(&self) -> PathBuf {
        self.0.join("Library/Logs/Postvorta")
    }

    /// A line of configuration that names this home's data root.
    pub fn data_root_line(&self) -> String {
        format!("data_root = '{}'\n", self.0.join("data").display())
    }

    /// Writes the configuration at its default place.
    pub fn configure(&self, text: &str) {
        fs::create_dir_all(self.support()).unwrap();
        fs::write(self.support().join("config.toml"), text).unwrap();
    }

    /// Runs the binary with this folder as its home.
    pub fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_postvorta"))
            .args(args)
            .env("HOME", &self.0)
            .output()
            .unwrap()
    }

    /// Everything in every file of the log folder.
    pub fn log_text(&self) -> String {
        let mut text = String::new();
        for entry in fs::read_dir(self.logs()).unwrap() {
            text += &fs::read_to_string(entry.unwrap().path()).unwrap();
        }
        text
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}
