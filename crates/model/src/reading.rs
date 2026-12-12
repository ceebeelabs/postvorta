//! What a device reported, which is not the same as a value (ADR 0028).

use std::fmt;

/// One reading from a device. [`Reading::settled`] is the only way to get the
/// value out of it.
///
/// ```
/// use postvorta_model::{IdleOrOk, Reading};
/// let reading = Reading::reported(7_u32, IdleOrOk::Ok);
/// let value: Option<&u32> = reading.settled();
/// assert_eq!(value, Some(&7));
/// ```
///
/// There is no default reading:
///
/// ```compile_fail
/// use postvorta_model::Reading;
/// let reading = Reading::<u32>::default();
/// ```
///
/// No substitute can stand in for a missing value:
///
/// ```compile_fail
/// use postvorta_model::{IdleOrOk, Reading};
/// let reading = Reading::reported(7_u32, IdleOrOk::Ok);
/// let value = reading.unwrap_or(0);
/// ```
///
/// ```compile_fail
/// use postvorta_model::{IdleOrOk, Reading};
/// let reading = Reading::reported(7_u32, IdleOrOk::Ok);
/// let value = reading.unwrap_or_default();
/// ```
///
/// A reading does not convert to its value:
///
/// ```compile_fail
/// use postvorta_model::{IdleOrOk, Reading};
/// let reading = Reading::reported(7_u32, IdleOrOk::Ok);
/// let value: u32 = reading.into();
/// ```
///
/// ```compile_fail
/// use postvorta_model::{IdleOrOk, Reading};
/// let reading = Reading::reported(7_u32, IdleOrOk::Ok);
/// let value: Option<u32> = Option::from(reading);
/// ```
///
/// ```compile_fail
/// use postvorta_model::{IdleOrOk, Reading};
/// let reading = Reading::reported(7_u32, IdleOrOk::Ok);
/// let value: u32 = *reading;
/// ```
///
/// Matching on the settled state does not hand out the value either:
///
/// ```compile_fail
/// use postvorta_model::{IdleOrOk, Reading};
/// let reading = Reading::reported(7_u32, IdleOrOk::Ok);
/// if let Reading::Settled(settled) = reading {
///     let value = settled.value;
/// }
/// ```
#[derive(Clone, Debug)]
pub enum Reading<T> {
    /// There is no report to go by.
    Unknown(Why),
    /// The device says the property is in progress.
    Busy(Shown<T>),
    /// The device reports a failure.
    Alert(Shown<T>),
    /// The only case that yields a value.
    Settled(Settled<T>),
}

impl<T> Reading<T> {
    /// A settled reading of a value the device reported.
    pub fn reported(value: T, state: IdleOrOk) -> Self {
        Self::Settled(Settled { value, state })
    }

    /// The value, if the reading is settled.
    pub fn settled(&self) -> Option<&T> {
        match self {
            Self::Settled(settled) => Some(&settled.value),
            Self::Unknown(_) | Self::Busy(_) | Self::Alert(_) => None,
        }
    }
}

/// The inside of a settled reading. Its value is read with
/// [`Reading::settled`].
#[derive(Clone, Debug)]
pub struct Settled<T> {
    value: T,
    state: IdleOrOk,
}

impl<T> Settled<T> {
    /// The property state the device reported with the value.
    pub fn state(&self) -> IdleOrOk {
        self.state
    }
}

/// The property states in which a value is settled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdleOrOk {
    Idle,
    Ok,
}

/// Why a reading is unknown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    NeverReported,
    Deleted,
    Stale,
    /// Reported, but not in a form that says what the value is.
    Unreadable,
    ConnectionLost,
}

/// A reported value in the words the operator is shown it in.
pub trait InWords {
    fn in_words(&self) -> String;
}

macro_rules! in_words_as_displayed {
    ($($name:ty),*) => {$(
        impl InWords for $name {
            fn in_words(&self) -> String {
                self.to_string()
            }
        }
    )*};
}

// As these were already written: a whole number keeps its decimal point.
impl InWords for f64 {
    fn in_words(&self) -> String {
        format!("{self:?}")
    }
}

in_words_as_displayed!(
    u32,
    String,
    crate::Link,
    crate::CoolerState,
    crate::Park,
    crate::Tracking,
    crate::PierSide,
    crate::GuiderState,
    crate::OfDate
);

impl InWords for crate::SiderealTime {
    fn in_words(&self) -> String {
        format!("{:?} h", self.hours().get())
    }
}

impl InWords for Vec<String> {
    fn in_words(&self) -> String {
        self.join(", ")
    }
}

impl InWords for crate::FrameSize {
    fn in_words(&self) -> String {
        format!("width {}, height {}", self.width, self.height)
    }
}

impl InWords for crate::PixelSize {
    fn in_words(&self) -> String {
        format!("x um {}, y um {}", self.x_um, self.y_um)
    }
}

impl InWords for crate::Bayer {
    fn in_words(&self) -> String {
        format!(
            "pattern {}, x offset {}, y offset {}",
            self.pattern, self.x_offset, self.y_offset
        )
    }
}

/// The last report of a busy or alerting property, if there is one. It is for
/// showing to the operator and cannot be taken out as a value.
///
/// ```
/// use postvorta_model::Shown;
/// let text = Shown::last(7_u32).to_string();
/// assert_eq!(text, "7");
/// ```
///
/// ```compile_fail
/// use postvorta_model::Shown;
/// let value = Shown::last(7_u32).0;
/// ```
#[derive(Clone, Debug)]
pub struct Shown<T>(Option<T>);

impl<T> Shown<T> {
    pub fn last(value: T) -> Self {
        Self(Some(value))
    }

    pub fn nothing() -> Self {
        Self(None)
    }

    /// The last report as text for the operator, `None` if there is none. It
    /// is for serializing what is shown: the text is not the value.
    pub fn described(&self) -> Option<String>
    where
        T: InWords,
    {
        self.0.as_ref().map(InWords::in_words)
    }
}

impl<T: fmt::Display> fmt::Display for Shown<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Some(value) => value.fmt(f),
            None => f.write_str("nothing reported"),
        }
    }
}
