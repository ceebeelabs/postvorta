//! The header set of docs/05-fits.md, section 1, and its 80-byte cards.

use std::fmt;

/// Bytes in a card (one header line).
pub(crate) const CARD: usize = 80;
/// Header and data each fill whole blocks of this many bytes.
pub(crate) const BLOCK: usize = 2880;

/// The most characters between the quotes of a string value.
const STRING_ROOM: usize = 68;
/// The most characters of a number after `KEYWORD = `.
const NUMBER_ROOM: usize = 70;

/// A string that fits on one card: printable ASCII, at most 68 characters,
/// with each `'` counting twice. Nothing is truncated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Text(String);

impl Text {
    pub fn new(value: &str) -> Result<Self, TextError> {
        if !value.bytes().all(|byte| (b' '..=b'~').contains(&byte)) {
            return Err(TextError::NotPrintableAscii);
        }
        if value.len() + value.matches('\'').count() > STRING_ROOM {
            return Err(TextError::TooLong);
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Why a string cannot be written. The message does not repeat the string.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextError {
    NotPrintableAscii,
    TooLong,
}

impl fmt::Display for TextError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotPrintableAscii => "not printable ASCII",
            Self::TooLong => "over 68 characters",
        })
    }
}

impl std::error::Error for TextError {}

/// A `DATE-OBS` value: `YYYY-MM-DDThh:mm:ss.sss`, in UTC, with no `Z`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DateObs(String);

impl DateObs {
    /// `None` unless the text has exactly that form and names a time that
    /// exists. Second 60 is not accepted, as in the session and frame IDs.
    pub fn new(value: &str) -> Option<Self> {
        const FORM: &[u8] = b"0000-00-00T00:00:00.000";
        let bytes = value.as_bytes();
        let shaped = bytes.len() == FORM.len()
            && bytes.iter().zip(FORM).all(|(&byte, &form)| match form {
                b'0' => byte.is_ascii_digit(),
                _ => byte == form,
            });
        if !shaped {
            return None;
        }
        let number = |from: usize, to: usize| {
            bytes[from..to]
                .iter()
                .fold(0_u32, |sum, &digit| sum * 10 + u32::from(digit - b'0'))
        };
        let (year, month, day) = (number(0, 4), number(5, 7), number(8, 10));
        let leap =
            year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
        let days = match month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 if leap => 29,
            2 => 28,
            _ => return None,
        };
        let exists = (1..=days).contains(&day)
            && number(11, 13) < 24
            && number(14, 16) < 60
            && number(17, 19) < 60;
        exists.then(|| Self(value.to_owned()))
    }
}

/// The frame type, with the values only a light frame has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Light {
        /// The operator's name for the wheel slot; `None` without a wheel.
        filter: Option<Text>,
        /// The target's name.
        object: Text,
    },
    Dark,
    Bias,
}

/// The order of the rows in the data (ADR 0018). Rows are stored as received,
/// and top-down is the only order Postvorta takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowOrder {
    TopDown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BayerPattern {
    Rggb,
    Bggr,
    Grbg,
    Gbrg,
}

impl BayerPattern {
    /// The pattern with this name, spelled in capitals as `BAYERPAT` holds it.
    pub fn from_name(name: &str) -> Option<Self> {
        [Self::Rggb, Self::Bggr, Self::Grbg, Self::Gbrg]
            .into_iter()
            .find(|pattern| pattern.name() == name)
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Rggb => "RGGB",
            Self::Bggr => "BGGR",
            Self::Grbg => "GRBG",
            Self::Gbrg => "GBRG",
        }
    }
}

/// The color filter array of a color camera.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bayer {
    pub pattern: BayerPattern,
    pub x_offset: u32,
    pub y_offset: u32,
}

