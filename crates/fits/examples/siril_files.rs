//! Writes the synthetic files that `.github/scripts/check-fits.py` and
//! `check-siril.py` read (docs/05-fits.md, "Proof"), all through the writer:
//!
//! ```text
//! cargo run -p postvorta-fits --example siril_files -- <new directory>
//! ```
//!
//! Every value is invented. The expected colors and header values are stated
//! again in `check-siril.py`; a change here changes them there.

use std::error::Error;
use std::fs::{self, File};
use std::path::{Path, PathBuf};

use postvorta_fits::{Bayer, BayerPattern, DateObs, Header, Kind, RowOrder, Text, Writer};

const WIDTH: u32 = 128;
const HEIGHT: u32 = 96;

const RED: u16 = 60000;
const GREEN: u16 = 30000;
const BLUE: u16 = 10000;

const PATTERNS: [(&str, BayerPattern); 4] = [
    ("RGGB", BayerPattern::Rggb),
    ("BGGR", BayerPattern::Bggr),
    ("GRBG", BayerPattern::Grbg),
    ("GBRG", BayerPattern::Gbrg),
];

/// The pixels of a uniform colored scene seen through `pattern`. The first
/// stored row is row 0 of the pattern, and an offset moves the pattern's
/// start by that many pixels (docs/05-fits.md, section 2).
fn mosaic(pattern: &str, x_offset: u32, y_offset: u32) -> Vec<u16> {
    let colors = pattern.as_bytes();
    (0..HEIGHT)
        .flat_map(|row| (0..WIDTH).map(move |column| (column, row)))
        .map(|(column, row)| {
            let at = 2 * ((row + y_offset) % 2) + (column + x_offset) % 2;
            match colors[at as usize] {
                b'R' => RED,
                b'G' => GREEN,
                _ => BLUE,
            }
        })
        .collect()
}

fn text(value: &str) -> Result<Text, Box<dyn Error>> {
    Ok(Text::new(value)?)
}

fn header(width: u32, height: u32) -> Result<Header, Box<dyn Error>> {
    Ok(Header {
        width,
        height,
        kind: Kind::Light {
            filter: None,
            object: text("Test Target")?,
        },
        exposure_seconds: 1.0,
        date_obs: DateObs::new("2000-01-02T03:04:05.678").ok_or("DATE-OBS")?,
        gain: None,
        offset: None,
        ccd_temperature_celsius: None,
        set_temperature_celsius: None,
        x_binning: 1,
        y_binning: 1,
        x_pixel_size_um: None,
        y_pixel_size_um: None,
        focal_length_mm: None,
        row_order: RowOrder::TopDown,
        bayer: None,
        instrument: text("Test Camera")?,
        software_version: text("0.0.0")?,
        frame_id: text("s20000102T030000Z-0a1b2c-0001")?,
        session_id: text("s20000102T030000Z-0a1b2c")?,
    })
}

/// Writes `<directory>/frame.fits`. Nothing that exists is replaced.
fn write(directory: PathBuf, header: &Header, pixels: &[u16]) -> Result<(), Box<dyn Error>> {
    fs::create_dir_all(&directory)?;
    let file = File::create_new(directory.join("frame.fits"))?;
    // Stored big-endian and offset by 32768, which flips the top bit.
    let data: Vec<u8> = pixels
        .iter()
        .flat_map(|pixel| (pixel ^ 0x8000).to_be_bytes())
        .collect();
    let mut writer = Writer::new(file, header)?;
    writer.write(&data)?;
    writer.finish()?;
    Ok(())
}

fn color(
    directory: PathBuf,
    scene: &str,
    stated: BayerPattern,
    x_offset: u32,
    y_offset: u32,
) -> Result<(), Box<dyn Error>> {
    let header = Header {
        bayer: Some(Bayer {
            pattern: stated,
            x_offset,
            y_offset,
        }),
        ..header(WIDTH, HEIGHT)?
    };
    write(directory, &header, &mosaic(scene, x_offset, y_offset))
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut arguments = std::env::args_os().skip(1);
    let (Some(root), None) = (arguments.next(), arguments.next()) else {
        return Err("usage: siril_files <new directory>".into());
    };
    let root = Path::new(&root);
    fs::create_dir(root)?;

    for (name, pattern) in PATTERNS {
        for (x, y) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
            let case = format!("{}_x{x}_y{y}", name.to_lowercase());
            color(root.join("bayer").join(case), name, pattern, x, y)?;
        }
    }

    // The negative control: an RGGB mosaic that says it is BGGR.
    color(
        root.join("wrong-bayerpat"),
        "RGGB",
        BayerPattern::Bggr,
        0,
        0,
    )?;

    let pixels = vec![1000; (WIDTH * HEIGHT) as usize];
    for (case, gain, offset, filter, date_obs) in [
        ("gain-zero", 0, 8, "Ha", "2000-01-02T03:04:05.678"),
        ("gain-139", 139, 21, "OIII", "2001-11-12T13:14:15.016"),
    ] {
        let header = Header {
            kind: Kind::Light {
                filter: Some(text(filter)?),
                object: text("Test Target")?,
            },
            date_obs: DateObs::new(date_obs).ok_or("DATE-OBS")?,
            gain: Some(gain),
            offset: Some(offset),
            ..header(WIDTH, HEIGHT)?
        };
        write(root.join("header").join(case), &header, &pixels)?;
    }

    // An odd pixel count, which ends the data inside a checksum word. Only
    // the FITS verifier reads it.
    let pixels = [0, 1, 2, 3, 65535, 32767, 32768, 4660, 256];
    write(root.join("odd-count"), &header(3, 3)?, &pixels)?;
    Ok(())
}
