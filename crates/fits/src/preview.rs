//! The preview of a committed frame: its pixels averaged in 4×4 blocks and
//! stretched to eight bits (ADR 0031; docs/07-architecture.md, section 5).
//!
//! The input is the file as committed, read and never changed. The result is
//! gray, whatever the frame is: a color frame is reduced as its mosaic, so
//! each block holds whole pattern tiles, and [`Preview::color`] says that the
//! frame is color so that the interface can label the picture.
//!
//! The figures of the stretch are choices, not measurements: black is
//! [`SHADOW_SIGMAS`] spread units below the median, white is full scale, and
//! the midtones move the median to [`BACKGROUND`] of the range. The spread is
//! the median absolute deviation scaled to match a standard deviation.

use std::fmt;

use crate::header::BLOCK;

/// The side of the square of pixels that becomes one.
pub const BLOCK_SIDE: usize = 4;
/// How far below the median the black point is, in spreads.
pub const SHADOW_SIGMAS: f64 = 2.8;
/// Where the median ends up, as a fraction of the output range.
pub const BACKGROUND: f64 = 0.25;
/// Turns a median absolute deviation into a standard deviation, for a normal
/// distribution.
const MAD_TO_SIGMA: f64 = 1.4826;
const CARD: usize = 80;

/// A reduced, stretched, gray picture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preview {
    pub width: u32,
    pub height: u32,
    /// `width * height` bytes, rows from the top.
    pub pixels: Vec<u8>,
    /// The frame has a Bayer pattern (`BAYERPAT`); the pixels are still gray.
    pub color: bool,
}

/// Why a file has no preview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreviewError {
    /// The header ends too early, or a card it needs is missing or is not
    /// what Postvorta writes.
    Header(&'static str),
    /// The data is shorter than the header says.
    Short,
}

impl fmt::Display for PreviewError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Header(what) => write!(f, "the file's header: {what}"),
            Self::Short => f.write_str("the file's data is shorter than its header says"),
        }
    }
}

impl std::error::Error for PreviewError {}

/// The preview of `file`, the bytes of a committed frame.
pub fn preview(file: &[u8]) -> Result<Preview, PreviewError> {
    let image = Image::parse(file)?;
    let (width, height, reduced) = image.reduce();
    let pixels = stretch(&reduced);
    Ok(Preview {
        width,
        height,
        pixels,
        color: image.color,
    })
}

struct Image<'a> {
    width: usize,
    height: usize,
    data: &'a [u8],
    color: bool,
}

