//! The configuration file (ADR 0036; docs/07-architecture.md, section 10).
//! The keys are those of docs/config.example.toml.
//!
//! The file is read by hand rather than into a derived type: a refusal names
//! the key and never repeats its value, which may be a serial.

use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

use postvorta_core::center;
use postvorta_indi::MountDeadlines;
use postvorta_model::{Degrees, ExposureRequest, FrameSize, FrameType, Hours, Serial, Settle};
use postvorta_motion::Limits;
use postvorta_phd2::{Deadlines as Phd2Deadlines, Expected};
use toml::{Table, Value};

/// Every key, by table; the first entry is the file's top level.
const KEYS: &[(&str, &[&str])] = &[
    ("", &["data_root", "listen", "host_names"]),
    ("camera", &["device", "serial"]),
    ("filter_wheel", &["device", "serial", "none"]),
    (
        "mount",
        &[
            "device",
            // Known only so that `mount` can refuse it by name (ADR 0089).
            "serial",
            "connect_seconds",
            "goto_seconds",
            "slew_seconds",
            "tracking_seconds",
            "abort_seconds",
            "settle_seconds",
            "status_timeout_seconds",
            "position_jump_degrees",
            "arrival_degrees",
            "meridian_margin_hours",
        ],
    ),
    ("indi", &["address"]),
    (
        "phd2",
        &[
            "address",
            "profile",
            "frame_width",
            "frame_height",
            "settle_pixels",
            "settle_time_seconds",
            "settle_timeout_seconds",
            "dither_pixels",
            "star_loss_seconds",
            "camera",
            "mount",
            "read_seconds",
            "connect_seconds",
            "stop_seconds",
            "poll_seconds",
            "settle_margin_seconds",
            "calibration_seconds",
        ],
    ),
    (
        "centering",
        &[
            "tolerance_degrees",
            "max_attempts",
            "exposure_seconds",
            "gain",
            "offset",
        ],
    ),
    (
        "solver",
        &[
            "path",
            "database_dir",
            "database",
            "field_height_degrees",
            "focal_length_mm",
        ],
    ),
    ("keep_awake", &["path"]),
    (
        "meridian",
        &[
            "h_min_seconds",
            "h_max_seconds",
            "h_end_seconds",
            "cutoff_lead_seconds",
            "exposure_margin_seconds",
        ],
    ),
    (
        "deadlines",
        &[
            "camera_connect_seconds",
            "camera_command_seconds",
            "cooler_command_seconds",
            "cooling_wait_seconds",
            "exposure_start_seconds",
            "exposure_download_seconds",
            "wheel_connect_seconds",
            "filter_change_seconds",
        ],
    ),
];

/// INDI's default port (docs/01-indi.md).
const INDI_PORT: u16 = 7624;
/// The port of PHD2's first instance (docs/03-guiding.md, section 1).
const PHD2_PORT: u16 = 4400;
/// ADR 0022.
const SOLVER_PATH: &str = "/usr/local/bin/astap_cli";
const SOLVER_DATABASES: &str = "/usr/local/opt/astap/";
/// Where macOS has it (ADR 0035).
const CAFFEINATE: &str = "/usr/bin/caffeinate";
/// Settling and dithering (docs/03-guiding.md, section 2).
const SETTLE: Settle = Settle {
    pixels: 1.5,
    time_seconds: 10.0,
    timeout_seconds: 60.0,
};
const DITHER_PIXELS: f64 = 3.0;
/// ADR 0015: no frame with a locked star for this long is a lost guider.
const STAR_LOSS: Duration = Duration::from_secs(20);
/// ADR 0040: the wait for the camera's temperature is at most this.
const LONGEST_COOLING_WAIT: Duration = Duration::from_secs(15 * 60);
/// ADR 0011.
const H_MIN: Duration = Duration::from_secs(5 * 60);
/// Hour angles are under 12 hours (ADR 0011).
const HALF_DAY_SECONDS: f64 = 12.0 * 3600.0;

/// A device role (ADR 0004).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    /// Its INDI device name, exactly as written.
    pub device: String,
    /// `None` if the device published none when it was assigned.
    pub serial: Option<Serial>,
}

#[derive(Clone, Debug)]
pub struct Phd2 {
    pub address: SocketAddr,
    pub profile: Option<String>,
    pub frame_size: Option<FrameSize>,
    pub settle: Settle,
    pub dither_pixels: f64,
    /// How long without a locked star counts as a lost guider (ADR 0015).
    pub star_loss: Duration,
}

#[derive(Clone, Debug)]
pub struct Solver {
    pub path: PathBuf,
    pub database_dir: PathBuf,
    pub database: Option<String>,
    pub field_height_degrees: Option<f64>,
    pub focal_length_mm: Option<f64>,
}

