//! The message log writer (docs/plans/2026-12-14-message-logging.md, section 4.4).
//!
//! One std thread ("log-writer") owns the log files. It reads the log queue of the net thread
//! (`LogRx`) and a control channel. Each command carries a boundary: the admission number that
//! the UI read when it sent the command. The writer handles all entries up to the boundary and
//! then applies the command, so a command takes effect at an exact place in the message stream.
//! A message goes only to the logs that serve its generation and whose filter matches.
//!
//! The UI never waits for the writer. It sends with `try_send`, and it reads a status snapshot
//! after a wake-up. A record is written at once with one `write_all` (no buffer in the app).

use std::collections::{HashMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{self, Read as _, Seek as _, SeekFrom, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use jiff::tz::TimeZone;
use navigator_core::logfmt::{LogFields, encode_record};
use navigator_core::net::{LogEntry, LogFeed, LogRx};
use navigator_core::private_fs;
use navigator_core::topic::Filter;
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use crate::messages::log_ts;

/// The most logs that are open in the whole app.
pub const MAX_OPEN: usize = 5;
/// Commands that wait for their boundary. The writer reads no more commands while it has this
/// many (the channel then fills and the UI gets "busy").
const PENDING_MAX: usize = 64;
/// The control channel. The UI sends at most a few commands for each log.
const CONTROL_CAPACITY: usize = 64;
/// The UI reads the counts at most once in this time.
const COUNTS_EVERY: Duration = Duration::from_secs(1);
/// The text of a log when the writer died.
pub const STOPPED_TEXT: &str = "The log writer stopped.";

/// The request to open one log.
#[derive(Clone, Debug)]
pub struct OpenReq {
    /// The id of the log rule.
    pub id: Uuid,
    /// The generation of the connect that the log serves.
    pub generation: u64,
    pub path: PathBuf,
    /// A valid topic filter without `$share/`.
    pub filter: String,
    pub fields: LogFields,
    /// The UI numbers each open. The snapshot of this open has the same number, so the UI knows
    /// the answer from an older state of the same log.
    pub ticket: u64,
}

/// A command and its boundary.
type Item = (u64, Cmd);

enum Cmd {
    /// Opens the log. A log that is open already serves the new generation.
    Open(Box<OpenReq>),
    Stop(Uuid),
    /// Syncs and closes every file, then answers.
    Quit(oneshot::Sender<()>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LogState {
    Writing,
    Stopped,
    /// The log stopped with this text for the user.
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogStat {
    pub ticket: u64,
    pub state: LogState,
    pub records: u64,
    pub bytes: u64,
}

/// What the UI reads after a wake-up.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub logs: HashMap<Uuid, LogStat>,
    /// Messages that the net thread could not queue for the writer (the queue was full).
    pub drops: u64,
    /// The log queue is at 80 % or more (until it is below 50 %).
    pub nearly_full: bool,
    /// The writer thread is gone. Every log is off.
    pub dead: bool,
}

/// A place that a log writes to. A test replaces the file with a sink that fails.
pub trait Sink: Write + Send {
    fn sync(&mut self) -> io::Result<()>;
}

impl Sink for File {
    fn sync(&mut self) -> io::Result<()> {
        self.sync_data()
    }
}

/// Wraps the opened file (for tests).
pub type Wrap = Arc<dyn Fn(File) -> Box<dyn Sink> + Send + Sync>;

pub struct Config {
    pub tz: TimeZone,
    /// Folders of the app (settings, diagnostic logs). A log cannot use a file in them.
    pub protected: Vec<PathBuf>,
    pub wrap: Option<Wrap>,
}

/// The UI side. Methods never block.
pub struct LogWriter {
    tx: mpsc::Sender<Item>,
    feed: LogFeed,
    shared: Arc<Mutex<Snapshot>>,
}

fn lock(m: &Mutex<Snapshot>) -> MutexGuard<'_, Snapshot> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl LogWriter {
    /// Starts the thread. The receiver gets a wake-up when the snapshot changes (capacity 1: a
    /// wake-up that is already waiting covers the next change).
    pub fn start(feed: LogFeed, rx: LogRx, cfg: Config) -> (Self, mpsc::Receiver<()>) {
        let (tx, ctl) = mpsc::channel(CONTROL_CAPACITY);
        let (wake, wake_rx) = mpsc::channel(1);
        feed.set_waker(wake.clone());
        let shared = Arc::new(Mutex::new(Snapshot::default()));
        let thread_shared = shared.clone();
        let spawned = std::thread::Builder::new()
            .name("log-writer".into())
            .spawn(move || run(cfg, rx, ctl, &thread_shared, &wake));
        if let Err(e) = spawned {
            tracing::error!(error = %e, "Cannot start the log writer");
            lock(&shared).dead = true;
        }
        (Self { tx, feed, shared }, wake_rx)
    }

    /// Drops and the 80 % flag, read from the queue itself, so they are right even when the
    /// writer is stalled. The net thread wakes the UI (the receiver of [`LogWriter::start`]) on
    /// the first crossing and on the first drop after each read here.
    pub fn queue_state(&self) -> (u64, bool) {
        (self.feed.drops(), self.feed.nearly_full())
    }

    /// The net thread queues messages for the writer only while this is on.
    pub fn set_feed(&self, on: bool) {
        self.feed.set_on(on);
    }

    /// Opens a log at the place in the stream where the UI is now, and turns the feed on.
    /// `Err` is the text for the user.
    pub fn open(&self, req: OpenReq) -> Result<(), &'static str> {
        self.feed.set_on(true);
        self.send(Cmd::Open(Box::new(req)))
    }

    /// Stops a log after the entries that the net thread accepted so far.
    pub fn stop(&self, id: Uuid) -> Result<(), &'static str> {
        self.send(Cmd::Stop(id))
    }

    /// The seal for the end of the app: the feed goes off, the writer writes what the net thread
    /// accepted, syncs and closes the files, and answers on the receiver. `None`: the writer is
    /// gone or busy, and there is nothing to wait for.
    pub fn seal(&self) -> Option<oneshot::Receiver<()>> {
        self.feed.set_on(false);
        let (done, rx) = oneshot::channel();
        self.send(Cmd::Quit(done)).ok().map(|()| rx)
    }

    fn send(&self, cmd: Cmd) -> Result<(), &'static str> {
        // The boundary is read and the command queued under the feed lock: the writer can see no
        // entry above the boundary before the command is in the channel.
        self.feed.at_boundary(|boundary| {
            self.tx.try_send((boundary, cmd)).map_err(|e| match e {
                mpsc::error::TrySendError::Full(_) => "The log writer is busy.",
                mpsc::error::TrySendError::Closed(_) => STOPPED_TEXT,
            })
        })
    }

    pub fn snapshot(&self) -> Snapshot {
        lock(&self.shared).clone()
    }
}

