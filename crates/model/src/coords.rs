//! Units and sky coordinates (ADR 0013).
//!
//! J2000 and epoch-of-date coordinates are different types. This crate has no
//! conversion between them.

/// A finite number of hours.
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub struct Hours(f64);

impl Hours {
    /// `None` if the number is not finite.
    pub fn new(hours: f64) -> Option<Self> {
        hours.is_finite().then_some(Self(hours))
    }

    pub fn get(self) -> f64 {
        self.0
    }
}

/// A finite number of degrees.
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub struct Degrees(f64);

impl Degrees {
    /// `None` if the number is not finite.
    pub fn new(degrees: f64) -> Option<Self> {
        degrees.is_finite().then_some(Self(degrees))
    }

    pub fn get(self) -> f64 {
        self.0
    }
}

fn in_a_day(hours: Hours) -> bool {
    (0.0..24.0).contains(&hours.get())
}

fn on_the_sphere(ra: Hours, dec: Degrees) -> bool {
    in_a_day(ra) && (-90.0..=90.0).contains(&dec.get())
}

/// Right ascension and declination in J2000: targets and plate solutions.
///
/// ```
/// use postvorta_model::{Degrees, Hours, J2000};
/// fn takes_j2000(_: J2000) {}
/// let position = J2000::new(Hours::new(1.0).unwrap(), Degrees::new(2.0).unwrap()).unwrap();
/// takes_j2000(position);
/// ```
///
/// It is not accepted where epoch-of-date coordinates are expected:
///
/// ```compile_fail
/// use postvorta_model::{Degrees, Hours, J2000, OfDate};
/// fn takes_of_date(_: OfDate) {}
/// let position = J2000::new(Hours::new(1.0).unwrap(), Degrees::new(2.0).unwrap()).unwrap();
/// takes_of_date(position);
/// ```
///
/// ```compile_fail
/// use postvorta_model::{Degrees, Hours, J2000, OfDate};
/// let position = J2000::new(Hours::new(1.0).unwrap(), Degrees::new(2.0).unwrap()).unwrap();
/// let converted: OfDate = position.into();
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct J2000 {
    ra: Hours,
    dec: Degrees,
}

/// Right ascension and declination in the epoch of date: what the mount is
/// commanded with and reports.
///
/// It is not accepted where J2000 coordinates are expected:
///
/// ```
/// use postvorta_model::{Degrees, Hours, OfDate};
/// fn takes_of_date(_: OfDate) {}
/// let position = OfDate::new(Hours::new(1.0).unwrap(), Degrees::new(2.0).unwrap()).unwrap();
/// takes_of_date(position);
/// ```
///
/// ```compile_fail
/// use postvorta_model::{Degrees, Hours, J2000, OfDate};
/// fn takes_j2000(_: J2000) {}
/// let position = OfDate::new(Hours::new(1.0).unwrap(), Degrees::new(2.0).unwrap()).unwrap();
/// takes_j2000(position);
/// ```
///
/// ```compile_fail
/// use postvorta_model::{Degrees, Hours, J2000, OfDate};
/// let position = OfDate::new(Hours::new(1.0).unwrap(), Degrees::new(2.0).unwrap()).unwrap();
/// let converted: J2000 = position.into();
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OfDate {
    ra: Hours,
    dec: Degrees,
}

macro_rules! position {
    ($name:ident) => {
        impl $name {
            /// `None` unless right ascension is from 0 h up to, not
            /// including, 24 h and declination is within ±90°.
            pub fn new(ra: Hours, dec: Degrees) -> Option<Self> {
                on_the_sphere(ra, dec).then_some(Self { ra, dec })
            }

            pub fn ra(self) -> Hours {
                self.ra
            }

            pub fn dec(self) -> Degrees {
                self.dec
            }
        }
    };
}

position!(J2000);
position!(OfDate);

/// Local sidereal time, as the mount driver reports it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SiderealTime(Hours);

impl SiderealTime {
    /// `None` unless the time is from 0 h up to, not including, 24 h.
    pub fn new(hours: Hours) -> Option<Self> {
        in_a_day(hours).then_some(Self(hours))
    }

    pub fn hours(self) -> Hours {
        self.0
    }
}