/// Everything a session with a mount needs beyond the camera's, with each key
/// it takes present. See [`Config::mount_setup`].
#[derive(Clone, Debug)]
pub struct MountSetup {
    /// The mount's INDI device name.
    pub device: String,
    pub deadlines: MountDeadlines,
    /// What each command is given beyond the adapter's wait, to show in the
    /// reports.
    pub settle: Duration,
    pub limits: Limits,
    /// The equipment PHD2's profile is expected to have.
    pub expected: Expected,
    pub guider: Phd2Deadlines,
    pub centering: center::Settings,
    pub exposure_margin: Duration,
}

/// The `[mount]` keys beyond the device, as the file has them.
#[derive(Clone, Copy, Debug, Default)]
struct MountKeys {
    connect: Option<Duration>,
    goto: Option<Duration>,
    slew: Option<Duration>,
    tracking: Option<Duration>,
    abort: Option<Duration>,
    settle: Option<Duration>,
    status_timeout: Option<Duration>,
    position_jump: Option<Degrees>,
    arrival: Option<Degrees>,
    meridian_margin: Option<Hours>,
}

/// The `[phd2]` keys a session with a mount needs, beyond the profile and the
/// frame size.
#[derive(Clone, Debug, Default)]
struct GuiderKeys {
    camera: Option<String>,
    mount: Option<String>,
    read: Option<Duration>,
    connect: Option<Duration>,
    stop: Option<Duration>,
    poll: Option<Duration>,
    settle_margin: Option<Duration>,
    calibration: Option<Duration>,
}

#[derive(Clone, Copy, Debug, Default)]
struct CenteringKeys {
    tolerance: Option<Degrees>,
    max_attempts: Option<u32>,
    exposure_seconds: Option<f64>,
    gain: Option<i32>,
    offset: Option<i32>,
}

/// Times past the meridian (ADR 0011).
#[derive(Clone, Copy, Debug)]
pub struct Meridian {
    pub h_min: Duration,
    /// No default: measured on the rig.
    pub h_max: Option<Duration>,
    /// The limit on the second side of the pier (ADR 0037). No default:
    /// measured on the rig.
    pub h_end: Option<Duration>,
    /// No default.
    pub cutoff_lead: Option<Duration>,
    /// What has to be left beyond an exposure's own time before the cutoff.
    /// No default. See [`Config::exposure_margin`].
    pub exposure_margin: Option<Duration>,
}

/// How long each step of the sequence may take. Nothing here has a default:
/// no figure is measured on hardware. See [`Config::step_deadlines`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StepDeadlines {
    /// Connecting the camera, disconnecting it and opening its image
    /// connection.
    pub camera_connect: Duration,
    /// A camera setting, an abort, or switching the cooler off.
    pub camera_command: Duration,
    /// The cooler's target command.
    pub cooler_command: Duration,
    /// The wait for the camera to reach its temperature before an exposure.
    pub cooling_wait: Duration,
    /// The camera acknowledging an exposure.
    pub exposure_start: Duration,
    /// What the image may take to arrive once the exposure's time is over,
    /// and how long it may stand still.
    pub exposure_download: Duration,
    /// `None` on a rig with no filter wheel.
    pub wheel: Option<WheelStepDeadlines>,
}

/// The filter wheel's steps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WheelStepDeadlines {
    pub connect: Duration,
    pub filter_change: Duration,
}

/// The `[deadlines]` as the file has them; a missing one is refused by
/// [`Config::step_deadlines`], when a sequence is about to start.
#[derive(Clone, Copy, Debug, Default)]
struct Deadlines {
    camera_connect: Option<Duration>,
    camera_command: Option<Duration>,
    cooler_command: Option<Duration>,
    cooling_wait: Option<Duration>,
    exposure_start: Option<Duration>,
    exposure_download: Option<Duration>,
    wheel_connect: Option<Duration>,
    filter_change: Option<Duration>,
}

#[derive(Clone, Debug)]
pub struct Config {
    /// No default. The folder existed when the file was read.
    pub data_root: PathBuf,
    /// `None` means loopback only. Any other address lets other devices
    /// reach the core, over plain HTTP.
    pub listen: Option<SocketAddr>,
    /// The names, besides the loopback ones and the listen address, that a
    /// request's `Host` may have; lowercase, without a port. Empty by
    /// default.
    pub host_names: Vec<String>,
    pub camera: Option<Device>,
    pub filter_wheel: Option<Device>,
    /// `[filter_wheel] none = true`: the rig has no wheel, said outright. No
    /// wheel configured is not the same: a sequence refuses to start on it.
    pub no_filter_wheel: bool,
    pub mount: Option<Device>,
    pub indi_address: SocketAddr,
    pub phd2: Phd2,
    pub solver: Solver,
    /// The program that keeps the Mac awake during a session.
    pub keep_awake: PathBuf,
    pub meridian: Meridian,
    deadlines: Deadlines,
    mount_keys: MountKeys,
    guider_keys: GuiderKeys,
    centering_keys: CenteringKeys,
}