struct OpenLog {
    id: Uuid,
    generation: u64,
    filter: Filter,
    fields: LogFields,
    ticket: u64,
    sink: Box<dyn Sink>,
    /// The canonical path: two logs cannot write to one file.
    canon: PathBuf,
    /// The file does not end with a line break: the first record starts with one.
    separate: bool,
    records: u64,
    bytes: u64,
}

struct Core {
    cfg: Config,
    open: Vec<OpenLog>,
    stats: HashMap<Uuid, LogStat>,
    shared: Arc<Mutex<Snapshot>>,
    wake: mpsc::Sender<()>,
    pending: VecDeque<Item>,
    /// The number of the last entry that was handled.
    last: u64,
    buf: Vec<u8>,
    drops: u64,
    nearly_full: bool,
    last_publish: Instant,
    counts_dirty: bool,
    done: bool,
}

fn run(
    cfg: Config,
    mut rx: LogRx,
    mut ctl: mpsc::Receiver<Item>,
    shared: &Arc<Mutex<Snapshot>>,
    wake: &mpsc::Sender<()>,
) {
    let mut core = Core {
        cfg,
        open: Vec::new(),
        stats: HashMap::new(),
        shared: shared.clone(),
        wake: wake.clone(),
        pending: VecDeque::new(),
        last: 0,
        buf: Vec::new(),
        drops: 0,
        nearly_full: false,
        last_publish: Instant::now(),
        counts_dirty: false,
        done: false,
    };
    let ran = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .map(|rt| {
            catch_unwind(AssertUnwindSafe(|| {
                rt.block_on(core.run(&mut rx, &mut ctl))
            }))
        });
    match ran {
        Ok(Ok(())) => {
            core.close_all();
            core.publish();
        }
        // A panic or no runtime: every log is off, and the app goes on.
        Ok(Err(_)) | Err(_) => {
            core.open.clear();
            let mut s = lock(shared);
            for stat in s.logs.values_mut().chain(core.stats.values_mut()) {
                if stat.state == LogState::Writing {
                    stat.state = LogState::Failed(STOPPED_TEXT.into());
                }
            }
            s.dead = true;
            drop(s);
            let _ = wake.try_send(());
        }
    }
}

impl Core {
    async fn run(&mut self, rx: &mut LogRx, ctl: &mut mpsc::Receiver<Item>) {
        while !self.done {
            let due = self
                .counts_dirty
                .then(|| tokio::time::Instant::from_std(self.last_publish + COUNTS_EVERY));
            tokio::select! {
                biased;
                cmd = ctl.recv(), if self.pending.len() < PENDING_MAX => match cmd {
                    Some(item) => {
                        self.pending.push_back(item);
                        self.apply_ready();
                    }
                    None => break,
                },
                entry = rx.recv_async() => match entry {
                    Some(entry) => {
                        // A command whose boundary is below this entry is in the channel already.
                        while self.pending.len() < PENDING_MAX {
                            let Ok(item) = ctl.try_recv() else { break };
                            self.pending.push_back(item);
                        }
                        self.apply_ready();
                        if self.done {
                            break;
                        }
                        self.entry(&entry);
                        self.watch_queue(rx);
                        self.apply_ready();
                    }
                    None => break,
                },
                () = async {
                    match due {
                        Some(at) => tokio::time::sleep_until(at).await,
                        None => std::future::pending().await,
                    }
                } => self.publish(),
            }
        }
    }

    /// Applies every command whose boundary the writer has reached, in order.
    fn apply_ready(&mut self) {
        while self.pending.front().is_some_and(|(b, _)| *b <= self.last) {
            let Some((_, cmd)) = self.pending.pop_front() else {
                break;
            };
            match cmd {
                Cmd::Open(req) => self.open_log(*req),
                Cmd::Stop(id) => self.stop_log(id),
                Cmd::Quit(done) => {
                    self.close_all();
                    self.publish();
                    let _ = done.send(());
                    self.done = true;
                    return;
                }
            }
        }
    }

    /// The drops and the 80 % flag show at once. The writer sees them on its next entry: with a
    /// full queue it always has entries.
    fn watch_queue(&mut self, rx: &LogRx) {
        let (drops, full) = (rx.drops(), rx.nearly_full());
        if (drops, full) != (self.drops, self.nearly_full) {
            (self.drops, self.nearly_full) = (drops, full);
            self.publish();
        }
    }

