//! A fair share of a full uplink (docs/selling-internet.md, *Limits*).
//!
//! The phone's TCP stack shares a full uplink by connection: a buyer with
//! eight gets eight times what one with one gets. Here, where there is not
//! enough for all, no buyer gets more than a common level, each way; what
//! one does not use, the others may.
//!
//! Nothing says when the uplink is full, or how much it carries (on a
//! mobile network that changes all the time), so it is found out by giving.
//! It is looked at twice a second, where two buyers or more are active:
//!
//! - Nobody is held at first. Now and then the one that moves the most is
//!   held a little below that, for a moment. Where another then moves more,
//!   the uplink was full, and it is shared; where not, nobody is held.
//! - Shared, all are held to one level: what the uplink carries, less what
//!   those below the level move and some more for them to grow, in equal
//!   parts. A little more is tried again and again, as long as it is used.
//! - A slow uplink keeps what it cannot carry yet in a long buffer, a second
//!   of it and more, and there nobody comes to move more within a moment.
//!   But all that is sent over it is late then: where two buyers or more are,
//!   all that send something, it is full, and shared at once. As long as they
//!   are, less is given than it carries, till the buffer is empty: it carries
//!   no less for that. Where they stay late all the same, the uplink is not
//!   why, and that is not looked at for a while.
//! - Where nobody comes up to the level any more, the uplink is not full, or
//!   carries less than it did: it is looked at anew.

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::os::fd::RawFd;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use tokio::sync::Notify;
use tokio::time::Instant;

use super::lock;

/// How often the shares are looked at again.
const TICK: Duration = Duration::from_millis(500);
/// Nobody is held to less, in bytes a second: a call is left alone.
const FLOOR: f64 = 65536.0;
/// Less than this in a second is no part in it.
const ACTIVE: f64 = 8192.0;
/// The part of what the uplink carries that is given: a little less, so that
/// none has to fight another's connections for its own.
const GIVEN: f64 = 0.98;
/// One below the level is left so much times what it moves to grow, and so
/// much where it does grow, by this part in a tick.
const LEFT: f64 = 1.2;
const LEFT_GROWING: f64 = 2.0;
const GREW: f64 = 1.05;
/// One comes up to the level where it waited, and moved this part of it.
const USED: f64 = 0.9;
/// One that did and now moves less than this part does not get its own.
const FAILED: f64 = 0.8;
/// For so many ticks after it did, it is taken to want its part.
const WANTS: u32 = 6;
/// Where more is given and one has less than this part of what it had, while
/// all together have not so much more, the others took it: the uplink is full.
const LOST: f64 = 0.85;
const RISEN: f64 = 1.05;
/// Where less than this part of what the uplink carried is moved, it stands
/// still (the phone goes from one cell to the next), which tells nothing.
const STILL: f64 = 0.1;
/// Whether the uplink is full is tried for so many ticks at the most; it is
/// where the others together move more by this part of what the most gave up.
const TRY: u32 = 7;
const GAINED: f64 = 0.5;
/// Not tried where all have an equal part, or this many times that at the
/// most, and one part in so many at the least.
const UNEQUAL: f64 = 1.15;
/// So much of what is moved is left free for that, but no more than this part
/// of what the one held has.
const ROOM: f64 = 0.15;
const GIVES: f64 = 0.3;
/// And for so many ticks after, while one below the level still grows.
const SETTLE: u32 = 10;
/// Connections are late by so many seconds more than they need where the
/// uplink's buffer is full; for so many ticks, to be taken for that.
const LATE: f64 = 0.25;
const LATE_FOR: u32 = 2;
/// Where they were, and now none of them is by more than this, the uplink
/// carries more than is given.
const EASY: f64 = 0.1;
/// A connection that was begun as the buffer was full never saw how little
/// it needs: no more than so many seconds beyond the quickest one of all.
const FARTHER: f64 = 0.1;
/// The part of what the uplink carries that is given meanwhile; and where it
/// is still late after so many ticks, it carries this part of that.
const EMPTIES: f64 = 0.7;
const STILL_LATE: u32 = 10;
const CARRIES_LESS: f64 = 0.85;
/// How late the least late is must come down to this part of what it was in
/// that time. Where it does not twice, they are late for another reason, as
/// the servers are far off or busy: that says nothing for so many ticks.
const LESS_LATE: f64 = 0.9;
const NOT_LESS_MOST: u32 = 2;
const LATE_ELSEWHERE: u32 = 240;
/// Where they are still late after so many ticks, or late again and again,
/// nobody is held for so many: where no more goes through then, and all are
/// much later soon, it is the uplink after all.
const LATE_MOST: u32 = 60;
const LATE_LOOK: u32 = 8;
/// A connection says how late all are where its server was heard from in so
/// many milliseconds.
const HEARD: u32 = 2000;
/// First after so many ticks, then after twice as many each time, up to so
/// many.
const AGAIN: u32 = 2;
const AGAIN_MOST: u32 = 40;
/// How much more is given at first where all of it is used, twice that each
/// tick up to so much; and for how many ticks no more after that failed,
/// twice as many where it fails again, up to so many.
const MORE: f64 = 0.04;
const MORE_MOST: f64 = 0.5;
const REST: u32 = 3;
const REST_MOST: u32 = 12;
/// Where one of two stands still, the other is held for so many ticks more:
/// its connection may be on its way back, and would not get there beside one
/// that takes everything.
const ALONE: u32 = 10;
/// The least that is more given where it is seen that there is room.
const MORE_EASY: f64 = 0.16;
/// After so many ticks in which nobody comes up to the level it is no use.
const UNUSED: u32 = 3;
/// A held buyer may move this much of a second's at once, or [`LEAST`].
const BURST: f64 = 0.1;
const LEAST: f64 = 16384.0;
/// The part of a held buyer's that its datagrams may take while a stream
/// waits; that waits within so long after it did.
const DATAGRAMS: f64 = 0.75;
const WAITS: Duration = Duration::from_millis(200);
/// What waits for its share looks again after so many seconds, as that may
/// have grown.
const LOOK: f64 = 0.05;

/// What a buyer is held to, one way.
struct Held {
    /// Bytes in a second; none: not held.
    to: Option<f64>,
    /// What it may move now, and of that in datagrams; below 0, what it
    /// moved beyond that.
    left: f64,
    datagrams: f64,
    at: Instant,
    /// When a stream waited last.
    stream: Option<Instant>,
}

/// One buyer's traffic, one way.
pub struct Meter {
    moved: AtomicU64,
    /// What came or went over the uplink, some of which the phone's own
    /// buffers hold.
    linked: AtomicI64,
    waited: AtomicBool,
    held: Mutex<Held>,
    /// The streams that wait, in order.
    turn: tokio::sync::Mutex<()>,
}

impl Meter {
    fn new() -> Meter {
        let held = Held { to: None, left: 0.0, datagrams: 0.0, at: Instant::now(), stream: None };
        Meter {
            moved: AtomicU64::new(0),
            linked: AtomicI64::new(0),
            waited: AtomicBool::new(false),
            held: Mutex::new(held),
            turn: tokio::sync::Mutex::new(()),
        }
    }

    /// `linked` bytes came or went over the uplink.
    pub fn linked(&self, linked: i64) {
        self.linked.fetch_add(linked, Ordering::Relaxed);
    }

    /// Take `bytes` of the share; where there is nothing left of it, how many
    /// seconds till there may be.
    fn take(&self, bytes: usize, datagram: bool) -> Result<(), f64> {
        let mut held = lock(&self.held);
        if let Some(to) = held.to {
            let now = Instant::now();
            let more = to * (now - held.at).as_secs_f64();
            let burst = (to * BURST).max(LEAST);
            held.left = (held.left + more).min(burst);
            held.datagrams = (held.datagrams + more * DATAGRAMS).min(burst);
            held.at = now;
            let waits = held.stream.is_some_and(|at| now - at < WAITS);
            let left = if datagram && waits { held.datagrams } else { held.left };
            if left <= 0.0 {
                if !datagram {
                    held.stream = Some(now);
                }
                self.waited.store(true, Ordering::Relaxed);
                return Err(((1.0 - left) / to).min(LOOK));
            }
            held.left -= bytes as f64;
            if datagram && waits {
                held.datagrams -= bytes as f64;
            }
        }
        self.moved.fetch_add(bytes as u64, Ordering::Relaxed);
        Ok(())
    }

