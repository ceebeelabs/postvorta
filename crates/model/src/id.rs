//! Session and frame IDs (ADR 0036).
//!
//! Each ID has one spelling, so a file name read back from disk either is the
//! ID or is refused.

use std::fmt;
use std::str::FromStr;

/// A calendar time in UTC, to the second, with a four-digit year.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UtcSecond {
    year: u16,
    month: u8,
    day: u8,
    hour: u8,
    minute: u8,
    second: u8,
}

impl UtcSecond {
    /// `None` if there is no such time. Second 60 is not accepted.
    pub fn new(year: u16, month: u8, day: u8, hour: u8, minute: u8, second: u8) -> Option<Self> {
        let leap =
            year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
        let days = match month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 if leap => 29,
            2 => 28,
            _ => return None,
        };
        let exists = year <= 9999 && (1..=days).contains(&day);
        (exists && hour < 24 && minute < 60 && second < 60).then_some(Self {
            year,
            month,
            day,
            hour,
            minute,
            second,
        })
    }
}

/// `s<UTC as YYYYMMDDTHHMMSSZ>-<6 lowercase hex digits>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SessionId {
    start: UtcSecond,
    random: [u8; 3],
}

impl SessionId {
    /// The caller supplies the clock reading and the random bytes.
    pub fn new(start: UtcSecond, random: [u8; 3]) -> Self {
        Self { start, random }
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let UtcSecond {
            year,
            month,
            day,
            hour,
            minute,
            second,
        } = self.start;
        let [a, b, c] = self.random;
        write!(
            f,
            "s{year:04}{month:02}{day:02}T{hour:02}{minute:02}{second:02}Z-{a:02x}{b:02x}{c:02x}"
        )
    }
}

impl FromStr for SessionId {
    type Err = ParseIdError;

    fn from_str(text: &str) -> Result<Self, ParseIdError> {
        // The digits of `text` between two byte positions.
        let number = |from: usize, to: usize, radix: u32| {
            let digits = text.get(from..to).ok_or(ParseIdError)?;
            u32::from_str_radix(digits, radix).map_err(|_| ParseIdError)
        };
        let two = |from| u8::try_from(number(from, from + 2, 10)?).map_err(|_| ParseIdError);
        let year = u16::try_from(number(1, 5, 10)?).map_err(|_| ParseIdError)?;
        let start = UtcSecond::new(year, two(5)?, two(7)?, two(10)?, two(12)?, two(14)?)
            .ok_or(ParseIdError)?;
        let [_, a, b, c] = number(18, 24, 16)?.to_be_bytes();
        let id = Self::new(start, [a, b, c]);
        // Refuses a wrong separator, a sign, capital hex and anything after.
        if id.to_string() == text {
            Ok(id)
        } else {
            Err(ParseIdError)
        }
    }
}

/// The session ID, `-`, and the frame's number in planned order, written with
/// at least 4 digits. Past 9999 the text no longer sorts in number order; the
/// type's own order does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FrameId {
    session: SessionId,
    number: u32,
}

impl FrameId {
    pub fn new(session: SessionId, number: u32) -> Self {
        Self { session, number }
    }

    pub fn session(self) -> SessionId {
        self.session
    }

    pub fn number(self) -> u32 {
        self.number
    }
}

impl fmt::Display for FrameId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}-{:04}", self.session, self.number)
    }
}

impl FromStr for FrameId {
    type Err = ParseIdError;

    fn from_str(text: &str) -> Result<Self, ParseIdError> {
        let (session, number) = text.rsplit_once('-').ok_or(ParseIdError)?;
        let id = Self::new(session.parse()?, number.parse().map_err(|_| ParseIdError)?);
        if id.to_string() == text {
            Ok(id)
        } else {
            Err(ParseIdError)
        }
    }
}

/// The text is not an ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParseIdError;

impl fmt::Display for ParseIdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("not a session or frame ID")
    }
}

impl std::error::Error for ParseIdError {}
