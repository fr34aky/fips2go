//! The history of this phone's sessions through exits (fips-exit's
//! `docs/reputation.md`, phase 2): what the list of exits shows of each exit
//! this phone used. By the rules fips-exit-client's daemon keeps its own,
//! in the same form: one session a line, as fips-exit-proto's `history`
//! reads it (its vectors, copied to `history_vectors.json`, hold the line).
//!
//! A session is the tunnel carrying traffic to one exit, from the engine's
//! start or a change of exit to the engine's stop or the next change. One
//! that has carried nothing back for ten minutes ends there, as does one
//! that reached nothing by the end of the day it first sent; the next
//! begins with the same exit. A session in which this phone sent nothing to
//! the exit, through the tunnel or to its resolver, is not written.
//!
//! The file is in the app's own storage (`exit_history_path`), written
//! whole and renamed into place when a session ends and every [`EVERY`]
//! with the session under way as it stands, so that an app that is killed
//! loses that much at most. It holds the newest [`PER_EXIT`] sessions of
//! each of [`EXITS`] exits, and nothing older than a year.
//!
//! Served as paid: once a session is reached, the exit's payment service is
//! asked over the mesh, from this phone's fips address, what this phone's
//! package there is (`GET /v1/terms`, `you.package`); the session is `paid`
//! where it is live. When the tunnel has carried nothing back for a minute,
//! this phone sending as a drop counts it, it is asked again, and where the
//! package is live then and carried over IPv4 (what this phone sends
//! through an exit), one echo request goes through the tunnel to
//! [`PING_TO`]; only where nothing at all comes back from the exit within
//! [`PING_WAIT`] is that time `unserved`, and counted whole, from its
//! start until something comes back (`unserved_seconds`). The session
//! notes the package the exit named (`package`, `until`), and `over` where
//! the exit said later that it was not live any more: each package is
//! judged once it is over, by fips-exit-proto's `history::summary`, and
//! not served as paid where more than a tenth of its time went unserved
//! (docs/reputation.md in fips-exit, phase 1c). No key is needed: the exit
//! says of the address that asks its own package. Where the exit says the
//! package is paused (the exit carries nobody till it goes on, and the
//! package ends later by the pause), the time with nothing back is the
//! pause's: not tried, counted apart (`pauses`, `paused_seconds`), and the
//! package not over for it.

use fips_exit_proto::history as proto;
use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How often the session under way is written.
const EVERY: Duration = Duration::from_secs(600);
const PER_EXIT: usize = 50;
const EXITS: usize = 200;
const DAY: u64 = proto::DAY;
const YEAR: u64 = 365 * DAY;
const HEADER: &str =
    "# fips2go: the sessions this phone had through exits (fips-exit docs/reputation.md)\n";
/// How often the tally is looked at while an exit is selected.
const TICK: Duration = Duration::from_secs(3);

/// Of the times the exit's resolver took to answer, which is said: the
/// lowest tenth, mostly its cache, so mostly the way there and back.
const LATENCY_PART: u64 = 10;
/// The answers' times are counted in milliseconds up to this, and above it
/// as this.
const LATENCY_MAX_MS: usize = 2000;
/// Speed: what came from the exit over about this long, when it was more
/// than [`PEAK_LEAST`].
const PEAK_OVER: Duration = Duration::from_secs(9);
const PEAK_KEPT: Duration = Duration::from_secs(12);
const PEAK_LEAST: u64 = 1_000_000;
/// A drop: packets went to the exit this long and none came back through
/// the tunnel, after some had; and in that time a question to its resolver
/// went unanswered, or this many packets did. One connection that gets no answer, to a host
/// that is down, sends far fewer: that is not the exit's.
const DROP_AFTER: Duration = Duration::from_secs(20);
const DROP_PACKETS: u64 = 20;
/// A drop this long ends the session, the exit unchanged.
const LONG_DROP: Duration = Duration::from_secs(600);
/// The tunnel carried nothing back this long, this phone sending as a drop
/// counts it: the moment to ask the exit's payment service.
const UNSERVED_AFTER: Duration = Duration::from_secs(proto::UNSERVED_AFTER);
/// A session that did not reach its exit ends with the day it first sent
/// to it, once this many seconds have passed since.
const UNREACHED_ENDS: u64 = 600;
/// Between two looks, more than this by the wall clock is a sleep (the
/// monotonic clock stops while the phone is suspended): no drop is counted
/// across it.
const ASLEEP: u64 = 15;

/// The payment service's port, as fips-exit-pay has it.
const PAY_PORT: u16 = 5170;
/// How long the exit has to answer, in all.
const ASK_TIMEOUT: Duration = Duration::from_secs(10);
/// After a question that got no answer, how long until the next: twice as
/// long after each more in a row, up to [`LONGEST`]. An exit with no
/// payment service, as an open one is, is asked seldom then, and not every
/// minute.
const AGAIN: Duration = Duration::from_secs(60);
const LONGEST: Duration = Duration::from_secs(3600);
/// Where the echo request goes, through the tunnel: what fips-exit-client
/// pings by default (`CHECK_TO`).
pub const PING_TO: Ipv4Addr = Ipv4Addr::new(1, 1, 1, 1);
/// How long the ping waits for anything from the exit.
const PING_WAIT: Duration = Duration::from_secs(5);

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The first of something in a session: when, in unix milliseconds.
fn mark(first: &AtomicU64) {
    if first.load(Ordering::Relaxed) == 0 {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(1)
            .max(1);
        let _ = first.compare_exchange(0, now, Ordering::Relaxed, Ordering::Relaxed);
    }
}

/// What the session under way counted: the tunnel and the exit's resolver
/// add to it as they carry, the sampler as it looks.
#[derive(Default)]
pub struct Tally {
    /// Which session this is: counted up first when one ends, so that what
    /// a thread notes of the one before is not added to the next.
    epoch: AtomicU64,
    /// Unix seconds it began.
    start: AtomicU64,
    first_to_ms: AtomicU64,
    first_from_ms: AtomicU64,
    packets_to: AtomicU64,
    /// Packets from the exit, whatever became of them here: it sent them.
    packets_from: AtomicU64,
    queries: AtomicU64,
    answers: AtomicU64,
    /// Questions the exit's resolver did not answer in time, or at all.
    unanswered: AtomicU64,
    bytes_to: AtomicU64,
    bytes_from: AtomicU64,
    peak_bps: AtomicU64,
    drops: AtomicU64,
    active_secs: AtomicU64,
    paid: AtomicU64,
    unserved: AtomicU64,
    /// The package the exit said was live: its name and its date; 1 where
    /// it said later that the package was not live any more.
    package: Mutex<Option<(String, Option<u64>)>>,
    over: AtomicU64,
    /// The time with nothing back the exit last said was unserved (when it
    /// began, as the sampler has it), and the seconds that went unserved:
    /// the sampler counts them, of that time, as it counts `active_secs`.
    unserved_stall: Mutex<Option<Instant>>,
    unserved_secs: AtomicU64,
    /// The same of the time it said the package was paused in (the exit
    /// carries nobody till it goes on), and how many such times: counted
    /// apart, neither served nor unserved.
    paused_stall: Mutex<Option<Instant>>,
    paused_secs: AtomicU64,
    pauses: AtomicU64,
    /// The resolver's answers, counted by millisecond.
    latency: Mutex<Vec<u32>>,
    /// The node has no peer: nothing it sends reaches any exit, and what
    /// goes meanwhile is not counted as sent to this one, so that a phone
    /// without a network does not take its exit for one that does not
    /// answer. The recorder says it at each look.
    offline: AtomicBool,
}

impl Tally {
    /// An inner packet of `bytes` went to the exit.
    pub fn sent(&self, bytes: u64) {
        if self.offline.load(Ordering::Relaxed) {
            return;
        }
        mark(&self.first_to_ms);
        self.packets_to.fetch_add(1, Ordering::Relaxed);
        self.bytes_to.fetch_add(bytes, Ordering::Relaxed);
    }

    /// An inner packet of `bytes` came from the exit, let in or not.
    pub fn heard(&self, bytes: u64) {
        mark(&self.first_from_ms);
        self.packets_from.fetch_add(1, Ordering::Relaxed);
        self.bytes_from.fetch_add(bytes, Ordering::Relaxed);
    }

    /// A question went to the exit's resolver.
    pub fn asked(&self) {
        if self.offline.load(Ordering::Relaxed) {
            return;
        }
        mark(&self.first_to_ms);
        self.queries.fetch_add(1, Ordering::Relaxed);
    }

    /// A question went to the exit's resolver and it did not answer.
    pub fn unanswered(&self) {
        if self.offline.load(Ordering::Relaxed) {
            return;
        }
        self.unanswered.fetch_add(1, Ordering::Relaxed);
    }

    /// The node has a peer, or none (`online` false): what is sent while it
    /// has none is not counted.
    fn online(&self, online: bool) {
        self.offline.store(!online, Ordering::Relaxed);
    }

    /// The exit's resolver answered, `ms` after the question went.
    pub fn answered(&self, ms: u128) {
        mark(&self.first_from_ms);
        self.answers.fetch_add(1, Ordering::Relaxed);
        let mut counts = lock(&self.latency);
        if counts.is_empty() {
            counts.resize(LATENCY_MAX_MS + 1, 0);
        }
        let at = (ms as usize).min(LATENCY_MAX_MS);
        counts[at] = counts[at].saturating_add(1);
    }

    /// What came back through the tunnel: an answer of the exit's resolver
    /// does not say the tunnel carries.
    fn heard_from_exit(&self) -> u64 {
        self.packets_from.load(Ordering::Relaxed)
    }

    fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Relaxed)
    }

    /// A new session, from `now`.
    pub(crate) fn reset(&self, now: u64) {
        self.epoch.fetch_add(1, Ordering::Relaxed);
        for counter in [
            &self.first_to_ms,
            &self.first_from_ms,
            &self.packets_to,
            &self.packets_from,
            &self.queries,
            &self.answers,
            &self.unanswered,
            &self.bytes_to,
            &self.bytes_from,
            &self.peak_bps,
            &self.drops,
            &self.active_secs,
            &self.paid,
            &self.unserved,
            &self.over,
            &self.unserved_secs,
            &self.paused_secs,
            &self.pauses,
        ] {
            counter.store(0, Ordering::Relaxed);
        }
        lock(&self.latency).clear();
        *lock(&self.package) = None;
        *lock(&self.unserved_stall) = None;
        *lock(&self.paused_stall) = None;
        self.start.store(now, Ordering::Relaxed);
    }

    /// The session under way with `exit` (its fips address and npub), as it
    /// stands at `now`; none where no exit was selected, or this phone sent
    /// it nothing.
    pub(crate) fn session(
        &self,
        exit: Option<(Ipv6Addr, &str)>,
        now: u64,
    ) -> Option<proto::Session> {
        let (exit, npub) = exit?;
        let n = |a: &AtomicU64| a.load(Ordering::Relaxed);
        let (to, from) = (n(&self.first_to_ms), n(&self.first_from_ms));
        if to == 0 {
            return None;
        }
        let start = match n(&self.start) {
            0 => to / 1000,
            start => start,
        };
        let package = lock(&self.package).clone();
        Some(proto::Session {
            start,
            end: now.max(start),
            exit,
            npub: Some(npub.to_string()),
            reached: from != 0,
            connect_ms: (from != 0).then(|| from.saturating_sub(to)),
            latency_ms: latency_of(&lock(&self.latency)),
            peak_bps: Some(n(&self.peak_bps)).filter(|&bps| bps > 0),
            drops: n(&self.drops),
            seconds: n(&self.active_secs),
            bytes_to: n(&self.bytes_to),
            bytes_from: n(&self.bytes_from),
            paid: n(&self.paid) != 0,
            unserved: Some(n(&self.unserved)).filter(|&at| at != 0),
            package: package.as_ref().map(|(id, _)| id.clone()),
            until: package.and_then(|(_, until)| until),
            over: n(&self.over) != 0,
            unserved_seconds: n(&self.unserved_secs),
            pauses: n(&self.pauses),
            paused_seconds: n(&self.paused_secs),
        })
    }

    /// Whether the session under way is to end at `now`, the exit
    /// unchanged: it has not answered for long (`long_drop`), or nothing
    /// came back from it by the end of the day (UTC) this phone first sent
    /// to it, ten minutes after that at least, and the node has a peer now.
    fn over(&self, now: u64, long_drop: bool) -> bool {
        let (to, from) = (
            self.first_to_ms.load(Ordering::Relaxed) / 1000,
            self.first_from_ms.load(Ordering::Relaxed),
        );
        long_drop
            || (to != 0
                && from == 0
                && to / DAY < now / DAY
                && now.saturating_sub(to) >= UNREACHED_ENDS
                && !self.offline.load(Ordering::Relaxed))
    }
}

/// The lowest tenth of the answers' times, of a count of them by
/// millisecond; none of none.
fn latency_of(counts: &[u32]) -> Option<u64> {
    let total: u64 = counts.iter().map(|&n| u64::from(n)).sum();
    if total == 0 {
        return None;
    }
    let wanted = total.div_ceil(LATENCY_PART);
    let mut seen = 0;
    for (ms, &n) in counts.iter().enumerate() {
        seen += u64::from(n);
        if seen >= wanted {
            return Some(ms as u64);
        }
    }
    None
}

/// A line of the file: what is needed to keep or drop it, and the line.
#[derive(Debug, Clone, PartialEq)]
struct Line {
    start: u64,
    end: u64,
    exit: String,
    text: String,
}

impl Line {
    fn of(session: &proto::Session) -> Line {
        Line {
            start: session.start,
            end: session.end,
            exit: session.exit.to_string(),
            text: session.line(),
        }
    }

    /// A line of the file as this app or a later one wrote it: kept as it
    /// is, if it says when and which exit.
    fn read(text: &str) -> Option<Line> {
        let (mut start, mut end, mut exit) = (None, None, None);
        for word in text.split_ascii_whitespace() {
            match word.split_once('=')? {
                ("start", value) => start = value.parse().ok(),
                ("end", value) => end = value.parse().ok(),
                ("exit", value) => exit = value.parse::<Ipv6Addr>().ok().map(|a| a.to_string()),
                _ => {}
            }
        }
        Some(Line {
            start: start?,
            end: end?,
            exit: exit?,
            text: text.to_string(),
        })
    }
}

/// What is kept of `lines` at `now`: the newest [`PER_EXIT`] of each exit,
/// of the [`EXITS`] exits used last, none older than a year; oldest first.
fn kept(lines: Vec<Line>, now: u64) -> Vec<Line> {
    let mut of: HashMap<String, Vec<Line>> = HashMap::new();
    for line in lines
        .into_iter()
        .filter(|line| line.end.saturating_add(YEAR) >= now)
    {
        of.entry(line.exit.clone()).or_default().push(line);
    }
    let mut exits: Vec<(u64, Vec<Line>)> = of
        .into_values()
        .map(|mut lines| {
            lines.sort_by(|a, b| (b.start, b.end).cmp(&(a.start, a.end)));
            lines.truncate(PER_EXIT);
            (lines.iter().map(|line| line.end).max().unwrap_or(0), lines)
        })
        .collect();
    exits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1[0].exit.cmp(&b.1[0].exit)));
    exits.truncate(EXITS);
    let mut all: Vec<Line> = exits.into_iter().flat_map(|(_, lines)| lines).collect();
    all.sort_by(|a, b| (a.start, a.end, &a.exit).cmp(&(b.start, b.end, &b.exit)));
    all
}

/// What the history file holds: its sessions, as the list of exits reads
/// them; none where there is no file or it cannot be read.
pub fn sessions_in(path: &Path) -> Vec<proto::Session> {
    std::fs::read(path)
        .map(|bytes| proto::parse(&String::from_utf8_lossy(&bytes)))
        .unwrap_or_default()
}

/// The sessions of this run, the tally, and the file they go into: what
/// the exit switch keeps of each exit it carries for.
#[derive(Default)]
pub struct Record {
    pub tally: Tally,
    /// The file, once the engine names one ([`Self::keep`]).
    path: OnceLock<PathBuf>,
    /// The sessions that ended, and what was in the file: also what holds
    /// a session's end, so that what is noted of one cannot cross into the
    /// next ([`Self::held`]).
    done: Mutex<Vec<Line>>,
    /// The number of the last text made for the file, under `done`; and of
    /// the last written, under its own lock: the file is written outside
    /// `done`, so that a change of exit does not wait on the disk, and an
    /// older text never over a newer.
    texts: AtomicU64,
    written: Mutex<u64>,
    /// Counted up to wake the recorder: an exit selected, or the engine
    /// stopping.
    wake: (Mutex<u64>, Condvar),
    /// The engine stopped: the session under way has ended, once.
    finished: AtomicBool,
}

impl Record {
    /// Keep the sessions in the file at `path`, with what it holds already.
    /// A file that is there and cannot be read is left as it is, and
    /// nothing is kept this run, rather than written over with this run's
    /// sessions alone.
    pub fn keep(&self, path: &Path) {
        let lines = match std::fs::read(path) {
            Ok(bytes) => String::from_utf8_lossy(&bytes)
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .filter_map(Line::read)
                .collect(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => {
                tracing::warn!(error = %e, "the exit history cannot be read: none is kept this time");
                return;
            }
        };
        let mut done = lock(&self.done);
        if self.path.set(path.to_path_buf()).is_ok() {
            let mine = std::mem::take(&mut *done);
            *done = kept(lines.into_iter().chain(mine).collect(), unix_now());
        }
    }

    /// `f`, held as a session's end is: a change of exit or a new session
    /// does not come in between.
    pub fn held<T>(&self, f: impl FnOnce() -> T) -> T {
        let _done = lock(&self.done);
        f()
    }

    /// A session that ended, as `ended` says, asked with the history held
    /// (and anything it changes changed meanwhile, the exit and the tally):
    /// kept, and the file written. Nothing once the engine stopped: the
    /// session under way went into the history then.
    pub fn end_with(&self, now: u64, ended: impl FnOnce() -> Option<proto::Session>) {
        let text = {
            let mut done = lock(&self.done);
            if self.finished() {
                return;
            }
            let Some(session) = ended() else { return };
            self.keep_held(&mut done, &session, now)
        };
        self.write(text);
    }

    /// The file written again, with the session under way as `current`
    /// says it stands, asked with the history held; not once the engine
    /// stopped.
    pub fn write_with(&self, now: u64, current: impl FnOnce() -> Option<proto::Session>) {
        let text = {
            let done = lock(&self.done);
            if self.finished() {
                return;
            }
            let current = current();
            self.text_held(&done, current.as_ref(), now)
        };
        self.write(text);
    }

    /// `session` kept with those that ended, `done` held; the text the file
    /// is to be.
    fn keep_held(
        &self,
        done: &mut Vec<Line>,
        session: &proto::Session,
        now: u64,
    ) -> Option<(u64, String)> {
        done.push(Line::of(session));
        let all = std::mem::take(done);
        *done = kept(all, now);
        self.text_held(done, None, now)
    }

    /// The text the file is to be, of `done` and `current`, with its
    /// number; none where no file is kept.
    fn text_held(
        &self,
        done: &[Line],
        current: Option<&proto::Session>,
        now: u64,
    ) -> Option<(u64, String)> {
        self.path.get()?;
        let mut lines = done.to_vec();
        lines.extend(current.map(Line::of));
        let mut text = String::from(HEADER);
        for line in kept(lines, now) {
            text.push_str(&line.text);
            text.push('\n');
        }
        Some((self.texts.fetch_add(1, Ordering::SeqCst) + 1, text))
    }

    /// The file written as `text` says, unless a newer one was written
    /// already.
    fn write(&self, text: Option<(u64, String)>) {
        let (Some((number, text)), Some(path)) = (text, self.path.get()) else {
            return;
        };
        let mut written = lock(&self.written);
        if *written >= number {
            return;
        }
        *written = number;
        let mut new = path.as_os_str().to_owned();
        new.push(".new");
        let new = PathBuf::from(new);
        let written = (|| {
            let mut out = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&new)?;
            out.set_permissions(std::fs::Permissions::from_mode(0o600))?;
            out.write_all(text.as_bytes())?;
            out.sync_all()?;
            std::fs::rename(&new, path)
        })();
        if let Err(e) = written {
            let _ = std::fs::remove_file(&new);
            tracing::warn!(error = %e, "the exit history is not written");
        }
    }

