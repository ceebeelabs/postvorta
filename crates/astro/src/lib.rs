//! Conversion between J2000 and the epoch of date, and offsets on the sphere
//! (ADR 0013; docs/02-mount.md).
//!
//! The crate is pure: it reads no clock, file or socket; the caller passes the
//! UTC time of each conversion. It uses ERFA through the `erfars` crate, which
//! builds ERFA's C source, so a C compiler is needed to build it.
//!
//! The conversion from J2000 to the epoch of date applies annual aberration
//! (the Earth's barycentric velocity from ERFA's `Apci13`) and then the
//! IAU 2006/2000A bias-precession-nutation matrix (`Pnm06a`). It applies no
//! refraction, proper motion, parallax or gravitational light deflection. The
//! J2000 frame is taken as the ICRS, which differs from it by tens of
//! milliarcseconds; the frame bias is part of the matrix.
//!
//! TT is used as TDB, which differs by under 2 ms and is far below one
//! microarcsecond of effect here.

mod sphere;

pub use sphere::{Offset, Sky, displace, offset, separation};

use erfars::Astrom;
use erfars::astrometry::{Ab, Apci13};
use erfars::calendar::Jd2cal;
use erfars::precnutpolar::Pnm06a;
use erfars::timescales::{Dtf2d, Taitt, Utctai};
use postvorta_model::{Degrees, Hours, J2000, OfDate};

/// Why a conversion or an offset could not be computed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The date and time are not a valid UTC time; carries ERFA's status.
    BadTime(i32),
    /// The bearing is undefined: the starting point is at a celestial pole.
    AtPole,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::BadTime(code) => write!(f, "not a valid UTC time (ERFA status {code})"),
            Error::AtPole => write!(f, "the bearing is undefined at a celestial pole"),
        }
    }
}

impl std::error::Error for Error {}

/// A UTC date and time, the instant of a conversion.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Utc {
    /// Terrestrial Time as a two-part Julian date.
    tt: (f64, f64),
}

impl Utc {
    /// A UTC calendar date and time. `second` may be up to 61 on a day with
    /// a leap second. Fails for an impossible date or time.
    pub fn new(
        year: i32,
        month: i32,
        day: i32,
        hour: i32,
        minute: i32,
        second: f64,
    ) -> Result<Self, Error> {
        // Dtf2d accepts a seconds field up to 61 only on leap-second days and
        // reports a status below zero otherwise; it also does not check that
        // the date exists in every case, so confirm it by a round trip.
        let ((u1, u2), status) =
            Dtf2d(true, year, month, day, hour, minute, second).map_err(Error::BadTime)?;
        // Status 2 and 3 mean the time is after the end of the day (for
        // example 60 s on a day without a leap second): refuse it rather than
        // carry it into the next minute. Status 1 (dubious year) is accepted.
        if status >= 2 {
            return Err(Error::BadTime(status));
        }
        let ((y, m, d, _), _) = Jd2cal(u1, u2).map_err(Error::BadTime)?;
        if (y, m, d) != (year, month, day) {
            return Err(Error::BadTime(-3));
        }
        // A status above zero is a warning about the leap-second table for
        // a distant year; the effect on the position is far below an
        // arcsecond, so it is accepted.
        let ((a1, a2), _) = Utctai(u1, u2).map_err(Error::BadTime)?;
        Ok(Self { tt: Taitt(a1, a2) })
    }

    /// The UTC time of a Unix timestamp: whole seconds since 1970-01-01
    /// 00:00:00 UTC, which counts no leap second, and nanoseconds within the
    /// second. The caller reads the clock; this crate reads none.
    ///
    /// A leap second itself cannot be named this way, so the time within
    /// one is a second off. Fails for a nanosecond count of a second or more
    /// and for a year beyond what ERFA accepts.
    pub fn from_unix(seconds: i64, nanoseconds: u32) -> Result<Self, Error> {
        if nanoseconds >= 1_000_000_000 {
            return Err(Error::BadTime(-4));
        }
        let days = seconds.div_euclid(86_400);
        let of_day = seconds.rem_euclid(86_400);
        let (year, month, day) = civil_from_days(days);
        let year = i32::try_from(year).map_err(|_| Error::BadTime(-1))?;
        Self::new(
            year,
            month,
            day,
            i32::try_from(of_day / 3600).expect("below 24"),
            i32::try_from(of_day % 3600 / 60).expect("below 60"),
            (of_day % 60) as f64 + f64::from(nanoseconds) / 1e9,
        )
    }
}

