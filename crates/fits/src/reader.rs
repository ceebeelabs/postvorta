//! Reads the file a driver delivers, which is input and never output (ADR
//! 0019): its header is held in bounded memory, checked, and replaced by one
//! built from the allow-list.
//!
//! Nothing here keeps or shows a delivered value in a message: errors name
//! keywords only.

use std::fmt;

use crate::header::{
    BLOCK, Bayer, BayerPattern, CARD, DateObs, Header, HeaderError, Kind, RowOrder, Text,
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

impl Delivered {
    /// Checks the header and builds the one to write, which takes only the
    /// allow-listed values (docs/05-fits.md, section 1). Every other card is
    /// left behind unread. Every check that fails is reported.
    pub fn check(&self, expected: &Expected) -> Result<(Header, Data), Rejected> {
        let mut checks = Checks {
            cards: &self.cards,
            faults: Vec::new(),
        };

        // The data: a single unsigned 16-bit array of the full frame.
        checks.require("BITPIX", integer, |&v| v == 16, Problem::Unsupported);
        checks.require("NAXIS", integer, |&v| v == 2, Problem::Unsupported);
        let width = i64::from(expected.width);
        checks.require("NAXIS1", integer, |&v| v == width, Problem::Mismatch);
        let height = i64::from(expected.height);
        checks.require("NAXIS2", integer, |&v| v == height, Problem::Mismatch);
        checks.require("BZERO", real, |&v| v == 32768.0, Problem::Unsupported);
        checks.require("BSCALE", real, |&v| v == 1.0, Problem::Unsupported);
        if !matches!(checks.find("BLANK"), Ok(None)) {
            checks.fault("BLANK", Problem::Unsupported);
        }

        checks.require(
            "ROWORDER",
            string,
            |v| v == "TOP-DOWN",
            Problem::Unsupported,
        );
        checks.require("XBINNING", integer, |&v| v == 1, Problem::Unsupported);
        checks.require("YBINNING", integer, |&v| v == 1, Problem::Unsupported);

        let image_type = match expected.kind {
            Kind::Light { .. } => "Light Frame",
            Kind::Dark => "Dark Frame",
            Kind::Bias => "Bias Frame",
        };
        checks.require("IMAGETYP", string, |v| v == image_type, Problem::Mismatch);
        let seconds = expected.exposure_seconds;
        checks.require("EXPTIME", real, |&v| v == seconds, Problem::Mismatch);
        let gain = checks.setting("GAIN", expected.gain);
        let offset = checks.setting("OFFSET", expected.offset);
        let date_obs = checks.required("DATE-OBS", |value| DateObs::new(&string(value)?));
        let instrument = checks.required("INSTRUME", |value| Text::new(&string(value)?).ok());
        let ccd_temperature_celsius = checks.optional("CCD-TEMP", real);
        let x_pixel_size_um = checks.optional("XPIXSZ", real);
        let y_pixel_size_um = checks.optional("YPIXSZ", real);
        let focal_length_mm = checks.optional("FOCALLEN", real);
        checks.bayer(expected.bayer);

        // Both are `Some` unless there is a fault for them.
        let (Some(date_obs), Some(instrument), true) =
            (date_obs, instrument, checks.faults.is_empty())
        else {
            return Err(Rejected(checks.faults));
        };
        let header = Header {
            width: expected.width,
            height: expected.height,
            kind: expected.kind.clone(),
            exposure_seconds: expected.exposure_seconds,
            date_obs,
            gain,
            offset,
            ccd_temperature_celsius,
            set_temperature_celsius: expected.set_temperature_celsius,
            x_binning: 1,
            y_binning: 1,
            x_pixel_size_um,
            y_pixel_size_um,
            focal_length_mm,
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
        let array_end = self.header_length.saturating_add(encoded.data_length);
        let data = Data {
            size: self.size,
            array_end,
            file_end: array_end
                .checked_next_multiple_of(BLOCK as u64)
                .unwrap_or(u64::MAX),
            seen: self.header_length,
        };
        Ok((header, data))
    }
}

/// One check that failed. It names the keyword, never the value.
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
    /// Differs from the request or the camera.
    Mismatch,
    /// A gain or offset with a fraction.
    NotIntegral,
    /// Does not fit in the new header.
    Unwritable,
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let problem = match self.problem {
            Problem::Missing => "is missing",
            Problem::Unreadable => "cannot be read",
            Problem::Repeated => "is given twice and the two differ",
            Problem::Unsupported => "is not supported",
            Problem::Mismatch => "differs from the request or the camera",
            Problem::NotIntegral => "is not a whole number",
            Problem::Unwritable => "does not fit in the new header",
        };
        write!(f, "{} {problem}", self.keyword)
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
        if let Some(value) = self.required(keyword, read)
            && !holds(&value)
        {
            self.fault(keyword, otherwise);
        }
    }

    /// `GAIN` or `OFFSET`: left out if not reported, and otherwise the whole
    /// number that was asked for.
    fn setting(&mut self, keyword: &'static str, asked: i32) -> Option<i32> {
        let value = self.optional(keyword, real)?;
        if value.fract() != 0.0 {
            self.fault(keyword, Problem::NotIntegral);
        } else if value != f64::from(asked) {
            self.fault(keyword, Problem::Mismatch);
        } else {
            return Some(asked);
        }
        None
    }

    /// A color camera's file has its pattern and both offsets; a mono
    /// camera's has none of the three.
    fn bayer(&mut self, camera: Option<Bayer>) {
        let Some(camera) = camera else {
            for keyword in ["BAYERPAT", "XBAYROFF", "YBAYROFF"] {
                if !matches!(self.find(keyword), Ok(None)) {
                    self.fault(keyword, Problem::Mismatch);
                }
            }
            return;
        };
        if let Some(name) = self.required("BAYERPAT", string) {
            match BayerPattern::from_name(&name) {
                None => self.fault("BAYERPAT", Problem::Unsupported),
                Some(pattern) if pattern != camera.pattern => {
                    self.fault("BAYERPAT", Problem::Mismatch);
                }
                Some(_) => {}
            }
        }
        let x = i64::from(camera.x_offset);
        self.require("XBAYROFF", integer, |&v| v == x, Problem::Mismatch);
        let y = i64::from(camera.y_offset);
        self.require("YBAYROFF", integer, |&v| v == y, Problem::Mismatch);
    }
}
