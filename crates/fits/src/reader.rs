//! Reads the file a driver delivers, which is input and never output (ADR
//! 0019): its header is held in bounded memory, checked, and replaced by one
//! built from the allow-list.
//!
//! No message shows delivered text: errors name keywords. A value that differs
//! from the request or the camera is also given, with the expected one, as a
//! number or as a name this crate knows ([`Compared`]).

use std::fmt;

use crate::header::{
    BLOCK, Bayer, BayerPattern, CARD, DateObs, Header, HeaderError, ImageType, Kind, Partial,
    RowOrder, Text,
};

/// The most blocks a delivered header may take. This is a bound on memory,
/// chosen here: 1152 cards.
const HEADER_BLOCKS: usize = 32;

/// Reads the header of one delivery.
pub struct HeaderReader {
    /// The delivery's declared length: the BLOB's `size`.
    size: u64,
    bytes: Vec<u8>,
}

/// What [`HeaderReader::read`] made of the bytes so far.
#[derive(Debug)]
pub enum Progress<'a> {
    /// The header has not ended; all the bytes were taken. A delivery that
    /// ends here is short.
    More(HeaderReader),
    /// The header, and the bytes after its last block, which go to
    /// [`Data::take`].
    Header(Delivered, &'a [u8]),
}

impl HeaderReader {
    /// `size` is the length the delivery declares for itself.
    pub fn new(size: u64) -> Self {
        Self {
            size,
            bytes: Vec::new(),
        }
    }

    /// Takes the next bytes of the delivery.
    pub fn read(mut self, mut bytes: &[u8]) -> Result<Progress<'_>, ReadError> {
        while !bytes.is_empty() {
            let room = BLOCK - self.bytes.len() % BLOCK;
            let (part, rest) = bytes.split_at(room.min(bytes.len()));
            self.bytes.extend_from_slice(part);
            bytes = rest;
            if !self.bytes.len().is_multiple_of(BLOCK) {
                break;
            }
            let start = self.bytes.len() - BLOCK;
            if start == 0 && !is_simple(&self.bytes[..CARD]) {
                return Err(ReadError::NotFits);
            }
            let end = cards(&self.bytes[start..]).position(|card| card.trim_ascii_end() == b"END");
            if let Some(end) = end {
                let header_length = self.bytes.len() as u64;
                self.bytes.truncate(start + end * CARD);
                let delivered = Delivered {
                    size: self.size,
                    header_length,
                    cards: self.bytes,
                };
                return Ok(Progress::Header(delivered, bytes));
            }
            if self.bytes.len() == HEADER_BLOCKS * BLOCK {
                return Err(ReadError::TooLarge);
            }
        }
        Ok(Progress::More(self))
    }
}

/// Does not show the header.
impl fmt::Debug for HeaderReader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("HeaderReader(..)")
    }
}

/// Why a delivery has no header to check. Nothing of it can be kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadError {
    /// It does not start with `SIMPLE = T`.
    NotFits,
    /// `END` did not come within the limit.
    TooLarge,
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotFits => "the delivered file does not start with SIMPLE = T",
            Self::TooLarge => "the delivered header is over the size limit",
        })
    }
}

impl std::error::Error for ReadError {}

/// What the delivered header is checked against, and the values the core adds
/// to the new one. Each comes from the request, the camera's reported
/// properties or the core's own state; none is read from the delivery.
#[derive(Clone, Debug, PartialEq)]
pub struct Expected {
    /// The frame type asked for, with a light frame's filter and target.
    pub kind: Kind,
    pub exposure_seconds: f64,
    pub gain: i32,
    pub offset: i32,
    /// The camera's full frame, in pixels.
    pub width: u32,
    pub height: u32,
    /// `None` for a mono camera. A camera not known to be mono or color must
    /// not be passed as either.
    pub bayer: Option<Bayer>,
    /// Only when a cooling target is set.
    pub set_temperature_celsius: Option<f64>,
    pub software_version: Text,
    pub frame_id: Text,
    pub session_id: Text,
}

/// A delivered header, in memory only.
pub struct Delivered {
    size: u64,
    /// Bytes the header's blocks take in the delivery.
    header_length: u64,
    /// The cards before `END`.
    cards: Vec<u8>,
}

/// Does not show the header.
impl fmt::Debug for Delivered {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Delivered(..)")
    }
}