/// Why the configuration is refused. It holds no value from the file.
///
/// Shown with `Display`, to the operator, it names an unknown key as the file
/// spells it. That name is the operator's text, so the log takes
/// [`ConfigError::for_log`] instead.
#[derive(Debug, PartialEq, Eq)]
pub struct ConfigError {
    /// For a file that is not TOML.
    line: Option<usize>,
    /// The table of `key` or of `unknown`; empty for the top level.
    table: &'static str,
    /// A key or table of ours.
    key: Option<&'static str>,
    /// A key or table that is not ours, escaped.
    unknown: Option<String>,
    problem: &'static str,
}

impl ConfigError {
    /// Only line numbers, names from [`KEYS`] and fixed reasons.
    pub(crate) fn for_log(&self) -> String {
        match (&self.unknown, self.table) {
            (None, _) => self.to_string(),
            (Some(_), "") => self.problem.to_string(),
            (Some(_), table) => format!("{} in `{table}`", self.problem),
        }
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = self.unknown.as_deref().or(self.key);
        if let Some(line) = self.line {
            write!(f, "line {line}")?;
            if name.is_some() {
                f.write_str(", ")?;
            }
        }
        if let Some(name) = name {
            let dot = if self.table.is_empty() { "" } else { "." };
            write!(f, "`{}{dot}{name}`", self.table)?;
        }
        write!(f, ": {}", self.problem)
    }
}

impl std::error::Error for ConfigError {}

fn refused(table: &'static str, key: &'static str, problem: &'static str) -> ConfigError {
    ConfigError {
        line: None,
        table,
        key: Some(key),
        unknown: None,
        problem,
    }
}

fn unknown_key(table: &'static str, name: &str) -> ConfigError {
    ConfigError {
        line: None,
        table,
        key: None,
        unknown: Some(name.escape_debug().to_string()),
        problem: "unknown key",
    }
}

impl Config {
    /// Reads the text of a configuration file. It looks at the disk only to
    /// see that the data root is there.
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let mut file: Table = text.parse().map_err(|error: toml::de::Error| {
            // The parser's message and excerpt can hold values.
            not_toml(text, error.span().map(|span| span.start))
        })?;
        refuse_unknown(&file)?;

        let mut top = Section::top(&mut file);
        let data_root = top
            .folder_or_file("data_root")?
            .ok_or_else(|| top.refuse("data_root", "is required and has no default"))?;
        if !data_root.is_dir() {
            return Err(top.refuse("data_root", "must be a folder that exists"));
        }
        let listen = top.address("listen")?;
        let host_names = top.host_names("host_names")?;

        let camera = device(&mut file, "camera")?;
        let no_filter_wheel = no_wheel(&mut file)?;
        let filter_wheel = device(&mut file, "filter_wheel")?;
        let (mount, mount_keys) = mount(&mut file)?;

        let mut indi = Section::take(&mut file, "indi")?;
        let indi_address = indi.server("address", INDI_PORT)?;

        let mut phd2 = Section::take(&mut file, "phd2")?;
        let address = phd2.server("address", PHD2_PORT)?;
        if !address.ip().is_loopback() {
            // docs/03-guiding.md, section 1.
            return Err(phd2.refuse("address", "must be a loopback address"));
        }
        let frame_size = match (phd2.pixels("frame_width")?, phd2.pixels("frame_height")?) {
            (Some(width), Some(height)) => Some(FrameSize { width, height }),
            (None, None) => None,
            (None, _) => return Err(phd2.refuse("frame_width", "is required with frame_height")),
            (_, None) => return Err(phd2.refuse("frame_height", "is required with frame_width")),
        };
        let guider_keys = GuiderKeys {
            camera: phd2.name("camera")?,
            mount: phd2.name("mount")?,
            read: phd2.seconds("read_seconds")?,
            connect: phd2.seconds("connect_seconds")?,
            stop: phd2.seconds("stop_seconds")?,
            poll: phd2.seconds("poll_seconds")?,
            settle_margin: phd2.seconds("settle_margin_seconds")?,
            calibration: phd2.seconds("calibration_seconds")?,
        };
        let phd2 = Phd2 {
            address,
            profile: phd2.name("profile")?,
            frame_size,
            settle: Settle {
                pixels: phd2.positive("settle_pixels")?.unwrap_or(SETTLE.pixels),
                time_seconds: phd2
                    .not_negative("settle_time_seconds")?
                    .unwrap_or(SETTLE.time_seconds),
                timeout_seconds: phd2
                    .positive("settle_timeout_seconds")?
                    .unwrap_or(SETTLE.timeout_seconds),
            },
            dither_pixels: phd2.positive("dither_pixels")?.unwrap_or(DITHER_PIXELS),
            star_loss: phd2.seconds("star_loss_seconds")?.unwrap_or(STAR_LOSS),
        };