    /// The engine stops: the session under way ends, as `ended` says,
    /// once; nothing goes into the history after it.
    pub fn finish_with(&self, now: u64, ended: impl FnOnce() -> Option<proto::Session>) {
        let text = {
            let mut done = lock(&self.done);
            if self.finished.swap(true, Ordering::SeqCst) {
                None
            } else {
                ended().and_then(|session| self.keep_held(&mut done, &session, now))
            }
        };
        self.write(text);
        self.wake();
    }

    pub fn finished(&self) -> bool {
        self.finished.load(Ordering::SeqCst)
    }

    /// Wake the recorder.
    pub fn wake(&self) {
        *lock(&self.wake.0) += 1;
        self.wake.1.notify_all();
    }

    /// Until [`Self::wake`] after `seen`, or `timeout` where there is one.
    fn wait(&self, seen: &mut u64, timeout: Option<Duration>) {
        let woken = lock(&self.wake.0);
        let woken = match timeout {
            Some(timeout) => {
                self.wake
                    .1
                    .wait_timeout_while(woken, timeout, |n| *n == *seen)
                    .unwrap_or_else(|e| e.into_inner())
                    .0
            }
            None => self
                .wake
                .1
                .wait_while(woken, |n| *n == *seen)
                .unwrap_or_else(|e| e.into_inner()),
        };
        *seen = *woken;
    }
}

/// What the recorder looks every [`TICK`]: how long the session carried
/// anything, its speed, its drops, and whether the tunnel has carried
/// nothing back for a minute.
#[derive(Default)]
struct Sampler {
    epoch: u64,
    last: Option<(Instant, u64, [u64; 5])>,
    window: VecDeque<(Instant, u64)>,
    /// Since when packets went to the exit and none came back, how many
    /// packets went meanwhile and questions went unanswered, and when the
    /// last went.
    stalled: Option<(Instant, u64, u64, Instant)>,
    /// Of the time under way with nothing back, the seconds counted as
    /// `active_secs` are, and how many of them went into `unserved_secs`
    /// or `paused_secs` since the exit said that time was unserved, or
    /// paused.
    stall_secs: u64,
    stall_counted: u64,
    in_drop: bool,
    /// The session was said to end, for a long drop.
    ended: bool,
}

impl Sampler {
    /// Whether, at `now`, the tunnel has carried nothing back for
    /// [`UNSERVED_AFTER`], this phone sending meanwhile as a drop counts it
    /// and still sending (something went within the last [`DROP_AFTER`]):
    /// the moment to ask the exit's payment service. Where so, when the
    /// stall began, which tells one stall from the next.
    fn stalled_long(&self, now: Instant) -> Option<Instant> {
        self.stalled
            .filter(|&(since, packets, questions, last)| {
                (questions > 0 || packets >= DROP_PACKETS)
                    && now.duration_since(since) >= UNSERVED_AFTER
                    && now.duration_since(last) <= DROP_AFTER
            })
            .map(|(since, ..)| since)
    }

    /// A look, at `now` (monotonic) and `wall` (unix seconds). Whether the
    /// session is to end: a drop has lasted [`LONG_DROP`] (said once of a
    /// session).
    fn tick(&mut self, t: &Tally, now: Instant, wall: u64) -> bool {
        let epoch = t.epoch();
        if epoch != self.epoch {
            *self = Sampler {
                epoch,
                ..Sampler::default()
            };
        }
        let ours = || t.epoch() == epoch;
        let load = |a: &AtomicU64| a.load(Ordering::Relaxed);
        let counts = [
            load(&t.packets_to),
            load(&t.packets_from),
            load(&t.queries),
            load(&t.answers),
            load(&t.unanswered),
        ];
        let from_bytes = load(&t.bytes_from);
        let mut ends = false;
        if let Some((then, then_wall, before)) = self.last {
            let packets = counts[0].saturating_sub(before[0]);
            let questions = counts[2].saturating_sub(before[2]);
            let answers = counts[3].saturating_sub(before[3]);
            let unanswered = counts[4].saturating_sub(before[4]);
            // Back: something through the tunnel; or an answer of the exit's
            // resolver, while no packet went since nothing came back. An
            // answer does not say the tunnel carries.
            let quiet = packets == 0 && self.stalled.is_none_or(|(_, packets, ..)| packets == 0);
            let sent = packets + questions > 0;
            let got = counts[1] > before[1] || (answers > 0 && quiet);
            let secs = now.duration_since(then).as_secs_f64().round() as u64;
            if (sent || got) && ours() {
                t.active_secs.fetch_add(secs, Ordering::Relaxed);
            }
            if got || wall.saturating_sub(then_wall) > ASLEEP {
                (
                    self.stalled,
                    self.in_drop,
                    self.stall_secs,
                    self.stall_counted,
                ) = (None, false, 0, 0);
            } else if sent {
                self.stall_secs += secs;
                let (since, stalled_packets, stalled_questions, last) =
                    self.stalled.get_or_insert((then, 0, 0, now));
                *stalled_packets += packets;
                *stalled_questions += unanswered;
                *last = now;
                let reached = load(&t.first_from_ms) != 0;
                let telling = *stalled_questions > 0 || *stalled_packets >= DROP_PACKETS;
                let lasted = now.duration_since(*since);
                if reached && telling && lasted >= DROP_AFTER && ours() {
                    if !self.in_drop {
                        t.drops.fetch_add(1, Ordering::Relaxed);
                        self.in_drop = true;
                    }
                    if lasted >= LONG_DROP && !self.ended {
                        (ends, self.ended) = (true, true);
                    }
                }
            }
        }
        // The time under way said to be unserved, or paused: its seconds
        // so far, and from now on as they come, as the exit said last; none
        // unserved past the package's date, when nothing is owed any more.
        let (unserved, paused) = (*lock(&t.unserved_stall), *lock(&t.paused_stall));
        if let Some((since, ..)) = self.stalled
            && ours()
        {
            let more = self.stall_secs - self.stall_counted;
            if unserved == Some(since) {
                let until = lock(&t.package).as_ref().and_then(|(_, until)| *until);
                if until.is_none_or(|until| wall < until) {
                    t.unserved_secs.fetch_add(more, Ordering::Relaxed);
                }
                self.stall_counted = self.stall_secs;
            } else if paused == Some(since) {
                t.paused_secs.fetch_add(more, Ordering::Relaxed);
                self.stall_counted = self.stall_secs;
            }
        }
        self.last = Some((now, wall, counts));
        self.window.push_back((now, from_bytes));
        while self
            .window
            .front()
            .is_some_and(|(at, _)| now.duration_since(*at) > PEAK_KEPT)
        {
            self.window.pop_front();
        }
        if let Some(&(at, bytes)) = self.window.front() {
            let over = now.duration_since(at);
            let came = from_bytes.saturating_sub(bytes);
            if over >= PEAK_OVER && came > PEAK_LEAST && ours() {
                let bps = (came as f64 * 8.0 / over.as_secs_f64()) as u64;
                t.peak_bps.fetch_max(bps, Ordering::Relaxed);
            }
        }
        ends
    }
}

/// What the exit's terms say of this phone's package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Package {
    /// None, or one that is not live.
    NotLive,
    /// Live. `ipv4`: carried over IPv4 too; false where another client of
    /// the exit derives the same inner IPv4 address, and this phone, which
    /// sends IPv4 alone through an exit, is not carried at all then. `id`:
    /// the exit's name for it, where it said one as it should; `until`: its
    /// date, where it said one. Without them the package is not told from
    /// the next, and is not judged.
    Live {
        ipv4: bool,
        id: Option<String>,
        until: Option<u64>,
    },
    /// Paused: the exit paused, and carries nobody till it goes on, when
    /// the package ends later by the pause. Not over, and the time with
    /// nothing back meanwhile is the pause's, neither served nor unserved.
    /// `id` and `until` as for a live one.
    Paused {
        id: Option<String>,
        until: Option<u64>,
    },
}

/// What the terms (a `GET /v1/terms` answer's body) say of the asker's
/// package (`you.package`): its standing, whether it is carried over IPv4
/// (true where not said, as before the exit said it), its name and its
/// date; none where they are not as they should be. A name or a date not
/// as it should be is none, and the standing stands.
pub fn package_in(body: &[u8]) -> Option<Package> {
    let terms: serde_json::Value = serde_json::from_slice(body).ok()?;
    let package = match terms
        .as_object()?
        .get("you")
        .and_then(|you| you.get("package"))
    {
        None | Some(serde_json::Value::Null) => return Some(Package::NotLive),
        Some(package) => package,
    };
    let ipv4 = match package.get("ipv4") {
        None => true,
        Some(serde_json::Value::Bool(ipv4)) => *ipv4,
        Some(_) => return None,
    };
    let id = package
        .get("id")
        .and_then(serde_json::Value::as_str)
        .filter(|id| proto::is_package_id(id))
        .map(str::to_string);
    let until = package
        .get("until")
        .and_then(serde_json::Value::as_u64)
        .filter(|&until| until != 0);
    match package.get("standing")?.as_str()? {
        "live" => Some(Package::Live { ipv4, id, until }),
        "paused" => Some(Package::Paused { id, until }),
        _ => Some(Package::NotLive),
    }
}

