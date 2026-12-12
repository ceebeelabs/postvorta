//! The capture path against the fake INDI server: a temporary data root, a
//! file system that records, stalls and fails, and the wiring of the binary.
//!
//! The delivered image is written here by hand from docs/05-fits.md. All of
//! its values are invented, the site keywords' included; no byte comes from a
//! camera, a driver or another program's file.

// Each test file uses only part of this.
#![allow(dead_code)]

use std::fmt::Debug;
use std::fs;
use std::io::{self, Read};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, ThreadId};
use std::time::Duration;

use postvorta::config::Config;
use postvorta::wiring::{
    BlockingThreads, Deadlines, DeviceError, Devices, Session, SessionError, capture,
    connect_devices, new_session, open_session,
};
use postvorta_core::sequence::Timer;
use postvorta_core::{Capture, Light};
use postvorta_indi::{CameraDeadlines, Client, IndiCamera, IndiFilterWheel, WheelDeadlines};
use postvorta_model::{FrameId, IdleOrOk, J2000, Reading, SessionId, UtcSecond};
use postvorta_store::DataLock;
use postvorta_store::fs::{Disk, FileSystem, FrameFile, Listed, StoreFile};
use postvorta_store::journal::{Entry, Environment, Journal, SessionStart};
use postvorta_testkit::indi::{CAMERA, FILTER_WHEEL, FakeIndiServer};
use tokio::time::{Instant, sleep};

pub const LONG: Duration = Duration::from_secs(10);
/// A deadline for a step a test does not mean to cut short: a loaded runner
/// does not take this long to answer.
pub const ROOMY: Duration = Duration::from_secs(60);
/// The deadline of a tracking command, the one deadline left short on purpose.
/// The fake, like the EQMod driver, never answers tracking on with Ok, so
/// every tracking on waits this out: a loaded runner cannot change that
/// outcome, and a longer value only makes each test wait longer.
pub const TRACKING: Duration = Duration::from_secs(1);
/// The same for the mount's status. It is shorter because it is also the
/// cutoff's hold, which a cutoff lead of 60 s has to exceed.
pub const STATUS_ROOM: Duration = Duration::from_secs(30);
pub const CAMERA_SERIAL: &str = "EXAMPLE-CAMERA-0001";
pub const WHEEL_SERIAL: &str = "EXAMPLE-WHEEL-0001";

pub type Path4 = Capture<IndiCamera, IndiFilterWheel, BlockingThreads>;

pub fn runtime<F: Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}

pub fn session_id() -> SessionId {
    SessionId::new(UtcSecond::new(2026, 1, 2, 3, 4, 5).unwrap(), [0; 3])
}

pub fn frame(number: u32) -> FrameId {
    FrameId::new(session_id(), number)
}

/// Slot 2 of the fake wheel is "Green".
pub fn light(number: u32) -> Light {
    Light {
        frame: frame(number),
        target: "Test Target".to_owned(),
        filter_slot: 2,
        seconds: 0.05,
        gain: 139,
        offset: 21,
    }
}

pub fn saved_path(number: u32) -> String {
    format!("Test-Target/Green/lights/{}.fits", frame(number))
}

pub fn part_path(number: u32, attempt: u32) -> String {
    format!("Test-Target/Green/lights/{}.a{attempt}.part", frame(number))
}

/// The pixels of the 4 by 4 image: the values 0 to 15 as FITS stores them.
pub fn pixels() -> Vec<u8> {
    (0..16_u16)
        .flat_map(|value| (value ^ 0x8000).to_be_bytes())
        .collect()
}

/// A header block of these cards and `END`.
pub fn block(cards: &[&str]) -> Vec<u8> {
    let mut bytes: Vec<u8> = cards
        .iter()
        .chain(["END"].iter())
        .flat_map(|card| format!("{card:<80}").into_bytes())
        .collect();
    bytes.resize(2880, b' ');
    bytes
}