        let mut centering = Section::take(&mut file, "centering")?;
        let centering_keys = CenteringKeys {
            tolerance: centering.degrees("tolerance_degrees")?,
            max_attempts: centering.count("max_attempts")?,
            exposure_seconds: centering.positive("exposure_seconds")?,
            gain: centering.integer("gain")?,
            offset: centering.integer("offset")?,
        };

        let mut solver = Section::take(&mut file, "solver")?;
        let field = solver.positive("field_height_degrees")?;
        if field.is_some_and(|degrees| degrees >= 180.0) {
            return Err(solver.refuse("field_height_degrees", "must be under 180"));
        }
        let solver = Solver {
            path: solver
                .folder_or_file("path")?
                .unwrap_or_else(|| SOLVER_PATH.into()),
            database_dir: solver
                .folder_or_file("database_dir")?
                .unwrap_or_else(|| SOLVER_DATABASES.into()),
            database: solver.name("database")?,
            field_height_degrees: field,
            focal_length_mm: solver.positive("focal_length_mm")?,
        };

        let mut keep_awake = Section::take(&mut file, "keep_awake")?;
        let keep_awake = keep_awake
            .folder_or_file("path")?
            .unwrap_or_else(|| CAFFEINATE.into());

        let mut meridian = Section::take(&mut file, "meridian")?;
        let meridian = Meridian {
            h_min: meridian.hour_angle("h_min_seconds")?.unwrap_or(H_MIN),
            h_max: meridian.hour_angle("h_max_seconds")?,
            h_end: meridian.hour_angle("h_end_seconds")?,
            cutoff_lead: match meridian.hour_angle("cutoff_lead_seconds")? {
                Some(lead) if lead.is_zero() => {
                    return Err(meridian.refuse("cutoff_lead_seconds", "must be above 0"));
                }
                lead => lead,
            },
            exposure_margin: meridian.seconds("exposure_margin_seconds")?,
        };

        let mut deadlines = Section::take(&mut file, "deadlines")?;
        let deadlines = Deadlines {
            camera_connect: deadlines.seconds("camera_connect_seconds")?,
            camera_command: deadlines.seconds("camera_command_seconds")?,
            cooler_command: deadlines.seconds("cooler_command_seconds")?,
            cooling_wait: match deadlines.seconds("cooling_wait_seconds")? {
                // ADR 0040: at most 15 minutes.
                Some(wait) if wait > LONGEST_COOLING_WAIT => {
                    return Err(
                        deadlines.refuse("cooling_wait_seconds", "must be at most 15 minutes")
                    );
                }
                wait => wait,
            },
            exposure_start: deadlines.seconds("exposure_start_seconds")?,
            exposure_download: deadlines.seconds("exposure_download_seconds")?,
            wheel_connect: deadlines.seconds("wheel_connect_seconds")?,
            filter_change: deadlines.seconds("filter_change_seconds")?,
        };