/// Everything a header says that differs between frames.
///
/// There is no default: each value is stated, and a `None` is left out of the
/// file. Whether the values agree with the request and the camera is for the
/// caller to check.
#[derive(Clone, Debug, PartialEq)]
pub struct Header {
    /// `NAXIS1`, in pixels.
    pub width: u32,
    /// `NAXIS2`, in pixels.
    pub height: u32,
    pub kind: Kind,
    pub exposure_seconds: f64,
    pub date_obs: DateObs,
    pub gain: Option<i32>,
    pub offset: Option<i32>,
    pub ccd_temperature_celsius: Option<f64>,
    /// Only when a cooling target is set.
    pub set_temperature_celsius: Option<f64>,
    /// Anything but 1 is refused: binning is out of scope.
    pub x_binning: u32,
    /// Anything but 1 is refused.
    pub y_binning: u32,
    pub x_pixel_size_um: Option<f64>,
    pub y_pixel_size_um: Option<f64>,
    pub focal_length_mm: Option<f64>,
    pub row_order: RowOrder,
    /// `None` for a mono camera.
    pub bayer: Option<Bayer>,
    /// The camera's device name.
    pub instrument: Text,
    /// Written after `Postvorta ` in `SWCREATE`.
    pub software_version: Text,
    pub frame_id: Text,
    pub session_id: Text,
}

/// Why a header cannot be written. It names the keyword, never the value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeaderError {
    /// The width or height is zero, or the data is too large to count.
    Dimensions,
    /// The binning is not 1 by 1.
    Binning,
    /// The number is not finite, or does not fit on a card.
    Number(&'static str),
    Text(&'static str, TextError),
}

impl fmt::Display for HeaderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Dimensions => f.write_str("NAXIS1 and NAXIS2 do not describe an image"),
            Self::Binning => f.write_str("XBINNING and YBINNING are not both 1"),
            Self::Number(keyword) => write!(f, "{keyword} is not a number that fits on a card"),
            Self::Text(keyword, error) => write!(f, "{keyword} is {error}"),
        }
    }
}

impl std::error::Error for HeaderError {}

/// A header in bytes.
pub(crate) struct Encoded {
    /// Whole blocks, with a blank `DATASUM`.
    pub(crate) bytes: Vec<u8>,
    /// Where the `DATASUM` card starts in `bytes`.
    pub(crate) datasum_at: usize,
    /// Bytes the data array holds, before padding.
    pub(crate) data_length: u64,
}

impl Header {
    pub(crate) fn encode(&self) -> Result<Encoded, HeaderError> {
        Partial::from(self).encode()
    }
}

/// The frame type as a file spells it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ImageType {
    Light,
    Dark,
    Bias,
}

impl ImageType {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Light => "Light Frame",
            Self::Dark => "Dark Frame",
            Self::Bias => "Bias Frame",
        }
    }
}

/// A header of the values that passed their checks, for a file that is kept
/// but is not a frame: a quarantined image or an unclaimed one (docs/05-fits.md,
/// section 4). Every value but the array's dimensions and the core's own
/// `SWCREATE` may be missing, and a missing one is left out of the file, never
/// replaced by another. It is built by [`Delivered::salvage`](crate::Delivered::salvage).
#[derive(Clone, Debug, PartialEq)]
pub struct Partial {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) image_type: Option<ImageType>,
    pub(crate) filter: Option<Text>,
    pub(crate) object: Option<Text>,
    pub(crate) exposure_seconds: Option<f64>,
    pub(crate) date_obs: Option<DateObs>,
    pub(crate) gain: Option<i32>,
    pub(crate) offset: Option<i32>,
    pub(crate) ccd_temperature_celsius: Option<f64>,
    pub(crate) set_temperature_celsius: Option<f64>,
    pub(crate) x_binning: Option<u32>,
    pub(crate) y_binning: Option<u32>,
    pub(crate) x_pixel_size_um: Option<f64>,
    pub(crate) y_pixel_size_um: Option<f64>,
    pub(crate) focal_length_mm: Option<f64>,
    pub(crate) row_order: Option<RowOrder>,
    pub(crate) bayer: Option<Bayer>,
    pub(crate) instrument: Option<Text>,
    pub(crate) software_version: Text,
    pub(crate) frame_id: Option<Text>,
    pub(crate) session_id: Option<Text>,
}