/// What the camera delivers, with `more` cards before `END`.
pub fn delivery_with(more: &[&str]) -> Vec<u8> {
    let mut cards = vec![
        "SIMPLE  =                    T",
        "SITELAT = 'zz-invented-lat'",
        "SITELONG= 'zz-invented-lon'",
        "BITPIX  =                   16",
        "NAXIS   =                    2",
        "NAXIS1  =                    4",
        "NAXIS2  =                    4",
        "BZERO   =                32768",
        "BSCALE  =                    1",
        "ROWORDER= 'TOP-DOWN'",
        "INSTRUME= 'Fake Camera'",
        "EXPTIME =                 0.05",
        "XBINNING=                    1",
        "YBINNING=                    1",
        "XPIXSZ  =                  3.8",
        "YPIXSZ  =                  3.8",
        "CCD-TEMP=                -10.0",
        "IMAGETYP= 'Light Frame'",
        "DATE-OBS= '2000-01-02T03:04:05.678'",
        "GAIN    =                  139",
        "OFFSET  =                   21",
    ];
    cards.extend(more);
    let mut bytes = block(&cards);
    bytes.extend(pixels());
    bytes.resize(2 * 2880, 0);
    bytes
}

pub fn delivery() -> Vec<u8> {
    delivery_with(&[])
}

pub fn fake() -> FakeIndiServer {
    let server = FakeIndiServer::start().unwrap();
    server.set_serial(CAMERA, Some(CAMERA_SERIAL));
    server.set_serial(FILTER_WHEEL, Some(WHEEL_SERIAL));
    server.set_image(delivery());
    server
}

/// A delivery of an exposure of 0.8 s.
pub fn image_of_800_ms() -> Vec<u8> {
    let mut bytes = delivery();
    let card = b"EXPTIME =                 0.05";
    let at = bytes.windows(card.len()).position(|w| w == card).unwrap();
    bytes[at..at + card.len()].copy_from_slice(b"EXPTIME =                  0.8");
    bytes
}

/// A solved `.ini` of ASTAP's keys, written by hand, centered here.
pub fn solved(center: J2000) -> Vec<u8> {
    format!(
        "PLTSOLVD=T\nCRPIX1=2328.5\nCRPIX2=1760.5\nCRVAL1={}\nCRVAL2={}\nCDELT1=-0.00038\n\
         CDELT2=0.00038\nCROTA1=0.0\nCROTA2=0.0\nCD1_1=-0.00038\nCD1_2=0.0\nCD2_1=0.0\n\
         CD2_2=0.00038\nCMDLINE=astap_cli -f frame.fits -o scratch/solve\n",
        center.ra().get() * 15.0,
        center.dec().get()
    )
    .into_bytes()
}

pub struct TempRoot(PathBuf, bool);