        Ok(Self {
            data_root,
            listen,
            host_names,
            camera,
            filter_wheel,
            no_filter_wheel,
            mount,
            indi_address,
            phd2,
            solver,
            keep_awake,
            meridian,
            deadlines,
            mount_keys,
            guider_keys,
            centering_keys,
        })
    }

    /// What a session needs of a configured mount, `None` without a `[mount]`
    /// table, or the first key that is missing. None has a default: no figure
    /// is measured on hardware. `h_max_seconds`, `h_end_seconds` and
    /// `cutoff_lead_seconds` are among them, so a session with a mount has its tracking cutoff.
    pub fn mount_setup(&self) -> Result<Option<MountSetup>, ConfigError> {
        let Some(mount) = &self.mount else {
            return Ok(None);
        };
        fn need<T>(
            table: &'static str,
            key: &'static str,
            found: Option<T>,
        ) -> Result<T, ConfigError> {
            found.ok_or_else(|| refused(table, key, "is required and has no default"))
        }
        let m = &self.mount_keys;
        let deadlines = MountDeadlines {
            connect: need("mount", "connect_seconds", m.connect)?,
            goto: need("mount", "goto_seconds", m.goto)?,
            slew: need("mount", "slew_seconds", m.slew)?,
            tracking: need("mount", "tracking_seconds", m.tracking)?,
            abort: need("mount", "abort_seconds", m.abort)?,
        };
        let settle = need("mount", "settle_seconds", m.settle)?;
        let limits = Limits {
            status_timeout: need("mount", "status_timeout_seconds", m.status_timeout)?,
            position_jump: need("mount", "position_jump_degrees", m.position_jump)?,
            arrival: need("mount", "arrival_degrees", m.arrival)?,
            meridian_margin: need("mount", "meridian_margin_hours", m.meridian_margin)?,
        };
        let g = &self.guider_keys;
        let expected = Expected {
            profile: need("phd2", "profile", self.phd2.profile.clone())?,
            // The two are set together.
            frame_size: need("phd2", "frame_width", self.phd2.frame_size)?,
            camera: need("phd2", "camera", g.camera.clone())?,
            mount: need("phd2", "mount", g.mount.clone())?,
        };
        let guider = Phd2Deadlines {
            read: need("phd2", "read_seconds", g.read)?,
            connect: need("phd2", "connect_seconds", g.connect)?,
            stop: need("phd2", "stop_seconds", g.stop)?,
            poll: need("phd2", "poll_seconds", g.poll)?,
            settle_margin: need("phd2", "settle_margin_seconds", g.settle_margin)?,
            calibration: need("phd2", "calibration_seconds", g.calibration)?,
        };
        let c = &self.centering_keys;
        let tolerance = need("centering", "tolerance_degrees", c.tolerance)?;
        let attempts = need("centering", "max_attempts", c.max_attempts)?;
        let exposure = ExposureRequest {
            frame_type: FrameType::Light,
            seconds: need("centering", "exposure_seconds", c.exposure_seconds)?,
            gain: need("centering", "gain", c.gain)?,
            offset: need("centering", "offset", c.offset)?,
        };
        need("meridian", "h_max_seconds", self.meridian.h_max)?;
        need("meridian", "h_end_seconds", self.meridian.h_end)?;
        need("meridian", "cutoff_lead_seconds", self.meridian.cutoff_lead)?;
        Ok(Some(MountSetup {
            device: mount.device.clone(),
            deadlines,
            settle,
            limits,
            expected,
            guider,
            centering: center::Settings::new(tolerance, attempts, exposure),
            exposure_margin: self.exposure_margin()?,
        }))
    }

    /// How long a Stop's own connections and answers are waited for, where the
    /// configuration says: the mount's connect and abort, and PHD2's connect,
    /// read and stop. A Stop is sent whether or not they are set.
    pub(crate) fn stop_waits(&self, unset: Duration) -> (MountDeadlines, Phd2Deadlines) {
        let (m, g) = (&self.mount_keys, &self.guider_keys);
        let mount = MountDeadlines {
            connect: m.connect.unwrap_or(unset),
            goto: unset,
            slew: unset,
            tracking: unset,
            abort: m.abort.unwrap_or(unset),
        };
        let guider = Phd2Deadlines {
            read: g.read.unwrap_or(unset),
            connect: g.connect.unwrap_or(unset),
            stop: g.stop.unwrap_or(unset),
            poll: g.poll.unwrap_or(Duration::from_millis(200)),
            settle_margin: unset,
            calibration: unset,
        };
        (mount, guider)
    }

    /// The exposure margin of the time budget before the meridian (ADR
    /// 0011), which a sequence that points the mount needs. It has no
    /// default; a missing one is refused by its key.
    pub fn exposure_margin(&self) -> Result<Duration, ConfigError> {
        self.meridian.exposure_margin.ok_or_else(|| {
            refused(
                "meridian",
                "exposure_margin_seconds",
                "is required and has no default",
            )
        })
    }

    /// The deadline of every step of the sequence, or the first one that
    /// is missing, by key. A sequence is not started without them: no figure
    /// is measured, so none is assumed. The wheel's are needed only when a
    /// wheel is configured; with neither a wheel nor `none = true`, the
    /// wheel is the missing key.
    pub fn step_deadlines(&self) -> Result<StepDeadlines, ConfigError> {
        let need = |table, key, found: Option<Duration>| {
            found.ok_or_else(|| refused(table, key, "is required and has no default"))
        };
        let d = &self.deadlines;
        let camera_connect = need("deadlines", "camera_connect_seconds", d.camera_connect)?;
        let camera_command = need("deadlines", "camera_command_seconds", d.camera_command)?;
        let cooler_command = need("deadlines", "cooler_command_seconds", d.cooler_command)?;
        let cooling_wait = need("deadlines", "cooling_wait_seconds", d.cooling_wait)?;
        let exposure_start = need("deadlines", "exposure_start_seconds", d.exposure_start)?;
        let exposure_download = need(
            "deadlines",
            "exposure_download_seconds",
            d.exposure_download,
        )?;
        let wheel = match (&self.filter_wheel, self.no_filter_wheel) {
            (Some(_), _) => Some(WheelStepDeadlines {
                connect: need("deadlines", "wheel_connect_seconds", d.wheel_connect)?,
                filter_change: need("deadlines", "filter_change_seconds", d.filter_change)?,
            }),
            (None, true) => None,
            (None, false) => {
                return Err(refused(
                    "filter_wheel",
                    "device",
                    "is required, or set `none = true` if the rig has no filter wheel",
                ));
            }
        };
        Ok(StepDeadlines {
            camera_connect,
            camera_command,
            cooler_command,
            cooling_wait,
            exposure_start,
            exposure_download,
            wheel,
        })
    }
}

