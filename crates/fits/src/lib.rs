//! FITS header rules, writer, reader and preview reduction.
//!
//! So far there is the header model and the writer, for the one kind of file
//! Postvorta writes: a single header and a two-dimensional unsigned 16-bit
//! array (ADR 0020). A [`Header`] holds the keywords of docs/05-fits.md,
//! section 1, and nothing else (ADR 0017). Nothing here opens, syncs or
//! renames a file.

mod header;
mod writer;

pub use header::{
    Bayer, BayerPattern, DateObs, Header, HeaderError, Kind, RowOrder, Text, TextError,
};
pub use writer::{WriteError, Writer};