    /// Whether a datagram of `bytes` may go; then it is counted.
    pub fn datagram(&self, bytes: usize) -> bool {
        self.take(bytes, true).is_ok()
    }

    /// Done once `bytes` of a stream may go: who came first, first.
    pub async fn stream(&self, bytes: usize) {
        let _turn = self.turn.lock().await;
        while let Err(wait) = self.take(bytes, false) {
            tokio::time::sleep(Duration::from_secs_f64(wait)).await;
        }
    }

    pub fn is_held(&self) -> bool {
        lock(&self.held).to.is_some()
    }

    pub(super) fn hold(&self, to: Option<f64>) {
        let mut held = lock(&self.held);
        if held.to.is_none() {
            (held.left, held.datagrams, held.at) = (0.0, LEAST, Instant::now());
        }
        held.to = to;
    }
}

/// A TCP connection, and what it sends up.
struct Sends {
    account: String,
    /// The phone's address in it: another one is another network.
    from: IpAddr,
    /// How long its packets need to the server and back, in seconds, where
    /// that was seen.
    needs: Option<f64>,
    /// That is taken from another one's, as the buffer was full.
    taken: bool,
    /// What it sent in all, in bytes, and of late.
    sent: u64,
    lately: u64,
}

/// The TCP connections of all buyers.
#[derive(Default)]
struct Connections {
    open: HashMap<RawFd, Sends>,
    /// The quickest round trip from each of the phone's addresses.
    quickest: HashMap<IpAddr, f64>,
    /// The phone's addresses of late. One it had not: it may be on another
    /// network.
    seen: Vec<IpAddr>,
    moved: bool,
}

impl Connections {
    /// One was begun just now, at `at`.
    fn begun(&mut self, at: RawFd, account: &str, from: IpAddr) {
        // The round trip of its beginning. TCP itself forgets the least one
        // after some minutes.
        let Some(trip) = Trip::of(at) else { return };
        let most = self.most(from);
        let (needs, taken) = (trip.least.min(most), trip.least > most);
        if !self.seen.contains(&from) {
            self.moved = true;
            self.seen.truncate(3);
            self.seen.insert(0, from);
        }
        if trip.least < f64::MAX {
            let quickest = self.quickest.entry(from).or_insert(needs);
            *quickest = quickest.min(needs);
        }
        let needs = (trip.least < f64::MAX).then_some(needs);
        self.open.insert(at, Sends { account: account.to_string(), from, needs, taken, sent: trip.sent, lately: 0 });
    }

    /// What one that is begun now may need at the most: where another is late,
    /// the buffer is full, and a long round trip says nothing of the server.
    fn most(&self, from: IpAddr) -> f64 {
        let late = self.open.iter().filter(|(at, sends)| {
            let now = Trip::of(**at).filter(|trip| trip.heard).and_then(|trip| trip.now);
            // One whose need is taken may only be farther off than that.
            let late = if sends.taken { 2.0 * LATE } else { LATE };
            now.zip(sends.needs).is_some_and(|(now, needs)| now - needs >= late)
        });
        // Also one from another address: IPv4 and IPv6 go over one uplink.
        let quickest = late.filter_map(|(_, sends)| self.quickest.get(&sends.from)).copied().fold(f64::MAX, f64::min);
        if quickest < f64::MAX { quickest.min(self.quickest.get(&from).copied().unwrap_or(f64::MAX)) + FARTHER } else { f64::MAX }
    }

    /// That all are late is not the uplink's doing: what was taken is not what
    /// they need.
    fn trust(&mut self) {
        for (at, sends) in self.open.iter_mut().filter(|(_, sends)| sends.taken) {
            if let Some(trip) = Trip::of(*at).filter(|trip| trip.least < f64::MAX) {
                (sends.needs, sends.taken) = (Some(trip.least), false);
            }
        }
    }

    /// The one at `at` is over. What was seen from an address is forgotten with
    /// its last connection: it may be used on another network next.
    fn ended(&mut self, at: RawFd) {
        self.open.remove(&at);
        self.quickest.retain(|from, _| self.open.values().any(|sends| sends.from == *from));
    }

    /// Look at what each sends from now on.
    fn start(&mut self) {
        for (at, sends) in &mut self.open {
            sends.lately = 0;
            if let Some(trip) = Trip::of(*at) {
                sends.sent = trip.sent;
            }
        }
    }

    /// How late each buyer is that sends something: the connection of its
    /// that sends the most.
    fn lates(&mut self) -> HashMap<String, f64> {
        let mut most: HashMap<&str, (u64, f64)> = HashMap::new();
        let mut waiting: HashSet<&str> = HashSet::new();
        let mut all: HashMap<&str, u64> = HashMap::new();
        for (at, sends) in &mut self.open {
            let Some(trip) = Trip::of(*at) else { continue };
            sends.lately = sends.lately / 2 + trip.sent.saturating_sub(sends.sent);
            sends.sent = trip.sent;
            *all.entry(&sends.account).or_default() += sends.lately;
            if trip.waits {
                waiting.insert(&sends.account);
            }
            // Its beginning may have said nothing, as it was sent twice.
            let needs = sends.needs.unwrap_or_else(|| {
                sends.taken = true;
                self.quickest.get(&sends.from).map_or(f64::MAX, |quickest| quickest + FARTHER)
            });
            let needs = needs.min(trip.least);
            if needs == f64::MAX {
                continue;
            }
            sends.needs = Some(needs);
            if let Some(quickest) = self.quickest.get_mut(&sends.from) {
                *quickest = quickest.min(needs);
            }
            if let Some(now) = trip.now.filter(|_| sends.lately > 0) {
                let this = (sends.lately, now - needs);
                let of = most.entry(&sends.account).or_insert(this);
                if this.0 > of.0 {
                    *of = this;
                }
            }
        }
        // One that sends little, and has no more to send, does not need a part.
        most.retain(|account, _| all[account] as f64 >= ACTIVE || waiting.contains(account));
        most.into_iter().map(|(account, (_, late))| (account.to_string(), late)).collect()
    }
}

/// How long a TCP connection's packets take to the server and back, in
/// seconds.
struct Trip {
    /// The least in the last minutes.
    least: f64,
    /// Now, where something it sent is under way.
    now: Option<f64>,
    /// The server was heard from lately.
    heard: bool,
    /// More is to be sent, which the uplink did not take yet.
    waits: bool,
    /// What it sent in all, in bytes, as far as the server has it.
    sent: u64,
}

impl Trip {
    fn of(at: RawFd) -> Option<Trip> {
        // `struct tcp_info` up to `tcpi_min_rtt`.
        let mut info = [0u32; 38];
        let mut size = std::mem::size_of_val(&info) as libc::socklen_t;
        // SAFETY: `info` is there for the call, of the size it says.
        let got =
            unsafe { libc::getsockopt(at, libc::IPPROTO_TCP, libc::TCP_INFO, info.as_mut_ptr().cast(), &mut size) };
        if got != 0 || (size as usize) < std::mem::size_of_val(&info) {
            return None;
        }
        // `tcpi_bytes_acked`, of 64 bits.
        let [a, b, c, d] = info[30].to_ne_bytes();
        let [e, f, g, h] = info[31].to_ne_bytes();
        let sent = u64::from_ne_bytes([a, b, c, d, e, f, g, h]);
        let seconds = |micros: u32| f64::from(micros) / 1e6;
        // `tcpi_min_rtt`: not known where nothing was acknowledged so far.
        let least = if info[37] == u32::MAX { f64::MAX } else { seconds(info[37]) };
        // `tcpi_unacked` and `tcpi_rtt`.
        let now = (info[6] > 0 && info[17] > 0).then(|| seconds(info[17]));
        // `tcpi_last_ack_recv` and `tcpi_notsent_bytes`.
        Some(Trip { least, now, heard: info[14] < HEARD, waits: info[36] > 0, sent })
    }
}