impl<'a> Image<'a> {
    fn parse(file: &'a [u8]) -> Result<Self, PreviewError> {
        let mut width = None;
        let mut height = None;
        let mut color = false;
        let mut checked = 0;
        let mut end = None;
        for (at, card) in file.as_chunks::<CARD>().0.iter().enumerate() {
            let keyword = std::str::from_utf8(&card[..8])
                .map_err(|_| PreviewError::Header("not text"))?
                .trim_end();
            let value = || {
                let text = std::str::from_utf8(&card[10..]).ok()?;
                let text = text.split('/').next()?.trim();
                Some(text.trim_matches('\'').trim().to_owned())
            };
            let number = |keyword: &'static str| {
                value()
                    .and_then(|v| v.parse::<f64>().ok())
                    .ok_or(PreviewError::Header(keyword))
            };
            match keyword {
                "END" => {
                    end = Some((at + 1) * CARD);
                    break;
                }
                "BITPIX" if number("BITPIX")? != 16.0 => {
                    return Err(PreviewError::Header("BITPIX is not 16"));
                }
                "NAXIS" if number("NAXIS")? != 2.0 => {
                    return Err(PreviewError::Header("NAXIS is not 2"));
                }
                "BZERO" if number("BZERO")? != 32768.0 => {
                    return Err(PreviewError::Header("BZERO is not 32768"));
                }
                "BSCALE" if number("BSCALE")? != 1.0 => {
                    return Err(PreviewError::Header("BSCALE is not 1"));
                }
                "NAXIS1" => width = Some(number("NAXIS1")?),
                "NAXIS2" => height = Some(number("NAXIS2")?),
                "BAYERPAT" => color = true,
                _ => {}
            }
            if matches!(keyword, "BITPIX" | "NAXIS" | "BZERO" | "BSCALE") {
                checked += 1;
            }
        }
        let end = end.ok_or(PreviewError::Header("no END card"))?;
        // BZERO and BSCALE are written by Postvorta and read here as the
        // reader requires them.
        if checked != 4 {
            return Err(PreviewError::Header(
                "BITPIX, NAXIS, BZERO or BSCALE is missing",
            ));
        }
        let size = |value: Option<f64>, name| match value {
            Some(v) if v >= 1.0 && v.fract() == 0.0 && v <= f64::from(u32::MAX) => Ok(v as usize),
            _ => Err(PreviewError::Header(name)),
        };
        let width = size(width, "NAXIS1")?;
        let height = size(height, "NAXIS2")?;
        let start = end.div_ceil(BLOCK) * BLOCK;
        let length = width
            .checked_mul(height)
            .and_then(|pixels| pixels.checked_mul(2))
            .ok_or(PreviewError::Header("NAXIS1 and NAXIS2"))?;
        let data = file
            .get(start..)
            .and_then(|rest| rest.get(..length))
            .ok_or(PreviewError::Short)?;
        Ok(Self {
            width,
            height,
            data,
            color,
        })
    }

    /// The unsigned value at `x`, `y`.
    fn at(&self, x: usize, y: usize) -> u16 {
        let at = (y * self.width + x) * 2;
        // The file holds the signed value, offset by 32768 (BZERO).
        let stored = i16::from_be_bytes([self.data[at], self.data[at + 1]]);
        (i32::from(stored) + 32768) as u16
    }

    /// The mean of each block of up to 4×4 pixels. A block at the right or
    /// bottom edge that is cut short is the mean of the pixels it has.
    fn reduce(&self) -> (u32, u32, Vec<f64>) {
        let across = self.width.div_ceil(BLOCK_SIDE);
        let down = self.height.div_ceil(BLOCK_SIDE);
        let mut out = Vec::with_capacity(across * down);
        for by in 0..down {
            let ys = by * BLOCK_SIDE..((by + 1) * BLOCK_SIDE).min(self.height);
            for bx in 0..across {
                let xs = bx * BLOCK_SIDE..((bx + 1) * BLOCK_SIDE).min(self.width);
                let count = (xs.len() * ys.len()) as f64;
                let mut sum = 0_u64;
                for y in ys.clone() {
                    for x in xs.clone() {
                        sum += u64::from(self.at(x, y));
                    }
                }
                out.push(sum as f64 / count);
            }
        }
        // `across` and `down` are at most the width and the height, which
        // were checked to fit in `u32`.
        (across as u32, down as u32, out)
    }
}

fn median(sorted: &[f64]) -> f64 {
    let n = sorted.len();
    if n % 2 == 1 {
        sorted[n / 2]
    } else {
        (sorted[n / 2 - 1] + sorted[n / 2]) / 2.0
    }
}

/// The midtones transfer function: 0 stays 0, 1 stays 1, and `balance` goes
/// to one half.
fn midtones(balance: f64, x: f64) -> f64 {
    if x <= 0.0 {
        0.0
    } else if x >= 1.0 {
        1.0
    } else if balance == 0.5 {
        x
    } else {
        (balance - 1.0) * x / ((2.0 * balance - 1.0) * x - balance)
    }
}

/// Stretches block means (0 to 65535) to eight bits from their median and
/// spread.
fn stretch(values: &[f64]) -> Vec<u8> {
    const FULL: f64 = 65535.0;
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let middle = median(&sorted);
    let mut deviations: Vec<f64> = sorted.iter().map(|v| (v - middle).abs()).collect();
    deviations.sort_by(f64::total_cmp);
    let sigma = median(&deviations) * MAD_TO_SIGMA;
    let black = (middle - SHADOW_SIGMAS * sigma).clamp(0.0, FULL);
    let range = FULL - black;
    // Where the median falls between black and white.
    let at_median = if range > 0.0 {
        ((middle - black) / range).clamp(0.0, 1.0)
    } else {
        0.0
    };
    // The balance for which the function takes `at_median` to `BACKGROUND`
    // (the function is its own inverse in its first argument and its result;
    // the tests check the median's place).
    let balance = midtones(BACKGROUND, at_median);
    values
        .iter()
        .map(|&v| {
            if range <= 0.0 {
                // The black point is full scale (the median is saturated, so
                // the spread is zero): saturated stays white, anything below
                // it is black, so overexposure is not hidden.
                return if v >= black { 255 } else { 0 };
            }
            let x = (v - black) / range;
            (midtones(balance, x.clamp(0.0, 1.0)) * 255.0).round() as u8
        })
        .collect()
}