    fn entry(&mut self, entry: &LogEntry) {
        self.last = entry.number;
        let msg = &entry.msg;
        let mut ts: Option<String> = None;
        let mut failed: Vec<(usize, io::Error)> = Vec::new();
        for (i, log) in self.open.iter_mut().enumerate() {
            if log.generation != msg.generation || !log.filter.matches(&msg.topic) {
                continue;
            }
            self.buf.clear();
            if log.separate {
                self.buf.push(b'\n');
            }
            let ts = ts.get_or_insert_with(|| log_ts(msg.received_at, &self.cfg.tz));
            encode_record(&mut self.buf, &log.fields, ts, msg);
            match log.sink.write_all(&self.buf) {
                Ok(()) => {
                    log.separate = false;
                    log.records += 1;
                    log.bytes += self.buf.len() as u64;
                    self.counts_dirty = true;
                }
                Err(e) => failed.push((i, e)),
            }
        }
        if self.buf.capacity() > 1 << 20 {
            self.buf = Vec::new();
        }
        // Highest index first: a removal does not move the lower ones.
        for (i, e) in failed.into_iter().rev() {
            let log = self.open.remove(i);
            self.finish(log, LogState::Failed(io_text(&e)));
        }
        if self.counts_dirty && self.last_publish.elapsed() >= COUNTS_EVERY {
            self.publish();
        }
    }

    fn open_log(&mut self, req: OpenReq) {
        if let Some(log) = self.open.iter_mut().find(|l| l.id == req.id) {
            log.generation = req.generation;
            log.ticket = req.ticket;
            self.publish();
            return;
        }
        let state = if self.open.len() >= MAX_OPEN {
            Err("Five logs are open.".to_string())
        } else {
            match (
                Filter::new(&req.filter),
                open_file(&self.cfg, &req, &self.open),
            ) {
                (None, _) => Err("The topic filter is not valid.".to_string()),
                (_, Err(text)) => Err(text),
                (Some(filter), Ok(o)) => {
                    self.open.push(OpenLog {
                        id: req.id,
                        generation: req.generation,
                        filter,
                        fields: req.fields,
                        ticket: req.ticket,
                        sink: o.sink,
                        canon: o.canon,
                        separate: o.separate,
                        records: 0,
                        bytes: 0,
                    });
                    Ok(())
                }
            }
        };
        let stat = match state {
            Ok(()) => LogStat {
                ticket: req.ticket,
                state: LogState::Writing,
                records: 0,
                bytes: 0,
            },
            Err(text) => LogStat {
                ticket: req.ticket,
                state: LogState::Failed(text),
                records: 0,
                bytes: 0,
            },
        };
        self.stats.insert(req.id, stat);
        self.publish();
    }

    fn stop_log(&mut self, id: Uuid) {
        // A log that failed is not open: it keeps its failure until a new Open of it.
        if let Some(i) = self.open.iter().position(|l| l.id == id) {
            let log = self.open.remove(i);
            self.finish(log, LogState::Stopped);
        }
    }

    /// Syncs and closes a log. A failed sync turns a stop into a failure.
    fn finish(&mut self, mut log: OpenLog, state: LogState) {
        let state = match (log.sink.sync(), state) {
            (Err(e), LogState::Stopped) => LogState::Failed(format!(
                "{} The last records can be incomplete.",
                io_text(&e)
            )),
            (_, state) => state,
        };
        self.stats.insert(
            log.id,
            LogStat {
                ticket: log.ticket,
                state,
                records: log.records,
                bytes: log.bytes,
            },
        );
        self.publish();
    }

    fn close_all(&mut self) {
        for log in std::mem::take(&mut self.open) {
            self.finish(log, LogState::Stopped);
        }
    }

    fn publish(&mut self) {
        for log in &self.open {
            self.stats.insert(
                log.id,
                LogStat {
                    ticket: log.ticket,
                    state: LogState::Writing,
                    records: log.records,
                    bytes: log.bytes,
                },
            );
        }
        {
            let mut s = lock(&self.shared);
            s.logs.clone_from(&self.stats);
            (s.drops, s.nearly_full) = (self.drops, self.nearly_full);
        }
        self.last_publish = Instant::now();
        self.counts_dirty = false;
        let _ = self.wake.try_send(());
    }
}

struct Opened {
    sink: Box<dyn Sink>,
    canon: PathBuf,
    separate: bool,
}

/// The text for the user of an I/O error. It has no path and no payload.
fn io_text(e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => "The disk is full.".into(),
        io::ErrorKind::PermissionDenied => "The app has no permission for this file.".into(),
        io::ErrorKind::AlreadyExists => "The file exists now.".into(),
        io::ErrorKind::NotFound => "The folder does not exist.".into(),
        _ => format!("The file cannot be written ({e})."),
    }
}

/// `path` with the links of its existing part resolved.
fn resolve(path: &Path) -> PathBuf {
    let mut tail = Vec::new();
    let mut p = path.to_path_buf();
    loop {
        if let Ok(mut c) = p.canonicalize() {
            c.extend(tail.iter().rev());
            return c;
        }
        match (p.parent(), p.file_name()) {
            (Some(parent), Some(name)) => {
                tail.push(name.to_owned());
                p = parent.to_path_buf();
            }
            _ => return path.to_path_buf(),
        }
    }
}

