//! Centering by offset (ADR 0012, ADR 0023) through the whole path: the real
//! loop, the motion gate and the INDI adapters against the fake INDI server,
//! the real ASTAP adapter against the fake solver program, and the store's
//! keeper of unclaimed images.
//!
//! The pointing error is scripted: each solve's answer is where a mount with a
//! fixed error would be after the go-to that the loop is expected to send. A
//! fake shows that the code and its assumptions agree, not how a mount, a
//! camera or ASTAP behaves.

mod rig;

use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use postvorta::config::Solver as SolverConfig;
use postvorta::wiring::{
    BlockingThreads, MountGate, capture, centering_with, field_height_degrees, mount_gate,
    start_solver,
};
use postvorta_astap::Astap;
use postvorta_astro::{Offset, Utc, displace, offset, separation, to_of_date};
use postvorta_core::center::{Centering, Settings, Time};
use postvorta_indi::{Client, Command, MountDeadlines};
use postvorta_model::{
    Availability, Camera, Degrees, ExposureRequest, FrameType, Hours, J2000, Outcome, Solver,
    Tracking,
};
use postvorta_motion::{Limits, Phase, State};
use postvorta_testkit::indi::{FakeIndiServer, MOUNT};
use postvorta_testkit::solver::{FakeSolver, NO_SOLUTION_INI, NOT_ENOUGH_STARS_INI, Run};
use rig::*;
use tokio::time::{Instant, sleep};

const DEADLINES: MountDeadlines = MountDeadlines {
    connect: LONG,
    goto: LONG,
    slew: Duration::from_secs(20),
    tracking: Duration::from_secs(1),
    abort: LONG,
};
const SETTLE: Duration = Duration::from_secs(5);
/// The fake's sidereal time, which runs on from here.
const LST: f64 = 5.0;
/// A field height D50 covers.
const FIELD: f64 = 1.34;

fn limits() -> Limits {
    Limits {
        status_timeout: Duration::from_secs(3),
        position_jump: Degrees::new(0.5).unwrap(),
        arrival: Degrees::new(0.05).unwrap(),
        meridian_margin: Hours::new(0.1).unwrap(),
    }
}

fn j2000(ra: f64, dec: f64) -> J2000 {
    J2000::new(Hours::new(ra).unwrap(), Degrees::new(dec).unwrap()).unwrap()
}

fn target() -> J2000 {
    j2000(6.0, 20.0)
}

fn other_target() -> J2000 {
    j2000(6.5, 25.0)
}

fn at() -> Utc {
    Utc::new(2026, 12, 6, 0, 0, 0.0).unwrap()
}

fn degrees(value: f64) -> Degrees {
    Degrees::new(value).unwrap()
}

/// The mount's pointing error: where it ends up is the commanded position
/// moved by this.
fn error() -> Offset {
    Offset {
        bearing: degrees(40.0),
        distance: degrees(0.3),
    }
}

fn settings() -> Settings {
    Settings::new(
        degrees(0.01),
        4,
        ExposureRequest {
            frame_type: FrameType::Light,
            seconds: 0.05,
            gain: 139,
            offset: 21,
        },
    )
}

/// The clock of the test, and the real pause.
struct Fixed;

impl Time for Fixed {
    fn utc(&self) -> Result<Utc, String> {
        Ok(at())
    }

    fn sleep(&self, how_long: Duration) -> impl Future<Output = ()> + Send {
        tokio::time::sleep(how_long)
    }
}

/// A solved `.ini` of ASTAP's keys, written by hand like the fixture, for a
/// field centered here.
fn solved(center: J2000) -> Vec<u8> {
    format!(
        "PLTSOLVD=T\nCRPIX1=2328.5\nCRPIX2=1760.5\nCRVAL1={}\nCRVAL2={}\nCDELT1=-0.00038\n\
         CDELT2=0.00038\nCROTA1=0.0\nCROTA2=0.0\nCD1_1=-0.00038\nCD1_2=0.0\nCD2_1=0.0\n\
         CD2_2=0.00038\nCMDLINE=astap_cli -f frame.fits -o scratch/solve\n",
        center.ra().get() * 15.0,
        center.dec().get()
    )
    .into_bytes()
}