/// A buyer's TCP connection, looked at till this is dropped: before the
/// socket is closed.
pub struct Connection<'a> {
    of: &'a Meters,
    at: RawFd,
}

impl Drop for Connection<'_> {
    fn drop(&mut self) {
        lock(&self.of.connections).ended(self.at);
    }
}

/// What a buyer moved in a tick, in bytes a second, what of its came or went
/// over the uplink, and whether it waited for its share.
struct Moved {
    account: String,
    rate: f64,
    linked: f64,
    waited: bool,
    /// How late it is ([`Connections::lates`]).
    late: Option<f64>,
}

/// What is known of a buyer, one way.
#[derive(Default)]
struct Known {
    /// Bytes in a second, evened out over a few ticks.
    rate: f64,
    /// That as a try began, or as more was given.
    before: f64,
    grows: bool,
    /// It comes up to the level.
    used: bool,
    /// It did lately: for so many ticks more it is taken to want that.
    wants: u32,
    /// It did, and does not get that now, for so many ticks.
    failed: u32,
    /// It is late.
    late: bool,
}

/// Where the sharing is.
#[derive(Clone, Copy)]
enum Step {
    /// Nobody is held, for so many ticks more.
    Free(u32),
    /// Whether the uplink is full is tried, for so many ticks more.
    Trying(u32),
    /// It is, and all are held to the level.
    Shared,
}

/// What is known of all, one way.
struct Shared {
    known: HashMap<String, Known>,
    step: Step,
    /// After how many ticks it is tried again the next time.
    again: u32,
    /// What came and went over the uplink in the last tick.
    last: f64,
    /// What it carries, as far as was seen.
    carries: f64,
    level: f64,
    /// How much more is given next, or for how many ticks no more is.
    more: f64,
    rest: u32,
    rest_next: u32,
    /// What was moved before more was given.
    before: f64,
    settle: u32,
    /// Who is held in a try.
    tried: String,
    gives: f64,
    /// For how many ticks nobody came up to the level.
    unused: u32,
    /// For how many ticks the connections of all were late.
    late: u32,
    /// For how many ticks they were since it is shared; how late the least
    /// late was as that was looked at, and how often it had not become less.
    full: u32,
    was_late: f64,
    most_late: f64,
    not_less: u32,
    /// What went through as they were first.
    went: f64,
    /// What it carried before, where a try said that it is full.
    tried_full: bool,
    carried: f64,
    /// For how many ticks more that says nothing.
    elsewhere: u32,
    /// That is to see whether they are so late then.
    looks: Option<f64>,
    /// For how many ticks they were since they were in time.
    spent: u32,
    /// The uplink has a long buffer: it is shared since they were.
    long: bool,
    /// For how many ticks they were neither that nor late.
    between: u32,
    /// One of them is late.
    one_late: bool,
    /// How late the least late is.
    least_late: f64,
    /// None of them is late.
    easy: bool,
    /// For how many ticks no two were active.
    alone: u32,
}

impl Default for Shared {
    fn default() -> Shared {
        Shared {
            known: HashMap::new(),
            step: Step::Free(AGAIN),
            again: AGAIN,
            last: 0.0,
            carries: 0.0,
            level: 0.0,
            more: MORE,
            rest: 0,
            rest_next: REST,
            before: 0.0,
            settle: 0,
            tried: String::new(),
            gives: 0.0,
            unused: 0,
            late: 0,
            full: 0,
            was_late: 0.0,
            most_late: 0.0,
            not_less: 0,
            went: 0.0,
            tried_full: false,
            carried: 0.0,
            elsewhere: 0,
            looks: None,
            spent: 0,
            long: false,
            between: 0,
            one_late: false,
            least_late: 0.0,
            easy: false,
            alone: 0,
        }
    }
}

impl Shared {
    /// What each is held to, if it is, after a tick in which they `moved`
    /// that.
    fn share(&mut self, moved: &[Moved]) -> HashMap<String, f64> {
        self.known.retain(|account, _| moved.iter().any(|of| of.account == *account));
        let last = moved.iter().map(|of| of.linked).sum::<f64>().max(0.0);
        let now = (self.last + last) / 2.0;
        self.last = last;
        let mut joined = false;
        for of in moved {
            let known = self.known.entry(of.account.clone()).or_default();
            let before = known.rate;
            known.rate = (before + of.linked.max(0.0)) / 2.0;
            joined |= before < ACTIVE && known.rate >= ACTIVE;
            known.grows = of.linked > before * GREW;
            let used = of.waited && of.rate >= USED * self.level;
            // One on its way back, after the uplink stood still, does not.
            known.late = of.late.is_some_and(|late| late >= LATE);
            let fails = !known.grows && !used && known.wants > 0 && of.rate < FAILED * self.level;
            known.failed = if fails { known.failed + 1 } else { 0 };
            known.used = used;
            known.wants = if used { WANTS } else { known.wants.saturating_sub(1) };
            if self.long && !used && of.late.is_none() && of.linked < ACTIVE {
                // Nothing of it is under way: it has stopped.
                (known.wants, known.failed) = (0, 0);
            }
        }
        if joined {
            self.again = AGAIN;
        }
        // One that is late moves next to nothing, and wants to all the same.
        // One that is not, and sends next to nothing, says nothing: its round
        // trips are of before.
        let says = |of: &&Moved| self.known[&of.account].rate >= ACTIVE || self.known[&of.account].late;
        let lates: Vec<f64> = moved.iter().filter(says).filter_map(|of| of.late).collect();
        self.elsewhere = self.elsewhere.saturating_sub(1);
        // Once they are, till the buffer is empty.
        let least = if self.late >= LATE_FOR || self.full > 0 { EASY } else { LATE };
        if let Some(late) = self.looks.filter(|_| self.elsewhere == 0) {
            self.looks = None;
            let latest = lates.iter().copied().fold(f64::MAX, f64::min);
            if lates.len() > 1 && (latest < late || now > self.went / USED) {
                self.elsewhere = LATE_ELSEWHERE;
            }
        }
        let late = self.elsewhere == 0 && lates.len() > 1 && lates.iter().all(|late| *late >= least);
        self.one_late = lates.iter().any(|late| *late >= LATE);
        self.late = if late { self.late + 1 } else { 0 };
        self.least_late = lates.iter().copied().fold(f64::MAX, f64::min);
        self.easy = !lates.is_empty() && lates.iter().all(|late| *late < EASY);
        if self.easy {
            self.spent = 0;
        }
        let alone = !late && self.known.values().filter(|known| known.rate >= ACTIVE).count() < 2;
        self.alone = if alone { self.alone + 1 } else { 0 };
        let waits = self.long && matches!(self.step, Step::Shared) && self.known.len() > 1 && self.alone < ALONE;
        if alone && !waits {
            self.spent = 0;
            self.step = Step::Free(AGAIN);
            return HashMap::new();
        }
        self.step = match self.step {
            // Not as it goes on after it stood still.
            Step::Free(_) | Step::Trying(_)
                if self.late >= LATE_FOR && now >= ACTIVE && last > now / 2.0 && last < now * 1.5 =>
            {
                self.start(now)
            }
            // All are let go, to see how late they are then.
            Step::Free(_) if self.looks.is_some() => Step::Free(0),
            Step::Free(left) if left > 0 => Step::Free(if joined { left.min(AGAIN) } else { left - 1 }),
            // What still grows is not all the uplink carries, nor what falls
            // away.
            Step::Free(_) if last < ACTIVE || last < now / 2.0 => Step::Free(0),
            Step::Free(_) if self.known.get(&self.most()).is_some_and(|known| known.grows) => Step::Free(0),
            Step::Free(_) => self.start(now),
            // Who came or went meanwhile would be taken for what was gained.
            Step::Trying(_) if joined || !self.known.contains_key(&self.tried) => Step::Free(AGAIN),
            Step::Trying(left) => {
                let most = &self.known[&self.tried];
                let gave = (most.before - most.rate).max(self.gives / 2.0);
                let others = self.known.iter().filter(|(account, _)| **account != self.tried);
                let gained: f64 = others.map(|(_, known)| known.rate - known.before).sum();
                if gained > (gave * GAINED).max(ACTIVE) {
                    (self.more, self.rest, self.rest_next, self.unused) = (MORE, REST, REST, 0);
                    self.settle = SETTLE;
                    (self.tried_full, self.before) = (true, now);
                    Step::Shared
                } else if left > 0 {
                    Step::Trying(left - 1)
                } else {
                    let again = self.again;
                    self.again = (again * 2).min(AGAIN_MOST);
                    Step::Free(again)
                }
            }
            Step::Shared => self.look(now),
        };
        if !matches!(self.step, Step::Shared) {
            self.full = 0;
        }
        self.level = match self.step {
            Step::Free(_) => return HashMap::new(),
            Step::Trying(_) => (self.known[&self.tried].before - self.gives).max(FLOOR),
            Step::Shared => self.divide().max(FLOOR),
        };
        let trying = matches!(self.step, Step::Trying(_));
        let held = self.known.keys().filter(|account| !trying || **account == self.tried);
        held.map(|account| (account.clone(), self.level)).collect()
    }