fn open_file(cfg: &Config, req: &OpenReq, open: &[OpenLog]) -> Result<Opened, String> {
    let path = &req.path;
    if !path.is_absolute() {
        return Err("The file path must be absolute.".into());
    }
    let resolved = resolve(path);
    if cfg
        .protected
        .iter()
        .any(|d| resolved.starts_with(resolve(d)))
    {
        return Err("The app uses this file.".into());
    }
    if let Some(dir) = path.parent() {
        private_fs::create_dir(dir).map_err(|e| io_text(&e))?;
    }
    // The dialog asked the user once. A file that exists now is appended to.
    let mut options = OpenOptions::new();
    options.read(true).append(true).create(true);
    private_fs::private_file(&mut options);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        // A FIFO must not block the open.
        options.custom_flags(libc::O_NONBLOCK);
    }
    let mut file = options.open(path).map_err(|e| {
        if path.is_dir() {
            "This path is a folder.".to_string()
        } else {
            io_text(&e)
        }
    })?;
    let meta = file.metadata().map_err(|e| io_text(&e))?;
    if !meta.is_file() {
        return Err("This is not a regular file.".into());
    }
    if is_protected_link(cfg, &meta) {
        return Err("The app uses this file.".into());
    }
    let canon = resolve(path);
    if open.iter().any(|l| l.canon == canon) {
        return Err("Another log writes to this file.".into());
    }
    let mut separate = false;
    if meta.len() > 0 {
        let mut last = [0u8];
        file.seek(SeekFrom::End(-1))
            .and_then(|_| file.read_exact(&mut last))
            .map_err(|e| io_text(&e))?;
        separate = last[0] != b'\n';
    }
    let sink: Box<dyn Sink> = match &cfg.wrap {
        Some(wrap) => wrap(file),
        None => Box::new(file),
    };
    Ok(Opened {
        sink,
        canon,
        separate,
    })
}