/// What the loop is expected to command, and where each solve is expected to
/// say the mount is, for a mount with a fixed error: worked out apart from
/// the code under test, from the same sphere functions.
fn script(target: J2000, rounds: usize) -> (Vec<J2000>, Vec<J2000>) {
    let (mut commanded, mut at_solve) = (Vec::new(), Vec::new());
    let mut next = target;
    for _ in 0..rounds {
        let reached = displace(next, error()).unwrap();
        commanded.push(next);
        at_solve.push(reached);
        let correction = offset(reached, target).unwrap();
        next = displace(next, correction).unwrap();
    }
    (commanded, at_solve)
}

fn runs(centers: &[J2000]) -> Vec<Run> {
    centers.iter().map(|c| Run::new(&solved(*c), 0)).collect()
}

/// A temporary directory removed on drop.
struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "postvorta-centering-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Everything, wired: a session with a camera and a wheel, a mount gate on its
/// own connection, the solver and the centering.
struct Bench {
    server: Arc<FakeIndiServer>,
    root: TempRoot,
    gate: Arc<MountGate>,
    _keeper: Aborting,
    path: Path4,
    centering: Centering<BlockingThreads, Fixed>,
    astap: Astap,
    fake: FakeSolver,
    _databases: Dir,
    _scratch: Dir,
}

/// The task that keeps the gate current, stopped on drop.
struct Aborting(tokio::task::JoinHandle<()>);

impl Drop for Aborting {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The mount's driver connected by another client, as if it had been before.
async fn driver_connected(server: &FakeIndiServer) {
    let (client, mut claims) = Client::new(server.address());
    client.connect(LONG).await.unwrap();
    until(&client, |s| {
        s.switch(MOUNT, "CONNECTION", "CONNECT").settled().is_some()
    })
    .await;
    let handle = claims.take(MOUNT).unwrap();
    let command = Command::Switch(vec![("CONNECT".to_string(), true)]);
    assert_eq!(
        handle.send("CONNECTION", command, LONG).await,
        Outcome::Done
    );
    until(&client, |s| {
        s.switch(MOUNT, "TELESCOPE_TRACK_STATE", "TRACK_ON")
            .settled()
            .is_some()
    })
    .await;
}

/// Says the mount is as reported, once the operator can be asked.
async fn confirm(gate: &MountGate) {
    let deadline = Instant::now() + LONG;
    let prompt = loop {
        match gate.ask_state() {
            Ok(prompt) => break prompt,
            Err(why) => {
                assert!(Instant::now() < deadline, "{why:?}");
                sleep(Duration::from_millis(20)).await;
            }
        }
    };
    gate.confirm_state(prompt, None).unwrap();
}

async fn bench(known: bool) -> Bench {
    let (server, spy, root) = (fake(), Spy::default(), TempRoot::new());
    server.set_sidereal_time(LST);
    let session = create(&root, &spy).await;
    let devices = devices(&root, &server, &session).await.unwrap();
    driver_connected(&server).await;

    let (client, mut claims) = Client::new(server.address());
    client.connect(LONG).await.unwrap();
    until(&client, |s| {
        s.switch(MOUNT, "CONNECTION", "CONNECT").settled().is_some()
    })
    .await;
    let handle = claims.take(MOUNT).unwrap();
    let gate = Arc::new(mount_gate(
        client.clone(),
        handle,
        session.journal.clone(),
        DEADLINES,
        SETTLE,
        limits(),
    ));
    let keeper = postvorta::wiring::keep_current(gate.clone(), &client, Duration::from_millis(20));
    if known {
        confirm(&gate).await;
        // Centering starts from a mount that tracks, as an operator leaves it:
        // a go-to from a stopped one can read a position update that the
        // driver sends while the mount drifts, with the state Idle, as the
        // answer to the go-to (see the follow-ups of this change).
        let _ = gate.set_tracking(Tracking::On, None).await.unwrap();
        let deadline = Instant::now() + LONG;
        while gate.state() != State::Known(Phase::Tracking) {
            assert!(Instant::now() < deadline, "{:?}", gate.state());
            sleep(Duration::from_millis(20)).await;
        }
    }

    let centering = centering_with(&session, Fixed).unwrap();
    let path = capture(session, devices);

    let fake_solver = FakeSolver::new();
    let databases = Dir::new();
    for n in 0..1476 {
        fs::write(databases.path().join(format!("d50_{n:04}.1476")), b"x").unwrap();
    }
    let scratch = Dir::new();
    let config = SolverConfig {
        path: fake_solver.program(),
        database_dir: databases.path().to_path_buf(),
        database: None,
        field_height_degrees: Some(FIELD),
        focal_length_mm: None,
    };
    let astap = start_solver(&config, path.camera()).await;
    assert_eq!(astap.availability(), Availability::Available);
    Bench {
        server: Arc::new(server),
        root,
        gate,
        _keeper: Aborting(keeper),
        path,
        centering,
        astap,
        fake: fake_solver,
        _databases: databases,
        _scratch: scratch,
    }
}

impl Bench {
    async fn center(
        &mut self,
        target: J2000,
        settings: &Settings,
    ) -> Result<postvorta_core::center::Centered, postvorta_core::center::NotCentered> {
        self.centering
            .center(
                &*self.gate,
                self.path.camera(),
                &self.astap,
                target,
                None,
                settings,
            )
            .await
    }