/// What a kept file's header is built from, when there is no frame for it.
#[derive(Clone, Copy, Debug)]
pub enum Source<'a> {
    /// An exposure was asked for: its values are what the delivery is checked
    /// against, and the core's own values come from it.
    Request(&'a Expected),
    /// No exposure was waiting for the image. Nothing is checked against a
    /// request, and the header has no frame ID and no value from one.
    Unclaimed {
        software_version: &'a Text,
        session_id: &'a Text,
    },
}

/// A header made of what passed, with the data to go with it. See
/// [`Delivered::salvage`].
#[derive(Debug)]
pub struct Salvage {
    pub header: Partial,
    pub data: Data,
    /// What was left out and why: every check that failed. For a request this
    /// is at least one fault; for an unclaimed image it may be none.
    pub faults: Vec<Fault>,
}

/// The values of a delivery that passed, before they are made a header.
struct Gathered {
    partial: Option<Partial>,
    faults: Vec<Fault>,
}

impl Delivered {
    /// Checks the header and builds the one to write, which takes only the
    /// allow-listed values (docs/05-fits.md, section 1). Every other card is
    /// left behind unread. Every check that fails is reported.
    pub fn check(&self, expected: &Expected) -> Result<(Header, Data), Rejected> {
        let Gathered { partial, faults } = self.gather(Source::Request(expected));
        // Both are `Some` unless there is a fault for them.
        let (Some(partial), true) = (partial, faults.is_empty()) else {
            return Err(Rejected(faults));
        };
        let (Some(date_obs), Some(instrument)) = (partial.date_obs, partial.instrument) else {
            return Err(Rejected(faults));
        };
        let header = Header {
            width: expected.width,
            height: expected.height,
            kind: expected.kind.clone(),
            exposure_seconds: expected.exposure_seconds,
            date_obs,
            gain: partial.gain,
            offset: partial.offset,
            ccd_temperature_celsius: partial.ccd_temperature_celsius,
            set_temperature_celsius: expected.set_temperature_celsius,
            x_binning: 1,
            y_binning: 1,
            x_pixel_size_um: partial.x_pixel_size_um,
            y_pixel_size_um: partial.y_pixel_size_um,
            focal_length_mm: partial.focal_length_mm,
            row_order: RowOrder::TopDown,
            bayer: expected.bayer,
            instrument,
            software_version: expected.software_version.clone(),
            frame_id: expected.frame_id.clone(),
            session_id: expected.session_id.clone(),
        };
        // A header the writer would refuse is refused here, before any file.
        let encoded = header.encode().map_err(|error| {
            let (keyword, problem) = match error {
                HeaderError::Number(keyword) | HeaderError::Text(keyword, _) => {
                    (keyword, Problem::Unwritable)
                }
                HeaderError::Dimensions => ("NAXIS1", Problem::Unsupported),
                HeaderError::Binning => ("XBINNING", Problem::Unsupported),
            };
            Rejected(vec![Fault { keyword, problem }])
        })?;
        Ok((header, self.data(encoded.data_length)))
    }

    /// Builds a header of the values that pass their checks, leaving out each
    /// one that fails, so that the pixels can be kept (docs/05-fits.md,
    /// section 4). The pixels must be readable: a single unsigned 16-bit
    /// two-dimensional array with a positive size. Where they are not,
    /// this refuses and nothing can be kept.
    ///
    /// The array's size is the delivered one, since the file cannot be
    /// described without it; a size that differs from a request is a fault
    /// all the same. With [`Source::Request`] a value is kept only if it
    /// agrees with the request; with [`Source::Unclaimed`] it is kept if it
    /// can be read.
    pub fn salvage(&self, source: Source<'_>) -> Result<Salvage, Rejected> {
        let Gathered {
            partial,
            mut faults,
        } = self.gather(source);
        let Some(mut header) = partial else {
            return Err(Rejected(faults));
        };
        let encoded = loop {
            match header.encode() {
                Ok(encoded) => break encoded,
                Err(HeaderError::Number(keyword)) if header.omit_number(keyword) => {
                    faults.push(Fault {
                        keyword,
                        problem: Problem::Unwritable,
                    });
                }
                Err(HeaderError::Number(keyword) | HeaderError::Text(keyword, _)) => {
                    faults.push(Fault {
                        keyword,
                        problem: Problem::Unwritable,
                    });
                    return Err(Rejected(faults));
                }
                Err(HeaderError::Dimensions) => {
                    faults.push(Fault {
                        keyword: "NAXIS1",
                        problem: Problem::Unsupported,
                    });
                    return Err(Rejected(faults));
                }
                Err(HeaderError::Binning) => {
                    faults.push(Fault {
                        keyword: "XBINNING",
                        problem: Problem::Unsupported,
                    });
                    return Err(Rejected(faults));
                }
            }
        };
        let data = self.data(encoded.data_length);
        Ok(Salvage {
            header,
            data,
            faults,
        })
    }

