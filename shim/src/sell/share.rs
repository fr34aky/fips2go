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
//! - Where nobody comes up to the level any more, the uplink is not full, or
//!   carries less than it did: it is looked at anew.

use std::collections::HashMap;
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

/// What a buyer moved in a tick, in bytes a second, what of its came or went
/// over the uplink, and whether it waited for its share.
struct Moved {
    account: String,
    rate: f64,
    linked: f64,
    waited: bool,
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
            let fails = !known.grows && !used && known.wants > 0 && of.rate < FAILED * self.level;
            known.failed = if fails { known.failed + 1 } else { 0 };
            known.used = used;
            known.wants = if used { WANTS } else { known.wants.saturating_sub(1) };
        }
        if joined {
            self.again = AGAIN;
        }
        if self.known.values().filter(|known| known.rate >= ACTIVE).count() < 2 {
            self.step = Step::Free(AGAIN);
            return HashMap::new();
        }
        self.step = match self.step {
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
            *known = Known { rate: known.rate, before: known.rate, grows: known.grows, ..Known::default() };
        });
        self.carries = self.at_least(now);
        self.tried = self.most();
        let rates = || self.known.values().map(|known| known.rate).filter(|rate| *rate >= ACTIVE);
        let equal = rates().sum::<f64>() / rates().count().max(1) as f64;
        if rates().all(|rate| rate < UNEQUAL * equal && rate > equal / UNEQUAL) {
            return Step::Free(AGAIN);
        }
        self.gives = (ROOM * self.carries).min(GIVES * self.known[&self.tried].rate);
        Step::Trying(TRY)
    }

    /// What the uplink carries, `now` being moved: at the least what nobody
    /// is held below.
    fn at_least(&self, now: f64) -> f64 {
        now.max(FLOOR * self.known.len() as f64 / (1.0 - ROOM))
    }

    /// Who moves the most.
    fn most(&self) -> String {
        let most = self.known.iter().max_by(|a, b| a.1.rate.total_cmp(&b.1.rate));
        most.map(|(account, _)| account.clone()).unwrap_or_default()
    }

    /// See what became of the last level, and what the uplink carries.
    fn look(&mut self, now: f64) -> Step {
        let used = self.known.values().any(|known| known.used);
        self.unused = if used { 0 } else { self.unused + 1 };
        if self.unused >= UNUSED {
            self.again = AGAIN;
            return if now < ACTIVE { Step::Free(AGAIN) } else { self.start(now) };
        }
        if now < STILL * self.carries {
            return Step::Free(AGAIN);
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
            } else if used {
                // It wants less now, or the uplink carries less.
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
        let given = if self.settle > 0 { 1.0 - ROOM } else { GIVEN };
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

    /// Start to look at what is moved from now on.
    fn start(&mut self) {
        for meter in self.meters.values() {
            meter.moved.store(0, Ordering::Relaxed);
            meter.linked.store(0, Ordering::Relaxed);
            meter.hold(None);
        }
        self.shared = Shared::default();
    }

    /// Look at what each moved in the last `tick`, and share out anew.
    fn tick(&mut self, tick: Duration) {
        let moved = self.meters.iter().map(|(account, meter)| Moved {
            account: account.clone(),
            rate: meter.moved.swap(0, Ordering::Relaxed) as f64 / tick.as_secs_f64(),
            linked: meter.linked.swap(0, Ordering::Relaxed) as f64 / tick.as_secs_f64(),
            waited: meter.waited.swap(false, Ordering::Relaxed),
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
}

impl Shares {
    /// The meters of `account`'s buyer, the same for all its connections.
    pub fn of(&self, account: &str) -> Meters {
        let [up, down] = &mut *lock(&self.ways);
        let meters = Meters { up: up.meter(account), down: down.meter(account) };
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
            ways.iter_mut().for_each(|way| way.tick(tick));
        }
        several
    }

    fn start(&self) {
        lock(&self.ways).iter_mut().for_each(Way::start);
    }
}

/// Share out what `of` has the shares of, as long as that is there. While
/// there is one buyer at the most, the phone is not woken for it.
pub async fn share<T>(of: Weak<T>, shares: impl Fn(&T) -> &Shares) {
    let Some(several) = of.upgrade().map(|of| shares(&of).several.clone()) else { return };
    loop {
        several.notified().await;
        let Some(there) = of.upgrade() else { return };
        shares(&there).start();
        drop(there);
        let mut at = Instant::now();
        loop {
            tokio::time::sleep(TICK).await;
            let Some(there) = of.upgrade() else { return };
            // The phone may have been busy, and this late.
            let before = std::mem::replace(&mut at, Instant::now());
            if !shares(&there).tick(at - before) {
                shares(&there).start();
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
            });
            let held = shared.share(&seen.collect::<Vec<_>>());
            buyers.iter_mut().enumerate().for_each(|(i, of)| of.held = held.get(&name(i)).copied());
        }
        moved.iter().map(|sum| sum / (ticks - ticks / 2) as f64).collect()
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
