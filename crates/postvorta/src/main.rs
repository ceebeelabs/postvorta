//! The Postvorta binary.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "usage: postvorta [--config <path>]\n       postvorta token [--rotate]";

enum Command {
    /// Run the core, with the `--config` path if one is given.
    Serve(Option<PathBuf>),
    Token {
        rotate: bool,
    },
}

/// `None` for arguments that are not understood.
fn arguments(mut args: impl Iterator<Item = OsString>) -> Option<Command> {
    match (args.next(), args.next(), args.next()) {
        (None, ..) => Some(Command::Serve(None)),
        (Some(flag), Some(path), None) if flag == "--config" => {
            Some(Command::Serve(Some(path.into())))
        }
        (Some(word), None, _) if word == "token" => Some(Command::Token { rotate: false }),
        (Some(word), Some(flag), None) if word == "token" && flag == "--rotate" => {
            Some(Command::Token { rotate: true })
        }
        _ => None,
    }
}

fn main() -> ExitCode {
    let Some(command) = arguments(std::env::args_os().skip(1)) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let Some(home) = std::env::home_dir().filter(|home| home.is_absolute()) else {
        eprintln!("postvorta: the home folder is not known");
        return ExitCode::FAILURE;
    };
    let done = match command {
        Command::Token { rotate } => {
            postvorta::token(&home, rotate).map(|token| println!("{token}"))
        }
        Command::Serve(config) => return serve(&home, config.as_deref()),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("postvorta: {error}");
            ExitCode::FAILURE
        }
    }
}

fn serve(home: &Path, config: Option<&Path>) -> ExitCode {
    // The instance lock is held while `running` lives.
    let started = postvorta::start(home, config)
        .and_then(|mut running| running.listen().map(|server| (running, server)));
    let (_running, server) = match started {
        Ok(started) => started,
        Err(error) => {
            eprintln!("postvorta: {error}");
            return ExitCode::FAILURE;
        }
    };
    if let Err(error) = server.end_on_signals() {
        eprintln!("postvorta: the signals to quit cannot be caught: {error}");
        return ExitCode::FAILURE;
    }
    println!(
        "postvorta: listening on http://{}; `postvorta token` prints the token",
        server.address()
    );
    match server.run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("postvorta: the server stopped: {error}");
            ExitCode::FAILURE
        }
    }
}