    fn data(&self, data_length: u64) -> Data {
        let array_end = self.header_length.saturating_add(data_length);
        Data {
            size: self.size,
            array_end,
            file_end: array_end
                .checked_next_multiple_of(BLOCK as u64)
                .unwrap_or(u64::MAX),
            seen: self.header_length,
        }
    }

    /// Runs every check. The header is `None` where the pixels cannot be
    /// read, which is a fault of the data's own keywords: the type, the
    /// dimensions, the scaling and the blank value.
    fn gather(&self, source: Source<'_>) -> Gathered {
        let mut checks = Checks {
            cards: &self.cards,
            faults: Vec::new(),
        };
        let expected = match source {
            Source::Request(expected) => Some(expected),
            Source::Unclaimed { .. } => None,
        };

        // The data: a single unsigned 16-bit array.
        checks.require("BITPIX", integer, |&v| v == 16, Problem::Unsupported);
        checks.require("NAXIS", integer, |&v| v == 2, Problem::Unsupported);
        let width = checks.dimension("NAXIS1", expected.map(|e| e.width));
        let height = checks.dimension("NAXIS2", expected.map(|e| e.height));
        checks.require("BZERO", real, |&v| v == 32768.0, Problem::Unsupported);
        checks.require("BSCALE", real, |&v| v == 1.0, Problem::Unsupported);
        if !matches!(checks.find("BLANK"), Ok(None)) {
            checks.fault("BLANK", Problem::Unsupported);
        }
        // A fault in the dimensions leaves `None` above; any other is in the
        // type or the scaling, which leave the pixels unreadable.
        let unreadable = checks
            .faults
            .iter()
            .any(|fault| !matches!(fault.keyword, "NAXIS1" | "NAXIS2"));

        let row_order = checks.passes(
            "ROWORDER",
            string,
            |v| v == "TOP-DOWN",
            Problem::Unsupported,
            RowOrder::TopDown,
        );
        let x_binning = checks.passes("XBINNING", integer, |&v| v == 1, Problem::Unsupported, 1);
        let y_binning = checks.passes("YBINNING", integer, |&v| v == 1, Problem::Unsupported, 1);

        let image_type = checks.image_type(expected.map(|e| &e.kind));
        let exposure_seconds = match expected {
            Some(expected) => {
                let seconds = expected.exposure_seconds;
                checks.equals("EXPTIME", real, seconds, Reading::real)
            }
            None => checks.optional("EXPTIME", real),
        };
        let gain = checks.setting("GAIN", expected.map(|e| e.gain));
        let offset = checks.setting("OFFSET", expected.map(|e| e.offset));
        let date_obs = checks.required("DATE-OBS", |value| DateObs::new(&string(value)?));
        let instrument = checks.required("INSTRUME", |value| Text::new(&string(value)?).ok());
        let ccd_temperature_celsius = checks.optional("CCD-TEMP", real);
        let x_pixel_size_um = checks.optional("XPIXSZ", real);
        let y_pixel_size_um = checks.optional("YPIXSZ", real);
        let focal_length_mm = checks.optional("FOCALLEN", real);
        let bayer = checks.bayer(expected.map(|e| e.bayer));

        let (Some(width), Some(height), false) = (width, height, unreadable) else {
            return Gathered {
                partial: None,
                faults: checks.faults,
            };
        };
        let (kind, filter, object, software_version, frame_id, session_id) = match source {
            Source::Request(expected) => {
                let (filter, object) = match &expected.kind {
                    Kind::Light { filter, object } => (filter.clone(), Some(object.clone())),
                    Kind::Dark | Kind::Bias => (None, None),
                };
                // The request's filter and target only go with an image that
                // is the kind of frame it asked for.
                let named = image_type.is_some();
                (
                    image_type,
                    filter.filter(|_| named),
                    object.filter(|_| named),
                    expected.software_version.clone(),
                    Some(expected.frame_id.clone()),
                    Some(expected.session_id.clone()),
                )
            }
            Source::Unclaimed {
                software_version,
                session_id,
            } => (
                image_type,
                None,
                None,
                software_version.clone(),
                None,
                Some(session_id.clone()),
            ),
        };
        let partial = Partial {
            width,
            height,
            image_type: kind,
            filter,
            object,
            exposure_seconds,
            date_obs,
            gain,
            offset,
            ccd_temperature_celsius,
            // Only when a cooling target is set, and then the core's value.
            set_temperature_celsius: expected.and_then(|e| e.set_temperature_celsius),
            x_binning,
            y_binning,
            x_pixel_size_um,
            y_pixel_size_um,
            focal_length_mm,
            row_order,
            bayer,
            instrument,
            software_version,
            frame_id,
            session_id,
        };
        Gathered {
            partial: Some(partial),
            faults: checks.faults,
        }
    }
}

