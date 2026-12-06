//! Writes one file while its data arrives (ADR 0019).

use std::fmt;
use std::io::{self, Seek, SeekFrom, Write};

use crate::header::{BLOCK, Encoded, Header, HeaderError, Partial, datasum_card};

/// Writes the header, passes the data through unchanged, then pads it and
/// fills in `DATASUM`.
///
/// The data is the array as FITS stores it: big-endian, offset by 32768, rows
/// in the order received. Until [`Writer::finish`] returns `Ok` the output is
/// not a finished file. Syncing and naming it are the caller's.
pub struct Writer<W> {
    out: W,
    /// Where the `DATASUM` card is in `out`.
    datasum_at: u64,
    data_length: u64,
    written: u64,
    sum: DataSum,
    /// A write was refused or failed, so what `out` holds is not known.
    failed: bool,
}

impl<W: Write + Seek> Writer<W> {
    /// Writes the header at the current position of `out`, which must not be
    /// in append mode. A header that is refused writes nothing.
    pub fn new(out: W, header: &Header) -> Result<Self, WriteError> {
        Self::start(out, header.encode().map_err(WriteError::Header)?)
    }

    /// As [`Writer::new`], for the header of a file that is kept but is not a
    /// frame.
    pub fn partial(out: W, header: &Partial) -> Result<Self, WriteError> {
        Self::start(out, header.encode().map_err(WriteError::Header)?)
    }

    fn start(mut out: W, encoded: Encoded) -> Result<Self, WriteError> {
        let datasum_at = out.stream_position()? + encoded.datasum_at as u64;
        out.write_all(&encoded.bytes)?;
        Ok(Self {
            out,
            datasum_at,
            data_length: encoded.data_length,
            written: 0,
            sum: DataSum::default(),
            failed: false,
        })
    }

    /// Writes the next bytes of the data. Bytes past the end of the array are
    /// refused, and none of that call's bytes are written.
    pub fn write(&mut self, bytes: &[u8]) -> Result<(), WriteError> {
        if self.failed {
            return Err(WriteError::Failed);
        }
        self.failed = true;
        if bytes.len() as u64 > self.data_length - self.written {
            return Err(WriteError::TooMuchData);
        }
        self.out.write_all(bytes)?;
        self.sum.add(self.written, bytes);
        self.written += bytes.len() as u64;
        self.failed = false;
        Ok(())
    }

    /// Pads the data to a whole block, fills in `DATASUM`, flushes, and
    /// returns `out` positioned after the file.
    pub fn finish(mut self) -> Result<W, WriteError> {
        if self.failed {
            return Err(WriteError::Failed);
        }
        if self.written != self.data_length {
            return Err(WriteError::TooLittleData);
        }
        // Less than one block, so the length fits in `usize`.
        let padding = (BLOCK as u64 - self.written % BLOCK as u64) % BLOCK as u64;
        self.out.write_all(&[0; BLOCK][..padding as usize])?;
        let end = self.out.stream_position()?;
        self.out.seek(SeekFrom::Start(self.datasum_at))?;
        self.out.write_all(&datasum_card(Some(self.sum.get())))?;
        self.out.seek(SeekFrom::Start(end))?;
        self.out.flush()?;
        Ok(self.out)
    }
}

/// The 32-bit ones' complement sum of the data read as big-endian words (FITS
/// 4.0, section 4.4.2.7). Zero padding adds nothing to it.
#[derive(Default)]
struct DataSum(u32);

impl DataSum {
    /// `at` is how far into the data `bytes` starts.
    fn add(&mut self, at: u64, bytes: &[u8]) {
        let mut sum = u64::from(self.0);
        for (position, &byte) in (at..).zip(bytes) {
            let shift = 8 * (3 - position % 4);
            sum += u64::from(byte) << shift;
            // The carry out of 32 bits comes back in at the bottom.
            sum = (sum & 0xffff_ffff) + (sum >> 32);
        }
        // Each step above leaves at most 32 bits.
        self.0 = sum as u32;
    }

    fn get(&self) -> u32 {
        self.0
    }
}

/// Why a file was not written.
#[derive(Debug)]
pub enum WriteError {
    Header(HeaderError),
    /// More data than the dimensions hold.
    TooMuchData,
    /// Less data than the dimensions hold.
    TooLittleData,
    /// An earlier write was refused or failed.
    Failed,
    Io(io::Error),
}

impl fmt::Display for WriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Header(error) => error.fmt(f),
            Self::TooMuchData => f.write_str("more data than the image holds"),
            Self::TooLittleData => f.write_str("less data than the image holds"),
            Self::Failed => f.write_str("an earlier write was refused or failed"),
            Self::Io(error) => write!(f, "writing failed: {error}"),
        }
    }
}

impl std::error::Error for WriteError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Header(error) => Some(error),
            Self::Io(error) => Some(error),
            Self::TooMuchData | Self::TooLittleData | Self::Failed => None,
        }
    }
}

impl From<io::Error> for WriteError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}