impl From<&Header> for Partial {
    fn from(header: &Header) -> Self {
        let (image_type, filter, object) = match &header.kind {
            Kind::Light { filter, object } => {
                (ImageType::Light, filter.clone(), Some(object.clone()))
            }
            Kind::Dark => (ImageType::Dark, None, None),
            Kind::Bias => (ImageType::Bias, None, None),
        };
        Self {
            width: header.width,
            height: header.height,
            image_type: Some(image_type),
            filter,
            object,
            exposure_seconds: Some(header.exposure_seconds),
            date_obs: Some(header.date_obs.clone()),
            gain: header.gain,
            offset: header.offset,
            ccd_temperature_celsius: header.ccd_temperature_celsius,
            set_temperature_celsius: header.set_temperature_celsius,
            x_binning: Some(header.x_binning),
            y_binning: Some(header.y_binning),
            x_pixel_size_um: header.x_pixel_size_um,
            y_pixel_size_um: header.y_pixel_size_um,
            focal_length_mm: header.focal_length_mm,
            row_order: Some(header.row_order),
            bayer: header.bayer,
            instrument: Some(header.instrument.clone()),
            software_version: header.software_version.clone(),
            frame_id: Some(header.frame_id.clone()),
            session_id: Some(header.session_id.clone()),
        }
    }
}

impl Partial {
    /// Leaves out the number of this keyword. `false` if it is not one the
    /// header can drop.
    pub(crate) fn omit_number(&mut self, keyword: &str) -> bool {
        match keyword {
            "EXPTIME" => self.exposure_seconds = None,
            "CCD-TEMP" => self.ccd_temperature_celsius = None,
            "SET-TEMP" => self.set_temperature_celsius = None,
            "XPIXSZ" => self.x_pixel_size_um = None,
            "YPIXSZ" => self.y_pixel_size_um = None,
            "FOCALLEN" => self.focal_length_mm = None,
            _ => return false,
        }
        true
    }

    pub(crate) fn encode(&self) -> Result<Encoded, HeaderError> {
        let data_length = u64::from(self.width)
            .checked_mul(u64::from(self.height))
            .and_then(|pixels| pixels.checked_mul(2))
            .filter(|&length| length > 0)
            .ok_or(HeaderError::Dimensions)?;
        if self.x_binning.is_some_and(|binning| binning != 1)
            || self.y_binning.is_some_and(|binning| binning != 1)
        {
            return Err(HeaderError::Binning);
        }
        let software = Text::new(&format!("Postvorta {}", self.software_version.0))
            .map_err(|error| HeaderError::Text("SWCREATE", error))?;

        let mut cards = Cards(Vec::with_capacity(BLOCK));
        cards.value("SIMPLE", "T");
        cards.integer("BITPIX", 16);
        cards.integer("NAXIS", 2);
        cards.integer("NAXIS1", self.width);
        cards.integer("NAXIS2", self.height);
        cards.integer("BZERO", 32768);
        cards.integer("BSCALE", 1);
        if let Some(image_type) = self.image_type {
            cards.string("IMAGETYP", image_type.name());
        }
        cards.optional_real("EXPTIME", self.exposure_seconds)?;
        if let Some(date_obs) = &self.date_obs {
            cards.string("DATE-OBS", &date_obs.0);
            cards.string("TIMESYS", "UTC");
        }
        if let Some(filter) = &self.filter {
            cards.string("FILTER", &filter.0);
        }
        if let Some(gain) = self.gain {
            cards.integer("GAIN", gain);
        }
        if let Some(offset) = self.offset {
            cards.integer("OFFSET", offset);
        }
        cards.optional_real("CCD-TEMP", self.ccd_temperature_celsius)?;
        cards.optional_real("SET-TEMP", self.set_temperature_celsius)?;
        if let Some(binning) = self.x_binning {
            cards.integer("XBINNING", binning);
        }
        if let Some(binning) = self.y_binning {
            cards.integer("YBINNING", binning);
        }
        cards.optional_real("XPIXSZ", self.x_pixel_size_um)?;
        cards.optional_real("YPIXSZ", self.y_pixel_size_um)?;
        cards.optional_real("FOCALLEN", self.focal_length_mm)?;
        if let Some(RowOrder::TopDown) = self.row_order {
            cards.string("ROWORDER", "TOP-DOWN");
        }
        if let Some(bayer) = self.bayer {
            cards.string("BAYERPAT", bayer.pattern.name());
            cards.integer("XBAYROFF", bayer.x_offset);
            cards.integer("YBAYROFF", bayer.y_offset);
        }
        if let Some(instrument) = &self.instrument {
            cards.string("INSTRUME", &instrument.0);
        }
        if let Some(object) = &self.object {
            cards.string("OBJECT", &object.0);
        }
        cards.string("SWCREATE", &software.0);
        if let Some(frame_id) = &self.frame_id {
            cards.string("PVFRAME", &frame_id.0);
        }
        if let Some(session_id) = &self.session_id {
            cards.string("PVSESSN", &session_id.0);
        }
        let datasum_at = cards.0.len();
        cards.0.extend_from_slice(&datasum_card(None));
        cards.0.extend_from_slice(&card("END"));

        let mut bytes = cards.0;
        bytes.resize(bytes.len().next_multiple_of(BLOCK), b' ');
        Ok(Encoded {
            bytes,
            datasum_at,
            data_length,
        })
    }
}