    /// What the mount was sent, as the property and the members it set.
    fn mount_commands(&self) -> Vec<String> {
        self.server
            .received()
            .into_iter()
            .filter(|r| r.element.name.starts_with("new"))
            .filter(|r| r.element.attribute("device") == Some(MOUNT))
            .map(|r| {
                let members: Vec<_> = r
                    .element
                    .children
                    .iter()
                    .map(|c| format!("{}={}", c.attribute("name").unwrap(), c.text))
                    .collect();
                format!(
                    "{} {}",
                    r.element.attribute("name").unwrap(),
                    members.join(",")
                )
            })
            .collect()
    }

    /// The coordinates of every go-to the mount was sent, in the epoch of
    /// date.
    fn go_tos(&self) -> Vec<(f64, f64)> {
        self.server
            .received()
            .into_iter()
            .filter(|r| r.element.attribute("device") == Some(MOUNT))
            .filter(|r| r.element.attribute("name") == Some("EQUATORIAL_EOD_COORD"))
            .map(|r| {
                let number = |name| {
                    let member = r
                        .element
                        .children
                        .iter()
                        .find(|c| c.attribute("name") == Some(name));
                    member.unwrap().text.trim().parse().unwrap()
                };
                (number("RA"), number("DEC"))
            })
            .collect()
    }

    /// The solving calls, without the startup `-h`.
    fn solves(&self) -> Vec<Vec<String>> {
        self.fake
            .calls()
            .into_iter()
            .map(|call| {
                call.iter()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
            })
            .filter(|call| call != &["-h"])
            .collect()
    }

    /// No sync was ever sent: the only thing the mount was told about what
    /// its coordinates mean is to track.
    fn assert_no_sync(&self) {
        for sent in self.mount_commands() {
            if sent.starts_with("ON_COORD_SET") {
                assert_eq!(sent, "ON_COORD_SET TRACK=On", "{sent}");
            }
            assert!(!sent.contains("SYNC"), "{sent}");
        }
    }

    /// Nothing at all went to the mount and the camera, and nothing was
    /// solved.
    fn assert_nothing_happened(&self, mount_before: usize) {
        assert_eq!(self.mount_commands().len(), mount_before);
        assert_eq!(exposures(&self.server), 0);
        assert!(self.solves().is_empty());
    }

    fn assert_went_to(&self, wanted: &[J2000]) {
        let sent = self.go_tos();
        assert_eq!(sent.len(), wanted.len(), "{sent:?}");
        for ((ra, dec), wanted) in sent.into_iter().zip(wanted) {
            let wanted = to_of_date(*wanted, at());
            assert!((ra - wanted.ra().get()).abs() < 1e-9, "{ra}");
            assert!((dec - wanted.dec().get()).abs() < 1e-9, "{dec}");
        }
    }

    fn images(&self) -> Vec<String> {
        self.root
            .files()
            .into_iter()
            .filter(|f| f.starts_with("unclaimed/"))
            .collect()
    }
}

/// What happens while a solve runs: the solver's own answer is returned after.
enum During {
    Stop,
    LoseMount(Arc<FakeIndiServer>),
}

/// The real solver, with something done to the mount while it solves.
struct Disturbed {
    inner: Astap,
    gate: Arc<MountGate>,
    during: During,
}

impl Solver for Disturbed {
    fn availability(&self) -> Availability {
        self.inner.availability()
    }

    async fn solve(
        &self,
        file: &Path,
        hint: postvorta_model::SolveHint,
    ) -> postvorta_model::SolveOutcome {
        let answer = self.inner.solve(file, hint).await;
        match &self.during {
            During::Stop => {
                let _ = self.gate.stop(None).await;
            }
            During::LoseMount(server) => {
                server.drop_mount_link();
                let deadline = Instant::now() + LONG;
                while !matches!(self.gate.state(), State::Unknown(_)) {
                    assert!(Instant::now() < deadline);
                    sleep(Duration::from_millis(10)).await;
                }
            }
        }
        answer
    }