/// One check that failed. It names the keyword; only a
/// [`Problem::Mismatch`] has values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fault {
    pub keyword: &'static str,
    pub problem: Problem,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    Missing,
    /// Not in the form its type takes.
    Unreadable,
    /// Given more than once, and not written the same way each time.
    Repeated,
    /// Not a kind of frame Postvorta stores.
    Unsupported,
    /// Differs from the request or the camera, with the two values. `None`
    /// where there is no value to expect: a mono camera's Bayer cards.
    Mismatch(Option<Compared>),
    /// A gain or offset with a fraction.
    NotIntegral,
    /// Does not fit in the new header.
    Unwritable,
}

/// The two values of a [`Problem::Mismatch`], for the operator to tell a wrong
/// request from a wrong delivery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Compared {
    /// From the request or the camera.
    pub expected: Reading,
    /// `None` where the delivery holds text that is not a name known here,
    /// which no message shows.
    pub delivered: Option<Reading>,
}

/// A value a message may show. It cannot hold delivered text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reading {
    Whole(i64),
    /// The bits of an `f64`; see [`Reading::real`].
    Real(u64),
    /// A frame type or a Bayer pattern.
    Name(&'static str),
}

impl Reading {
    pub fn real(value: f64) -> Self {
        Self::Real(value.to_bits())
    }
}

impl fmt::Display for Reading {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Whole(value) => value.fmt(f),
            Self::Real(bits) => f64::from_bits(bits).fmt(f),
            Self::Name(name) => f.write_str(name),
        }
    }
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let problem = match self.problem {
            Problem::Missing => "is missing",
            Problem::Unreadable => "cannot be read",
            Problem::Repeated => "is given twice and the two differ",
            Problem::Unsupported => "is not supported",
            Problem::Mismatch(_) => "differs from the request or the camera",
            Problem::NotIntegral => "is not a whole number",
            Problem::Unwritable => "does not fit in the new header",
        };
        write!(f, "{} {problem}", self.keyword)?;
        let Problem::Mismatch(Some(Compared {
            expected,
            delivered,
        })) = self.problem
        else {
            return Ok(());
        };
        write!(f, " (expected {expected}")?;
        if let Some(delivered) = delivered {
            write!(f, ", delivered {delivered}")?;
        }
        f.write_str(")")
    }
}

/// Why a frame fails the checks: at least one [`Fault`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rejected(Vec<Fault>);

impl Rejected {
    pub fn faults(&self) -> &[Fault] {
        &self.0
    }
}

impl From<Vec<Fault>> for Rejected {
    fn from(faults: Vec<Fault>) -> Self {
        Self(faults)
    }
}

impl fmt::Display for Rejected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (position, fault) in self.0.iter().enumerate() {
            if position > 0 {
                f.write_str("; ")?;
            }
            fault.fmt(f)?;
        }
        Ok(())
    }
}

impl std::error::Error for Rejected {}

/// Counts the bytes after the header and picks out the data array.
///
/// The delivery must be exactly the header's blocks and the array rounded up
/// to a whole block, and as long as it said it was. [`Data::finish`] says
/// whether it was; until then nothing shows that the data is whole.
#[derive(Debug)]
pub struct Data {
    size: u64,
    /// Where the array ends in the delivery.
    array_end: u64,
    /// Where the delivery must end.
    file_end: u64,
    seen: u64,
}