    /// Start to try whether the uplink is full, `now` being moved.
    fn start(&mut self, now: f64) -> Step {
        self.known.values_mut().for_each(|known| {
            *known = Known {
                rate: known.rate,
                before: known.rate,
                grows: known.grows,
                late: known.late,
                ..Known::default()
            };
        });
        self.carries = self.at_least(now);
        self.long &= self.one_late;
        self.tried = self.most();
        // One that is late and moves next to nothing has not its part.
        let full = self.late >= LATE_FOR;
        let counts = |known: &&Known| known.rate >= ACTIVE || full && known.late;
        let rates = || self.known.values().filter(counts).map(|known| known.rate);
        let equal = rates().sum::<f64>() / rates().count().max(1) as f64;
        if rates().all(|rate| rate < UNEQUAL * equal && rate > equal / UNEQUAL) {
            return Step::Free(AGAIN);
        }
        if full {
            (self.tried_full, self.before) = (false, now);
            (self.full, self.not_less, self.went) = (1, 0, now);
            (self.was_late, self.most_late) = (self.least_late, self.least_late);
            (self.more, self.rest, self.rest_next, self.unused, self.settle) = (MORE, REST, REST, 0, 0);
            self.long = true;
            return Step::Shared;
        }
        self.gives = (ROOM * self.carries).min(GIVES * self.known[&self.tried].rate);
        Step::Trying(TRY)
    }

    /// What the uplink carries, `now` being moved: at the least what nobody
    /// is held below.
    fn at_least(&self, now: f64) -> f64 {
        let moving = self.known.values().filter(|known| known.rate >= ACTIVE || known.late).count();
        now.max(FLOOR * moving as f64 / (1.0 - ROOM))
    }

    /// Who moves the most.
    fn most(&self) -> String {
        let most = self.known.iter().max_by(|a, b| a.1.rate.total_cmp(&b.1.rate));
        most.map(|(account, _)| account.clone()).unwrap_or_default()
    }

    /// See what became of the last level, and what the uplink carries.
    fn look(&mut self, now: f64) -> Step {
        self.full = if self.late >= if self.long { 1 } else { LATE_FOR } { self.full + 1 } else { 0 };
        if self.full > 0 && now >= STILL * self.carries {
            if self.full == 1 {
                self.carried = self.carries;
                // What was moved meanwhile went into the buffer.
                let before = if self.long || self.rest == 0 && self.more > MORE { self.before } else { now };
                self.carries = self.at_least(before.min(self.carries));
                (self.not_less, self.went, self.before) = (0, self.carries, self.carries);
                (self.was_late, self.most_late) = (self.least_late, self.least_late);
            } else if !self.known.values().any(|known| known.used)
                || self.full > LATE_FOR + 1 && now < USED * EMPTIES * self.carries
            {
                // Not even what is given is moved: that is what it carries.
                // More was moved as the buffer filled, or it has got slower.
                let carries = self.at_least(now.min(self.carries));
                if carries < self.carries / RISEN {
                    // From now on less is given than it carries.
                    self.not_less = 0;
                    (self.was_late, self.most_late) = (self.least_late, self.least_late);
                }
                self.carries = carries;
                self.went = self.went.min(now);
            }
            self.spent += 1;
            let look = self.full.is_multiple_of(STILL_LATE) || self.spent >= LATE_MOST;
            if look && self.least_late < LATE && self.spent < LATE_MOST {
                // Hardly late any more: the buffer is as good as empty.
                (self.late, self.full, self.not_less) = (0, 0, 0);
            } else if look {
                let less = self.least_late < LESS_LATE * self.was_late;
                // Later than ever: more is given than it carries, by far.
                let more = self.least_late * LESS_LATE > self.most_late;
                self.not_less = if less || more { 0 } else { self.not_less + 1 };
                if less || more {
                    self.was_late = self.least_late;
                }
                self.most_late = self.most_late.max(self.least_late);
                // The least that each has may be all it carries: then the
                // buffer stays full, as much goes through as before, and
                // they have equal parts all the same.
                let as_before = now >= USED * self.went && now <= self.went / USED;
                let least = self.level <= FLOOR && as_before;
                if self.not_less >= NOT_LESS_MOST && !least || self.spent >= LATE_MOST {
                    (self.late, self.long, self.again) = (0, false, AGAIN);
                    let sure = self.not_less >= NOT_LESS_MOST && !least;
                    self.elsewhere = if sure { LATE_ELSEWHERE } else { LATE_LOOK };
                    // Where the buffer was not emptied, it is no fuller then.
                    let later = if least { 0.0 } else { self.least_late + LATE };
                    self.looks = (!sure).then_some(later.max(2.0 * LATE));
                    (self.full, self.spent) = (0, 0);
                    if self.tried_full {
                        self.carries = self.carried;
                        return Step::Shared;
                    }
                    return Step::Free(AGAIN);
                }
                self.carries = self.at_least(self.carries * if more { EMPTIES } else { CARRIES_LESS });
            }
            (self.more, self.rest, self.rest_next, self.unused) = (MORE, REST, REST, 0);
            self.known.values_mut().for_each(|known| known.failed = 0);
            (self.long, self.between) = (true, 0);
            return Step::Shared;
        }
        let used = self.known.values().any(|known| known.used);
        self.unused = if used { 0 } else { self.unused + 1 };
        if self.unused >= UNUSED {
            self.again = AGAIN;
            return if now < ACTIVE { Step::Free(AGAIN) } else { self.start(now) };
        }
        if now < STILL * self.carries {
            return Step::Free(AGAIN);
        }
        // With a long buffer it is seen that there is room: who gets less
        // now has yet to come to its part.
        if self.long && self.easy {
            self.before = now;
            if used {
                self.more = self.more.max(MORE_EASY);
                self.carries *= 1.0 + self.more;
                self.more = (self.more * 2.0).min(MORE_MOST);
            }
            self.between = 0;
            (self.rest, self.rest_next, self.settle) = (0, REST, 0);
            self.known.values_mut().for_each(|known| (known.failed, known.before) = (0, known.rate));
            return Step::Shared;
        }
        // Late, but not much: the buffer begins to fill, and is let be. Where
        // it stays so, that says nothing.
        if self.long && self.least_late < f64::MAX {
            self.between += 1;
            if self.between < STILL_LATE {
                return Step::Shared;
            }
            self.long = false;
        }
        // One that comes to its part needs room for it.
        let level = self.level;
        let grows = self.known.values().any(|known| known.grows && known.rate < USED * level);
        self.settle = if grows { self.settle.saturating_sub(1) } else { 0 };
        let trying = self.rest == 0 && self.more > MORE;
        let mut lost = false;
        if trying && now < RISEN * self.before {
            for known in self.known.values_mut().filter(|known| known.rate < LOST * known.before) {
                (known.wants, lost) = (WANTS, true);
            }
        }
        // Where more is given, at the first sign that it is not there.
        let most = if trying { 0 } else { 1 };
        if lost || self.known.values().any(|known| known.failed > most) {
            if trying {
                (self.carries, self.rest) = (self.before, self.rest_next);
                self.rest_next = (self.rest_next * 2).min(REST_MOST);
            } else if used && !self.long {
                // It wants less now, or the uplink carries less. With a long
                // buffer that is seen, and would be full again at once.
                self.again = AGAIN;
                return self.start(now);
            } else {
                // It carries less than it did, and may soon carry more.
                (self.carries, self.rest, self.rest_next) = (self.at_least(now), REST, REST);
            }
            self.more = MORE;
            self.known.values_mut().for_each(|known| known.failed = 0);
        } else if self.settle > 0 || self.rest > 0 {
            self.rest = self.rest.saturating_sub(1);
        } else if used {
            if !trying || now > RISEN * self.before {
                self.before = now;
                self.known.values_mut().for_each(|known| known.before = known.rate);
            }
            self.carries *= 1.0 + self.more;
            self.more = (self.more * 2.0).min(MORE_MOST);
            if self.more == MORE_MOST {
                self.rest_next = REST;
            }
        }
        Step::Shared
    }

