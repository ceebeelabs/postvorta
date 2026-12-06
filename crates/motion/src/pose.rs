//! What one complete report says the mount is doing.

use postvorta_model::{
    Degrees, IdleOrOk, Motor, MountReport, OfDate, Park, PierSide, Reading, Tracking,
};

use crate::{Cause, Contradiction, Item};

/// A report in which every reading is there. `None` is a busy reading, of the
/// three a command can explain.
#[derive(Clone, Debug)]
pub(crate) struct Pose {
    pub park: Park,
    pub tracking: Option<Tracking>,
    pub ra: Motor,
    pub dec: Motor,
    pub pier_side: PierSide,
    pub position: Option<OfDate>,
    /// The state of the position property, unless it is busy.
    pub position_state: Option<IdleOrOk>,
    /// The next coordinate's meaning is busy.
    pub on_coord_set_busy: bool,
    lst_hours: f64,
    /// The sidereal time that goes with the position. The driver sends the
    /// time of a poll first, so it may be older than `lst_hours`.
    position_lst: f64,
}

/// The value, `None` if busy, or why there is neither.
fn read<T: Clone>(reading: &Reading<T>, item: Item) -> Result<Option<T>, Cause> {
    match reading {
        Reading::Unknown(why) => Err(Cause::Missing(item, *why)),
        Reading::Alert(_) => Err(Cause::Alert(item)),
        Reading::Busy(_) => Ok(None),
        Reading::Settled(_) => Ok(reading.settled().cloned()),
    }
}

/// A reading that may not be busy.
fn settled<T: Clone>(reading: &Reading<T>, item: Item) -> Result<T, Cause> {
    read(reading, item)?.ok_or(Cause::Busy(item))
}

impl Pose {
    pub fn new(report: &MountReport) -> Result<Self, Cause> {
        let park = settled(&report.park, Item::Park)?;
        let tracking = read(&report.tracking, Item::Tracking)?;
        let ra_ready = settled(&report.ra_axis.initialized, Item::RaInitialized)?;
        let ra = settled(&report.ra_axis.motor, Item::RaMotor)?;
        let dec_ready = settled(&report.dec_axis.initialized, Item::DecInitialized)?;
        let dec = settled(&report.dec_axis.motor, Item::DecMotor)?;
        if !(ra_ready && dec_ready) {
            return Err(Cause::Contradiction(Contradiction::NotInitialized));
        }
        let pier_side = settled(&report.pier_side, Item::PierSide)?;
        let position = read(&report.position, Item::Position)?;
        let position_state = match &report.position {
            Reading::Settled(settled) => Some(settled.state()),
            _ => None,
        };
        let lst = settled(&report.sidereal_time, Item::SiderealTime)?;
        settled(&report.target_pier_side, Item::TargetPierSide)?;
        let on_coord_set = read(&report.on_coord_set, Item::OnCoordSet)?;
        settled(&report.sync_points, Item::SyncPoints)?;
        settled(&report.sync_delta, Item::SyncDelta)?;
        Ok(Self {
            park,
            tracking,
            ra,
            dec,
            pier_side,
            position,
            position_state,
            on_coord_set_busy: on_coord_set.is_none(),
            lst_hours: lst.hours().get(),
            position_lst: lst.hours().get(),
        })
    }

    /// Keeps an unchanged position with the time it was reported at. With the
    /// RA axis running, a position that is not sent again still holds, as of
    /// the poll before a new time.
    pub fn pair_time(&mut self, before: &Self) {
        if self.position != before.position || self.position_state != before.position_state {
            return;
        }
        self.position_lst = if self.ra == Motor::Running && self.lst_hours != before.lst_hours {
            before.lst_hours
        } else {
            before.position_lst
        };
    }

    /// The first busy reading, which only a command in progress explains.
    pub fn busy(&self) -> Option<Item> {
        if self.tracking.is_none() {
            Some(Item::Tracking)
        } else if self.position.is_none() {
            Some(Item::Position)
        } else {
            self.on_coord_set_busy.then_some(Item::OnCoordSet)
        }
    }