    async fn cancel(&self) {
        self.inner.cancel().await;
    }
}

fn arg_after<'a>(call: &'a [String], flag: &str) -> &'a str {
    let at = call.iter().position(|a| a == flag).unwrap();
    &call[at + 1]
}

// Converging

#[test]
fn a_scripted_pointing_error_converges_within_the_attempts_and_the_tolerance() {
    runtime(async {
        let mut bench = bench(true).await;
        let (commanded, at_solve) = script(target(), 2);
        // The first solve is off by the error, the second is within tolerance.
        assert!(separation(at_solve[0], target()).get() > 0.29);
        assert!(separation(at_solve[1], target()).get() < 0.01);
        bench.fake.script(&runs(&at_solve));

        let centered = bench.center(target(), &settings()).await.unwrap();

        assert_eq!(centered.attempts.len(), 2);
        assert_eq!(
            centered
                .attempts
                .iter()
                .map(|a| a.commanded)
                .collect::<Vec<_>>(),
            commanded
        );
        assert!(centered.attempts[0].error.get() > 0.29);
        assert!(centered.attempts[1].error.get() <= 0.01);
        assert!(centered.attempts.iter().all(|a| !a.wider_search));
        // The go-tos are the target, then the target plus the offset: the
        // solved error added to the commanded position.
        bench.assert_went_to(&commanded);
        assert_eq!(exposures(&bench.server), 2);
        assert_eq!(bench.solves().len(), 2);
        // The offset the core holds is the correction, and the mount keeps no
        // trace of it.
        let held = bench.centering.offset(&bench.gate).unwrap();
        assert_eq!(held.0, target());
        let wanted = offset(target(), commanded[1]).unwrap();
        assert!((held.1.distance.get() - wanted.distance.get()).abs() < 1e-9);
        assert!((held.1.bearing.get() - wanted.bearing.get()).abs() < 1e-9);
        assert_eq!(centered.offset, held.1);
        bench.assert_no_sync();
        // After tracking was turned on, the mount was told to track and the
        // coordinates, twice, in that order.
        let names: Vec<_> = bench
            .mount_commands()
            .iter()
            .map(|c| c.split(' ').next().unwrap().to_owned())
            .collect();
        assert_eq!(
            names[names.len() - 4..],
            [
                "ON_COORD_SET",
                "EQUATORIAL_EOD_COORD",
                "ON_COORD_SET",
                "EQUATORIAL_EOD_COORD"
            ]
        );
    });
}

#[test]
fn a_target_that_is_already_centered_takes_one_round() {
    runtime(async {
        let mut bench = bench(true).await;
        bench.fake.script(&runs(&[target()]));
        let centered = bench.center(target(), &settings()).await.unwrap();
        assert_eq!(centered.attempts.len(), 1);
        assert!(centered.offset.distance.get().abs() < 1e-12);
        assert_eq!(bench.go_tos().len(), 1);
        assert_eq!(exposures(&bench.server), 1);
    });
}

#[test]
fn the_centering_images_are_unclaimed_and_never_planned_frames_or_overwritten() {
    runtime(async {
        let mut bench = bench(true).await;
        let (_, at_solve) = script(target(), 2);
        bench.fake.script(&runs(&at_solve));
        bench.center(target(), &settings()).await.unwrap();

        // Two images, under unclaimed/, each a new file; each solve read one
        // of them.
        let images = bench.images();
        assert_eq!(
            images,
            ["unclaimed/image-0001.fits", "unclaimed/image-0002.fits"]
        );
        let first = fs::read(bench.root.directory().join(&images[0])).unwrap();
        let solves = bench.solves();
        let files: Vec<_> = solves.iter().map(|call| arg_after(call, "-f")).collect();
        assert_eq!(
            files,
            images
                .iter()
                .map(|i| bench.root.directory().join(i).display().to_string())
                .collect::<Vec<_>>()
        );

        // No frame ID was used: the planned frames are still all there to be
        // taken, and the first image is as it was.
        let saved = bench.path.light(&light(1)).await.unwrap();
        assert_eq!(saved.path, saved_path(1));
        assert_eq!(
            fs::read(bench.root.directory().join(&images[0])).unwrap(),
            first
        );
        let Bench {
            root,
            path,
            gate,
            centering,
            _keeper,
            ..
        } = bench;
        drop((path, gate, centering, _keeper));
        sleep(Duration::from_millis(300)).await;
        let kinds = kinds(&root.entries());
        // Only the frame that was taken as a frame is committed.
        assert_eq!(kinds.iter().filter(|k| *k == "frame_saved").count(), 1);
        assert_eq!(kinds.iter().filter(|k| *k == "commit_intent").count(), 1);
    });
}