impl Data {
    /// Takes the next bytes of the delivery and returns those that belong to
    /// the array, which may be none. Padding and anything after it are counted
    /// and dropped.
    pub fn take<'a>(&mut self, bytes: &'a [u8]) -> &'a [u8] {
        let left = self.array_end.saturating_sub(self.seen);
        let keep = usize::try_from(left).map_or(bytes.len(), |left| left.min(bytes.len()));
        self.seen = self.seen.saturating_add(bytes.len() as u64);
        &bytes[..keep]
    }

    /// The delivery has ended.
    pub fn finish(self) -> Result<(), LengthError> {
        if self.seen < self.file_end {
            Err(LengthError::Short)
        } else if self.seen > self.file_end {
            Err(LengthError::Long)
        } else if self.seen != self.size {
            Err(LengthError::NotTheSize)
        } else {
            Ok(())
        }
    }
}

/// Why a delivery is not the file its header describes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LengthError {
    Short,
    Long,
    /// It differs from the length the delivery declared.
    NotTheSize,
}

impl fmt::Display for LengthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Short => "the delivered file is shorter than its header says",
            Self::Long => "the delivered file is longer than its header says",
            Self::NotTheSize => "the delivered file is not the size it declared",
        })
    }
}

impl std::error::Error for LengthError {}

/// A card's value, without its comment.
#[derive(PartialEq)]
enum Value {
    /// A quoted string, without its trailing spaces.
    String(String),
    /// A number or logical, as written.
    Bare(String),
}

/// The whole cards in `bytes`.
fn cards(bytes: &[u8]) -> impl Iterator<Item = &[u8; CARD]> {
    bytes.as_chunks::<CARD>().0.iter()
}

fn is_simple(card: &[u8]) -> bool {
    card.starts_with(b"SIMPLE  ") && matches!(value(card), Some(Value::Bare(value)) if value == "T")
}

/// The value of a card (FITS 4.0, section 4), or `None` if it has none that
/// can be read.
fn value(card: &[u8]) -> Option<Value> {
    let field = card.get(8..)?.strip_prefix(b"= ")?.trim_ascii_start();
    let printable = |byte: &u8| (b' '..=b'~').contains(byte);
    let Some(mut rest) = field.strip_prefix(b"'") else {
        let end = field.iter().position(|&byte| byte == b'/');
        let bare = field[..end.unwrap_or(field.len())].trim_ascii_end();
        let one_word = !bare.is_empty() && bare.iter().all(|b| printable(b) && *b != b' ');
        return one_word.then(|| Value::Bare(bare.iter().map(|&b| char::from(b)).collect()));
    };
    let mut string = String::new();
    loop {
        let (&byte, after) = rest.split_first()?;
        rest = after;
        if byte == b'\'' {
            // Two quotes stand for one; a single quote ends the string.
            let Some(after) = rest.strip_prefix(b"'") else {
                break;
            };
            rest = after;
        }
        if !printable(&byte) {
            return None;
        }
        string.push(char::from(byte));
    }
    let after = rest.trim_ascii_start();
    if !(after.is_empty() || after.starts_with(b"/")) {
        return None;
    }
    string.truncate(string.trim_end_matches(' ').len());
    Some(Value::String(string))
}

fn string(value: &Value) -> Option<String> {
    match value {
        Value::String(string) => Some(string.clone()),
        Value::Bare(_) => None,
    }
}

fn integer(value: &Value) -> Option<i64> {
    match value {
        Value::Bare(bare) => bare.parse().ok(),
        Value::String(_) => None,
    }
}

/// A finite number, with an `E` or `D` exponent or none.
fn real(value: &Value) -> Option<f64> {
    let Value::Bare(bare) = value else {
        return None;
    };
    // Keeps out the words `f64` would also take, such as `inf`.
    let digits = bare.bytes().all(|b| b"0123456789+-.eEdD".contains(&b));
    let number: f64 = bare.replace(['D', 'd'], "E").parse().ok()?;
    (digits && number.is_finite()).then_some(number)
}

/// The checks of one header, collecting what fails.
struct Checks<'a> {
    cards: &'a [u8],
    faults: Vec<Fault>,
}