/// The entry of [`KEYS`] for `table`.
fn table_of(table: &str) -> Option<(&'static str, &'static [&'static str])> {
    KEYS.iter().find(|(name, _)| *name == table).copied()
}

fn keys_of(table: &str) -> Option<&'static [&'static str]> {
    table_of(table).map(|(_, keys)| keys)
}

/// Looked at before any value, so that a misspelled key is named as such and
/// not as the key it leaves missing.
fn refuse_unknown(file: &Table) -> Result<(), ConfigError> {
    let top = keys_of("").unwrap_or_default();
    for (name, value) in file {
        if top.contains(&name.as_str()) {
            continue;
        }
        let Some((table, keys)) = table_of(name).filter(|_| !name.is_empty()) else {
            return Err(unknown_key("", name));
        };
        // A value that is no table is refused when the table is read.
        for key in value.as_table().into_iter().flat_map(Table::keys) {
            if !keys.contains(&key.as_str()) {
                return Err(unknown_key(table, key));
            }
        }
    }
    Ok(())
}

/// Names the line where parsing stopped and, if that line sets a key of ours,
/// the key. Nothing else of the file is repeated.
fn not_toml(text: &str, at: Option<usize>) -> ConfigError {
    let line = at.and_then(|at| {
        let before = text.as_bytes().get(..at)?;
        Some(before.iter().filter(|&&byte| byte == b'\n').count() + 1)
    });
    let (table, key) = line
        .and_then(|line| key_set_on(text, line))
        .map_or(("", None), |(table, key)| (table, Some(key)));
    ConfigError {
        line,
        table,
        key,
        unknown: None,
        problem: "cannot be read as TOML",
    }
}

/// The table and key of ours that line `line` sets, however TOML lets them be
/// spelled: bare, quoted or dotted.
fn key_set_on(text: &str, line: usize) -> Option<(&'static str, &'static str)> {
    let mut header = "";
    let mut set = None;
    for (number, content) in text.lines().take(line).enumerate() {
        let content = content.trim();
        if let Some(rest) = content.strip_prefix('[') {
            header = rest.split(']').next().unwrap_or_default();
        } else if number + 1 == line {
            set = content.split_once('=').map(|(key, _)| key);
        }
    }
    let mut path: Vec<&str> = header
        .split('.')
        .filter(|_| !header.is_empty())
        .chain(set?.split('.'))
        .map(unquoted)
        .collect();
    let name = path.pop()?;
    let (table, keys) = match path[..] {
        [] => table_of("")?,
        [table] if !table.is_empty() => table_of(table)?,
        _ => return None,
    };
    let key = keys.iter().find(|key| **key == name)?;
    Some((table, key))
}

/// One part of a dotted key, without the spaces and quotes around it.
fn unquoted(part: &str) -> &str {
    let part = part.trim();
    ['"', '\'']
        .iter()
        .find_map(|&quote| part.strip_prefix(quote)?.strip_suffix(quote))
        .unwrap_or(part)
}

/// `[filter_wheel] none = true`. It is taken out of the table, and refused
/// beside a device: the rig has a wheel or it has none.
fn no_wheel(file: &mut Table) -> Result<bool, ConfigError> {
    let Some(Value::Table(wheel)) = file.get_mut("filter_wheel") else {
        return Ok(false);
    };
    let Some(none) = wheel.remove("none") else {
        return Ok(false);
    };
    let none = match none {
        Value::Boolean(none) => none,
        _ => return Err(refused("filter_wheel", "none", "must be true or false")),
    };
    if none && (wheel.contains_key("device") || wheel.contains_key("serial")) {
        return Err(refused(
            "filter_wheel",
            "none",
            "cannot be set beside a device or a serial",
        ));
    }
    if none {
        // Nothing else of the table is read.
        file.remove("filter_wheel");
    }
    Ok(none)
}

fn device(file: &mut Table, role: &'static str) -> Result<Option<Device>, ConfigError> {
    if !file.contains_key(role) {
        return Ok(None);
    }
    let mut section = Section::take(file, role)?;
    let device = section
        .name("device")?
        .ok_or_else(|| section.refuse("device", "is required for this role"))?;
    let serial = section.name("serial")?.map(Serial::new);
    Ok(Some(Device { device, serial }))
}

