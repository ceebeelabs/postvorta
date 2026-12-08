//! The access token (ADR 0032): 128 random bits, as 32 hex digits, in a file
//! only the user can read.
//!
//! The server reads the file for each request, so a rotation takes effect
//! without restarting the core.

use std::fmt;
use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

const NAME: &str = "token";
const DIGITS: usize = 32;
/// Read and write for the user, nothing for anyone else.
const MODE: u32 = 0o600;

/// It has no `Debug` or `Display`, so it is not printed by accident.
pub(crate) struct Token(String);

impl Token {
    /// For the `token` command and the login's cookie, and nothing else.
    pub(crate) fn reveal(&self) -> &str {
        &self.0
    }

    /// Compares every byte, so that the time taken does not tell how many of
    /// them were right.
    pub(crate) fn matches(&self, given: &[u8]) -> bool {
        given.len() == self.0.len()
            && self
                .0
                .bytes()
                .zip(given)
                .fold(0, |differs, (own, &given)| differs | (own ^ given))
                == 0
    }
}

/// Why there is no token to use. It holds no part of the file.
#[derive(Debug)]
pub enum TokenError {
    Io(io::Error),
    /// Others than the user may use the file.
    NotPrivate,
    /// The file does not hold a token.
    Malformed,
}

impl TokenError {
    /// Without the system's own message.
    pub(crate) fn for_log(&self) -> String {
        match self {
            Self::Io(error) => error.kind().to_string(),
            Self::NotPrivate | Self::Malformed => self.to_string(),
        }
    }
}

impl fmt::Display for TokenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "{error}"),
            Self::NotPrivate => f.write_str(
                "other users have access to the token file; replace the token with \
                 `postvorta token --rotate`",
            ),
            Self::Malformed => f.write_str(
                "the token file does not hold a token; replace it with \
                 `postvorta token --rotate`",
            ),
        }
    }
}

impl From<io::Error> for TokenError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

pub(crate) fn path(folder: &Path) -> PathBuf {
    folder.join(NAME)
}

/// The token in `folder`. A file that cannot be used is left as it is.
pub(crate) fn read(folder: &Path) -> Result<Token, TokenError> {
    let file = File::open(path(folder))?;
    if file.metadata()?.permissions().mode() & 0o077 != 0 {
        return Err(TokenError::NotPrivate);
    }
    let mut text = Vec::new();
    // One byte more than a token and its newline shows a file that is longer.
    file.take(DIGITS as u64 + 2).read_to_end(&mut text)?;
    let digits = text.strip_suffix(b"\n").unwrap_or(&text);
    if digits.len() != DIGITS || !digits.iter().all(|b| b"0123456789abcdef".contains(b)) {
        return Err(TokenError::Malformed);
    }
    Ok(Token(digits.iter().map(|&b| char::from(b)).collect()))
}

/// The token in `folder`, which must exist, made first if there is none.
pub(crate) fn read_or_create(folder: &Path) -> Result<Token, TokenError> {
    match read(folder) {
        Err(TokenError::Io(error)) if error.kind() == ErrorKind::NotFound => {}
        found => return found,
    }
    let new = write_new(folder)?;
    // A link does not replace: if a token appeared meanwhile, it stays.
    let linked = fs::hard_link(&new, path(folder));
    fs::remove_file(&new)?;
    match linked {
        Err(error) if error.kind() != ErrorKind::AlreadyExists => return Err(error.into()),
        _ => {}
    }
    File::open(folder)?.sync_all()?;
    read(folder)
}

/// Replaces the token in `folder`, which must exist, whatever the file holds.
pub(crate) fn rotate(folder: &Path) -> Result<Token, TokenError> {
    let new = write_new(folder)?;
    if let Err(error) = fs::rename(&new, path(folder)) {
        let _ = fs::remove_file(&new);
        return Err(error.into());
    }
    File::open(folder)?.sync_all()?;
    read(folder)
}

fn random() -> io::Result<String> {
    let mut bytes = [0; DIGITS / 2];
    getrandom::fill(&mut bytes)
        .map_err(|error| io::Error::other(format!("no random bytes: {error}")))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// A new token, complete and synced, in a file of its own beside the real one.
fn write_new(folder: &Path) -> io::Result<PathBuf> {
    // The name is random too, and has nothing of the token in it.
    let new = folder.join(format!("{NAME}.{}.new", random()?));
    let token = random()?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(MODE)
        .open(&new)?;
    let written = file
        // Whatever the umask took away.
        .set_permissions(Permissions::from_mode(MODE))
        .and_then(|()| file.write_all(format!("{token}\n").as_bytes()))
        .and_then(|()| file.sync_all());
    if let Err(error) = written {
        let _ = fs::remove_file(&new);
        return Err(error);
    }
    Ok(new)
}