    /// Whether the reports agree with a mount at rest or tracking, as they
    /// stand with no command in progress.
    pub fn agrees(&self) -> Result<Tracking, Contradiction> {
        match self.tracking {
            Some(Tracking::On) if self.park == Park::Parked => {
                Err(Contradiction::TrackingWhileParked)
            }
            Some(Tracking::On) if self.ra == Motor::Stopped => {
                Err(Contradiction::RaStoppedWhileTracking)
            }
            Some(Tracking::On) => Ok(Tracking::On),
            _ if self.ra == Motor::Running || self.dec == Motor::Running => {
                Err(Contradiction::RunningWhileTrackingOff)
            }
            _ => Ok(Tracking::Off),
        }
    }

    /// Whether the position moved further than `limit` since `before`. While
    /// tracking the right ascension holds, and while stopped the hour angle
    /// does. Reports on either side of a tracking change are not compared.
    /// A position whose state changed was sent on the other side of one.
    pub fn jumped_from(&self, before: &Self, limit: Degrees) -> bool {
        let (Some(from), Some(to)) = (before.position, self.position) else {
            return false;
        };
        if before.tracking != self.tracking {
            return false;
        }
        if before.position_state != self.position_state {
            return self.jumped_while_tracking_changes(before, limit);
        }
        let along = |pose: &Self, position: OfDate| match pose.tracking {
            Some(Tracking::On) => Some(position.ra().get()),
            Some(Tracking::Off) => Some(pose.position_lst - position.ra().get()),
            None => None,
        };
        let (Some(from_hours), Some(to_hours)) = (along(before, from), along(self, to)) else {
            return false;
        };
        separation((from_hours, from.dec().get()), (to_hours, to.dec().get())) > limit.get()
    }

    /// Whether the position moved further than `limit` from anywhere that
    /// starting or stopping to track explains. The declination holds, and the
    /// right ascension gains from nothing, with the RA axis following the sky
    /// throughout, to all the sidereal time that passed, with it stopped.
    pub fn jumped_while_tracking_changes(&self, before: &Self, limit: Degrees) -> bool {
        let (Some(from), Some(to)) = (before.position, self.position) else {
            return false;
        };
        let passed = (self.position_lst - before.position_lst).rem_euclid(24.0);
        let gained = (to.ra().get() - from.ra().get() + 12.0).rem_euclid(24.0) - 12.0;
        let explained = gained.clamp(0.0, passed);
        separation((explained, from.dec().get()), (gained, to.dec().get())) > limit.get()
    }

    /// Whether what the operator would be confirming is no longer the same.
    /// The Dec motor of a tracking mount comes and goes with guide pulses.
    pub fn differs_from(&self, before: &Self, limit: Degrees) -> bool {
        let dec_matters = self.tracking != Some(Tracking::On);
        self.park != before.park
            || self.tracking != before.tracking
            || self.ra != before.ra
            || (dec_matters && self.dec != before.dec)
            || self.pier_side != before.pier_side
            || self.position.is_some() != before.position.is_some()
            || self.jumped_from(before, limit)
    }
}

/// The angle between two points on the sphere, in degrees. Each is an angle
/// along the equator in hours and a declination in degrees.
pub(crate) fn separation(from: (f64, f64), to: (f64, f64)) -> f64 {
    let along = ((to.0 - from.0) * 15.0).to_radians();
    let (from_dec, to_dec) = (from.1.to_radians(), to.1.to_radians());
    let half = |angle: f64| (angle / 2.0).sin().powi(2);
    let h = half(to_dec - from_dec) + from_dec.cos() * to_dec.cos() * half(along);
    (2.0 * h.clamp(0.0, 1.0).sqrt().asin()).to_degrees()
}

/// The angle between two positions, in degrees.
pub(crate) fn between(from: OfDate, to: OfDate) -> f64 {
    separation(
        (from.ra().get(), from.dec().get()),
        (to.ra().get(), to.dec().get()),
    )
}