// Stopping

#[test]
fn a_growing_error_stops_and_nothing_follows() {
    runtime(async {
        let mut bench = bench(true).await;
        let worse = displace(
            target(),
            Offset {
                bearing: degrees(40.0),
                distance: degrees(0.5),
            },
        )
        .unwrap();
        let first = displace(target(), error()).unwrap();
        bench.fake.script(&runs(&[first, worse]));

        let stopped = bench.center(target(), &settings()).await.unwrap_err();

        assert!(stopped.sent);
        assert!(stopped.why.contains("grew"), "{stopped}");
        assert_eq!(stopped.attempts.len(), 2);
        // Two rounds were made and no third go-to followed the growth.
        assert_eq!(bench.go_tos().len(), 2);
        assert_eq!(exposures(&bench.server), 2);
        assert_eq!(bench.solves().len(), 2);
        assert!(bench.centering.offset(&bench.gate).is_none());
        bench.assert_no_sync();
    });
}

#[test]
fn a_stop_during_a_solve_ends_the_run_and_no_go_to_follows() {
    runtime(async {
        let mut bench = bench(true).await;
        // Above tolerance: without the latch the next round would slew.
        let off = displace(target(), error()).unwrap();
        bench.fake.script(&runs(&[off]));
        let solver = Disturbed {
            inner: bench.astap.clone(),
            gate: bench.gate.clone(),
            during: During::Stop,
        };
        let stopped = bench
            .centering
            .center(
                &*bench.gate,
                bench.path.camera(),
                &solver,
                target(),
                None,
                &settings(),
            )
            .await
            .unwrap_err();
        assert!(stopped.why.contains("stopped"), "{stopped}");
        assert_eq!(bench.go_tos().len(), 1);
        assert_eq!(exposures(&bench.server), 1);
        assert!(bench.centering.offset(&bench.gate).is_none());
        bench.assert_no_sync();
    });
}

#[test]
fn a_lost_connection_during_a_solve_of_a_centered_image_is_not_success() {
    runtime(async {
        let mut bench = bench(true).await;
        bench.fake.script(&runs(&[target()]));
        let server = bench.server.clone();
        let solver = Disturbed {
            inner: bench.astap.clone(),
            gate: bench.gate.clone(),
            during: During::LoseMount(server),
        };
        let stopped = bench
            .centering
            .center(
                &*bench.gate,
                bench.path.camera(),
                &solver,
                target(),
                None,
                &settings(),
            )
            .await
            .unwrap_err();
        assert!(stopped.why.contains("unknown"), "{stopped}");
        assert!(bench.centering.offset(&bench.gate).is_none());
    });
}

#[test]
fn a_loss_and_a_reconfirmation_between_calls_still_discard_the_offset() {
    runtime(async {
        let mut bench = bench(true).await;
        let (_, at_solve) = script(target(), 2);
        bench.fake.script(&runs(&at_solve));
        bench.center(target(), &settings()).await.unwrap();

        bench.server.drop_mount_link();
        // The core is not asked anything while the mount is unknown: only the
        // keeper looks. Then the operator confirms the mount again.
        let deadline = Instant::now() + LONG;
        while bench.gate.state() == State::Known(Phase::Tracking) {
            assert!(Instant::now() < deadline);
            sleep(Duration::from_millis(5)).await;
        }
        // The fake leaves a stopped mount's motors running after a link
        // error; the operator's other software stops them, which is what the
        // driver then reports consistently.
        let (other, mut claims) = Client::new(bench.server.address());
        other.connect(LONG).await.unwrap();
        until(&other, |s| {
            s.switch(MOUNT, "TELESCOPE_ABORT_MOTION", "ABORT")
                .settled()
                .is_some()
        })
        .await;
        let handle = claims.take(MOUNT).unwrap();
        let abort = Command::Switch(vec![("ABORT".to_string(), true)]);
        assert_eq!(
            handle.send("TELESCOPE_ABORT_MOTION", abort, LONG).await,
            Outcome::Done
        );
        confirm(&bench.gate).await;
        assert!(matches!(bench.gate.state(), State::Known(_)));
        let before = bench.mount_commands().len();
        assert!(bench.centering.offset(&bench.gate).is_none());
        assert!(
            bench
                .centering
                .go_to_held(&bench.gate, target(), None)
                .await
                .is_err()
        );
        assert_eq!(bench.mount_commands().len(), before);
    });
}

