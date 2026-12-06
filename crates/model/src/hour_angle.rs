//! Hour angle (docs/02-mount.md, "Trigger and sides").

use crate::{Hours, OfDate, PierSide, SiderealTime};

/// `H = LST − RA of date`, from −12 h up to, not including, +12 h. Negative is
/// before the meridian, positive is past it.
///
/// It takes the right ascension of date, so a J2000 target does not compile:
///
/// ```compile_fail
/// use postvorta_model::{Degrees, HourAngle, Hours, J2000, SiderealTime};
/// let lst = SiderealTime::new(Hours::new(1.0).unwrap()).unwrap();
/// let target = J2000::new(Hours::new(1.0).unwrap(), Degrees::new(2.0).unwrap()).unwrap();
/// HourAngle::new(lst, target);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub struct HourAngle(Hours);

impl HourAngle {
    /// `target` is the intended target, not the mount's reported position.
    pub fn new(lst: SiderealTime, target: OfDate) -> Self {
        let mut shifted = (lst.hours().get() - target.ra().get() + 12.0).rem_euclid(24.0);
        // For a tiny negative number, rem_euclid rounds up to 24 itself.
        if shifted >= 24.0 {
            shifted = 0.0;
        }
        let hours = Hours::new(shifted - 12.0).expect("both inputs are finite and below 24");
        Self(hours)
    }

    pub fn hours(self) -> Hours {
        self.0
    }
}

impl HourAngle {
    /// The side the EQMod driver picks for a go-to to this target with
    /// `TARGETPIERSIDE=AUTO`: east once the target is past the meridian,
    /// otherwise west (docs/02-mount.md, "Trigger and sides"). It is read
    /// from the driver's source, not checked on a mount; the pier side the
    /// mount reports after the go-to is what decides.
    pub fn driver_side(self) -> PierSide {
        if self.0.get() > 0.0 {
            PierSide::East
        } else {
            PierSide::West
        }
    }
}
