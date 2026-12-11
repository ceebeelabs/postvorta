//! FITS header rules, writer, reader and preview reduction.
//!
//! So far there is the header model, the writer, the reader and the preview, for the one
//! kind of file Postvorta handles: a single header and a two-dimensional
//! unsigned 16-bit array (ADR 0020). A [`Header`] holds the keywords of
//! docs/05-fits.md, section 1, and nothing else (ADR 0017). A [`HeaderReader`]
//! takes the file a driver delivers and, if it passes the checks, gives the
//! `Header` to write in its place (ADR 0019). Nothing here opens, syncs or
//! renames a file.

mod header;
mod preview;
mod reader;
mod writer;

pub use header::{
    Bayer, BayerPattern, DateObs, Header, HeaderError, Kind, Partial, RowOrder, Text, TextError,
};
pub use preview::{BACKGROUND, BLOCK_SIDE, Preview, PreviewError, SHADOW_SIGMAS, preview};
pub use reader::{
    Compared, Data, Delivered, Expected, Fault, HeaderReader, LengthError, Problem, Progress,
    ReadError, Reading, Rejected, Salvage, Source,
};
pub use writer::{WriteError, Writer};