/// The `[mount]` table: the role, which has a device name and no serial
/// (ADR 0089), and its figures.
fn mount(file: &mut Table) -> Result<(Option<Device>, MountKeys), ConfigError> {
    if !file.contains_key("mount") {
        return Ok((None, MountKeys::default()));
    }
    let mut section = Section::take(file, "mount")?;
    if section.values.contains_key("serial") {
        return Err(section.refuse(
            "serial",
            "cannot be set: the mount is identified by its device name only",
        ));
    }
    let device = section
        .name("device")?
        .ok_or_else(|| section.refuse("device", "is required for this role"))?;
    let margin = section.positive("meridian_margin_hours")?;
    let margin = match margin {
        None => None,
        Some(hours) => Some(
            Hours::new(hours)
                .filter(|_| hours < 12.0)
                .ok_or_else(|| section.refuse("meridian_margin_hours", "must be under 12"))?,
        ),
    };
    let keys = MountKeys {
        connect: section.seconds("connect_seconds")?,
        goto: section.seconds("goto_seconds")?,
        slew: section.seconds("slew_seconds")?,
        tracking: section.seconds("tracking_seconds")?,
        abort: section.seconds("abort_seconds")?,
        settle: section.seconds("settle_seconds")?,
        status_timeout: section.seconds("status_timeout_seconds")?,
        position_jump: section.degrees("position_jump_degrees")?,
        arrival: section.degrees("arrival_degrees")?,
        meridian_margin: margin,
    };
    let mount = Device {
        device,
        serial: None,
    };
    Ok((Some(mount), keys))
}

/// Whether `name` is a DNS name (letters, digits and hyphens in labels of 1
/// to 63 characters, 253 in all), an IPv4 address, or an IPv6 address in
/// brackets.
fn is_host_name(name: &str) -> bool {
    if let Some(inside) = name
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
    {
        return inside.parse::<std::net::Ipv6Addr>().is_ok();
    }
    name.len() <= 253
        && name.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                && !label.starts_with('-')
                && !label.ends_with('-')
        })
}

/// `name` as a browser writes it in `Host`: lowercase, and an IPv6 address in
/// the URL standard's form (shortest, the first longest run of zeros left
/// out, an IPv4-mapped address in hex), so that `[2001:0DB8::7]` matches.
/// `name` has passed [`is_host_name`].
pub(crate) fn canonical_host_name(name: &str) -> String {
    match name
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
    {
        Some(inside) => match inside.parse::<std::net::Ipv6Addr>() {
            Ok(ip) => format!("[{}]", ipv6_text(ip)),
            Err(_) => name.to_ascii_lowercase(),
        },
        None => name.to_ascii_lowercase(),
    }
}

/// The URL standard's IPv6 serializer.
pub(crate) fn ipv6_text(ip: std::net::Ipv6Addr) -> String {
    let pieces = ip.segments();
    // The first longest run of two or more zero pieces.
    let (mut best, mut best_len, mut start) = (None, 1, 0);
    while start < 8 {
        if pieces[start] == 0 {
            let len = pieces[start..].iter().take_while(|p| **p == 0).count();
            if len > best_len {
                (best, best_len) = (Some(start), len);
            }
            start += len;
        } else {
            start += 1;
        }
    }
    let mut text = String::new();
    let mut i = 0;
    while i < 8 {
        if Some(i) == best {
            text += if i == 0 { "::" } else { ":" };
            i += best_len;
            continue;
        }
        text += &format!("{:x}", pieces[i]);
        if i != 7 {
            text.push(':');
        }
        i += 1;
    }
    text
}

/// The values of one table, taken one at a time.
struct Section {
    name: &'static str,
    values: Table,
}

impl Section {
    fn top(file: &mut Table) -> Self {
        let mut values = Table::new();
        for key in keys_of("").unwrap_or_default() {
            if let Some(value) = file.remove(*key) {
                values.insert((*key).to_string(), value);
            }
        }
        Self { name: "", values }
    }

    /// An absent table is an empty one.
    fn take(file: &mut Table, name: &'static str) -> Result<Self, ConfigError> {
        let values = match file.remove(name) {
            None => Table::new(),
            Some(Value::Table(values)) => values,
            Some(_) => return Err(refused("", name, "must be a table")),
        };
        Ok(Self { name, values })
    }

    fn refuse(&self, key: &'static str, problem: &'static str) -> ConfigError {
        refused(self.name, key, problem)
    }

    /// A string that is not empty or all spaces.
    fn name(&mut self, key: &'static str) -> Result<Option<String>, ConfigError> {
        match self.values.remove(key) {
            None => Ok(None),
            Some(Value::String(text)) if text.trim().is_empty() => {
                Err(self.refuse(key, "must not be empty"))
            }
            Some(Value::String(text)) => Ok(Some(text)),
            Some(_) => Err(self.refuse(key, "must be a string")),
        }
    }

    /// An absolute path: a relative one would depend on where the core was
    /// started.
    fn folder_or_file(&mut self, key: &'static str) -> Result<Option<PathBuf>, ConfigError> {
        let Some(path) = self.name(key)?.map(PathBuf::from) else {
            return Ok(None);
        };
        if !path.is_absolute() {
            return Err(self.refuse(key, "must be an absolute path"));
        }
        Ok(Some(path))
    }

    fn address(&mut self, key: &'static str) -> Result<Option<SocketAddr>, ConfigError> {
        let Some(text) = self.name(key)? else {
            return Ok(None);
        };
        text.parse()
            .map(Some)
            .map_err(|_| self.refuse(key, "must be an IP address and a port"))
    }