    /// The level: those below it have what they move, and some more, and the
    /// others equal parts of the rest.
    fn divide(&self) -> f64 {
        let most = self.most();
        let mut wants: Vec<f64> = Vec::new();
        for (account, known) in &self.known {
            wants.push(if known.wants > 0 || *account == most {
                f64::INFINITY
            } else {
                known.rate * if known.grows { LEFT_GROWING } else { LEFT }
            });
        }
        wants.sort_by(f64::total_cmp);
        let given = match self.full {
            0 if self.settle > 0 => 1.0 - ROOM,
            0 => GIVEN,
            _ => EMPTIES,
        };
        let (mut left, mut of) = (self.carries * given, wants.len());
        for want in wants {
            if want > left / of as f64 {
                break;
            }
            (left, of) = (left - want, of - 1);
        }
        left / of.max(1) as f64
    }
}

/// The buyers' shares, one way.
#[derive(Default)]
struct Way {
    meters: HashMap<String, Arc<Meter>>,
    shared: Shared,
}

impl Way {
    fn meter(&mut self, account: &str) -> Arc<Meter> {
        self.meters.entry(account.to_string()).or_insert_with(|| Arc::new(Meter::new())).clone()
    }

    /// Forget who has no connection left. Whether there are several others.
    fn has_several(&mut self) -> bool {
        self.meters.retain(|_, meter| Arc::strong_count(meter) > 1);
        self.meters.len() > 1
    }

    /// Start to look at what is moved from now on, so many ticks `since` it
    /// was looked at.
    fn start(&mut self, since: u32) {
        for meter in self.meters.values() {
            meter.moved.store(0, Ordering::Relaxed);
            meter.linked.store(0, Ordering::Relaxed);
            meter.hold(None);
        }
        // Late for another reason, they are so when there are two again.
        let elsewhere = self.shared.elsewhere.saturating_sub(since);
        self.shared = Shared { elsewhere, ..Shared::default() };
    }

    /// Look at what each moved in the last `tick`, and how late each is, and
    /// share out anew.
    fn tick(&mut self, lates: &HashMap<String, f64>, tick: Duration) {
        let moved = self.meters.iter().map(|(account, meter)| Moved {
            account: account.clone(),
            rate: meter.moved.swap(0, Ordering::Relaxed) as f64 / tick.as_secs_f64(),
            linked: meter.linked.swap(0, Ordering::Relaxed) as f64 / tick.as_secs_f64(),
            waited: meter.waited.swap(false, Ordering::Relaxed),
            late: lates.get(account).copied(),
        });
        let held = self.shared.share(&moved.collect::<Vec<_>>());
        for (account, meter) in &self.meters {
            meter.hold(held.get(account).copied());
        }
    }
}

/// The buyers' shares, from them and to them.
#[derive(Default)]
pub struct Shares {
    ways: Mutex<[Way; 2]>,
    connections: Arc<Mutex<Connections>>,
    /// Told where a second buyer has a connection, and at the end.
    several: Arc<Notify>,
}

impl Drop for Shares {
    fn drop(&mut self) {
        self.several.notify_one();
    }
}

/// One buyer's traffic: from it, and to it.
#[derive(Clone)]
pub struct Meters {
    pub up: Arc<Meter>,
    pub down: Arc<Meter>,
    account: String,
    connections: Arc<Mutex<Connections>>,
}

impl Meters {
    /// Look at the TCP connection at `at`, which is over the uplink, from the
    /// phone's address `from`.
    pub fn connection(&self, at: RawFd, from: IpAddr) -> Connection<'_> {
        lock(&self.connections).begun(at, &self.account, from);
        Connection { of: self, at }
    }
}

impl Shares {
    /// The meters of `account`'s buyer, the same for all its connections.
    pub fn of(&self, account: &str) -> Meters {
        let [up, down] = &mut *lock(&self.ways);
        let meters = Meters {
            up: up.meter(account),
            down: down.meter(account),
            account: account.to_string(),
            connections: self.connections.clone(),
        };
        if up.meters.len() > 1 {
            self.several.notify_one();
        }
        meters
    }

    /// The meter of what `account` sends up, where it has a connection.
    pub fn up(&self, account: &str) -> Option<Arc<Meter>> {
        lock(&self.ways)[0].meters.get(account).cloned()
    }

    /// Share out anew, `tick` after the last time. False where there is one
    /// buyer at the most: then there is nothing to share.
    fn tick(&self, tick: Duration) -> bool {
        let mut ways = lock(&self.ways);
        let several = ways.iter_mut().fold(false, |several, way| way.has_several() || several);
        if several {
            // Up alone. What comes down waits in a buffer that is not the
            // phone's, and is late by the server's pauses too.
            let [up, down] = &mut *ways;
            let mut connections = lock(&self.connections);
            if std::mem::take(&mut connections.moved) {
                (up.shared.elsewhere, up.shared.looks) = (0, None);
            }
            up.tick(&connections.lates(), tick);
            if up.shared.elsewhere == LATE_ELSEWHERE {
                connections.trust();
            }
            down.tick(&HashMap::new(), tick);
        }
        several
    }

    fn start(&self, since: Duration) {
        let ticks = (since.as_millis() / TICK.as_millis()).min(LATE_ELSEWHERE.into()) as u32;
        lock(&self.ways).iter_mut().for_each(|way| way.start(ticks));
        lock(&self.connections).start();
    }
}

