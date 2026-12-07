//! Why the mount is unknown, in words for the operator.

use std::fmt;

use postvorta_model::Why;

use crate::Motion;

/// One of the readings of docs/02-mount.md, section 5.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    Connection,
    Park,
    Tracking,
    RaInitialized,
    RaMotor,
    DecInitialized,
    DecMotor,
    PierSide,
    Position,
    SiderealTime,
    TargetPierSide,
    OnCoordSet,
    SyncPoints,
    SyncDelta,
}

impl fmt::Display for Item {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Connection => "connection",
            Self::Park => "park state",
            Self::Tracking => "tracking state",
            Self::RaInitialized => "RA axis initialization",
            Self::RaMotor => "RA motor",
            Self::DecInitialized => "Dec axis initialization",
            Self::DecMotor => "Dec motor",
            Self::PierSide => "pier side",
            Self::Position => "position",
            Self::SiderealTime => "sidereal time",
            Self::TargetPierSide => "target pier side",
            Self::OnCoordSet => "meaning of the next coordinate",
            Self::SyncPoints => "sync point count",
            Self::SyncDelta => "sync delta",
        })
    }
}

/// How a command missed its expected end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ending {
    /// It failed or was refused.
    Failed,
    /// What happened to it cannot be established.
    NoReply,
    TimedOut,
    /// A stop cut it short.
    Aborted,
}

/// Reports that do not agree with each other or with the motion phase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Contradiction {
    NotInitialized,
    RunningWhileTrackingOff,
    RaStoppedWhileTracking,
    TrackingWhileParked,
}

/// A change that no command from the core explains.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Park,
    PierSide,
    Tracking,
    Position,
    /// A go-to started.
    Goto,
}

/// How a go-to's end differs from what was expected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Miss {
    /// The mount tracks on another side of the pier.
    Side,
    /// The mount tracks beyond the arrival limit of the target.
    Position,
}

/// Why the mount is unknown (ADR 0010).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cause {
    /// The core has just started.
    Started,
    /// The connection to the server or to the device was lost.
    ConnectionLost,
    /// The device reported that it is not connected.
    Disconnected,
    Missing(Item, Why),
    Alert(Item),
    /// Busy when nothing the core sent explains it.
    Busy(Item),
    /// The sidereal time stopped changing.
    StatusStopped,
    Command(Motion, Ending),
    Contradiction(Contradiction),
    Unexplained(Change),
    /// A go-to's reports show the mount tracking, but not as expected.
    WrongArrival(Miss),
}

impl fmt::Display for Cause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Started => f.write_str("the core has just started"),
            Self::ConnectionLost => f.write_str("the connection was lost"),
            Self::Disconnected => f.write_str("the mount reports that it is not connected"),
            Self::Missing(item, why) => {
                let why = match why {
                    Why::NeverReported => "never reported",
                    Why::Deleted => "deleted",
                    Why::Stale => "stale",
                    Why::Unreadable => "unreadable",
                    Why::ConnectionLost => "the connection was lost",
                };
                write!(f, "the {item} is unknown: {why}")
            }
            Self::Alert(item) => write!(f, "the mount reports an alert for the {item}"),
            Self::Busy(item) => write!(f, "the mount reports the {item} as busy"),
            Self::StatusStopped => f.write_str("the mount's status updates have stopped"),
            Self::Command(motion, ending) => {
                let motion = match motion {
                    Motion::Goto { .. } => "go-to",
                    Motion::Flip => "flip",
                    Motion::TrackingOn => "tracking on command",
                    Motion::TrackingOff => "tracking off command",
                    Motion::Stop => "stop",
                };
                let ending = match ending {
                    Ending::Failed => "failed",
                    Ending::NoReply => "got no clear reply",
                    Ending::TimedOut => "did not end in time",
                    Ending::Aborted => "was aborted",
                };
                write!(f, "the {motion} {ending}")
            }
            Self::Contradiction(contradiction) => f.write_str(match contradiction {
                Contradiction::NotInitialized => "an axis is not initialized",
                Contradiction::RunningWhileTrackingOff => "an axis is running with tracking off",
                Contradiction::RaStoppedWhileTracking => {
                    "tracking is on and the RA axis is stopped"
                }
                Contradiction::TrackingWhileParked => "tracking is on and the mount is parked",
            }),
            Self::WrongArrival(miss) => f.write_str(match miss {
                Miss::Side => "the go-to ended tracking on the other side of the pier",
                Miss::Position => "the go-to ended tracking away from its target",
            }),
            Self::Unexplained(change) => f.write_str(match change {
                Change::Park => "the park state changed with no command",
                Change::PierSide => "the pier side changed with no command",
                Change::Tracking => "tracking changed with no command",
                Change::Position => "the position jumped",
                Change::Goto => "a go-to started with no command",
            }),
        }
    }
}
