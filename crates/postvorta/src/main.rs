//! The Postvorta binary.

use std::ffi::OsString;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "usage: postvorta [--config <path>] [--listen <address:port>]\n       postvorta token [--rotate]";

enum Command {
    /// Run the core, with the `--config` path and the `--listen` address if
    /// they are given. The address wins over the configuration's.
    Serve {
        config: Option<PathBuf>,
        listen: Option<SocketAddr>,
    },
    Token {
        rotate: bool,
    },
}

/// `None` for arguments that are not understood, a flag given twice or an
/// address that is not an IP address and a port.
fn arguments(mut args: impl Iterator<Item = OsString>) -> Option<Command> {
    let first = args.next();
    if first.as_deref() == Some("token".as_ref()) {
        return match (args.next(), args.next()) {
            (None, _) => Some(Command::Token { rotate: false }),
            (Some(flag), None) if flag == "--rotate" => Some(Command::Token { rotate: true }),
            _ => None,
        };
    }
    let (mut config, mut listen) = (None, None);
    let mut next = first;
    while let Some(flag) = next {
        let value = args.next()?;
        if flag == "--config" && config.is_none() {
            config = Some(PathBuf::from(value));
        } else if flag == "--listen" && listen.is_none() {
            listen = Some(value.to_str()?.parse().ok()?);
        } else {
            return None;
        }
        next = args.next();
    }
    Some(Command::Serve { config, listen })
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
        Command::Serve { config, listen } => return serve(&home, config.as_deref(), listen),
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("postvorta: {error}");
            ExitCode::FAILURE
        }
    }
}

fn serve(home: &Path, config: Option<&Path>, listen: Option<SocketAddr>) -> ExitCode {
    // The instance lock is held while `running` lives.
    let started = postvorta::start(home, config).and_then(|mut running| {
        // The command line says more than the file.
        running.config.listen = listen.or(running.config.listen);
        running.listen().map(|server| (running, server))
    });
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
    // Before the startup message, which says that the core is serving.
    if let Some(warning) = server.startup_warning() {
        eprintln!("{warning}");
    }
    println!("{}", server.startup_message());
    match server.run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("postvorta: the server stopped: {error}");
            ExitCode::FAILURE
        }
    }
}