/// How the recorder asks: the exit's payment service, and the tunnel.
pub trait Ask: Send + Sync {
    /// What the exit at `exit`, named `npub`, says of this phone's package;
    /// none where it did not answer as it should.
    fn package(&self, npub: &str, exit: Ipv6Addr) -> Option<Package>;
    /// One echo request to [`PING_TO`], sent through the tunnel; false
    /// where it could not be sent.
    fn ping(&self) -> bool;
}

/// What the recorder needs of the exit switch.
pub trait Switch: Send + Sync {
    fn record(&self) -> &Record;
    /// The selected exit: its fips address and npub.
    fn selected_exit(&self) -> Option<(Ipv6Addr, String)>;
    /// The session under way ended, the exit unchanged: into the history,
    /// and the next begins.
    fn split(&self, now: u64);
    /// The file written again, with the session under way.
    fn write_now(&self, now: u64);
}

/// The exit's answer, of the session numbered `epoch` with `exit`: its
/// `package`, and `unserved`, when and of which time with nothing back (the
/// sampler's start of it) it was not served as paid. Noted only where that
/// session is the one under way, held as a session's end is. A package
/// named is the session's; one named after another ends the session there,
/// into the history, so that each package has its own time, and the next
/// session is the new one's. Live, it is not over; not live, after one was
/// named, it is, and what goes unserved from then on is not counted.
/// Paused, it is not over either, and `paused`, the time with nothing back
/// it was said to be paused in (the sampler's start of it), is counted
/// apart from then on: one pause more where it is a new one.
fn note(
    switch: &dyn Switch,
    epoch: u64,
    exit: Ipv6Addr,
    package: &Package,
    unserved: Option<(u64, Instant)>,
    paused: Option<Instant>,
) {
    let record = switch.record();
    let t = &record.tally;
    let ours = || t.epoch() == epoch && switch.selected_exit().map(|(addr, _)| addr) == Some(exit);
    let another = || match package {
        Package::Live { id: Some(id), .. } | Package::Paused { id: Some(id), .. } => lock(&t.package)
            .as_ref()
            .is_some_and(|(named, _)| named != id),
        _ => false,
    };
    let apply = || {
        let mut named = lock(&t.package);
        match package {
            Package::Live { id, until, .. } | Package::Paused { id, until } => {
                t.paid.store(1, Ordering::Relaxed);
                t.over.store(0, Ordering::Relaxed);
                if let Some(id) = id {
                    *named = Some((id.clone(), *until));
                }
            }
            Package::NotLive => {
                if named.is_some() {
                    t.over.store(1, Ordering::Relaxed);
                }
            }
        }
        // Each time with nothing back is what the exit says of it last:
        // unserved, paused, or neither.
        if !matches!(package, Package::Live { .. }) {
            *lock(&t.unserved_stall) = None;
        }
        {
            let mut stall = lock(&t.paused_stall);
            if let Some(since) = paused
                && *stall != Some(since)
            {
                t.pauses.fetch_add(1, Ordering::Relaxed);
            }
            *stall = paused;
        }
        if let Some((at, since)) = unserved {
            let _ = t
                .unserved
                .compare_exchange(0, at.max(1), Ordering::Relaxed, Ordering::Relaxed);
            *lock(&t.unserved_stall) = Some(since);
        }
    };
    let split = record.held(|| {
        if !ours() {
            return false;
        }
        if another() {
            return true;
        }
        apply();
        false
    });
    if split {
        let now = unix_now();
        record.end_with(now, || {
            if !ours() {
                return None;
            }
            let ended = another()
                .then(|| {
                    let exit = switch.selected_exit();
                    let ended = t.session(exit.as_ref().map(|(a, n)| (*a, n.as_str())), now);
                    t.reset(now);
                    ended
                })
                .flatten();
            apply();
            ended
        });
    }
}

/// Whether, the ping sent, anything came back from the exit within
/// [`PING_WAIT`]: anything at all, the echo's reply or not. None where it
/// could not be sent.
fn pinged(tally: &Tally, ask: &dyn Ask, wait: Duration) -> Option<bool> {
    let before = tally.heard_from_exit();
    if !ask.ping() {
        return None;
    }
    let since = Instant::now();
    while since.elapsed() < wait {
        if tally.heard_from_exit() != before {
            return Some(true);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Some(tally.heard_from_exit() != before)
}

/// The questions that got no answer, in a row.
#[derive(Debug, Clone, Copy, Default)]
struct Unanswered {
    /// When the last went (unix seconds).
    at: u64,
    /// How many.
    count: u32,
    /// The session they were asked in: its epoch, one more.
    session: u64,
}

impl Unanswered {
    /// Another, asked at `at` in the session numbered `epoch`.
    fn missed(&mut self, at: u64, epoch: u64) {
        let count = if self.session == epoch + 1 {
            self.count.saturating_add(1)
        } else {
            1
        };
        *self = Unanswered {
            at,
            count,
            session: epoch + 1,
        };
    }

    /// Whether a question may go at `now` in the session numbered `epoch`:
    /// [`AGAIN`] after the last that got no answer, twice as long after
    /// each more in this session, [`LONGEST`] at most.
    fn may_ask(&self, now: u64, epoch: u64) -> bool {
        let count = if self.session == epoch + 1 {
            self.count
        } else {
            self.count.min(1)
        };
        if count == 0 {
            return true;
        }
        let wait = (AGAIN.as_secs() << (count - 1).min(16)).min(LONGEST.as_secs());
        now.saturating_sub(self.at) >= wait
    }
}

/// Of the stall under way, `stalled` (when it began), whether to ask about
/// it at `now`: where no answer came of it yet, or the last, `answered` (of
/// which stall, and when), came [`UNSERVED_AFTER`] ago or more.
fn to_ask(
    stalled: Option<Instant>,
    answered: Option<(Instant, Instant)>,
    now: Instant,
) -> Option<Instant> {
    stalled.filter(|since| {
        answered.is_none_or(|(asked, at)| {
            asked != *since || now.saturating_duration_since(at) >= UNSERVED_AFTER
        })
    })
}

/// When the recorder asks: once a session is reached, whether it is paid;
/// and once in each time the tunnel carried nothing back for a minute, and
/// each minute more it goes on, whether it is served as paid, and so
/// whether that time counts as unserved, or the package is over. One question at a time, in a thread of its
/// own, so that the looks go on meanwhile; one that got no answer is asked
/// again, [`AGAIN`] later, and longer after each more in a row
/// (`Unanswered`).
struct Asking {
    busy: Arc<AtomicBool>,
    /// The session whose `paid` was answered: its epoch, one more (0 for
    /// none).
    paid_answered: Arc<AtomicU64>,
    /// The stall whose question was answered last: when it began, and when
    /// the answer came.
    stall_answered: Arc<Mutex<Option<(Instant, Instant)>>>,
    unanswered: Arc<Mutex<Unanswered>>,
    ping_wait: Duration,
}

impl Asking {
    fn new() -> Asking {
        Asking {
            busy: Arc::new(AtomicBool::new(false)),
            paid_answered: Arc::new(AtomicU64::new(0)),
            stall_answered: Arc::new(Mutex::new(None)),
            unanswered: Arc::new(Mutex::new(Unanswered::default())),
            ping_wait: PING_WAIT,
        }
    }

    /// A look: `stalled` is the sampler's `stalled_long`.
    fn look<S: Switch + 'static>(
        &self,
        switch: &Arc<S>,
        ask: &Arc<dyn Ask>,
        stalled: Option<Instant>,
    ) {
        let t = &switch.record().tally;
        let epoch = t.epoch();
        let answered = *lock(&self.stall_answered);
        let stall = to_ask(stalled, answered, Instant::now());
        let reached = t.first_from_ms.load(Ordering::Relaxed) != 0;
        let paid = reached && self.paid_answered.load(Ordering::Relaxed) != epoch + 1;
        if stall.is_none() && !paid {
            return;
        }
        let now = unix_now();
        if !lock(&self.unanswered).may_ask(now, epoch) {
            return;
        }
        let Some((exit, npub)) = switch.selected_exit() else {
            return;
        };
        // One at a time: what is not asked now is asked at a later look.
        if self.busy.swap(true, Ordering::SeqCst) {
            return;
        }
        let (switch, ask, busy) = (switch.clone(), ask.clone(), self.busy.clone());
        let (paid_answered, stall_answered, unanswered) = (
            self.paid_answered.clone(),
            self.stall_answered.clone(),
            self.unanswered.clone(),
        );
        let ping_wait = self.ping_wait;
        let asked = std::thread::Builder::new()
            .name("served".into())
            .spawn(move || {
                match ask.package(&npub, exit) {
                    None => lock(&unanswered).missed(unix_now(), epoch),
                    Some(package) => {
                        *lock(&unanswered) = Unanswered::default();
                        let live = matches!(package, Package::Live { .. } | Package::Paused { .. });
                        if reached || live {
                            paid_answered.store(epoch + 1, Ordering::Relaxed);
                        }
                        if let Some(since) = stall {
                            *lock(&stall_answered) = Some((since, Instant::now()));
                        }
                        // Not served: live, carried over IPv4, and the tunnel,
                        // tried, gave nothing back.
                        let unserved = match (stall, &package) {
                            (Some(since), Package::Live { ipv4: true, .. }) => {
                                (pinged(&switch.record().tally, &*ask, ping_wait) == Some(false))
                                    .then_some((now, since))
                            }
                            _ => None,
                        };
                        // Paused: that time is the pause's, not tried.
                        let paused = stall.filter(|_| matches!(package, Package::Paused { .. }));
                        note(&*switch, epoch, exit, &package, unserved, paused);
                    }
                }
                busy.store(false, Ordering::SeqCst);
            });
        if asked.is_err() {
            self.busy.store(false, Ordering::SeqCst);
        }
    }
}

/// The recorder: looks at the tally every [`TICK`] while an exit is
/// selected, and not at all while none is (the tunnel idle costs no
/// wakeups); ends a session that is over, writes the file every
/// [`EVERY`], and asks what served as paid needs. `online` says whether
/// the node has a peer: while it has none, nothing is counted as sent to
/// the exit, and a session is not ended as never reached, so that a phone
/// without a network does not take its exit for one that does not answer.
/// Until `running` is cleared and the record woken.
pub fn spawn<S: Switch + 'static>(
    switch: Arc<S>,
    ask: Arc<dyn Ask>,
    online: Box<dyn Fn() -> bool + Send>,
    running: Arc<AtomicBool>,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("exit-history".into())
        .spawn(move || {
            let (mut sampler, asking) = (Sampler::default(), Asking::new());
            let (mut written, mut seen) = (Instant::now(), 0);
            while running.load(Ordering::Relaxed) && !switch.record().finished() {
                let timeout = switch.selected_exit().map(|_| TICK);
                switch.record().wait(&mut seen, timeout);
                if !running.load(Ordering::Relaxed) || switch.record().finished() {
                    break;
                }
                if switch.selected_exit().is_none() {
                    continue;
                }
                let (now, wall) = (Instant::now(), unix_now());
                let t = &switch.record().tally;
                t.online(online());
                let long_drop = sampler.tick(t, now, wall);
                asking.look(&switch, &ask, sampler.stalled_long(now));
                if t.over(wall, long_drop) {
                    switch.split(wall);
                }
                if written.elapsed() >= EVERY {
                    switch.write_now(wall);
                    written = now;
                }
            }
        })
}