/// The `DATASUM` card: the sum as a decimal string, or blank until it is
/// known.
pub(crate) fn datasum_card(sum: Option<u32>) -> [u8; CARD] {
    // Ten characters hold any 32-bit number.
    let value = sum.map_or_else(|| " ".repeat(10), |sum| sum.to_string());
    card(&string_card("DATASUM", &value))
}

/// Pads a line with spaces to a card. Every caller's line fits.
fn card(line: &str) -> [u8; CARD] {
    let mut card = [b' '; CARD];
    card[..line.len()].copy_from_slice(line.as_bytes());
    card
}

/// A string value starts in column 11, holds at least 8 characters and doubles
/// each quote.
fn string_card(keyword: &str, value: &str) -> String {
    let value = value.replace('\'', "''");
    format!("{keyword:<8}= '{value:<8}'")
}

struct Cards(Vec<u8>);

impl Cards {
    /// A logical or number ends in column 30, or runs on from column 11 if it
    /// is longer than that field.
    fn value(&mut self, keyword: &str, value: &str) {
        self.0
            .extend_from_slice(&card(&format!("{keyword:<8}= {value:>20}")));
    }

    fn integer(&mut self, keyword: &str, value: impl Into<i64>) {
        self.value(keyword, &value.into().to_string());
    }

    /// Written without an exponent, with the digits that read back as the
    /// same number, and always with a decimal point.
    fn real(&mut self, keyword: &'static str, value: f64) -> Result<(), HeaderError> {
        let mut digits = value.to_string();
        if !digits.contains('.') {
            digits.push_str(".0");
        }
        if !value.is_finite() || digits.len() > NUMBER_ROOM {
            return Err(HeaderError::Number(keyword));
        }
        self.value(keyword, &digits);
        Ok(())
    }

    fn optional_real(
        &mut self,
        keyword: &'static str,
        value: Option<f64>,
    ) -> Result<(), HeaderError> {
        value.map_or(Ok(()), |value| self.real(keyword, value))
    }

    /// `value` is a `Text`'s content or a constant of this module.
    fn string(&mut self, keyword: &str, value: &str) {
        self.0
            .extend_from_slice(&card(&string_card(keyword, value)));
    }
}
