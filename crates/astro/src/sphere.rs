//! Separation and offsets on the sphere, in great circles, never by raw
//! right-ascension subtraction.

use crate::{Error, angles_to_vector, vector_to_angles};
use postvorta_model::{Degrees, Hours, J2000, OfDate};

/// A sky position in one frame. Offsets are computed within one frame.
pub trait Sky: Copy {
    /// `None` is impossible for the output of this crate; see the impls.
    fn from_angles(ra: Hours, dec: Degrees) -> Self;
    fn right_ascension(self) -> Hours;
    fn declination(self) -> Degrees;
}

macro_rules! sky {
    ($t:ty) => {
        impl Sky for $t {
            fn from_angles(ra: Hours, dec: Degrees) -> Self {
                // The caller passes angles from a unit vector.
                <$t>::new(ra, dec).unwrap()
            }
            fn right_ascension(self) -> Hours {
                self.ra()
            }
            fn declination(self) -> Degrees {
                self.dec()
            }
        }
    };
}
sky!(J2000);
sky!(OfDate);

/// The direction and size of a displacement along a great circle.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Offset {
    /// From north, through east, in degrees: from 0 up to, not including, 360.
    pub bearing: Degrees,
    /// Angular distance, from 0 to 180 degrees.
    pub distance: Degrees,
}

type V = [f64; 3];

fn vector<S: Sky>(p: S) -> V {
    angles_to_vector(p.right_ascension().get(), p.declination().get())
}

fn dot(a: V, b: V) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: V, b: V) -> V {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn norm(a: V) -> f64 {
    dot(a, a).sqrt()
}

/// Unit vectors east and north at `a`; `None` at a pole.
fn east_north(a: V) -> Option<(V, V)> {
    let e = cross([0.0, 0.0, 1.0], a);
    let n = norm(e);
    if n < 1e-12 {
        return None;
    }
    let e = [e[0] / n, e[1] / n, e[2] / n];
    Some((e, cross(a, e)))
}

/// The angular distance between two positions, from 0 to 180 degrees.
pub fn separation<S: Sky>(a: S, b: S) -> Degrees {
    let (a, b) = (vector(a), vector(b));
    Degrees::new(norm(cross(a, b)).atan2(dot(a, b)).to_degrees()).unwrap()
}

/// The great-circle displacement that takes `from` to `to`. Fails at a
/// celestial pole, where a bearing has no meaning, unless the positions
/// coincide.
pub fn offset<S: Sky>(from: S, to: S) -> Result<Offset, Error> {
    let (a, b) = (vector(from), vector(to));
    let distance = norm(cross(a, b)).atan2(dot(a, b)).to_degrees();
    if distance == 0.0 {
        return Ok(Offset {
            bearing: Degrees::new(0.0).unwrap(),
            distance: Degrees::new(0.0).unwrap(),
        });
    }
    let (e, n) = east_north(a).ok_or(Error::AtPole)?;
    let mut bearing = dot(b, e).atan2(dot(b, n)).to_degrees();
    if bearing < 0.0 {
        bearing += 360.0;
    }
    if bearing >= 360.0 {
        bearing = 0.0;
    }
    Ok(Offset {
        bearing: Degrees::new(bearing).unwrap(),
        distance: Degrees::new(distance).unwrap(),
    })
}

/// The position reached from `from` by following `by` along a great circle.
/// Fails at a celestial pole unless the distance is zero.
pub fn displace<S: Sky>(from: S, by: Offset) -> Result<S, Error> {
    let a = vector(from);
    let d = by.distance.get().to_radians();
    if by.distance.get() == 0.0 {
        return Ok(from);
    }
    let (e, n) = east_north(a).ok_or(Error::AtPole)?;
    let t = by.bearing.get().to_radians();
    let (sd, cd) = d.sin_cos();
    let (st, ct) = t.sin_cos();
    let p = [
        a[0] * cd + (n[0] * ct + e[0] * st) * sd,
        a[1] * cd + (n[1] * ct + e[1] * st) * sd,
        a[2] * cd + (n[2] * ct + e[2] * st) * sd,
    ];
    let (ra, dec) = vector_to_angles(p);
    Ok(S::from_angles(ra, dec))
}
