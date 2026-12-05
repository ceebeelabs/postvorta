//! The Postvorta binary.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "usage: postvorta [--config <path>]";

/// The `--config` path. `None` for arguments that are not understood.
fn arguments(mut args: impl Iterator<Item = OsString>) -> Option<Option<PathBuf>> {
    match (args.next(), args.next(), args.next()) {
        (None, ..) => Some(None),
        (Some(flag), Some(path), None) if flag == "--config" => Some(Some(path.into())),
        _ => None,
    }
}

fn main() -> ExitCode {
    let Some(config) = arguments(std::env::args_os().skip(1)) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let Some(home) = std::env::home_dir().filter(|home| home.is_absolute()) else {
        eprintln!("postvorta: the home folder is not known");
        return ExitCode::FAILURE;
    };
    match postvorta::start(&home, config.as_deref()) {
        Ok(_running) => {
            // Nothing runs on the configuration yet; the lock ends with this.
            println!("postvorta: configuration read; there is nothing to run yet");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("postvorta: {error}");
            ExitCode::FAILURE
        }
    }
}