#[test]
fn the_attempt_limit_stops_and_the_last_correction_is_not_sent_unchecked() {
    runtime(async {
        let mut bench = bench(true).await;
        let mut limited = settings();
        limited.max_attempts = 2;
        let centers: Vec<_> = [0.3, 0.2]
            .into_iter()
            .map(|distance| {
                displace(
                    target(),
                    Offset {
                        bearing: degrees(40.0),
                        distance: degrees(distance),
                    },
                )
                .unwrap()
            })
            .collect();
        bench.fake.script(&runs(&centers));

        let stopped = bench.center(target(), &limited).await.unwrap_err();

        assert!(stopped.why.contains("attempts are used up"), "{stopped}");
        assert_eq!(bench.go_tos().len(), 2);
        assert_eq!(exposures(&bench.server), 2);
        assert!(bench.centering.offset(&bench.gate).is_none());
        bench.assert_no_sync();
    });
}

#[test]
fn no_solution_gets_one_wider_retry_of_the_same_image_and_converges() {
    runtime(async {
        let mut bench = bench(true).await;
        bench
            .fake
            .script(&[Run::new(NO_SOLUTION_INI, 1), Run::new(&solved(target()), 0)]);
        let centered = bench.center(target(), &settings()).await.unwrap();

        assert_eq!(centered.attempts.len(), 1);
        assert!(centered.attempts[0].wider_search);
        // One image, solved twice: 10 degrees and 60 s, then 30 and 180.
        assert_eq!(exposures(&bench.server), 1);
        let solves = bench.solves();
        assert_eq!(solves.len(), 2);
        assert_eq!(arg_after(&solves[0], "-f"), arg_after(&solves[1], "-f"));
        assert_eq!(arg_after(&solves[0], "-r"), "10");
        assert_eq!(arg_after(&solves[1], "-r"), "30");
    });
}

#[test]
fn two_failed_solves_ask_the_operator_and_no_slew_follows() {
    runtime(async {
        let mut bench = bench(true).await;
        bench.fake.script(&[Run::new(NO_SOLUTION_INI, 1)]);

        let stopped = bench.center(target(), &settings()).await.unwrap_err();

        assert!(stopped.sent);
        assert!(stopped.attempts.is_empty());
        assert!(stopped.why.contains("no solution"), "{stopped}");
        assert_eq!(bench.solves().len(), 2);
        // The one slew before the exposure, and none after the failures.
        assert_eq!(bench.go_tos().len(), 1);
        assert_eq!(exposures(&bench.server), 1);
        assert!(bench.centering.offset(&bench.gate).is_none());
        bench.assert_no_sync();
    });
}

#[test]
fn two_timeouts_ask_the_operator_and_no_slew_follows() {
    runtime(async {
        let mut bench = bench(true).await;
        let mut quick = settings();
        quick.first.time_limit = Duration::from_millis(300);
        quick.wider.time_limit = Duration::from_millis(300);
        bench.fake.script(&[Run {
            ini: None,
            exit_code: 0,
            hang: true,
        }]);

        let stopped = bench.center(target(), &quick).await.unwrap_err();

        assert!(stopped.why.contains("no answer"), "{stopped}");
        assert_eq!(bench.solves().len(), 2);
        assert_eq!(bench.go_tos().len(), 1);
        assert_eq!(exposures(&bench.server), 1);
    });
}

#[test]
fn too_few_stars_stop_at_once_without_a_retry_or_a_slew() {
    runtime(async {
        let mut bench = bench(true).await;
        bench.fake.script(&[Run::new(NOT_ENOUGH_STARS_INI, 1)]);
        let stopped = bench.center(target(), &settings()).await.unwrap_err();
        assert!(stopped.why.contains("too few stars"), "{stopped}");
        assert_eq!(bench.solves().len(), 1);
        assert_eq!(bench.go_tos().len(), 1);
    });
}