/// A hard link elsewhere to a file in a protected folder (Unix: same device and inode).
fn is_protected_link(cfg: &Config, meta: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        cfg.protected
            .iter()
            .filter_map(|d| std::fs::read_dir(d).ok())
            .flatten()
            .flatten()
            .filter_map(|e| std::fs::metadata(e.path()).ok())
            .any(|m| m.is_file() && (m.dev(), m.ino()) == (meta.dev(), meta.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = (cfg, meta);
        false
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    fn cfg() -> Config {
        Config {
            tz: TimeZone::UTC,
            protected: Vec::new(),
            wrap: None,
        }
    }

    /// A writer with a feed that no net thread fills: it can open, stop and seal.
    fn bare(cfg: Config) -> LogWriter {
        let (feed, rx) = LogFeed::new();
        LogWriter::start(feed, rx, cfg).0
    }

    /// A sink that fails in a chosen way. The default writes to the file and never fails.
    pub(super) struct Fault {
        pub(super) file: File,
        /// Wait before each write: the writer falls behind a burst.
        pub(super) delay: Duration,
        /// `StorageFull` after this many bytes.
        pub(super) fail_after: Option<usize>,
        pub(super) panic: bool,
        /// The sync waits until this is true.
        pub(super) gate: Option<Arc<AtomicBool>>,
    }

    impl Fault {
        pub(super) fn new(file: File) -> Self {
            Self {
                file,
                delay: Duration::ZERO,
                fail_after: None,
                panic: false,
                gate: None,
            }
        }
    }

    impl Write for Fault {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            assert!(!self.panic, "test panic in the log writer");
            std::thread::sleep(self.delay);
            let n = match &mut self.fail_after {
                Some(0) => return Err(io::ErrorKind::StorageFull.into()),
                Some(left) => {
                    let n = b.len().min(*left);
                    *left -= n;
                    n
                }
                None => b.len(),
            };
            self.file.write(&b[..n])
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Sink for Fault {
        fn sync(&mut self) -> io::Result<()> {
            if let Some(gate) = &self.gate {
                while !gate.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
            self.file.sync_data()
        }
    }

    pub(super) fn until(what: &str, mut f: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !f() {
            assert!(Instant::now() < end, "no {what} after 10 s");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn req(id: u128, path: &Path) -> OpenReq {
        OpenReq {
            id: Uuid::from_u128(id),
            generation: 1,
            path: path.to_path_buf(),
            filter: "a/#".into(),
            fields: LogFields::default(),
            ticket: 0,
        }
    }

    /// Opens a log and returns its state when the writer answered.
    fn open(w: &LogWriter, r: OpenReq) -> LogState {
        let id = r.id;
        w.open(r).expect("sent");
        until("an answer", || w.snapshot().logs.contains_key(&id));
        w.snapshot().logs[&id].state.clone()
    }

    fn failed(text: &str) -> LogState {
        LogState::Failed(text.into())
    }

    #[test]
    fn a_new_file_is_private_and_an_existing_file_is_appended_to() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("deep/er/a.jsonl");
        let w = bare(cfg());
        assert_eq!(open(&w, req(1, &path)), LogState::Writing);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).expect("meta").permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // A file that exists is appended to (the dialog asked the user before).
        w.stop(Uuid::from_u128(1)).expect("sent");
        until("a stop", || {
            w.snapshot()
                .logs
                .get(&Uuid::from_u128(1))
                .is_some_and(|l| l.state == LogState::Stopped)
        });
        assert_eq!(open(&w, req(2, &path)), LogState::Writing);
    }

    #[test]
    fn refused_paths_leave_the_other_logs_alone() {
        let dir = tempfile::tempdir().expect("dir");
        let own = dir.path().join("own");
        std::fs::create_dir(&own).expect("dir");
        std::fs::write(own.join("settings.json"), "{}").expect("file");
        let w = bare(Config {
            protected: vec![own.clone()],
            ..cfg()
        });
        let good = dir.path().join("good.jsonl");
        assert_eq!(open(&w, req(1, &good)), LogState::Writing);
        let folder = dir.path().join("folder");
        std::fs::create_dir(&folder).expect("dir");
        assert_eq!(open(&w, req(2, &folder)), failed("This path is a folder."));
        assert_eq!(
            open(&w, req(3, Path::new("rel.jsonl"))),
            failed("The file path must be absolute.")
        );
        // A file of the app, also one that does not exist yet.
        for name in ["settings.json", "mqtt-navigator.log"] {
            assert_eq!(
                open(&w, req(4, &own.join(name))),
                failed("The app uses this file.")
            );
        }
        // A hard link to a file of the app, outside the folder.
        #[cfg(unix)]
        {
            let link = dir.path().join("link.json");
            std::fs::hard_link(own.join("settings.json"), &link).expect("link");
            assert_eq!(open(&w, req(5, &link)), failed("The app uses this file."));
        }
        // Two logs, one file.
        assert_eq!(
            open(&w, req(6, &good)),
            failed("Another log writes to this file.")
        );
        // The good log was never touched.
        assert_eq!(
            w.snapshot().logs[&Uuid::from_u128(1)].state,
            LogState::Writing
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_cannot_block_the_writer() {
        let dir = tempfile::tempdir().expect("dir");
        let fifo = dir.path().join("pipe");
        let made = std::process::Command::new("mkfifo").arg(&fifo).status();
        assert!(made.is_ok_and(|s| s.success()), "mkfifo");
        let w = bare(cfg());
        assert_eq!(
            open(&w, req(1, &fifo)),
            failed("This is not a regular file.")
        );
        let good = dir.path().join("good.jsonl");
        assert_eq!(open(&w, req(2, &good)), LogState::Writing);
    }

    #[test]
    fn five_logs_open_and_a_sixth_fails_until_a_stop() {
        let dir = tempfile::tempdir().expect("dir");
        let w = bare(cfg());
        for n in 1..=5u128 {
            let path = dir.path().join(format!("{n}.jsonl"));
            assert_eq!(open(&w, req(n, &path)), LogState::Writing);
        }
        let sixth = dir.path().join("6.jsonl");
        assert_eq!(open(&w, req(6, &sixth)), failed("Five logs are open."));
        // The refused log made no file. Stop one log: the same request opens.
        assert!(!sixth.exists());
        w.stop(Uuid::from_u128(1)).expect("sent");
        until("a free slot", || {
            w.snapshot()
                .logs
                .get(&Uuid::from_u128(1))
                .is_some_and(|l| l.state == LogState::Stopped)
        });
        // A new request (a new rule id) for the same file.
        assert_eq!(open(&w, req(7, &sixth)), LogState::Writing);
    }

    #[test]
    fn quit_closes_every_file_and_the_writer_ends() {
        let dir = tempfile::tempdir().expect("dir");
        let w = bare(cfg());
        let path = dir.path().join("a.jsonl");
        assert_eq!(open(&w, req(1, &path)), LogState::Writing);
        let done = w.seal().expect("sent");
        done.blocking_recv().expect("the writer answers");
        assert_eq!(
            w.snapshot().logs[&Uuid::from_u128(1)].state,
            LogState::Stopped
        );
        // The thread has ended: a later command says so.
        until("the end of the writer", || w.stop(Uuid::nil()).is_err());
        assert!(w.seal().is_none());
    }

    #[test]
    fn a_stuck_writer_makes_the_seal_wait_and_never_blocks_the_caller() {
        let dir = tempfile::tempdir().expect("dir");
        let gate = Arc::new(AtomicBool::new(false));
        let g = gate.clone();
        let w = bare(Config {
            wrap: Some(Arc::new(move |f| {
                Box::new(Fault {
                    gate: Some(g.clone()),
                    ..Fault::new(f)
                })
            })),
            ..cfg()
        });
        let path = dir.path().join("a.jsonl");
        assert_eq!(open(&w, req(1, &path)), LogState::Writing);
        let mut done = w.seal().expect("sent");
        // The caller does not wait: the receiver is not ready while the sync is stuck.
        std::thread::sleep(Duration::from_millis(100));
        assert!(done.try_recv().is_err());
        gate.store(true, Ordering::Release);
        done.blocking_recv()
            .expect("the writer answers after the gate");
    }
}

/// The writer with the real net thread and the Mosquitto of `tests/broker` (port 18830).
#[cfg(all(test, feature = "broker-tests"))]
mod broker_tests {
    use bytes::Bytes;
    use navigator_core::Qos;
    use navigator_core::model::MsgProps;
    use navigator_core::net::{
        Command, ConnState, ConnectConfig, Event, Net, NetLimits, Outgoing, Protocol,
        PublishResult, Transport,
    };
    use navigator_core::profile::Profile;

    use super::tests::{Fault, until};
    use super::*;

    fn rid() -> String {
        Uuid::new_v4().simple().to_string()[..8].to_owned()
    }

    fn config(subs: &[&str]) -> ConnectConfig {
        ConnectConfig::from(Profile {
            host: "127.0.0.1".into(),
            port: 18830,
            transport: Transport::Tcp,
            protocol: Protocol::V5,
            client_id: format!("lw-{}", Uuid::new_v4()),
            subscriptions: subs
                .iter()
                .map(|s| ((*s).into(), Qos::AtLeastOnce))
                .collect(),
            ..Profile::default()
        })
    }

    /// A net thread with the writer on its log queue, and a second client that publishes.
    struct Rig {
        net: Net,
        publisher: Net,
        writer: LogWriter,
        wake: mpsc::Receiver<()>,
        feed: LogFeed,
        dir: tempfile::TempDir,
        topic: String,
        next_op: u64,
    }

    fn rig(cfg: Config) -> Rig {
        rig_with(cfg, NetLimits::default())
    }

    fn rig_with(cfg: Config, limits: NetLimits) -> Rig {
        let mut net = Net::start(limits);
        let rx = net.log_rx.take().expect("log queue");
        let feed = net.log_feed();
        let (writer, wake) = LogWriter::start(feed.clone(), rx, cfg);
        let publisher = Net::start(NetLimits::default());
        let g = publisher.connect(config(&[])).expect("connect");
        until("the publisher", || {
            let s = publisher.status.borrow();
            s.generation == g && s.state == ConnState::Connected
        });
        Rig {
            net,
            publisher,
            writer,
            wake,
            feed,
            dir: tempfile::tempdir().expect("dir"),
            topic: format!("lw/{}", rid()),
            next_op: 1,
        }
    }

    impl Rig {
        fn path(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
        }

        fn req(&self, id: u128, name: &str, generation: u64) -> OpenReq {
            OpenReq {
                id: Uuid::from_u128(id),
                generation,
                path: self.path(name),
                filter: format!("{}/#", self.topic),
                fields: LogFields::default(),
                ticket: 0,
            }
        }

        /// Connects with a generation that the caller took (the logs are open already) and waits
        /// for the SUBACK.
        fn connect_as(&mut self, generation: u64) {
            let filter = format!("{}/#", self.topic);
            self.net
                .connect_as(config(&[&filter]), generation)
                .expect("connect");
            until("the SUBACK", || {
                while let Ok(ev) = self.net.events.try_recv() {
                    if matches!(ev, Event::Subscribed { generation: g, .. } if g == generation) {
                        return true;
                    }
                }
                false
            });
        }

        fn connect(&mut self, reqs: Vec<OpenReq>) -> u64 {
            let generation = self.net.new_generation();
            for mut r in reqs {
                r.generation = generation;
                self.writer.open(r).expect("open");
            }
            self.connect_as(generation);
            generation
        }

        fn publish(&mut self, sub: &str, payload: &[u8], retain: bool) {
            self.send(sub, payload, Qos::AtLeastOnce, retain);
            let op = self.next_op - 1;
            until("the PUBACK", || {
                while let Ok(ev) = self.publisher.events.try_recv() {
                    if matches!(
                        ev,
                        Event::Published { op_id, result: PublishResult::Acknowledged, .. }
                            if op_id == op
                    ) {
                        return true;
                    }
                }
                false
            });
        }

        fn send(&mut self, sub: &str, payload: &[u8], qos: Qos, retain: bool) {
            let op_id = self.next_op;
            self.next_op += 1;
            let out = Outgoing {
                op_id,
                topic: format!("{}/{sub}", self.topic),
                payload: Bytes::copy_from_slice(payload),
                qos,
                retain,
                props: MsgProps::default(),
            };
            loop {
                if self
                    .publisher
                    .send(Command::Publish(Box::new(out.clone())))
                    .is_ok()
                {
                    return;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }

        fn admitted(&self, n: u64) {
            until("the messages in the log queue", || {
                self.feed.at_boundary(|last| last) >= n
            });
        }

        fn lines(&self, name: &str) -> Vec<serde_json::Value> {
            let text = std::fs::read_to_string(self.path(name)).unwrap_or_default();
            text.lines()
                .map(|l| serde_json::from_str(l).expect("a JSON line"))
                .collect()
        }

        fn state(&self, id: u128) -> LogState {
            let snap = self.writer.snapshot();
            snap.logs
                .get(&Uuid::from_u128(id))
                .map_or(LogState::Failed("no such log".into()), |s| s.state.clone())
        }
    }

    #[test]
    fn records_are_json_lines_with_ts_topic_and_payload() {
        let mut r = rig(Config {
            tz: TimeZone::fixed(jiff::tz::Offset::constant(-5)),
            protected: Vec::new(),
            wrap: None,
        });
        let req = r.req(1, "a.jsonl", 0);
        r.connect(vec![req]);
        r.publish("json", br#"{ "t": 21.5, "u": "C" }"#, false);
        r.publish("text", b"hello", false);
        r.publish("bin", &[0xff, 0xfe, 0x00], false);
        r.admitted(3);
        let done = r.writer.seal().expect("sent");
        done.blocking_recv().expect("sealed");
        let lines = r.lines("a.jsonl");
        assert_eq!(lines.len(), 3);
        let t = &r.topic;
        assert_eq!(lines[0]["topic"], format!("{t}/json"));
        assert_eq!(
            lines[0]["payload"],
            serde_json::json!({"t": 21.5, "u": "C"})
        );
        assert_eq!(lines[1]["payload"], "hello");
        assert_eq!(lines[2]["payload_encoding"], "base64");
        assert_eq!(lines[2]["payload"], "//4A");
        // The local time with the offset of the zone: 3 fraction digits, -05:00.
        let ts = lines[0]["ts"].as_str().expect("ts");
        assert!(
            ts.ends_with("-05:00") && ts.len() == 29 && &ts[19..20] == ".",
            "{ts}"
        );
        let text = std::fs::read_to_string(r.path("a.jsonl")).expect("file");
        assert!(text.ends_with("}\n") && !text.contains("\n\n"));
    }

    #[test]
    fn the_first_message_of_a_session_is_in_the_file_also_a_retained_one() {
        let mut r = rig(Config {
            tz: TimeZone::UTC,
            protected: Vec::new(),
            wrap: None,
        });
        // A retained message exists before the connect.
        r.publish("retained", b"old", true);
        let req = r.req(1, "a.jsonl", 0);
        r.connect(vec![req]);
        r.admitted(1);
        r.writer.stop(Uuid::from_u128(1)).expect("sent");
        until("the stop", || r.state(1) == LogState::Stopped);
        let lines = r.lines("a.jsonl");
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["payload"], "old");
        // Clean the retained message.
        r.publish("retained", b"", true);
    }

    #[test]
    fn an_empty_file_gets_no_separator_and_an_open_line_gets_one() {
        let mut r = rig(Config {
            tz: TimeZone::UTC,
            protected: Vec::new(),
            wrap: None,
        });
        // Start and stop a log before any message, start it again, then write.
        let req = r.req(1, "empty.jsonl", 0);
        r.writer.open(req).expect("open");
        until("the open", || r.state(1) == LogState::Writing);
        r.writer.stop(Uuid::from_u128(1)).expect("stop");
        until("the stop", || r.state(1) == LogState::Stopped);
        assert_eq!(
            std::fs::metadata(r.path("empty.jsonl"))
                .expect("meta")
                .len(),
            0
        );
        // A file that does not end with a line break.
        std::fs::write(r.path("open.jsonl"), "damaged").expect("file");
        let (a, b) = (r.req(2, "empty.jsonl", 0), r.req(3, "open.jsonl", 0));
        r.connect(vec![a, b]);
        r.publish("x", b"1", false);
        r.admitted(1);
        r.writer
            .seal()
            .expect("sent")
            .blocking_recv()
            .expect("sealed");
        let empty = std::fs::read_to_string(r.path("empty.jsonl")).expect("file");
        assert!(empty.starts_with('{'));
        let open = std::fs::read_to_string(r.path("open.jsonl")).expect("file");
        assert!(open.starts_with("damaged\n{"), "{open}");
    }

    fn slow() -> Config {
        Config {
            tz: TimeZone::UTC,
            protected: Vec::new(),
            wrap: Some(Arc::new(|f| {
                Box::new(Fault {
                    delay: Duration::from_millis(3),
                    ..Fault::new(f)
                })
            })),
        }
    }

    fn burst(r: &mut Rig, from: u64, to: u64) {
        for i in from..to {
            r.send("b", format!("m{i}").as_bytes(), Qos::AtMostOnce, false);
        }
    }

    /// The UI shows "Log queue nearly full" from the last wake-up. The warning must go away
    /// soon after the writer takes the queue below 50 %, not at the next count update (once a
    /// second). Big messages fill the byte limit with a few entries.
    #[test]
    fn the_nearly_full_warning_clears_at_once_when_the_queue_drains_below_half() {
        let limits = NetLimits {
            queue_bytes: 256 * 1024 * 1024,
            ..NetLimits::default()
        };
        let slow_writer = Config {
            tz: TimeZone::UTC,
            protected: Vec::new(),
            wrap: Some(Arc::new(|f| {
                Box::new(Fault {
                    delay: Duration::from_millis(20),
                    ..Fault::new(f)
                })
            })),
        };
        let mut r = rig_with(slow_writer, limits);
        // No payload in the records: the file stays small, so the test reads it fast.
        let mut a = r.req(1, "a.jsonl", 0);
        a.fields.payload = false;
        r.connect(vec![a]);
        let big = vec![b'x'; 512 * 1024];
        for _ in 0..70 {
            r.send("b", &big, Qos::AtMostOnce, false);
        }
        // What the UI does on each wake-up: read the queue state.
        let mut shown = false;
        let mut read = |r: &mut Rig| {
            if r.wake.try_recv().is_ok() {
                shown = r.writer.queue_state().1;
            }
            shown
        };
        until("the warning", || read(&mut r));
        let mut below = None;
        let mut lines_below = 0;
        until("the warning to clear", || {
            if below.is_none() && !r.writer.queue_state().1 {
                below = Some(Instant::now());
                lines_below = r.lines("a.jsonl").len() as u64;
            }
            !read(&mut r)
        });
        let late = below.expect("the queue went below 50 %").elapsed();
        assert!(
            // Without the clear wake-up the warning stays about 370 ms here (the count update).
            late < Duration::from_millis(250),
            "the warning stayed {late:?}"
        );
        // The wake-up came with fresh totals: all the records that were in the file when the
        // queue went below 50 % are in the snapshot. A count update that came earlier has less.
        let records = r.writer.snapshot().logs[&Uuid::from_u128(1)].records;
        assert!(
            records >= lines_below,
            "{records} records in the snapshot, {lines_below} in the file"
        );
    }

    #[test]
    fn stop_drains_to_its_boundary_and_start_skips_the_earlier_backlog() {
        let mut r = rig(slow());
        let first = r.req(1, "a.jsonl", 0);
        let generation = r.connect(vec![first]);
        burst(&mut r, 0, 100);
        r.admitted(100);
        // The writer is far behind (3 ms for each record). The user stops log 1 and starts log 2
        // now: log 1 gets all 100 accepted records, log 2 only the later ones.
        r.writer.stop(Uuid::from_u128(1)).expect("stop");
        let second = r.req(2, "b.jsonl", generation);
        r.writer.open(second).expect("open");
        burst(&mut r, 100, 120);
        r.admitted(120);
        until("the stop", || r.state(1) == LogState::Stopped);
        until("20 records", || {
            r.writer
                .snapshot()
                .logs
                .get(&Uuid::from_u128(2))
                .is_some_and(|l| l.records == 20)
        });
        let a = r.lines("a.jsonl");
        assert_eq!(a.len(), 100, "everything accepted before the stop");
        assert_eq!(a[99]["payload"], "m99");
        let b = r.lines("b.jsonl");
        assert_eq!(b.first().map(|v| v["payload"].clone()), Some("m100".into()));
        assert_eq!(b.len(), 20);
    }

    #[test]
    fn a_stop_and_a_start_cut_the_stream_once_while_messages_arrive() {
        let mut r = rig(slow());
        let first = r.req(1, "a.jsonl", 0);
        let generation = r.connect(vec![first]);
        burst(&mut r, 0, 50);
        // No wait: the net thread is admitting while the cut is made.
        r.writer.stop(Uuid::from_u128(1)).expect("stop");
        let second = r.req(2, "b.jsonl", generation);
        r.writer.open(second).expect("open");
        burst(&mut r, 50, 100);
        let done = r.writer.seal().expect("sent");
        done.blocking_recv().expect("sealed");
        let n = |v: &serde_json::Value| -> usize {
            v["payload"].as_str().expect("text")[1..]
                .parse()
                .expect("n")
        };
        let (a, b) = (r.lines("a.jsonl"), r.lines("b.jsonl"));
        // Every accepted message is in exactly one log, and the logs meet without a gap.
        if let (Some(last), Some(first)) = (a.last().map(n), b.first().map(n)) {
            assert_eq!(last + 1, first);
        }
        assert_eq!((a.len() + b.len()) as u64, r.feed.at_boundary(|last| last));
    }

    #[test]
    fn a_log_serves_only_the_messages_of_its_own_connect() {
        let mut r = rig(slow());
        let a = r.req(1, "old.jsonl", 0);
        r.connect(vec![a]);
        r.publish("x", b"old-connect", false);
        r.admitted(1);
        // A profile switch: stop the old log, open the new one for a new connect.
        r.writer.stop(Uuid::from_u128(1)).expect("stop");
        let b = r.req(2, "new.jsonl", 0);
        r.connect(vec![b]);
        r.publish("x", b"new-connect", false);
        r.admitted(2);
        r.writer
            .seal()
            .expect("sent")
            .blocking_recv()
            .expect("sealed");
        let old = r.lines("old.jsonl");
        let new = r.lines("new.jsonl");
        assert_eq!(
            old.iter().map(|v| &v["payload"]).collect::<Vec<_>>(),
            ["old-connect"]
        );
        assert_eq!(
            new.iter().map(|v| &v["payload"]).collect::<Vec<_>>(),
            ["new-connect"]
        );
    }

    #[test]
    fn quit_writes_what_the_net_thread_accepted_and_nothing_after() {
        let mut r = rig(slow());
        let a = r.req(1, "a.jsonl", 0);
        r.connect(vec![a]);
        burst(&mut r, 0, 60);
        r.admitted(60);
        let done = r.writer.seal().expect("sent");
        // More messages after the seal: the feed is off, so the net thread queues none.
        burst(&mut r, 60, 70);
        done.blocking_recv().expect("sealed");
        assert_eq!(r.lines("a.jsonl").len(), 60);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(r.lines("a.jsonl").len(), 60);
    }

    #[test]
    fn disk_full_stops_one_log_and_the_other_goes_on() {
        // The first file that opens fails after 100 bytes with StorageFull (after a partial
        // write).
        let first = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let wrap: Wrap = Arc::new(move |f| {
            if first.swap(false, std::sync::atomic::Ordering::AcqRel) {
                Box::new(Fault {
                    fail_after: Some(100),
                    ..Fault::new(f)
                })
            } else {
                Box::new(f)
            }
        });
        let mut r = rig(Config {
            tz: TimeZone::UTC,
            protected: Vec::new(),
            wrap: Some(wrap),
        });
        let (a, b) = (r.req(1, "full.jsonl", 0), r.req(2, "ok.jsonl", 0));
        r.connect(vec![a, b]);
        for i in 0..10 {
            r.publish("x", format!("payload-{i}").as_bytes(), false);
        }
        r.admitted(10);
        until("the second log to have all records", || {
            r.writer
                .snapshot()
                .logs
                .get(&Uuid::from_u128(2))
                .is_some_and(|l| l.records == 10)
        });
        assert_eq!(r.state(1), LogState::Failed("The disk is full.".into()));
        assert_eq!(r.state(2), LogState::Writing);
        assert!(!r.writer.snapshot().dead);
        assert_eq!(r.lines("ok.jsonl").len(), 10);
        // The failed file has whole lines and a cut last line at most.
        let cut = std::fs::read_to_string(r.path("full.jsonl")).expect("file");
        assert!(cut.len() <= 100);
        // A Stop does not overwrite the failure.
        r.writer.stop(Uuid::from_u128(1)).expect("stop");
        r.writer.stop(Uuid::from_u128(2)).expect("stop");
        until("the second log to stop", || r.state(2) == LogState::Stopped);
        assert_eq!(r.state(1), LogState::Failed("The disk is full.".into()));
    }

    #[test]
    fn a_panic_in_the_writer_turns_every_log_off_and_the_app_goes_on() {
        let mut r = rig(Config {
            tz: TimeZone::UTC,
            protected: Vec::new(),
            wrap: Some(Arc::new(|f| {
                Box::new(Fault {
                    panic: true,
                    ..Fault::new(f)
                })
            })),
        });
        let a = r.req(1, "a.jsonl", 0);
        r.connect(vec![a]);
        r.publish("x", b"1", false);
        until("the writer to die", || r.writer.snapshot().dead);
        assert_eq!(r.state(1), LogState::Failed(STOPPED_TEXT.into()));
        // The UI learns it too: commands fail with the same text and the net thread goes on.
        let a = r.req(2, "b.jsonl", 0);
        until("the closed channel", || r.writer.open(a.clone()).is_err());
        assert_eq!(r.writer.open(a), Err(STOPPED_TEXT));
        r.writer.set_feed(false);
        r.publish("x", b"2", false);
        assert_eq!(r.net.status.borrow().state, ConnState::Connected);
    }
}