/// The proleptic Gregorian date of a day count since 1970-01-01 (Howard
/// Hinnant's `civil_from_days`).
fn civil_from_days(days: i64) -> (i64, i32, i32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = i32::try_from(day_of_year - (153 * shifted_month + 2) / 5 + 1).expect("1 to 31");
    let month = i32::try_from(if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    })
    .expect("1 to 12");
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

type Vector = [f64; 3];

fn unit(ra_hours: f64, dec_degrees: f64) -> Vector {
    let ra = ra_hours.to_radians() * 15.0;
    let dec = dec_degrees.to_radians();
    [dec.cos() * ra.cos(), dec.cos() * ra.sin(), dec.sin()]
}

fn angles(p: Vector) -> (Hours, Degrees) {
    let two_pi = std::f64::consts::TAU;
    let mut ra = p[1].atan2(p[0]);
    if ra < 0.0 {
        ra += two_pi;
    }
    let mut hours = ra * 12.0 / std::f64::consts::PI;
    if hours >= 24.0 {
        hours = 0.0;
    }
    let dec = p[2].atan2(p[0].hypot(p[1])).to_degrees();
    // Finite by construction: the input is a finite unit vector.
    (Hours::new(hours).unwrap(), Degrees::new(dec).unwrap())
}

fn times(m: &[f64; 9], p: Vector) -> Vector {
    [
        m[0] * p[0] + m[1] * p[1] + m[2] * p[2],
        m[3] * p[0] + m[4] * p[1] + m[5] * p[2],
        m[6] * p[0] + m[7] * p[1] + m[8] * p[2],
    ]
}

fn transposed_times(m: &[f64; 9], p: Vector) -> Vector {
    [
        m[0] * p[0] + m[3] * p[1] + m[6] * p[2],
        m[1] * p[0] + m[4] * p[1] + m[7] * p[2],
        m[2] * p[0] + m[5] * p[1] + m[8] * p[2],
    ]
}

fn normalized(p: Vector) -> Vector {
    let n = (p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).sqrt();
    [p[0] / n, p[1] / n, p[2] / n]
}

struct Frame {
    astrom: Astrom,
    matrix: [f64; 9],
}

fn frame(at: Utc) -> Frame {
    let mut astrom = Astrom::default();
    Apci13(at.tt.0, at.tt.1, &mut astrom);
    let mut matrix = [0.0; 9];
    Pnm06a(at.tt.0, at.tt.1, &mut matrix);
    Frame { astrom, matrix }
}

impl Frame {
    fn aberrate(&self, p: Vector) -> Vector {
        Ab(&p, &self.astrom.v, self.astrom.em, self.astrom.bm1)
    }

    /// Undo `aberrate` by fixed-point iteration; the aberration is about
    /// 1e-4 radians, so each step gains four digits.
    fn unaberrate(&self, target: Vector) -> Vector {
        let mut p = target;
        for _ in 0..6 {
            let a = self.aberrate(p);
            p = normalized([
                p[0] + target[0] - a[0],
                p[1] + target[1] - a[1],
                p[2] + target[2] - a[2],
            ]);
        }
        p
    }
}

/// The J2000 position as it is in the epoch of date at `at`: precession,
/// nutation and annual aberration.
pub fn to_of_date(position: J2000, at: Utc) -> OfDate {
    let f = frame(at);
    let p = unit(position.ra().get(), position.dec().get());
    let q = times(&f.matrix, f.aberrate(p));
    let (ra, dec) = angles(q);
    // `angles` yields a right ascension in [0 h, 24 h) and a declination
    // within +-90 degrees.
    OfDate::new(ra, dec).unwrap()
}

/// The inverse of [`to_of_date`]: the J2000 position of an epoch-of-date
/// position at `at`.
pub fn to_j2000(position: OfDate, at: Utc) -> J2000 {
    let f = frame(at);
    let q = unit(position.ra().get(), position.dec().get());
    let p = f.unaberrate(transposed_times(&f.matrix, q));
    let (ra, dec) = angles(p);
    J2000::new(ra, dec).unwrap()
}

pub(crate) use angles as vector_to_angles;
pub(crate) use unit as angles_to_vector;