#[test]
fn a_canceled_solve_is_not_retried_and_leads_to_no_slew() {
    runtime(async {
        let mut bench = bench(true).await;
        let mut slow = settings();
        slow.first.time_limit = Duration::from_secs(60);
        bench.fake.script(&[Run {
            ini: None,
            exit_code: 0,
            hang: true,
        }]);
        let astap = bench.astap.clone();
        let fake = &bench.fake;
        let cancel = async {
            // Once the solve is under way.
            while fake.calls().iter().filter(|c| *c != &["-h"]).count() == 0 {
                sleep(Duration::from_millis(10)).await;
            }
            astap.cancel().await;
        };
        let centering = bench.centering.center(
            &*bench.gate,
            bench.path.camera(),
            &bench.astap,
            target(),
            None,
            &slow,
        );
        let (result, ()) = tokio::join!(centering, cancel);

        let stopped = result.unwrap_err();
        assert!(stopped.why.contains("canceled"), "{stopped}");
        assert_eq!(bench.solves().len(), 1);
        assert_eq!(bench.go_tos().len(), 1);
    });
}

#[test]
fn an_unavailable_solver_refuses_before_anything_is_sent() {
    runtime(async {
        let mut bench = bench(true).await;
        // A solver that was never started right: no field height.
        let broken = SolverConfig {
            path: bench.fake.program(),
            database_dir: PathBuf::from("/nonexistent-databases"),
            database: None,
            field_height_degrees: None,
            focal_length_mm: None,
        };
        bench.astap = start_solver(&broken, bench.path.camera()).await;
        let before = bench.mount_commands().len();
        let stopped = bench.center(target(), &settings()).await.unwrap_err();
        assert!(!stopped.sent);
        assert!(stopped.why.contains("unavailable"), "{stopped}");
        assert_eq!(bench.mount_commands().len(), before);
        assert_eq!(exposures(&bench.server), 0);
    });
}

#[test]
fn settings_that_make_no_sense_are_refused_before_anything_is_sent() {
    runtime(async {
        let mut bench = bench(true).await;
        let before = bench.mount_commands().len();
        let mut none = settings();
        none.max_attempts = 0;
        let mut flat = settings();
        flat.tolerance = degrees(0.0);
        let mut wide = settings();
        wide.wider.radius = degrees(181.0);
        for bad in [none, flat, wide] {
            let stopped = bench.center(target(), &bad).await.unwrap_err();
            assert!(!stopped.sent, "{stopped}");
        }
        bench.assert_nothing_happened(before);
    });
}

// The mount's state

#[test]
fn an_unknown_mount_gets_nothing_and_nothing_is_exposed_or_solved() {
    runtime(async {
        let mut bench = bench(false).await;
        assert!(matches!(bench.gate.state(), State::Unknown(_)));
        let before = bench.mount_commands().len();
        bench.fake.script(&runs(&[target()]));

        let stopped = bench.center(target(), &settings()).await.unwrap_err();

        assert!(!stopped.sent);
        assert!(stopped.why.contains("unknown"), "{stopped}");
        bench.assert_nothing_happened(before);
        assert!(bench.centering.offset(&bench.gate).is_none());
        let refused = bench
            .centering
            .go_to_held(&bench.gate, target(), None)
            .await;
        assert!(refused.is_err());
        assert_eq!(bench.mount_commands().len(), before);
    });
}

#[test]
fn a_go_to_the_driver_rejects_leaves_the_mount_unknown_and_nothing_follows() {
    runtime(async {
        let mut bench = bench(true).await;
        // The target is an hour past the limit: the driver refuses it.
        bench.server.set_mount_goto_limit(Some(0.5));
        bench.fake.script(&runs(&[target()]));

        let stopped = bench.center(target(), &settings()).await.unwrap_err();

        assert!(stopped.sent);
        assert!(stopped.why.contains("unknown"), "{stopped}");
        // No exposure, no solve and no second go-to after the failure.
        assert_eq!(bench.go_tos().len(), 1);
        assert_eq!(exposures(&bench.server), 0);
        assert!(bench.solves().is_empty());
        assert!(matches!(bench.gate.state(), State::Unknown(_)));
        assert!(bench.centering.offset(&bench.gate).is_none());
        bench.assert_no_sync();
    });
}