/// Share out what `of` has the shares of, as long as that is there. While
/// there is one buyer at the most, the phone is not woken for it.
pub async fn share<T>(of: Weak<T>, shares: impl Fn(&T) -> &Shares) {
    let mut ended = Instant::now();
    let Some(several) = of.upgrade().map(|of| shares(&of).several.clone()) else { return };
    loop {
        several.notified().await;
        let Some(there) = of.upgrade() else { return };
        shares(&there).start(ended.elapsed());
        drop(there);
        let mut at = Instant::now();
        loop {
            tokio::time::sleep(TICK).await;
            let Some(there) = of.upgrade() else { return };
            // The phone may have been busy, and this late.
            let before = std::mem::replace(&mut at, Instant::now());
            if !shares(&there).tick(at - before) {
                shares(&there).start(Duration::ZERO);
                ended = Instant::now();
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A buyer on a link that is made up: so many connections, and how much
    /// it wants at the most.
    struct Buyer {
        connections: f64,
        wants: f64,
        rate: f64,
        held: Option<f64>,
    }

    fn buyer(connections: u32, wants: f64) -> Buyer {
        Buyer { connections: connections.into(), wants, rate: 0.0, held: None }
    }

    /// So many ticks on a link that carries `carries`, which TCP shares by
    /// connection, each buyer's rate coming halfway to its part of it in a
    /// tick. What each moved, a tick, over the second half of them.
    fn run(shared: &mut Shared, buyers: &mut [Buyer], carries: f64, ticks: usize) -> Vec<f64> {
        let mut moved = vec![0.0; buyers.len()];
        for tick in 0..ticks {
            // By connection, but none more than it wants or is held to.
            let most: Vec<f64> = buyers.iter().map(|of| of.wants.min(of.held.unwrap_or(f64::MAX))).collect();
            let mut part = vec![0.0; buyers.len()];
            let mut open: Vec<usize> = (0..buyers.len()).collect();
            let mut left = carries;
            loop {
                let connections: f64 = open.iter().map(|&i| buyers[i].connections).sum();
                let each = left / connections;
                let Some(at) = open.iter().position(|&i| most[i] <= each * buyers[i].connections) else {
                    open.iter().for_each(|&i| part[i] = each * buyers[i].connections);
                    break;
                };
                let i = open.remove(at);
                (part[i], left) = (most[i], left - most[i]);
                if open.is_empty() {
                    break;
                }
            }
            for (of, part) in buyers.iter_mut().zip(part) {
                of.rate = if part < of.rate { part } else { (of.rate + part) / 2.0 };
            }
            if tick >= ticks / 2 {
                moved.iter_mut().zip(&*buyers).for_each(|(sum, of)| *sum += of.rate);
            }
            let name = |i: usize| i.to_string();
            let seen = buyers.iter().enumerate().map(|(i, of)| Moved {
                account: name(i),
                rate: of.rate,
                linked: of.rate,
                waited: of.held.is_some_and(|held| of.rate > 0.95 * held && held < of.wants),
                late: None,
            });
            let held = shared.share(&seen.collect::<Vec<_>>());
            buyers.iter_mut().enumerate().for_each(|(i, of)| of.held = held.get(&name(i)).copied());
        }
        moved.iter().map(|sum| sum / (ticks - ticks / 2) as f64).collect()
    }

    /// So many ticks on a link with a buffer of so many seconds, which each
    /// buyer that is not held keeps full, by connection. What got through of
    /// each, a tick, over the second half of them, and how late it was at
    /// the most then. All are late by `elsewhere` besides.
    fn run_long(
        shared: &mut Shared,
        buyers: &mut [Buyer],
        (carries, buffer, elsewhere): (f64, f64, f64),
        ticks: usize,
    ) -> (Vec<f64>, f64) {
        let tick = TICK.as_secs_f64();
        let mut kept = vec![0.0; buyers.len()];
        let (mut through, mut latest) = (vec![0.0; buyers.len()], 0f64);
        for at in 0..ticks {
            let room = (carries * (buffer + tick) - kept.iter().sum::<f64>()).max(0.0);
            let connections: f64 = buyers.iter().map(|of| of.connections).sum();
            // What one is held from leaves room for the others.
            buyers.iter_mut().for_each(|of| of.rate = 0.0);
            for _ in 0..20 {
                let left = room / tick - buyers.iter().map(|of| of.rate).sum::<f64>();
                for of in buyers.iter_mut() {
                    let most = of.wants.min(of.held.unwrap_or(f64::MAX));
                    of.rate = most.min(of.rate + left * of.connections / connections);
                }
            }
            buyers.iter().zip(&mut kept).for_each(|(of, kept)| *kept += of.rate * tick);
            let all: f64 = kept.iter().sum();
            let goes = (carries * tick / all.max(1.0)).min(1.0);
            for (kept, through) in kept.iter_mut().zip(&mut through) {
                *through += if at >= ticks / 2 { *kept * goes / tick } else { 0.0 };
                *kept *= 1.0 - goes;
            }
            let late = kept.iter().sum::<f64>() / carries + elsewhere;
            latest = if at >= ticks / 2 { latest.max(late) } else { 0.0 };
            let name = |i: usize| i.to_string();
            let seen = buyers.iter().enumerate().map(|(i, of)| Moved {
                account: name(i),
                rate: of.rate,
                linked: of.rate,
                waited: of.held.is_some_and(|held| of.rate > 0.95 * held && held < of.wants),
                late: (of.rate > 0.0).then_some(late),
            });
            let held = shared.share(&seen.collect::<Vec<_>>());
            buyers.iter_mut().enumerate().for_each(|(i, of)| of.held = held.get(&name(i)).copied());
        }
        (through.iter().map(|sum| sum / (ticks - ticks / 2) as f64).collect(), latest)
    }

    const MBIT: f64 = 125_000.0;

    /// Each of `rates` near `these`, in Mbit/s: more is tried now and then,
    /// which who has the most connections gets the most of.
    fn close(rates: &[f64], these: &[f64]) -> bool {
        rates.iter().zip(these).all(|(rate, this)| (rate / MBIT - this).abs() <= this * 0.2)
    }

    /// On a full link, buyers with eight connections, one and three come to
    /// equal shares; one that wants less has that, and the others the rest;
    /// also as the link comes to carry less, or more.
    #[test]
    fn a_full_link_is_shared_equally() {
        let all = f64::MAX;
        let mut shared = Shared::default();
        let mut buyers = [buyer(8, all), buyer(1, all), buyer(3, all)];
        for (carries, each) in [(30.0, 10.0), (9.0, 3.0), (60.0, 20.0)] {
            let rates = run(&mut shared, &mut buyers, carries * MBIT, 80);
            assert!(close(&rates, &[each; 3]), "{carries}: {rates:?}");
        }
        let mut buyers = [buyer(8, all), buyer(1, all), buyer(1, 2.0 * MBIT)];
        let rates = run(&mut Shared::default(), &mut buyers, 20.0 * MBIT, 40);
        assert!(close(&rates, &[8.7, 8.7, 2.0]), "{rates:?}");
    }

    /// A slow link with a long buffer is shared equally too, and soon; the
    /// buffer does not stay full.
    #[test]
    fn a_link_with_a_long_buffer_is_shared() {
        for (carries, buffer) in [(2.4, 1.5), (5.0, 0.7), (2.4, 3.0)] {
            let mut buyers = [buyer(8, f64::MAX), buyer(1, f64::MAX)];
            let (rates, late) = run_long(&mut Shared::default(), &mut buyers, (carries * MBIT, buffer, 0.0), 60);
            assert!(close(&rates, &[carries / 2.0; 2]), "{carries}, {buffer}: {rates:?}");
            assert!(late < buffer / 2.0 + LATE, "{carries}, {buffer}: late by {late}");
        }
    }

    /// One that gets next to nothing is late, and gets its part; also after
    /// they had equal parts of a full link for long.
    #[test]
    fn one_that_gets_next_to_nothing_gets_its_part() {
        let link = (2.4 * MBIT, 1.5, 0.0);
        let mut buyers = [buyer(60, f64::MAX), buyer(1, f64::MAX)];
        let (rates, _) = run_long(&mut Shared::default(), &mut buyers, link, 60);
        assert!(close(&rates, &[1.2, 1.2]), "{rates:?}");
        let mut shared = Shared::default();
        let mut buyers = [buyer(1, f64::MAX), buyer(1, f64::MAX)];
        run_long(&mut shared, &mut buyers, link, 100);
        buyers[0].connections = 8.0;
        let (rates, _) = run_long(&mut shared, &mut buyers, link, 60);
        assert!(close(&rates, &[1.2, 1.2]), "{rates:?}");
    }

    /// Where the least that each has is more than the link carries, its
    /// buffer stays full, and it is shared all the same.
    #[test]
    fn a_link_for_less_than_the_least_is_shared() {
        let mut buyers = [8, 1, 1, 1, 1].map(|connections| buyer(connections, f64::MAX));
        let (rates, _) = run_long(&mut Shared::default(), &mut buyers, (2.4 * MBIT, 1.5, 0.0), 300);
        // But for a moment now and then, to see whether it carries more.
        assert!(rates[1..].iter().all(|rate| *rate > 0.38 * MBIT), "{rates:?}");
    }

    /// What one of two had on a link with a long buffer, the other has soon
    /// after it stops.
    #[test]
    fn who_stops_leaves_a_long_buffer_to_the_other() {
        let mut shared = Shared::default();
        let link = (10.0 * MBIT, 1.0, 0.0);
        let mut buyers = [buyer(8, f64::MAX), buyer(1, f64::MAX)];
        run_long(&mut shared, &mut buyers, link, 60);
        buyers[1].wants = 0.0;
        let (rates, _) = run_long(&mut shared, &mut buyers, link, 8);
        assert!(rates[0] > 8.0 * MBIT, "{rates:?}");
    }

    /// Also where that comes and goes, or they move little.
    #[test]
    fn late_elsewhere_by_more_and_less_is_not_the_uplink() {
        for (wants, lates) in [([6.0, 2.0], [0.6, 0.5, 0.7, 0.48]), ([0.8, 0.32], [0.4; 4]), ([6.0, 2.0], [0.3, 0.2, 0.4, 0.15])] {
            let mut shared = Shared::default();
            let mut buyers = [buyer(8, wants[0] * MBIT), buyer(1, wants[1] * MBIT)];
            let (mut held, mut moved) = (0, 0.0);
            for at in 0..240 {
                let (rates, _) = run_long(&mut shared, &mut buyers, (50.0 * MBIT, 0.0, lates[at / 10 % 4]), 1);
                held += u32::from(matches!(shared.step, Step::Shared));
                moved += rates[0] / 240.0;
            }
            assert!(held <= LATE_MOST + 2 * STILL_LATE && moved > 0.7 * wants[0] * MBIT, "{wants:?}: {held}, {moved}");
        }
    }

    /// Also where they had only begun.
    #[test]
    fn late_elsewhere_as_they_begin_is_not_the_uplink() {
        let mut shared = Shared::default();
        let mut buyers = [buyer(8, 0.24 * MBIT), buyer(1, 0.08 * MBIT)];
        let link = (50.0 * MBIT, 0.0, 0.4);
        run_long(&mut shared, &mut buyers, link, 6);
        (buyers[0].wants, buyers[1].wants) = (6.0 * MBIT, 2.0 * MBIT);
        run_long(&mut shared, &mut buyers, link, LATE_MOST as usize);
        assert!(!matches!(shared.step, Step::Shared), "{:?}", shared.level);
    }

    /// Also where they moved about the least that each has as they were late,
    /// and want more now.
    #[test]
    fn late_elsewhere_at_the_least_is_not_the_uplink() {
        let mut shared = Shared::default();
        let mut buyers = [buyer(8, 0.88 * MBIT), buyer(1, 0.24 * MBIT)];
        let link = (50.0 * MBIT, 0.0, 0.4);
        run_long(&mut shared, &mut buyers, link, 4);
        (buyers[0].wants, buyers[1].wants) = (6.0 * MBIT, 2.0 * MBIT);
        run_long(&mut shared, &mut buyers, link, (LATE_MOST + LATE_LOOK) as usize);
        let (rates, _) = run_long(&mut shared, &mut buyers, link, 200);
        assert!(close(&rates, &[6.0, 2.0]), "{rates:?}");
    }

    /// Late for a moment, nobody is held.
    #[test]
    fn late_for_a_moment_is_not_shared() {
        let mut shared = Shared::default();
        let mut buyers = [buyer(8, 6.0 * MBIT), buyer(1, 2.0 * MBIT)];
        for late in [0.05, 0.05, 0.26, 0.12, 0.12, 0.05] {
            run_long(&mut shared, &mut buyers, (50.0 * MBIT, 0.0, late), 1);
            assert!(!matches!(shared.step, Step::Shared));
        }
    }

    /// Nor does a link that was found full by a try stop to be shared then.
    #[test]
    fn late_elsewhere_does_not_end_the_sharing() {
        let mut shared = Shared::default();
        let mut buyers = [buyer(8, f64::MAX), buyer(1, f64::MAX)];
        run(&mut shared, &mut buyers, 20.0 * MBIT, 60);
        assert!(shared.tried_full);
        for _ in 0..25 {
            let seen = [0, 1].map(|i: usize| Moved {
                account: i.to_string(),
                rate: buyers[i].held.unwrap_or(f64::MAX).min(10.0 * MBIT),
                linked: buyers[i].held.unwrap_or(f64::MAX).min(10.0 * MBIT),
                waited: true,
                late: Some(0.4),
            });
            let held = shared.share(&seen);
            assert_eq!(held.len(), 2);
            buyers.iter_mut().enumerate().for_each(|(i, of)| of.held = held.get(&i.to_string()).copied());
        }
        assert!(shared.elsewhere > 0 && shared.level > 8.0 * MBIT, "{}", shared.level / MBIT);
    }

    /// One that gets much slower while it is shared is shared on.
    #[test]
    fn a_long_buffer_that_empties_slower_is_shared_on() {
        for slower in [0.6, 0.5, 0.35] {
            let mut shared = Shared::default();
            let mut buyers = [buyer(8, f64::MAX), buyer(1, f64::MAX)];
            run_long(&mut shared, &mut buyers, (8.0 * MBIT, 1.5, 0.0), 60);
            let (rates, _) = run_long(&mut shared, &mut buyers, (8.0 * slower * MBIT, 1.5, 0.0), 80);
            assert!(shared.elsewhere == 0 && close(&rates, &[4.0 * slower; 2]), "{slower}: {rates:?}");
        }
    }

    /// Where all stay a little late, it is shared on too.
    #[test]
    fn a_little_late_does_not_end_the_sharing() {
        let mut shared = Shared::default();
        let mut buyers = [buyer(8, f64::MAX), buyer(1, f64::MAX)];
        let (rates, _) = run_long(&mut shared, &mut buyers, (4.0 * MBIT, 1.5, 0.15), 160);
        assert!(shared.elsewhere == 0 && rates[0] < 1.5 * rates[1], "{rates:?}");
    }

    /// Buyers that only have connections take nothing from the others.
    #[test]
    fn who_moves_nothing_does_not_keep_a_buffer_full() {
        let mut buyers: Vec<Buyer> = (0..12).map(|_| buyer(1, 0.0)).collect();
        (buyers[0], buyers[1]) = (buyer(8, f64::MAX), buyer(1, f64::MAX));
        let (rates, _) = run_long(&mut Shared::default(), &mut buyers, (2.4 * MBIT, 1.5, 0.0), 60);
        assert!(close(&rates[..2], &[1.2, 1.2]), "{rates:?}");
    }

    /// A connection is looked at from its beginning to its end.
    #[test]
    fn connections_are_looked_at() {
        use std::os::fd::AsRawFd;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let stream = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (shares, from) = (Shares::default(), stream.local_addr().unwrap().ip());
        let meters = shares.of("a");
        let connection = meters.connection(stream.as_raw_fd(), from);
        let looked = lock(&shares.connections);
        assert!(looked.open[&stream.as_raw_fd()].needs.is_some_and(|needs| needs < 0.1) && looked.quickest[&from] < 0.1);
        drop(looked);
        drop(connection);
        assert!(lock(&shares.connections).open.is_empty());
    }

    /// Where all are late for another reason, they are not held to less and
    /// less for it.
    #[test]
    fn late_elsewhere_is_not_the_uplink() {
        let mut shared = Shared::default();
        let mut buyers = [buyer(8, 6.0 * MBIT), buyer(1, 2.0 * MBIT)];
        let link = (50.0 * MBIT, 0.0, 0.6);
        run_long(&mut shared, &mut buyers, link, 60);
        let (rates, _) = run_long(&mut shared, &mut buyers, link, 200);
        assert!(close(&rates, &[6.0, 2.0]), "{rates:?}");
    }

    /// What a buyer does not want, the other has, but while they are asked,
    /// and a little that is left it to grow.
    #[test]
    fn what_one_does_not_use_the_others_may() {
        let mut buyers = [buyer(8, f64::MAX), buyer(1, MBIT)];
        let rates = run(&mut Shared::default(), &mut buyers, 20.0 * MBIT, 240);
        assert!(rates[0] > 0.9 * 19.0 * MBIT && close(&rates[1..], &[1.0]), "{rates:?}");
        // Also on a link that would carry more than they want.
        let mut buyers = [buyer(2, 40.0 * MBIT), buyer(1, 5.0 * MBIT)];
        let rates = run(&mut Shared::default(), &mut buyers, 100.0 * MBIT, 240);
        assert!(rates[0] > 0.87 * 40.0 * MBIT && close(&rates[1..], &[5.0]), "{rates:?}");
    }

    /// One buyer alone is not held, nor one beside whom nobody moves
    /// anything to speak of.
    #[test]
    fn one_alone_is_not_held() {
        let mut shared = Shared::default();
        let mut buyers = [buyer(8, f64::MAX), buyer(1, 1000.0)];
        let rates = run(&mut shared, &mut buyers, 20.0 * MBIT, 40);
        assert!(buyers.iter().all(|of| of.held.is_none()) && close(&rates[..1], &[20.0]), "{rates:?}");
    }

    /// A link that stands still for a while tells nothing of what it carries
    /// after: it is shared again as it goes on.
    #[test]
    fn a_link_that_stood_still_is_shared_again() {
        let mut shared = Shared::default();
        let mut buyers = [buyer(8, f64::MAX), buyer(1, f64::MAX)];
        for still in 1..20 {
            run(&mut shared, &mut buyers, 20.0 * MBIT, 30);
            run(&mut shared, &mut buyers, 0.0, still);
            let rates = run(&mut shared, &mut buyers, 20.0 * MBIT, 40);
            assert!(close(&rates, &[9.7, 9.7]), "{still}: {rates:?}");
        }
    }

    /// So is one among many that has only a few connections more.
    #[test]
    fn a_little_more_than_the_others_is_shared_too() {
        for (many, most) in [(8, 4), (5, 3), (16, 7), (3, 2)] {
            let mut buyers: Vec<_> = (0..many).map(|i| buyer(if i == 0 { most } else { 1 }, f64::MAX)).collect();
            let rates = run(&mut Shared::default(), &mut buyers, 40.0 * MBIT, 80);
            assert!(rates[0] < 1.4 * rates[1], "{many} {most}: {rates:?}");
        }
    }

    /// One that leaves while it is held in a try, or one that comes, does not
    /// end the sharing.
    #[test]
    fn who_comes_or_goes_does_not_end_the_sharing() {
        for ticks in 1..30 {
            let mut shared = Shared::default();
            let mut buyers = vec![buyer(1, f64::MAX), buyer(3, f64::MAX), buyer(8, f64::MAX)];
            run(&mut shared, &mut buyers, 20.0 * MBIT, ticks);
            buyers.pop();
            let rates = run(&mut shared, &mut buyers, 20.0 * MBIT, 60);
            assert!(close(&rates, &[9.5, 9.5]), "{ticks}: {rates:?}");
        }
    }

    /// Datagrams that had the whole share for long may go on as a stream
    /// comes.
    #[test]
    fn datagrams_go_on_as_a_stream_comes() {
        let meter = Meter::new();
        meter.hold(Some(MBIT));
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(800) {
            while meter.datagram(1200) {}
            std::thread::sleep(Duration::from_millis(1));
        }
        while meter.take(1200, false).is_ok() {}
        assert!(meter.datagram(1200));
    }

    /// Where there is enough for all, nobody has less than it wants to speak
    /// of, and a call nothing less at all.
    #[test]
    fn a_link_that_is_not_full_is_not_shared() {
        let mut shared = Shared::default();
        let mut buyers = [buyer(1, 20_000.0), buyer(1, 60_000.0)];
        for _ in 0..240 {
            run(&mut shared, &mut buyers, 100.0 * MBIT, 1);
            assert!(buyers.iter().all(|of| of.held.is_none_or(|held| held >= FLOOR)));
        }
        // One that paused has all it wants as it goes on.
        let mut buyers = [buyer(4, 30.0 * MBIT), buyer(1, 60_000.0)];
        run(&mut shared, &mut buyers, 100.0 * MBIT, 40);
        buyers[0].wants = 0.0;
        run(&mut shared, &mut buyers, 100.0 * MBIT, 20);
        buyers[0].wants = 30.0 * MBIT;
        let rates = run(&mut shared, &mut buyers, 100.0 * MBIT, 16);
        assert!(rates[0] > 0.8 * 30.0 * MBIT, "{rates:?}");
    }

    /// What one stops using, the others have soon.
    #[test]
    fn what_one_stops_using_the_others_have() {
        let mut shared = Shared::default();
        let mut buyers = [buyer(8, f64::MAX), buyer(1, 6.0 * MBIT)];
        run(&mut shared, &mut buyers, 20.0 * MBIT, 60);
        buyers[1].wants = 0.5 * MBIT;
        let rates = run(&mut shared, &mut buyers, 20.0 * MBIT, 20);
        assert!(rates[0] > 0.85 * 19.5 * MBIT, "{rates:?}");
    }

    /// A held buyer's datagrams go before its streams, but leave them a part.
    #[test]
    fn datagrams_go_before_streams_and_leave_them_a_part() {
        let meter = Meter::new();
        meter.hold(Some(MBIT));
        while meter.take(8192, false).is_ok() {}
        assert!(meter.datagram(1200), "though the streams took all");
        let (start, mut streams) = (Instant::now(), 0);
        while start.elapsed() < Duration::from_millis(1500) {
            while meter.datagram(1200) {}
            streams += usize::from(meter.take(1024, false).is_ok());
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(streams > 3, "{streams}");
    }

    /// A buyer that is held moves what it is held to, however many wait, and
    /// the others wait for nothing.
    #[tokio::test]
    async fn who_is_held_waits() {
        let meter = Arc::new(Meter::new());
        for _ in 0..100 {
            meter.stream(8192).await;
        }
        assert!(!meter.waited.load(Ordering::Relaxed));
        meter.moved.store(0, Ordering::Relaxed);
        meter.hold(Some(MBIT));
        let start = Instant::now();
        let many = (0..50).map(|_| {
            let meter = meter.clone();
            tokio::spawn(async move {
                while start.elapsed() < Duration::from_millis(600) {
                    meter.stream(8192).await;
                }
            })
        });
        for one in many.collect::<Vec<_>>() {
            let _ = tokio::time::timeout(Duration::from_millis(700), one).await;
            if start.elapsed() > Duration::from_millis(600) {
                break;
            }
        }
        let moved = meter.moved.load(Ordering::Relaxed) as f64;
        let most = MBIT * start.elapsed().as_secs_f64() + LEAST + 8192.0;
        assert!(meter.waited.load(Ordering::Relaxed) && moved <= most, "{moved} of {most}");
        meter.hold(None);
        assert!(meter.datagram(1200));
    }
}