    /// A list of names that a `Host` may have: DNS names or IP addresses,
    /// without a scheme or a port. An IPv6 address is in brackets.
    fn host_names(&mut self, key: &'static str) -> Result<Vec<String>, ConfigError> {
        let names = match self.values.remove(key) {
            None => return Ok(Vec::new()),
            Some(Value::Array(names)) => names,
            Some(_) => return Err(self.refuse(key, "must be a list of strings")),
        };
        names
            .into_iter()
            .map(|name| match name {
                Value::String(name) if is_host_name(&name) => Ok(canonical_host_name(&name)),
                Value::String(_) => Err(self.refuse(
                    key,
                    "must hold only host names or IP addresses, without a scheme or a port",
                )),
                _ => Err(self.refuse(key, "must be a list of strings")),
            })
            .collect()
    }

    /// The address of a server to connect to; loopback by default.
    fn server(&mut self, key: &'static str, port: u16) -> Result<SocketAddr, ConfigError> {
        let address = self
            .address(key)?
            .unwrap_or_else(|| (Ipv4Addr::LOCALHOST, port).into());
        if address.port() == 0 {
            return Err(self.refuse(key, "must name a port above 0"));
        }
        Ok(address)
    }

    /// A finite number, written as an integer or not.
    fn number(&mut self, key: &'static str) -> Result<Option<f64>, ConfigError> {
        let number = match self.values.remove(key) {
            None => return Ok(None),
            Some(Value::Integer(number)) => number as f64,
            Some(Value::Float(number)) => number,
            Some(_) => return Err(self.refuse(key, "must be a number")),
        };
        if !number.is_finite() {
            return Err(self.refuse(key, "must be a finite number"));
        }
        Ok(Some(number))
    }

    fn positive(&mut self, key: &'static str) -> Result<Option<f64>, ConfigError> {
        match self.number(key)? {
            Some(number) if number <= 0.0 => Err(self.refuse(key, "must be above 0")),
            number => Ok(number),
        }
    }

    fn not_negative(&mut self, key: &'static str) -> Result<Option<f64>, ConfigError> {
        match self.number(key)? {
            Some(number) if number < 0.0 => Err(self.refuse(key, "must not be negative")),
            number => Ok(number),
        }
    }

    /// Seconds from 0 up to, not including, 12 hours.
    fn hour_angle(&mut self, key: &'static str) -> Result<Option<Duration>, ConfigError> {
        match self.not_negative(key)? {
            Some(seconds) if seconds >= HALF_DAY_SECONDS => {
                Err(self.refuse(key, "must be under 12 hours"))
            }
            seconds => Ok(seconds.map(Duration::from_secs_f64)),
        }
    }

    /// A time in seconds above 0.
    fn seconds(&mut self, key: &'static str) -> Result<Option<Duration>, ConfigError> {
        match self.positive(key)? {
            Some(seconds) => Duration::try_from_secs_f64(seconds)
                .map(Some)
                .map_err(|_| self.refuse(key, "is not a time")),
            None => Ok(None),
        }
    }

    /// An angle above 0 and at most 180 degrees.
    fn degrees(&mut self, key: &'static str) -> Result<Option<Degrees>, ConfigError> {
        match self.positive(key)? {
            None => Ok(None),
            Some(degrees) => Degrees::new(degrees)
                .filter(|_| degrees <= 180.0)
                .map(Some)
                .ok_or_else(|| self.refuse(key, "must be at most 180")),
        }
    }

    fn integer(&mut self, key: &'static str) -> Result<Option<i32>, ConfigError> {
        match self.values.remove(key) {
            None => Ok(None),
            Some(Value::Integer(number)) => i32::try_from(number)
                .map(Some)
                .map_err(|_| self.refuse(key, "is out of range")),
            Some(_) => Err(self.refuse(key, "must be a whole number")),
        }
    }

    /// A whole number above 0.
    fn count(&mut self, key: &'static str) -> Result<Option<u32>, ConfigError> {
        match self.integer(key)? {
            None => Ok(None),
            Some(number) => u32::try_from(number)
                .ok()
                .filter(|&number| number > 0)
                .map(Some)
                .ok_or_else(|| self.refuse(key, "must be above 0")),
        }
    }

    /// A whole number of pixels above 0.
    fn pixels(&mut self, key: &'static str) -> Result<Option<u32>, ConfigError> {
        match self.values.remove(key) {
            None => Ok(None),
            Some(Value::Integer(number)) => u32::try_from(number)
                .ok()
                .filter(|&number| number > 0)
                .map(Some)
                .ok_or_else(|| self.refuse(key, "must be a number of pixels above 0")),
            Some(_) => Err(self.refuse(key, "must be a whole number")),
        }
    }
}
