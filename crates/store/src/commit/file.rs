//! The length and CRC32 of what was meant to be written, and the read-back
//! that compares the file with them (step 4 of the protocol).

use std::io::{self, Read, Seek, SeekFrom, Write};

use crc32fast::Hasher;
use postvorta_fits::{Expected, Header, HeaderReader, Progress};

use super::{Cause, io_cause};

/// The bytes at the start that are held, since the writer goes back to them to
/// fill in `DATASUM`: two blocks.
const HELD: u64 = 2 * 2880;

/// Passes a file's bytes through and keeps their length and CRC32 as the
/// finished file should have them.
pub(super) struct Tally<W> {
    out: W,
    head: Vec<u8>,
    /// Of the bytes after the held ones, which are only ever appended.
    tail: Hasher,
    position: u64,
    length: u64,
}

impl<W> Tally<W> {
    pub fn new(out: W) -> Self {
        Self {
            out,
            head: Vec::new(),
            tail: Hasher::new(),
            position: 0,
            length: 0,
        }
    }

    pub fn get_mut(&mut self) -> &mut W {
        &mut self.out
    }

    /// The length and CRC32.
    pub fn written(&self) -> (u64, u32) {
        let mut sum = Hasher::new();
        sum.update(&self.head);
        sum.combine(&self.tail);
        (self.length, sum.finalize())
    }
}

impl<W: Write> Write for Tally<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.position >= HELD && self.position != self.length {
            return Err(io::Error::other(
                "a frame file is rewritten only at its start",
            ));
        }
        // A write that would cross out of the held part stops at its end.
        let bytes = match HELD.checked_sub(self.position) {
            Some(room) if room > 0 => &bytes[..bytes.len().min(room as usize)],
            _ => bytes,
        };
        let count = self.out.write(bytes)?;
        let written = &bytes[..count];
        if self.position < HELD {
            // Within `HELD`, so it fits in `usize`.
            let from = self.position as usize;
            if self.head.len() < from + count {
                self.head.resize(from + count, 0);
            }
            self.head[from..from + count].copy_from_slice(written);
        } else {
            self.tail.update(written);
        }
        self.position += count as u64;
        self.length = self.length.max(self.position);
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

impl<W: Seek> Seek for Tally<W> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.position = self.out.seek(to)?;
        Ok(self.position)
    }
}

/// Reads the whole file: its length and CRC32 are those written, its header
/// passes the checks against the request and is the one written, and the data
/// it implies is all there.
pub(super) fn validate(
    mut file: impl Read,
    length: u64,
    crc32: u32,
    header: &Header,
    expected: &Expected,
) -> Result<(), Cause> {
    let mut sum = Hasher::new();
    let mut seen = 0_u64;
    let mut reader = Some(HeaderReader::new(length));
    let mut data = None;
    let mut chunk = vec![0; 1 << 16];
    loop {
        let count = match file.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(io_cause("reading the temporary file back")(error)),
        };
        let bytes = &chunk[..count];
        sum.update(bytes);
        seen += count as u64;
        if let Some(header_reader) = reader.take() {
            match header_reader.read(bytes).map_err(|_| Cause::ReadBack)? {
                Progress::More(more) => reader = Some(more),
                Progress::Header(found, rest) => {
                    let (found, mut array) = found.check(expected).map_err(|_| Cause::ReadBack)?;
                    if found != *header {
                        return Err(Cause::ReadBack);
                    }
                    array.take(rest);
                    data = Some(array);
                }
            }
        } else if let Some(array) = &mut data {
            array.take(bytes);
        }
    }
    let complete = data.is_some_and(|array| array.finish().is_ok());
    if complete && seen == length && sum.finalize() == crc32 {
        Ok(())
    } else {
        Err(Cause::ReadBack)
    }
}