/// The Internet checksum (RFC 1071) of `data`.
fn checksum(data: &[u8]) -> u16 {
    let mut sum: u32 = data
        .chunks(2)
        .map(|pair| u32::from(u16::from_be_bytes([pair[0], *pair.get(1).unwrap_or(&0)])))
        .sum();
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

/// An IPv4 echo request from `from` to `to`, whole, of eight bytes of its
/// own.
pub fn echo_request(from: Ipv4Addr, to: Ipv4Addr, id: u16, seq: u16) -> Vec<u8> {
    let mut packet = vec![0u8; 20];
    packet[0] = 0x45;
    packet[2..4].copy_from_slice(&36u16.to_be_bytes());
    packet[8] = 64;
    packet[9] = 1;
    packet[12..16].copy_from_slice(&from.octets());
    packet[16..20].copy_from_slice(&to.octets());
    let sum = checksum(&packet);
    packet[10..12].copy_from_slice(&sum.to_be_bytes());
    let mut body = [0u8; 16];
    body[0] = 8;
    body[4..6].copy_from_slice(&id.to_be_bytes());
    body[6..8].copy_from_slice(&seq.to_be_bytes());
    body[8..].copy_from_slice(b"fips2go!");
    let sum = checksum(&body);
    body[2..4].copy_from_slice(&sum.to_be_bytes());
    packet.extend_from_slice(&body);
    packet
}

/// How the engine asks: the payment service over the mesh link, from this
/// phone's fips address; the ping through the exit switch, handed to the
/// node as the pump hands a packet.
pub struct MeshAsk {
    pub mesh: Arc<crate::meshhttp::MeshLink>,
    pub switch: Arc<crate::exit::ExitSwitch>,
}

impl Ask for MeshAsk {
    fn package(&self, npub: &str, exit: Ipv6Addr) -> Option<Package> {
        let host = vec![("Host".to_string(), format!("{npub}.fips:{PAY_PORT}"))];
        let answer = crate::meshhttp::get(
            &self.mesh,
            npub,
            exit,
            PAY_PORT,
            "/v1/terms",
            &host,
            ASK_TIMEOUT,
        )
        .ok()?;
        (answer.status == 200)
            .then(|| package_in(&answer.body))
            .flatten()
    }

    fn ping(&self) -> bool {
        let id = (crate::meshhttp::random_u64() as u16) | 1;
        let packet = echo_request(self.switch.inner(), PING_TO, id, 1);
        let crate::exit::Outbound::Mesh(packets) = self.switch.outbound(&packet) else {
            return false;
        };
        for mut outer in packets.clone() {
            if !matches!(
                self.mesh.processor.process(&mut outer),
                fips::TunPacketAction::Forward
            ) {
                return false;
            }
            if self.mesh.outbound_tx.blocking_send(outer).is_err() {
                return false;
            }
        }
        self.switch.sent(&packets);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WALL: u64 = 1_800_000_000;
    const VECTORS: &str = include_str!("history_vectors.json");

    fn session(start: u64, exit: &str) -> proto::Session {
        proto::Session {
            start,
            end: start + 60,
            exit: exit.parse().unwrap(),
            npub: None,
            reached: true,
            connect_ms: None,
            latency_ms: None,
            peak_bps: None,
            drops: 0,
            seconds: 60,
            bytes_to: 1,
            bytes_from: 2,
            paid: false,
            unserved: None,
            package: None,
            until: None,
            over: false,
            unserved_seconds: 0,
            pauses: 0,
            paused_seconds: 0,
        }
    }

    /// The line this app writes is the one fips-exit's reader is held to:
    /// the vectors' `line`, written here from its fields.
    #[test]
    fn the_line_is_the_vectors() {
        let vectors: serde_json::Value = serde_json::from_str(VECTORS).unwrap();
        let line = vectors["line"]["text"].as_str().unwrap();
        let read = proto::Session::read(line).unwrap();
        assert_eq!(Line::of(&read).text, line);
        assert!(read.paid, "the vectors' line is of a paid session");
    }

    #[test]
    fn what_is_kept_is_the_newest_of_the_exits_used_last() {
        let now = WALL;
        let mut lines: Vec<Line> = (0..(PER_EXIT as u64 + 5))
            .map(|n| Line::of(&session(now - 10_000 + n, "fd00::1")))
            .collect();
        lines.push(Line::of(&session(now - YEAR - 61, "fd00::2")));
        let kept = kept(lines, now);
        assert_eq!(
            kept.len(),
            PER_EXIT,
            "the newest of one exit, and nothing older than a year"
        );
        assert_eq!(kept[0].start, now - 10_000 + 5, "the oldest of them first");
        let many: Vec<Line> = (0..(EXITS as u64 + 3))
            .map(|n| Line::of(&session(now - 5000 + n, &format!("fd00::{:x}", n + 16))))
            .collect();
        let kept = super::kept(many, now);
        assert_eq!(kept.len(), EXITS);
        assert!(
            !kept.iter().any(|line| line.exit == "fd00::10"),
            "the exit used longest ago went first"
        );
    }

    /// A switch for the tests: one exit, or none.
    struct Fake {
        record: Record,
        exit: Mutex<Option<(Ipv6Addr, String)>>,
    }

    impl Fake {
        fn new(dir: &Path) -> Arc<Fake> {
            let fake = Arc::new(Fake {
                record: Record::default(),
                exit: Mutex::new(Some(("fd12::1".parse().unwrap(), "npub1exit".into()))),
            });
            fake.record.keep(&dir.join("exit-history"));
            fake.record.tally.reset(WALL);
            fake
        }
    }

    impl Switch for Fake {
        fn record(&self) -> &Record {
            &self.record
        }
        fn selected_exit(&self) -> Option<(Ipv6Addr, String)> {
            lock(&self.exit).clone()
        }
        fn split(&self, now: u64) {
            self.record.end_with(now, || {
                let exit = self.selected_exit();
                let ended = self
                    .record
                    .tally
                    .session(exit.as_ref().map(|(a, n)| (*a, n.as_str())), now);
                self.record.tally.reset(now);
                ended
            });
        }
        fn write_now(&self, now: u64) {
            self.record.write_with(now, || {
                let exit = self.selected_exit();
                self.record
                    .tally
                    .session(exit.as_ref().map(|(a, n)| (*a, n.as_str())), now)
            });
        }
    }

    fn dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("fips2go-history-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A session is written as fips-exit's reader reads it, with what the
    /// tunnel and the resolver counted; one that sent nothing is not; the
    /// file keeps what it held, and a line this app does not know.
    #[test]
    fn the_sessions_are_written_and_read_back() {
        let dir = dir("written");
        let path = dir.join("exit-history");
        let before = format!(
            "# old\nstart={} end={} exit=fd00::9 reached=0 drops=0 seconds=0 bytes_to=0 bytes_from=0 later=1\n",
            WALL - 1000,
            WALL - 900
        );
        std::fs::write(&path, before).unwrap();
        let fake = Fake::new(&dir);
        let t = &fake.record.tally;
        t.sent(100);
        t.heard(1000);
        for ms in [40, 42, 300, 500, 600, 700, 800, 900, 950, 990] {
            t.asked();
            t.answered(ms);
        }
        fake.split(WALL + 3600);
        fake.split(WALL + 3700);
        let sessions = sessions_in(&path);
        assert_eq!(
            sessions.len(),
            2,
            "the one before, and this run's: none of nothing sent"
        );
        let s = &sessions[1];
        assert_eq!((s.start, s.end, s.reached), (WALL, WALL + 3600, true));
        assert_eq!(
            (s.bytes_to, s.bytes_from, s.latency_ms, s.npub.as_deref()),
            (100, 1000, Some(40), Some("npub1exit"))
        );
        assert!(
            std::fs::read_to_string(&path).unwrap().contains(" later=1"),
            "a word of a later app kept"
        );
        // What is under way, written as it stands.
        t.sent(5);
        fake.write_now(WALL + 3800);
        assert_eq!(sessions_in(&path).len(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Once the engine stopped, the session under way went into the
    /// history, and nothing more is written: not a split, not the session
    /// as it stands.
    #[test]
    fn nothing_is_written_after_the_stop() {
        let dir = dir("stopped");
        let fake = Fake::new(&dir);
        let path = dir.join("exit-history");
        fake.record.tally.sent(1);
        fake.record.finish_with(WALL + 10, || {
            fake.record
                .tally
                .session(Some(("fd12::1".parse().unwrap(), "npub1x")), WALL + 10)
        });
        assert_eq!(sessions_in(&path).len(), 1);
        let before = std::fs::read(&path).unwrap();
        fake.record.tally.sent(1);
        fake.split(WALL + 20);
        fake.write_now(WALL + 30);
        fake.record.finish_with(WALL + 40, || panic!("asked twice"));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A file that cannot be read is not written over.
    #[test]
    fn a_file_that_cannot_be_read_is_left_as_it_is() {
        let dir = dir("unreadable");
        std::fs::create_dir_all(dir.join("exit-history")).unwrap();
        let fake = Fake::new(&dir);
        fake.record.tally.sent(1);
        fake.split(WALL + 60);
        assert!(dir.join("exit-history").is_dir());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn at(base: Instant, s: u64) -> Instant {
        base + Duration::from_secs(s)
    }

    /// Drops, a long one ending the session, and the minute with nothing
    /// back that is the time to ask: still sending, and ended by anything
    /// from the exit.
    #[test]
    fn drops_and_the_time_to_ask() {
        let t = Tally::default();
        t.reset(WALL);
        let base = Instant::now();
        let mut sampler = Sampler::default();
        sampler.tick(&t, at(base, 0), WALL);
        // Never reached: no drop, but a minute of nothing back is the time
        // to ask.
        for s in (3..=60).step_by(3) {
            t.sent(100);
            t.sent(100);
            assert!(!sampler.tick(&t, at(base, s), WALL + s));
        }
        assert_eq!(
            t.drops.load(Ordering::Relaxed),
            0,
            "not after nothing ever came back"
        );
        assert_eq!(sampler.stalled_long(at(base, 60)), Some(at(base, 0)));
        // Something back: no longer.
        t.heard(10);
        sampler.tick(&t, at(base, 63), WALL + 63);
        assert!(sampler.stalled_long(at(base, 63)).is_none());
        // Reached, then nothing back while sending: a drop after 20 s, once.
        for s in (66..=126).step_by(3) {
            for _ in 0..3 {
                t.sent(100);
            }
            sampler.tick(&t, at(base, s), WALL + s);
        }
        assert_eq!(t.drops.load(Ordering::Relaxed), 1);
        // A burst, then nothing sent: not still sending.
        t.heard(1);
        sampler.tick(&t, at(base, 129), WALL + 129);
        for s in (132..=138).step_by(3) {
            for _ in 0..10 {
                t.sent(1);
            }
            sampler.tick(&t, at(base, s), WALL + s);
        }
        for s in (141..=210).step_by(3) {
            sampler.tick(&t, at(base, s), WALL + s);
        }
        assert!(
            sampler.stalled_long(at(base, 210)).is_none(),
            "the last sent more than 20 s ago"
        );
        // Ten minutes of it: the session ends, once.
        let mut ended = 0;
        for s in (213..=900).step_by(3) {
            t.asked();
            t.unanswered();
            ended += u32::from(sampler.tick(&t, at(base, s), WALL + s));
        }
        assert_eq!(ended, 1);
        // A sleep (the wall clock ran on, the monotonic one did not) is no
        // stall.
        t.reset(WALL);
        let mut sampler = Sampler::default();
        sampler.tick(&t, at(base, 0), WALL);
        t.sent(1);
        t.heard(1);
        for s in (3..=90).step_by(3) {
            t.asked();
            sampler.tick(&t, at(base, s), WALL + s * 100);
        }
        assert!(sampler.stalled_long(at(base, 90)).is_none());
    }

    /// The exit's resolver answering does not say the tunnel carries, and
    /// only a question it left unanswered tells.
    #[test]
    fn the_resolver_answering_is_not_the_tunnel() {
        let t = Tally::default();
        t.reset(WALL);
        let base = Instant::now();
        let mut sampler = Sampler::default();
        sampler.tick(&t, at(base, 0), WALL);
        t.sent(1);
        t.heard(1);
        sampler.tick(&t, at(base, 3), WALL + 3);
        // The tunnel carries nothing back, its retries backing off, while
        // the resolver answers: a stall all the same, and a drop.
        for s in (6..=72).step_by(3) {
            if s % 9 == 0 {
                for _ in 0..10 {
                    t.sent(100);
                }
            }
            t.asked();
            t.answered(20);
            sampler.tick(&t, at(base, s), WALL + s);
        }
        assert!(sampler.stalled_long(at(base, 72)).is_some());
        assert_eq!(t.drops.load(Ordering::Relaxed), 1);
        t.heard(1);
        sampler.tick(&t, at(base, 75), WALL + 75);
        // A host that is down retried, names answered meanwhile, each
        // answer in the tick after its question: nothing telling.
        for s in (78..=141).step_by(3) {
            if s % 30 == 0 {
                t.sent(60);
            }
            t.asked();
            if s > 78 {
                t.answered(20);
            }
            sampler.tick(&t, at(base, s), WALL + s);
        }
        assert!(sampler.stalled_long(at(base, 141)).is_none());
        assert_eq!(t.drops.load(Ordering::Relaxed), 1);
        // Questions alone, answered: back.
        for s in (144..=207).step_by(3) {
            t.asked();
            t.answered(20);
            sampler.tick(&t, at(base, s), WALL + s);
        }
        assert!(sampler.stalled_long(at(base, 207)).is_none());
    }

    /// Without a peer, nothing is counted as sent, and a session is not
    /// ended as never reached.
    #[test]
    fn nothing_is_judged_offline() {
        let t = Tally::default();
        let midnight = (WALL / DAY + 1) * DAY;
        t.reset(midnight - 60);
        t.online(false);
        t.sent(100);
        t.asked();
        t.unanswered();
        assert_eq!(t.first_to_ms.load(Ordering::Relaxed), 0);
        assert!(
            t.session(Some(("fd12::1".parse().unwrap(), "npub1x")), midnight)
                .is_none()
        );
        t.online(true);
        t.first_to_ms
            .store((midnight - 60) * 1000, Ordering::Relaxed);
        t.online(false);
        assert!(!t.over(midnight + 540, false), "offline");
        t.online(true);
        assert!(t.over(midnight + 540, false));
    }

    /// A question that got no answer waits a minute, then twice as long
    /// after each more in a row, an hour at most; an answer, or the next
    /// session, starts again.
    #[test]
    fn unanswered_questions_wait_longer_each_time() {
        let mut u = Unanswered::default();
        assert!(u.may_ask(0, 0));
        u.missed(1000, 0);
        assert!(!u.may_ask(1059, 0));
        assert!(u.may_ask(1060, 0));
        u.missed(1060, 0);
        assert!(!u.may_ask(1179, 0));
        assert!(u.may_ask(1180, 0), "two minutes");
        for _ in 0..40 {
            u.missed(2000, 0);
        }
        assert!(!u.may_ask(2000 + 3599, 0));
        assert!(u.may_ask(2000 + 3600, 0), "an hour at most");
        assert!(!u.may_ask(2000 + 59, 1));
        assert!(u.may_ask(2000 + 60, 1), "another session: a minute");
    }

    /// A session that reached nothing ends with its day, ten minutes after
    /// it first sent at least.
    #[test]
    fn an_unreached_session_ends_with_its_day() {
        let t = Tally::default();
        let midnight = (WALL / DAY + 1) * DAY;
        t.reset(midnight - 60);
        t.first_to_ms
            .store((midnight - 60) * 1000, Ordering::Relaxed);
        assert!(!t.over(midnight - 1, false));
        assert!(
            !t.over(midnight + 500, false),
            "ten minutes after it first sent"
        );
        assert!(t.over(midnight + 540, false));
        t.heard(1);
        assert!(!t.over(midnight + 540, false), "reached");
        assert!(t.over(midnight, true), "a long drop");
    }

    #[test]
    fn the_package_is_read_from_the_terms() {
        let terms = |package: &str| {
            format!(r#"{{"version":1,"you":{{"address":"fd99::2","package":{package}}}}}"#)
        };
        let live = terms(
            r#"{"id":"p0123456789abcdef","standing":"live","bytes_left":7,"until":1800086400,"members":1,"ipv4":true}"#,
        );
        assert_eq!(
            package_in(live.as_bytes()),
            Some(Package::Live {
                ipv4: true,
                id: Some("p0123456789abcdef".into()),
                until: Some(1_800_086_400)
            })
        );
        let seat = terms(r#"{"standing":"live","ipv4":false}"#);
        assert_eq!(package_in(seat.as_bytes()), Some(unnamed(false)));
        let unsaid = terms(r#"{"standing":"live"}"#);
        assert_eq!(
            package_in(unsaid.as_bytes()),
            Some(unnamed(true)),
            "as before the exit said it"
        );
        // A name or a date not as it should be is none; the standing stands.
        for odd in [
            r#"{"id":"p1","standing":"live","until":0}"#,
            r#"{"id":"P0123456789ABCDEF","standing":"live","until":-1}"#,
            r#"{"id":7,"standing":"live","until":"1800086400"}"#,
        ] {
            assert_eq!(
                package_in(terms(odd).as_bytes()),
                Some(unnamed(true)),
                "{odd}"
            );
        }
        assert_eq!(
            package_in(terms(r#"{"standing":"used-up"}"#).as_bytes()),
            Some(Package::NotLive)
        );
        // Paused: the exit paused, and the package is not over for it.
        let paused = terms(r#"{"id":"p0123456789abcdef","standing":"paused","until":1800086400}"#);
        assert_eq!(
            package_in(paused.as_bytes()),
            Some(Package::Paused {
                id: Some("p0123456789abcdef".into()),
                until: Some(1_800_086_400)
            })
        );
        assert_eq!(package_in(terms("null").as_bytes()), Some(Package::NotLive));
        assert_eq!(package_in(br#"{"version":1}"#), Some(Package::NotLive));
        for wrong in [
            &b"[]"[..],
            b"",
            b"{\"you\":{\"package\":{}}}",
            b"{\"you\":{\"package\":{\"standing\":1}}}",
        ] {
            assert_eq!(
                package_in(wrong),
                None,
                "{}",
                String::from_utf8_lossy(wrong)
            );
        }
        let odd_seat = terms(r#"{"standing":"live","ipv4":1}"#);
        assert_eq!(package_in(odd_seat.as_bytes()), None);
    }

    #[test]
    fn the_ping_is_whole() {
        let packet = echo_request(Ipv4Addr::new(100, 64, 1, 2), PING_TO, 7, 1);
        assert_eq!((packet.len(), packet[9], packet[20]), (36, 1, 8));
        assert_eq!(checksum(&packet[..20]), 0, "the header's");
        assert_eq!(checksum(&packet[20..]), 0, "the ICMP part's");
    }

    /// What the exit's payment service and the tunnel say, for the tests.
    struct Answers {
        package: Mutex<Option<Package>>,
        asked: AtomicU64,
        pings: AtomicU64,
        /// Something comes back when pinged, into this tally.
        echo: Option<Arc<Fake>>,
    }

    impl Ask for Answers {
        fn package(&self, _npub: &str, _exit: Ipv6Addr) -> Option<Package> {
            self.asked.fetch_add(1, Ordering::SeqCst);
            lock(&self.package).clone()
        }
        fn ping(&self) -> bool {
            self.pings.fetch_add(1, Ordering::SeqCst);
            if let Some(fake) = &self.echo {
                fake.record.tally.heard(64);
            }
            true
        }
    }

    /// A live package the exit names, carried over IPv4 or not.
    fn named(ipv4: bool) -> Package {
        Package::Live {
            ipv4,
            id: Some("p0123456789abcdef".into()),
            until: Some(WALL + 86_400),
        }
    }

    /// A live package the exit names not, as before it did.
    fn unnamed(ipv4: bool) -> Package {
        Package::Live {
            ipv4,
            id: None,
            until: None,
        }
    }

    fn answers(package: Option<Package>, echo: Option<Arc<Fake>>) -> Arc<Answers> {
        Arc::new(Answers {
            package: Mutex::new(package),
            asked: AtomicU64::new(0),
            pings: AtomicU64::new(0),
            echo,
        })
    }

    /// Until the question under way is answered.
    fn settle(asking: &Asking) {
        let since = Instant::now();
        while asking.busy.load(Ordering::SeqCst) && since.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// A stall is asked about once it is one, and again each minute it goes
    /// on; another stall at once.
    #[test]
    fn a_stall_is_asked_about_each_minute() {
        let base = Instant::now();
        assert_eq!(to_ask(None, None, at(base, 60)), None, "no stall");
        assert_eq!(to_ask(Some(base), None, at(base, 60)), Some(base));
        let answered = Some((base, at(base, 60)));
        assert_eq!(to_ask(Some(base), answered, at(base, 119)), None, "asked");
        assert_eq!(
            to_ask(Some(base), answered, at(base, 120)),
            Some(base),
            "a minute after"
        );
        assert_eq!(
            to_ask(
                Some(at(base, 130)),
                Some((base, at(base, 120))),
                at(base, 190)
            ),
            Some(at(base, 130)),
            "another"
        );
    }

    /// A time with nothing back that the exit said was unserved counts whole,
    /// from its start, as `active_secs` counts time; another does not.
    #[test]
    fn a_time_said_unserved_counts_from_its_start() {
        let t = Tally::default();
        let mut sampler = Sampler::default();
        let base = Instant::now();
        let send = |sampler: &mut Sampler, s: u64| {
            t.sent(100);
            t.sent(100);
            sampler.tick(&t, at(base, s), WALL + s);
        };
        sampler.tick(&t, at(base, 0), WALL);
        for s in (3..=60).step_by(3) {
            send(&mut sampler, s);
        }
        let since = sampler
            .stalled_long(at(base, 60))
            .expect("a minute of nothing back");
        assert_eq!(t.unserved_secs.load(Ordering::Relaxed), 0, "not said yet");
        *lock(&t.unserved_stall) = Some(since);
        send(&mut sampler, 63);
        assert_eq!(
            t.unserved_secs.load(Ordering::Relaxed),
            63,
            "from its start"
        );
        send(&mut sampler, 66);
        assert_eq!(t.unserved_secs.load(Ordering::Relaxed), 66);
        // Something back: it ends there.
        t.heard(1);
        sampler.tick(&t, at(base, 69), WALL + 69);
        assert_eq!(t.unserved_secs.load(Ordering::Relaxed), 66);
        // Another time with nothing back, not said to be unserved.
        for s in (72..=150).step_by(3) {
            send(&mut sampler, s);
        }
        assert_eq!(
            t.unserved_secs.load(Ordering::Relaxed),
            66,
            "the time said was another"
        );
        assert_eq!(t.active_secs.load(Ordering::Relaxed), 150);
        // Said, and the package's date past: nothing is owed then.
        *lock(&t.package) = Some(("p0123456789abcdef".into(), Some(WALL + 100)));
        *lock(&t.unserved_stall) = sampler.stalled_long(at(base, 150));
        send(&mut sampler, 153);
        assert_eq!(t.unserved_secs.load(Ordering::Relaxed), 66, "past its date");
    }

    /// A time with nothing back the exit said was paused counts toward
    /// `paused_secs` the same way, and not toward `unserved_secs`; one said
    /// unserved first, and then paused, is each from then on, and no second
    /// counts twice.
    #[test]
    fn a_time_said_paused_counts_apart() {
        let t = Tally::default();
        let mut sampler = Sampler::default();
        let base = Instant::now();
        let send = |sampler: &mut Sampler, s: u64| {
            t.sent(100);
            t.sent(100);
            sampler.tick(&t, at(base, s), WALL + s);
        };
        let n = |a: &AtomicU64| a.load(Ordering::Relaxed);
        sampler.tick(&t, at(base, 0), WALL);
        for s in (3..=60).step_by(3) {
            send(&mut sampler, s);
        }
        let since = sampler.stalled_long(at(base, 60)).unwrap();
        *lock(&t.unserved_stall) = Some(since);
        send(&mut sampler, 63);
        assert_eq!((n(&t.unserved_secs), n(&t.paused_secs)), (63, 0));
        // Said paused now: the pause's from then on.
        *lock(&t.unserved_stall) = None;
        *lock(&t.paused_stall) = Some(since);
        send(&mut sampler, 66);
        assert_eq!((n(&t.unserved_secs), n(&t.paused_secs)), (63, 3));
        // Past the package's date: paused all the same, its end moving.
        *lock(&t.package) = Some(("p0123456789abcdef".into(), Some(WALL + 50)));
        send(&mut sampler, 69);
        assert_eq!(n(&t.paused_secs), 6);
        // Something back: it ends there; the next, said paused, from its
        // start.
        t.heard(1);
        sampler.tick(&t, at(base, 72), WALL + 72);
        for s in (75..=138).step_by(3) {
            send(&mut sampler, s);
        }
        assert_eq!(n(&t.paused_secs), 6, "not said yet");
        *lock(&t.paused_stall) = sampler.stalled_long(at(base, 138));
        send(&mut sampler, 141);
        assert_eq!((n(&t.unserved_secs), n(&t.paused_secs)), (63, 6 + 69));
    }

    /// Paused, a package is paid and not over, the time with nothing back
    /// is not tried (no ping) and is the pause's: one pause for each time,
    /// however often it is said; the session's line says them.
    #[test]
    fn a_pause_is_neither_over_nor_unserved() {
        let dir = dir("paused");
        let fake = Fake::new(&dir);
        let switch: Arc<Fake> = fake.clone();
        let t = &fake.record.tally;
        let n = |a: &AtomicU64| a.load(Ordering::Relaxed);
        let stalls = || (*lock(&t.unserved_stall), *lock(&t.paused_stall));
        let exit: Ipv6Addr = "fd12::1".parse().unwrap();
        let base = Instant::now();
        let mut asking = Asking::new();
        asking.ping_wait = Duration::from_millis(300);
        let paused = Package::Paused { id: Some("p0123456789abcdef".into()), until: Some(WALL + 3600) };
        let answer = answers(Some(paused.clone()), None);
        let ask: Arc<dyn Ask> = answer.clone();
        t.sent(1);
        t.heard(1);
        asking.look(&switch, &ask, Some(base));
        settle(&asking);
        assert_eq!(answer.pings.load(Ordering::SeqCst), 0, "not tried");
        assert_eq!((n(&t.paid), n(&t.over), n(&t.unserved), n(&t.pauses)), (1, 0, 0, 1));
        assert_eq!(stalls(), (None, Some(base)));
        // Said unserved first, then paused: the pause's from then on, and
        // said again of the same time, still one pause.
        let epoch = t.epoch();
        let two = at(base, 90);
        note(&*fake, epoch, exit, &named(true), Some((WALL + 95, two)), None);
        assert_eq!(stalls(), (Some(two), None));
        note(&*fake, epoch, exit, &paused, None, Some(two));
        note(&*fake, epoch, exit, &paused, None, Some(two));
        assert_eq!((stalls(), n(&t.pauses), n(&t.over)), ((None, Some(two)), 2, 0));
        // Paused, with nothing back no longer: no time is the pause's.
        note(&*fake, epoch, exit, &paused, None, None);
        assert_eq!(stalls(), (None, None));
        t.paused_secs.store(300, Ordering::Relaxed);
        let line = t.session(Some((exit, "npub1exit")), WALL + 600).unwrap().line();
        assert!(line.contains(" pauses=2 paused_seconds=300"), "{line}");
        // Another package named, paused: the session ends there, and the
        // next counts its own.
        let other = Package::Paused { id: Some("p0000000000000001".into()), until: None };
        note(&*fake, epoch, exit, &other, None, Some(at(base, 200)));
        assert_eq!((n(&t.pauses), n(&t.paused_secs)), (1, 0), "the new session's own");
    }

    /// Paid once reached; unserved only where the package is live, carried
    /// over IPv4, and the ping gets nothing back; asked once a stall, and
    /// again a minute after no answer.
    #[test]
    fn served_as_paid_is_asked_and_noted() {
        let dir = dir("served");
        let fake = Fake::new(&dir);
        let switch: Arc<Fake> = fake.clone();
        let t = &fake.record.tally;
        let base = Instant::now();
        let mut asking = Asking::new();
        asking.ping_wait = Duration::from_millis(300);
        // Live, the ping unanswered: paid, then unserved.
        let live = answers(Some(named(true)), None);
        let ask: Arc<dyn Ask> = live.clone();
        t.sent(1);
        t.heard(1);
        asking.look(&switch, &ask, None);
        settle(&asking);
        assert_eq!(
            (
                t.paid.load(Ordering::Relaxed),
                t.unserved.load(Ordering::Relaxed)
            ),
            (1, 0)
        );
        asking.look(&switch, &ask, None);
        settle(&asking);
        assert_eq!(
            live.asked.load(Ordering::SeqCst),
            1,
            "paid is asked once a session"
        );
        asking.look(&switch, &ask, Some(base));
        settle(&asking);
        assert_eq!(live.pings.load(Ordering::SeqCst), 1);
        assert_ne!(t.unserved.load(Ordering::Relaxed), 0);
        assert_eq!(*lock(&t.unserved_stall), Some(base), "the time said");
        let session = fake
            .record
            .tally
            .session(Some(("fd12::1".parse().unwrap(), "npub1exit")), WALL + 60)
            .unwrap();
        assert!(session.unserved.is_some());
        assert_eq!(
            (session.package.as_deref(), session.until, session.over),
            (Some("p0123456789abcdef"), Some(WALL + 86_400), false)
        );
        // The next time with nothing back is asked about too.
        asking.look(&switch, &ask, Some(at(base, 70)));
        settle(&asking);
        assert_eq!(live.pings.load(Ordering::SeqCst), 2, "each time");
        assert_eq!(*lock(&t.unserved_stall), Some(at(base, 70)));
        // A new session: the ping answered is no unserved.
        t.reset(WALL + 100);
        let echoed = answers(Some(named(true)), Some(fake.clone()));
        let ask: Arc<dyn Ask> = echoed.clone();
        asking.look(&switch, &ask, Some(at(base, 100)));
        settle(&asking);
        assert_eq!(
            (
                echoed.pings.load(Ordering::SeqCst),
                t.unserved.load(Ordering::Relaxed)
            ),
            (1, 0)
        );
        // The same stall is not asked about again.
        asking.look(&switch, &ask, Some(at(base, 100)));
        settle(&asking);
        assert_eq!(echoed.asked.load(Ordering::SeqCst), 1);
        // No IPv4 seat: not pinged, never unserved.
        let seat = answers(Some(named(false)), None);
        let ask: Arc<dyn Ask> = seat.clone();
        asking.look(&switch, &ask, Some(at(base, 200)));
        settle(&asking);
        assert_eq!(
            (
                seat.pings.load(Ordering::SeqCst),
                t.unserved.load(Ordering::Relaxed)
            ),
            (0, 0)
        );
        // Not live: not pinged, and the package named is over.
        let over = answers(Some(Package::NotLive), None);
        let ask: Arc<dyn Ask> = over.clone();
        asking.look(&switch, &ask, Some(at(base, 300)));
        settle(&asking);
        assert_eq!(
            (
                over.pings.load(Ordering::SeqCst),
                t.unserved.load(Ordering::Relaxed),
                t.over.load(Ordering::Relaxed)
            ),
            (0, 0, 1)
        );
        // No answer: not asked again within a minute.
        let silent = answers(None, None);
        let ask: Arc<dyn Ask> = silent.clone();
        asking.look(&switch, &ask, Some(at(base, 400)));
        settle(&asking);
        asking.look(&switch, &ask, Some(at(base, 400)));
        settle(&asking);
        assert_eq!(silent.asked.load(Ordering::SeqCst), 1);
        lock(&asking.unanswered).at -= 61;
        asking.look(&switch, &ask, Some(at(base, 400)));
        settle(&asking);
        assert_eq!(silent.asked.load(Ordering::SeqCst), 2, "a minute later");
        lock(&asking.unanswered).at -= 61;
        asking.look(&switch, &ask, Some(at(base, 400)));
        settle(&asking);
        assert_eq!(
            silent.asked.load(Ordering::SeqCst),
            2,
            "two minutes after the second"
        );
        lock(&asking.unanswered).at -= 60;
        asking.look(&switch, &ask, Some(at(base, 400)));
        settle(&asking);
        assert_eq!(silent.asked.load(Ordering::SeqCst), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An answer goes into the session it was asked in, and no other.
    #[test]
    fn an_answer_goes_into_its_own_session() {
        let dir = dir("own");
        let fake = Fake::new(&dir);
        let t = &fake.record.tally;
        let exit: Ipv6Addr = "fd12::1".parse().unwrap();
        let epoch = t.epoch();
        let since = Instant::now();
        note(&*fake, epoch, exit, &named(true), Some((WALL + 5, since)), None);
        assert_eq!(
            (
                t.paid.load(Ordering::Relaxed),
                t.unserved.load(Ordering::Relaxed),
                lock(&t.package).is_some(),
                *lock(&t.unserved_stall)
            ),
            (1, WALL + 5, true, Some(since))
        );
        // Not live: over, and what goes unserved from then on is not
        // counted; live again, as after a top-up, named or not: not.
        note(&*fake, epoch, exit, &Package::NotLive, None, None);
        assert_eq!(
            (t.over.load(Ordering::Relaxed), *lock(&t.unserved_stall)),
            (1, None)
        );
        note(&*fake, epoch, exit, &unnamed(true), None, None);
        assert_eq!(t.over.load(Ordering::Relaxed), 0, "live, though unnamed");
        note(&*fake, epoch, exit, &Package::NotLive, None, None);
        note(&*fake, epoch, exit, &named(true), None, None);
        assert_eq!(t.over.load(Ordering::Relaxed), 0);
        // Another package named: the session ends there, the one before's,
        // into the history, and the next is the new one's.
        t.sent(1);
        t.active_secs.store(900, Ordering::Relaxed);
        let other = Package::Live {
            ipv4: true,
            id: Some("pfedcba9876543210".into()),
            until: None,
        };
        note(&*fake, epoch, exit, &other, Some((WALL + 9, since)), None);
        let ended = lock(&fake.record.done).last().map(|line| line.text.clone());
        let ended = ended.expect("the session before, in the history");
        for word in [
            " seconds=900 ",
            " unserved=1800000005 ",
            " package=p0123456789abcdef ",
        ] {
            assert!(ended.contains(word), "{word}: {ended}");
        }
        assert_eq!(t.epoch(), epoch + 1);
        assert_eq!(
            lock(&t.package).clone(),
            Some(("pfedcba9876543210".to_string(), None))
        );
        assert_eq!(
            (
                t.paid.load(Ordering::Relaxed),
                t.unserved.load(Ordering::Relaxed),
                t.active_secs.load(Ordering::Relaxed)
            ),
            (1, WALL + 9, 0)
        );
        let epoch = t.epoch();
        t.reset(WALL + 10);
        note(&*fake, epoch, exit, &named(true), Some((WALL + 20, since)), None);
        assert_eq!(
            (
                t.paid.load(Ordering::Relaxed),
                t.unserved.load(Ordering::Relaxed),
                lock(&t.package).is_some(),
                *lock(&t.unserved_stall)
            ),
            (0, 0, false, None)
        );
        note(
            &*fake,
            t.epoch(),
            "fd12::2".parse().unwrap(),
            &named(true),
            Some((WALL + 20, since)),
            None,
        );
        assert_eq!(t.unserved.load(Ordering::Relaxed), 0, "another exit");
        // Not live, no package named before: nothing is over.
        note(&*fake, t.epoch(), exit, &Package::NotLive, None, None);
        assert_eq!(t.over.load(Ordering::Relaxed), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The recorder: no looks while no exit is selected; a stop wakes it.
    #[test]
    fn the_recorder_stops_when_woken() {
        let dir = dir("recorder");
        let fake = Fake::new(&dir);
        *lock(&fake.exit) = None;
        let running = Arc::new(AtomicBool::new(true));
        let ask: Arc<dyn Ask> = answers(None, None);
        let handle = spawn(fake.clone(), ask, Box::new(|| true), running.clone()).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        running.store(false, Ordering::Relaxed);
        fake.record.wake();
        let since = Instant::now();
        handle.join().unwrap();
        assert!(since.elapsed() < Duration::from_secs(1));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