#[test]
fn the_offset_is_discarded_when_the_mount_becomes_unknown() {
    runtime(async {
        let mut bench = bench(true).await;
        let (_, at_solve) = script(target(), 2);
        bench.fake.script(&runs(&at_solve));
        bench.center(target(), &settings()).await.unwrap();
        assert!(bench.centering.offset(&bench.gate).is_some());

        bench.server.drop_mount_link();
        let deadline = Instant::now() + LONG;
        while !matches!(bench.gate.state(), State::Unknown(_)) {
            assert!(Instant::now() < deadline);
            sleep(Duration::from_millis(10)).await;
        }
        let before = bench.mount_commands().len();
        assert!(bench.centering.offset(&bench.gate).is_none());
        // Nothing is held to go to, and nothing is sent.
        assert!(
            bench
                .centering
                .go_to_held(&bench.gate, target(), None)
                .await
                .is_err()
        );
        assert_eq!(bench.mount_commands().len(), before);
    });
}

#[test]
fn the_offset_is_used_for_its_own_target_and_discarded_by_a_new_one() {
    runtime(async {
        let mut bench = bench(true).await;
        let (commanded, at_solve) = script(target(), 2);
        bench.fake.script(&runs(&at_solve));
        bench.center(target(), &settings()).await.unwrap();

        // The same target again goes to the position with the offset.
        let sent = bench
            .centering
            .go_to_held(&bench.gate, target(), None)
            .await
            .unwrap();
        assert_eq!(sent, commanded[1]);
        bench.assert_went_to(&[commanded[0], commanded[1], commanded[1]]);

        // Another target is not given it: the offset is gone, nothing is sent.
        let before = bench.mount_commands().len();
        let refused = bench
            .centering
            .go_to_held(&bench.gate, other_target(), None)
            .await
            .unwrap_err();
        assert!(refused.contains("another target"), "{refused}");
        assert_eq!(bench.mount_commands().len(), before);
        assert!(bench.centering.offset(&bench.gate).is_none());
        assert!(
            bench
                .centering
                .go_to_held(&bench.gate, target(), None)
                .await
                .is_err()
        );
        bench.assert_no_sync();
    });
}

#[test]
fn centering_a_new_target_starts_from_scratch() {
    runtime(async {
        let mut bench = bench(true).await;
        let (_, at_solve) = script(target(), 2);
        bench.fake.script(&runs(&at_solve));
        bench.center(target(), &settings()).await.unwrap();
        assert!(bench.centering.offset(&bench.gate).is_some());

        // The new target's first go-to is the target itself, with no offset,
        // and when it fails nothing of the old offset is left.
        bench.fake.script(&[Run::new(NOT_ENOUGH_STARS_INI, 1)]);
        let _ = bench.center(other_target(), &settings()).await.unwrap_err();
        let sent = bench.go_tos();
        let last = *sent.last().unwrap();
        let wanted = to_of_date(other_target(), at());
        assert!((last.0 - wanted.ra().get()).abs() < 1e-9);
        assert!((last.1 - wanted.dec().get()).abs() < 1e-9);
        assert!(bench.centering.offset(&bench.gate).is_none());
    });
}

// Wiring

#[test]
fn the_field_height_follows_from_the_focal_length_and_the_sensor() {
    // 2 * atan(h / 2f) with h = 3000 rows * 3.76 um = 11.28 mm, f = 500 mm,
    // worked out by hand: 2 * atan(0.01128) = 1.2926 degrees.
    let found = field_height_degrees(500.0, 3000, 3.76).unwrap();
    assert!((found - 1.2926).abs() < 1e-3, "{found}");
    assert_eq!(field_height_degrees(0.0, 3000, 3.76), None);
    assert_eq!(field_height_degrees(500.0, 0, 3.76), None);
    assert_eq!(field_height_degrees(f64::NAN, 3000, 3.76), None);
}

#[test]
fn the_configured_field_height_wins_and_without_either_the_solver_says_so() {
    runtime(async {
        let rig = rig().await;
        let camera = rig.path.camera();
        let mut config = SolverConfig {
            path: PathBuf::from("/nonexistent/astap_cli"),
            database_dir: PathBuf::from("/nonexistent"),
            database: None,
            field_height_degrees: Some(FIELD),
            focal_length_mm: Some(500.0),
        };
        assert_eq!(
            postvorta::wiring::solver_field_height(&config, camera),
            Some(FIELD)
        );
        // From the focal length and what the fake camera reports: 4 rows of
        // 3.8 um.
        config.field_height_degrees = None;
        let computed = postvorta::wiring::solver_field_height(&config, camera).unwrap();
        let wanted = field_height_degrees(500.0, 4, 3.8).unwrap();
        assert!((computed - wanted).abs() < 1e-12);
        config.focal_length_mm = None;
        assert_eq!(
            postvorta::wiring::solver_field_height(&config, camera),
            None
        );
        let _ = camera.report();
    });
}