impl Checks<'_> {
    fn fault(&mut self, keyword: &'static str, problem: Problem) {
        self.faults.push(Fault { keyword, problem });
    }

    /// The one value of `keyword`, or `None` if no card has the keyword.
    fn find(&self, keyword: &str) -> Result<Option<Value>, Problem> {
        let name = format!("{keyword:<8}");
        let mut cards = cards(self.cards).peekable();
        let mut found = None;
        while let Some(card) = cards.next() {
            if !card.starts_with(name.as_bytes()) {
                continue;
            }
            let value = value(card).ok_or(Problem::Unreadable)?;
            // A string that goes on would be cut short by reading this card.
            let continued = matches!(value, Value::String(_))
                && cards
                    .peek()
                    .is_some_and(|next| next.starts_with(b"CONTINUE"));
            if continued {
                return Err(Problem::Unreadable);
            }
            if found.as_ref().is_some_and(|earlier| *earlier != value) {
                return Err(Problem::Repeated);
            }
            found = Some(value);
        }
        Ok(found)
    }

    /// The value if the card is there; a card that cannot be read is a fault.
    fn optional<T>(
        &mut self,
        keyword: &'static str,
        read: impl Fn(&Value) -> Option<T>,
    ) -> Option<T> {
        let found = self.find(keyword).and_then(|value| match value {
            Some(value) => read(&value).map(Some).ok_or(Problem::Unreadable),
            None => Ok(None),
        });
        found.unwrap_or_else(|problem| {
            self.fault(keyword, problem);
            None
        })
    }

    /// As [`Checks::optional`], and a missing card is a fault too.
    fn required<T>(
        &mut self,
        keyword: &'static str,
        read: impl Fn(&Value) -> Option<T>,
    ) -> Option<T> {
        if matches!(self.find(keyword), Ok(None)) {
            self.fault(keyword, Problem::Missing);
        }
        self.optional(keyword, read)
    }

    /// A required value that must satisfy `holds`.
    fn require<T>(
        &mut self,
        keyword: &'static str,
        read: impl Fn(&Value) -> Option<T>,
        holds: impl FnOnce(&T) -> bool,
        otherwise: Problem,
    ) {
        self.passes(keyword, read, holds, otherwise, ());
    }

    /// As [`Checks::require`], and `keep` if the value is there and holds.
    fn passes<T, K>(
        &mut self,
        keyword: &'static str,
        read: impl Fn(&Value) -> Option<T>,
        holds: impl FnOnce(&T) -> bool,
        otherwise: Problem,
        keep: K,
    ) -> Option<K> {
        let value = self.required(keyword, read)?;
        if holds(&value) {
            return Some(keep);
        }
        self.fault(keyword, otherwise);
        None
    }

    fn mismatch(&mut self, keyword: &'static str, expected: Reading, delivered: Option<Reading>) {
        let compared = Compared {
            expected,
            delivered,
        };
        self.fault(keyword, Problem::Mismatch(Some(compared)));
    }

    /// A required value that must be `expected`, and is given back if it is.
    fn equals<T: Copy + PartialEq>(
        &mut self,
        keyword: &'static str,
        read: impl Fn(&Value) -> Option<T>,
        expected: T,
        show: fn(T) -> Reading,
    ) -> Option<T> {
        let value = self.required(keyword, read)?;
        if value == expected {
            return Some(expected);
        }
        self.mismatch(keyword, show(expected), Some(show(value)));
        None
    }

    /// `NAXIS1` or `NAXIS2`: the delivered size if it is a size at all, even
    /// where it is not the one asked for, which is a fault of its own.
    fn dimension(&mut self, keyword: &'static str, asked: Option<u32>) -> Option<u32> {
        let value = self.required(keyword, integer)?;
        let pixels = u32::try_from(value).ok().filter(|&pixels| pixels > 0);
        match asked {
            Some(asked) if value != i64::from(asked) => {
                let expected = Reading::Whole(asked.into());
                self.mismatch(keyword, expected, Some(Reading::Whole(value)));
            }
            Some(_) => {}
            None if pixels.is_none() => self.fault(keyword, Problem::Unsupported),
            None => {}
        }
        pixels
    }

    /// `IMAGETYP`: the kind asked for, or any kind Postvorta stores.
    fn image_type(&mut self, asked: Option<&Kind>) -> Option<ImageType> {
        let value = self.required("IMAGETYP", string)?;
        let found = [ImageType::Light, ImageType::Dark, ImageType::Bias]
            .into_iter()
            .find(|candidate| candidate.name() == value);
        let asked = asked.map(|kind| match kind {
            Kind::Light { .. } => ImageType::Light,
            Kind::Dark => ImageType::Dark,
            Kind::Bias => ImageType::Bias,
        });
        match (asked, found) {
            (Some(asked), Some(found)) if asked == found => Some(found),
            (None, Some(_)) => found,
            (Some(asked), _) => {
                let delivered = found.map(|found| Reading::Name(found.name()));
                self.mismatch("IMAGETYP", Reading::Name(asked.name()), delivered);
                None
            }
            (None, None) => {
                self.fault("IMAGETYP", Problem::Unsupported);
                None
            }
        }
    }

    /// `GAIN` or `OFFSET`: left out if not reported, and otherwise the whole
    /// number that was asked for, or, with nothing asked, the one delivered.
    fn setting(&mut self, keyword: &'static str, asked: Option<i32>) -> Option<i32> {
        let value = self.optional(keyword, real)?;
        if value.fract() != 0.0 {
            self.fault(keyword, Problem::NotIntegral);
        } else if let Some(asked) = asked {
            if value == f64::from(asked) {
                return Some(asked);
            }
            let expected = Reading::Whole(asked.into());
            self.mismatch(keyword, expected, Some(Reading::real(value)));
        } else if let Ok(whole) = i32::try_from(value as i64)
            && value.abs() < 1e15
        {
            return Some(whole);
        } else {
            self.fault(keyword, Problem::Unsupported);
        }
        None
    }

    /// A color camera's file has its pattern and both offsets; a mono
    /// camera's has none of the three. `camera` is `None` where nothing is
    /// known of the camera, and then a complete set is taken as delivered.
    /// Gives the pattern only if every check of it passed.
    fn bayer(&mut self, camera: Option<Option<Bayer>>) -> Option<Bayer> {
        let before = self.faults.len();
        let found = match camera {
            Some(None) => {
                for keyword in ["BAYERPAT", "XBAYROFF", "YBAYROFF"] {
                    if !matches!(self.find(keyword), Ok(None)) {
                        self.fault(keyword, Problem::Mismatch(None));
                    }
                }
                return None;
            }
            Some(Some(camera)) => {
                if let Some(name) = self.required("BAYERPAT", string) {
                    match BayerPattern::from_name(&name) {
                        None => self.fault("BAYERPAT", Problem::Unsupported),
                        Some(pattern) if pattern != camera.pattern => {
                            let expected = Reading::Name(camera.pattern.name());
                            let delivered = Some(Reading::Name(pattern.name()));
                            self.mismatch("BAYERPAT", expected, delivered);
                        }
                        Some(_) => {}
                    }
                }
                let x = i64::from(camera.x_offset);
                self.equals("XBAYROFF", integer, x, Reading::Whole);
                let y = i64::from(camera.y_offset);
                self.equals("YBAYROFF", integer, y, Reading::Whole);
                Some(camera)
            }
            None => self.delivered_bayer(),
        };
        found.filter(|_| self.faults.len() == before)
    }

    fn delivered_bayer(&mut self) -> Option<Bayer> {
        let name = self.optional("BAYERPAT", string);
        let x = self.optional("XBAYROFF", integer);
        let y = self.optional("YBAYROFF", integer);
        if name.is_none() && x.is_none() && y.is_none() {
            return None;
        }
        for (keyword, found) in [
            ("BAYERPAT", name.is_some()),
            ("XBAYROFF", x.is_some()),
            ("YBAYROFF", y.is_some()),
        ] {
            // A card that cannot be read has its fault already.
            if !found && matches!(self.find(keyword), Ok(None)) {
                self.fault(keyword, Problem::Missing);
            }
        }
        let pattern = name.as_deref().and_then(BayerPattern::from_name);
        if name.is_some() && pattern.is_none() {
            self.fault("BAYERPAT", Problem::Unsupported);
        }
        let offset = |value: Option<i64>| value.and_then(|v| u32::try_from(v).ok());
        let (x_offset, y_offset) = (offset(x), offset(y));
        for (keyword, given, kept) in [("XBAYROFF", x, x_offset), ("YBAYROFF", y, y_offset)] {
            if given.is_some() && kept.is_none() {
                self.fault(keyword, Problem::Unsupported);
            }
        }
        Some(Bayer {
            pattern: pattern?,
            x_offset: x_offset?,
            y_offset: y_offset?,
        })
    }
}