impl TempRoot {
    pub fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "postvorta-capture-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).unwrap();
        Self(path, true)
    }

    /// A root another process made and will remove.
    pub fn borrowed(path: PathBuf) -> Self {
        Self(path, false)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn directory(&self) -> PathBuf {
        self.0.join(session_id().to_string())
    }

    /// The files of the session, the journal aside.
    pub fn files(&self) -> Vec<String> {
        fn walk(root: &Path, directory: &Path, found: &mut Vec<String>) {
            for entry in fs::read_dir(directory).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(root, &path, found);
                } else {
                    let relative = path.strip_prefix(root).unwrap();
                    found.push(relative.to_str().unwrap().to_owned());
                }
            }
        }
        let mut found = Vec::new();
        walk(&self.directory(), &self.directory(), &mut found);
        found.retain(|name| !name.starts_with("journal."));
        found.sort();
        found
    }

    /// The data lock, once the last holder has let go of it: the frame
    /// thread drops its sink just after it answers.
    pub fn released(&self) -> DataLock {
        let deadline = std::time::Instant::now() + LONG;
        loop {
            match DataLock::acquire(&self.0) {
                Ok(lock) => return lock,
                Err(error) => assert!(std::time::Instant::now() < deadline, "{error}"),
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// The journal's records after `session_started`. No one may hold the
    /// session.
    pub fn entries(&self) -> Vec<Entry> {
        let lock = self.released();
        let opened =
            Journal::open(lock, Environment::default(), session_id(), "reader".into()).unwrap();
        opened
            .records
            .into_iter()
            .skip(1)
            .map(|record| record.entry)
            .collect()
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        if self.1 {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

/// One word for each record, with the kind of step for an intent.
pub fn kinds(entries: &[Entry]) -> Vec<String> {
    use postvorta_store::journal::RecordedStep;
    entries
        .iter()
        .map(|entry| match entry {
            Entry::StepIntent { command, .. } => match command {
                RecordedStep::Connect { .. } => "connect".to_owned(),
                RecordedStep::Filter { .. } => "filter".to_owned(),
                RecordedStep::Exposure { .. } => "exposure".to_owned(),
                other => format!("{other:?}"),
            },
            Entry::StepOutcome { outcome, .. } => format!("{outcome:?}").to_lowercase(),
            Entry::RunStarted {} => "run_started".to_owned(),
            Entry::CommitIntent { .. } => "commit_intent".to_owned(),
            Entry::FrameSaved { .. } => "frame_saved".to_owned(),
            Entry::FrameNotSaved { .. } => "frame_not_saved".to_owned(),
            other => format!("{other:?}"),
        })
        .collect()
}

type Stall = (mpsc::Sender<()>, mpsc::Receiver<()>);

#[derive(Default)]
pub struct Script {
    /// The thread of every sync.
    pub syncs: Vec<ThreadId>,
    /// What the volume reports as free, instead of what it does.
    pub free: Option<u64>,
    /// The next question about the free space waits.
    stall_free: Option<Stall>,
    /// The next sync of a frame file waits.
    stall_frame: Option<Stall>,
    /// The sync after an append holding this waits.
    stall_record: Option<(&'static str, Stall)>,
    /// An append holding this fails.
    pub fail_record: Option<&'static str>,
    /// Files read back differ from what was written.
    pub corrupt_reads: bool,
}

/// The real disk, watched. Clones share the script.
#[derive(Clone, Default)]
pub struct Spy(pub Arc<Mutex<Script>>);

/// A sync waits for this to be released, and gives up waiting after a while,
/// so that a test fails and does not hang.
pub struct Held {
    pub started: mpsc::Receiver<()>,
    pub release: mpsc::Sender<()>,
}

fn stall() -> (Stall, Held) {
    let (started, has_started) = mpsc::channel();
    let (release, released) = mpsc::channel();
    (
        (started, released),
        Held {
            started: has_started,
            release,
        },
    )
}

fn wait_out((started, released): Stall) {
    let _ = started.send(());
    let _ = released.recv_timeout(LONG);
}

impl Held {
    /// Waits for the sync to start, without blocking the executor.
    pub async fn reached(&self) {
        let deadline = Instant::now() + LONG;
        while self.started.try_recv().is_err() {
            assert!(Instant::now() < deadline, "the sync did not start");
            sleep(Duration::from_millis(5)).await;
        }
    }

    /// Runs `run`, with `then` once the stalled sync has started, and gives
    /// how the run ended. A run that ends before the record is written fails
    /// the test with how it ended.
    pub async fn during<R: Debug>(
        &self,
        run: impl Future<Output = R>,
        then: impl Future<Output = ()>,
    ) -> R {
        let mut run = std::pin::pin!(run);
        tokio::select! {
            biased;
            () = self.reached() => {}
            ended = &mut run => {
                assert!(
                    self.started.try_recv().is_ok(),
                    "the run ended before the stalled record was written: {ended:?}"
                );
                then.await;
                return ended;
            }
        }
        tokio::join!(run, then).0
    }
}

/// Tokio's clock, for a sequence, which a test can move on. A test of the
/// cooling wait's expiry keeps a long wait, so that the cooling that has to
/// succeed first is not cut short, and moves the clock past it.
#[derive(Clone, Default)]
pub struct Clock {
    passed: Arc<Mutex<Duration>>,
    sleeps: Arc<AtomicU32>,
}

impl Clock {
    pub fn pass(&self, time: Duration) {
        *self.passed.lock().unwrap() += time;
    }

    /// Waits until the sequence sleeps again: it goes on waiting.
    pub async fn waiting(&self) {
        let before = self.sleeps.load(Ordering::SeqCst);
        let deadline = Instant::now() + LONG;
        while self.sleeps.load(Ordering::SeqCst) == before {
            assert!(Instant::now() < deadline, "the sequence is not waiting");
            sleep(Duration::from_millis(5)).await;
        }
    }
}

impl Timer for Clock {
    fn now(&self) -> std::time::Instant {
        std::time::Instant::now() + *self.passed.lock().unwrap()
    }

    fn sleep(&self, duration: Duration) -> impl Future<Output = ()> + Send {
        self.sleeps.fetch_add(1, Ordering::SeqCst);
        sleep(duration)
    }
}

impl Spy {
    pub fn stall_frame_sync(&self) -> Held {
        let (stall, held) = stall();
        self.0.lock().unwrap().stall_frame = Some(stall);
        held
    }

    pub fn stall_free_space(&self) -> Held {
        let (stall, held) = stall();
        self.0.lock().unwrap().stall_free = Some(stall);
        held
    }

    pub fn stall_record(&self, needle: &'static str) -> Held {
        let (stall, held) = stall();
        self.0.lock().unwrap().stall_record = Some((needle, stall));
        held
    }

    fn synced(&self) {
        self.0.lock().unwrap().syncs.push(thread::current().id());
    }

    pub fn environment(&self) -> Environment {
        Environment {
            files: Box::new(self.clone()),
            ..Environment::default()
        }
    }

    fn wrap(&self, file: Box<dyn StoreFile>) -> Box<dyn StoreFile> {
        Box::new(SpyFile {
            file,
            spy: self.clone(),
            stall: None,
        })
    }
}

impl FileSystem for Spy {
    fn create_dir(&self, path: &Path) -> io::Result<()> {
        Disk.create_dir(path)
    }

    fn create_new(&self, path: &Path) -> io::Result<Box<dyn StoreFile>> {
        Ok(self.wrap(Disk.create_new(path)?))
    }

    fn open(&self, path: &Path) -> io::Result<Box<dyn StoreFile>> {
        Ok(self.wrap(Disk.open(path)?))
    }

    fn sync_dir(&self, path: &Path) -> io::Result<()> {
        self.synced();
        Disk.sync_dir(path)
    }

    fn create_frame(&self, path: &Path) -> io::Result<Box<dyn FrameFile>> {
        Ok(Box::new(SpyFrame {
            file: Disk.create_frame(path)?,
            spy: self.clone(),
        }))
    }

    fn open_read(&self, path: &Path) -> io::Result<Box<dyn Read + Send>> {
        let file = Disk.open_read(path)?;
        if self.0.lock().unwrap().corrupt_reads {
            return Ok(Box::new(file.chain(&b"x"[..])));
        }
        Ok(file)
    }

    fn rename_new(&self, from: &Path, to: &Path) -> io::Result<()> {
        Disk.rename_new(from, to)
    }

    fn list(&self, directory: &Path) -> io::Result<Vec<Listed>> {
        Disk.list(directory)
    }

    fn length(&self, path: &Path) -> io::Result<Option<u64>> {
        Disk.length(path)
    }

    fn remove_file(&self, path: &Path) -> io::Result<()> {
        Disk.remove_file(path)
    }

    fn free_bytes(&self, path: &Path) -> io::Result<u64> {
        let stall = self.0.lock().unwrap().stall_free.take();
        if let Some(stall) = stall {
            wait_out(stall);
        }
        match self.0.lock().unwrap().free {
            Some(bytes) => Ok(bytes),
            None => Disk.free_bytes(path),
        }
    }
}

struct SpyFrame {
    file: Box<dyn FrameFile>,
    spy: Spy,
}

impl io::Write for SpyFrame {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.file.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl io::Seek for SpyFrame {
    fn seek(&mut self, to: io::SeekFrom) -> io::Result<u64> {
        self.file.seek(to)
    }
}

impl FrameFile for SpyFrame {
    fn sync(&mut self) -> io::Result<()> {
        self.spy.synced();
        let stall = self.spy.0.lock().unwrap().stall_frame.take();
        if let Some(stall) = stall {
            wait_out(stall);
        }
        self.file.sync()
    }
}

struct SpyFile {
    file: Box<dyn StoreFile>,
    spy: Spy,
    stall: Option<Stall>,
}

impl StoreFile for SpyFile {
    fn read_all(&mut self) -> io::Result<Vec<u8>> {
        self.file.read_all()
    }

    fn append(&mut self, bytes: &[u8]) -> io::Result<()> {
        let holds = |needle: &str| String::from_utf8_lossy(bytes).contains(needle);
        let mut script = self.spy.0.lock().unwrap();
        if script.fail_record.is_some_and(holds) {
            return Err(io::Error::new(io::ErrorKind::StorageFull, "injected"));
        }
        if script.stall_record.as_ref().is_some_and(|(n, _)| holds(n)) {
            self.stall = script.stall_record.take().map(|(_, stall)| stall);
        }
        drop(script);
        self.file.append(bytes)
    }

    fn truncate(&mut self, length: u64) -> io::Result<()> {
        self.file.truncate(length)
    }

    fn sync(&mut self) -> io::Result<()> {
        self.spy.synced();
        if let Some(stall) = self.stall.take() {
            wait_out(stall);
        }
        self.file.sync()
    }
}

pub fn config(root: &TempRoot, indi: SocketAddr) -> Config {
    Config::parse(&format!(
        "data_root = '{}'\n\
         [camera]\ndevice = '{CAMERA}'\nserial = '{CAMERA_SERIAL}'\n\
         [filter_wheel]\ndevice = '{FILTER_WHEEL}'\nserial = '{WHEEL_SERIAL}'\n\
         [indi]\naddress = '{indi}'\n",
        root.path().display()
    ))
    .unwrap()
}

pub const DEADLINES: Deadlines = Deadlines {
    camera: CameraDeadlines {
        connect: LONG,
        command: LONG,
        cooler: LONG,
        start: LONG,
        download: LONG,
    },
    wheel: WheelDeadlines {
        connect: LONG,
        select: LONG,
    },
};

pub async fn create(root: &TempRoot, spy: &Spy) -> Session {
    new_session(
        root.path().to_owned(),
        session_id(),
        "run-1".into(),
        SessionStart {
            plan: Default::default(),
            frames: vec![frame(1), frame(2)],
        },
        spy.environment(),
        Box::new(spy.clone()),
    )
    .await
    .unwrap()
}

pub async fn reopen(root: &TempRoot, spy: &Spy) -> Result<Session, SessionError> {
    drop(root.released());
    open_session(
        root.path().to_owned(),
        session_id(),
        "run-2".into(),
        spy.environment(),
        Box::new(spy.clone()),
        |_| {},
    )
    .await
}

pub async fn devices(
    root: &TempRoot,
    server: &FakeIndiServer,
    session: &Session,
) -> Result<Devices, DeviceError> {
    let config = config(root, server.address());
    let devices = connect_devices(&config, DEADLINES, session).await?;
    homed(&devices.client).await;
    Ok(devices)
}

/// Waits until the wheel has said where it is, which is an Ok slot.
pub async fn homed(client: &Client) {
    until(client, |s| {
        matches!(
            s.number(FILTER_WHEEL, "FILTER_SLOT", "FILTER_SLOT_VALUE"),
            Reading::Settled(slot) if slot.state() == IdleOrOk::Ok
        )
    })
    .await;
}

/// Waits until the client has what `done` looks for.
pub async fn until(client: &Client, done: impl Fn(&postvorta_indi::Snapshot) -> bool) {
    let deadline = Instant::now() + LONG;
    while !done(&client.snapshot()) {
        assert!(Instant::now() < deadline, "{:#?}", client.snapshot());
        sleep(Duration::from_millis(5)).await;
    }
}

pub struct Rig {
    pub server: FakeIndiServer,
    pub spy: Spy,
    pub client: Client,
    pub path: Path4,
    pub root: TempRoot,
}

/// A new session with its devices, ready to capture.
pub async fn rig() -> Rig {
    let (server, spy, root) = (fake(), Spy::default(), TempRoot::new());
    let session = create(&root, &spy).await;
    let devices = devices(&root, &server, &session).await.unwrap();
    Rig {
        client: devices.client.clone(),
        path: capture(session, devices),
        server,
        spy,
        root,
    }
}

/// The names of the properties of `device` that commands were sent to.
pub fn commanded(server: &FakeIndiServer, device: &str) -> Vec<String> {
    server
        .received()
        .into_iter()
        .filter(|r| r.element.name.starts_with("new"))
        .filter(|r| r.element.attribute("device") == Some(device))
        .filter_map(|r| r.element.attribute("name").map(str::to_owned))
        .collect()
}

pub fn exposures(server: &FakeIndiServer) -> usize {
    let sent = commanded(server, CAMERA);
    sent.iter().filter(|name| *name == "CCD_EXPOSURE").count()
}

/// Every command the server has had, for showing that none followed.
pub fn commands(server: &FakeIndiServer) -> usize {
    commanded(server, CAMERA).len() + commanded(server, FILTER_WHEEL).len()
}

/// `image`, a light, said to be a dark.
pub fn dark_of(mut image: Vec<u8>) -> Vec<u8> {
    let at = image
        .windows(11)
        .position(|window| window == b"Light Frame")
        .unwrap();
    image[at..at + 11].copy_from_slice(b"Dark Frame ");
    image
}
