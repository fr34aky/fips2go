//! What carries the buyers, as fips-exit's payment service sees it (its
//! `Carrier`): the phone's own forwarding. It holds the accounts the service
//! puts (a package each: its bytes, what was used, its members, its end),
//! counts what each uses, and says what the session still has room for
//! (fips-exit, docs/paid-exit.md, *As a library*): until its end, and the
//! bytes left of its cap.
//!
//! The rules are the exit daemon's (fips-exit, docs/paid-exit.md,
//! *Accounts*): an account's numbers are raised, never lowered; its end is
//! set when it is made and afterwards only moved later; an address is a
//! member of one account at a time; a member is carried while its account
//! has bytes left and its end has not come. A member's inner IPv4 address
//! (fips-exit-net's formula, [`crate::exit::inner_ipv4`]) is 22 bits of its
//! fips address, so two can share one: the first keeps it, and the other
//! is carried over IPv6 alone (`no4`) till it is free.

use std::collections::HashMap;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use fips_exit_payd::carrier::{Account, Answer, Carrier, Room, Said, Seat, Usage};

/// The most accounts held at once: the phone serves about 16 buyers
/// (docs/selling-internet.md, *Limits*), a package each and some to spare.
pub const MOST_ACCOUNTS: usize = 64;
/// The most members of one account, as the payment service allows.
const MOST_MEMBERS: usize = 16;

/// A package, as it is held.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Held {
    granted: u64,
    used_in: u64,
    used_out: u64,
    members: Vec<Ipv6Addr>,
    /// Unix seconds; 0 for none.
    until: u64,
}

impl Held {
    fn carries(&self, now: u64) -> bool {
        self.used_in.saturating_add(self.used_out) < self.granted && (self.until == 0 || now < self.until)
    }
}

/// The session: until when it sells, how many bytes in all, and how many
/// it has carried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Session {
    pub until: u64,
    pub cap: u64,
    pub used: u64,
}

#[derive(Default)]
struct Table {
    accounts: HashMap<String, Held>,
    /// Whose account each member is in.
    member_of: HashMap<Ipv6Addr, String>,
    /// Who has each inner IPv4 address.
    v4: HashMap<Ipv4Addr, Ipv6Addr>,
}

/// The phone's carrier.
pub struct Seats {
    /// A word of this carrier's life: a new one, nothing held.
    epoch: String,
    table: Mutex<Table>,
    session: Mutex<Session>,
    /// Nobody is carried any more ([`Seats::stop`]).
    stopped: AtomicBool,
}

fn v4_of(address: Ipv6Addr) -> Ipv4Addr {
    crate::exit::inner_ipv4(&address.octets())
}

impl Seats {
    pub fn new(session: Session) -> Seats {
        let mut word = [0u8; 8];
        let _ = getrandom::fill(&mut word);
        let epoch = word.iter().map(|b| format!("{b:02x}")).collect();
        Seats { epoch, table: Mutex::default(), session: Mutex::new(session), stopped: AtomicBool::new(false) }
    }

    /// Carry nobody from now on, and have no room for a sale: the session is ending, and what buyers paid
    /// by channel is being collected.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
    }

    fn table(&self) -> std::sync::MutexGuard<'_, Table> {
        self.table.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn session_lock(&self) -> std::sync::MutexGuard<'_, Session> {
        self.session.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The session as it stands.
    pub fn session(&self) -> Session {
        *self.session_lock()
    }

    /// How many accounts are held.
    pub fn held(&self) -> usize {
        self.table().accounts.len()
    }

    /// The account `address` is carried in at `now`, where it is: a member
    /// of one with bytes left whose end has not come, and the session
    /// neither over nor at its cap. With whether it has its inner IPv4
    /// address.
    pub fn carries(&self, address: Ipv6Addr, now: u64) -> Option<(String, bool)> {
        let session = self.session();
        if now >= session.until || session.used >= session.cap || self.stopped.load(Ordering::SeqCst) {
            return None;
        }
        let table = self.table();
        let name = table.member_of.get(&address)?;
        let held = table.accounts.get(name)?;
        held.carries(now).then(|| (name.clone(), table.v4.get(&v4_of(address)) == Some(&address)))
    }

    /// Who has the inner IPv4 address `v4`: where a reply goes.
    pub fn holder(&self, v4: Ipv4Addr) -> Option<Ipv6Addr> {
        self.table().v4.get(&v4).copied()
    }

    /// `inward` bytes carried towards the internet and `outward` towards
    /// the buyer, for `account`: counted to it and to the session. Nothing,
    /// where it is not held.
    pub fn count(&self, account: &str, inward: u64, outward: u64) {
        let mut table = self.table();
        let Some(held) = table.accounts.get_mut(account) else { return };
        held.used_in = held.used_in.saturating_add(inward);
        held.used_out = held.used_out.saturating_add(outward);
        drop(table);
        let mut session = self.session_lock();
        session.used = session.used.saturating_add(inward).saturating_add(outward);
    }

    /// Seat `members` in `name`, in place of whom it had: each address
    /// taken out loses its inner IPv4 address, and each in it has it where
    /// nobody else does. How each sits: `v4` or `no4`.
    fn seat(table: &mut Table, name: &str, members: &[Ipv6Addr]) -> Vec<(Ipv6Addr, String)> {
        let old = table.accounts.get(name).map(|held| held.members.clone()).unwrap_or_default();
        for gone in old.iter().filter(|address| !members.contains(address)) {
            table.member_of.remove(gone);
            let v4 = v4_of(*gone);
            if table.v4.get(&v4) == Some(gone) {
                table.v4.remove(&v4);
            }
        }
        let mut seats = Vec::with_capacity(members.len());
        for member in members {
            table.member_of.insert(*member, name.to_string());
            let holder = *table.v4.entry(v4_of(*member)).or_insert(*member);
            seats.push((*member, if holder == *member { "v4" } else { "no4" }.to_string()));
        }
        if let Some(held) = table.accounts.get_mut(name) {
            held.members = members.to_vec();
        }
        seats
    }
}

impl Carrier for Seats {
    fn epoch(&self) -> Answer<'_, String> {
        let epoch = self.epoch.clone();
        Box::pin(async move { Ok(epoch) })
    }

    fn usage(&self) -> Answer<'_, Vec<Usage>> {
        let usage = self
            .table()
            .accounts
            .iter()
            .map(|(name, held)| Usage { name: name.clone(), used_in: held.used_in, used_out: held.used_out })
            .collect();
        Box::pin(async move { Ok(usage) })
    }

    fn put<'a>(&'a self, account: Account<'a>) -> Answer<'a, Vec<(Ipv6Addr, String)>> {
        let answer = (|| {
            let mut table = self.table();
            if account.members.len() > MOST_MEMBERS {
                return Err(Said::No("members".into()));
            }
            if let Some(other) =
                account.members.iter().find(|member| table.member_of.get(member).is_some_and(|in_| in_ != account.name))
            {
                return Err(Said::No(format!("elsewhere {other}")));
            }
            let full = table.accounts.len() >= MOST_ACCOUNTS;
            match table.accounts.get_mut(account.name) {
                Some(held) => {
                    held.granted = held.granted.max(account.granted);
                    held.used_in = held.used_in.max(account.used_in);
                    held.used_out = held.used_out.max(account.used_out);
                    // Moved later only: neither earlier nor away.
                    if account.until != 0 && held.until != 0 && account.until > held.until {
                        held.until = account.until;
                    }
                }
                None if full => return Err(Said::No("too-many-accounts".into())),
                None => {
                    let held = Held {
                        granted: account.granted,
                        used_in: account.used_in,
                        used_out: account.used_out,
                        members: Vec::new(),
                        until: account.until,
                    };
                    table.accounts.insert(account.name.to_string(), held);
                }
            }
            Ok(Seats::seat(&mut table, account.name, account.members))
        })();
        Box::pin(async move { answer })
    }

    fn drop<'a>(&'a self, name: &'a str) -> Answer<'a, ()> {
        let mut table = self.table();
        Seats::seat(&mut table, name, &[]);
        table.accounts.remove(name);
        Box::pin(async { Ok(()) })
    }

    fn check(&self, address: Ipv6Addr) -> Answer<'_, Seat> {
        let table = self.table();
        let v4 = table.v4.get(&v4_of(address)).is_none_or(|holder| *holder == address);
        let seat = match table.member_of.get(&address) {
            Some(account) => Seat::Member { account: account.clone(), v4 },
            None => Seat::Free { v4 },
        };
        Box::pin(async move { Ok(seat) })
    }

    fn room(&self) -> Option<Room> {
        let session = self.session();
        // Nothing is sold as it ends: nobody would be carried.
        let bytes = if self.stopped.load(Ordering::SeqCst) { 0 } else { session.cap.saturating_sub(session.used) };
        Some(Room { until: session.until, bytes })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_800_000_000;

    fn a(text: &str) -> Ipv6Addr {
        text.parse().unwrap()
    }

    fn put(seats: &Seats, name: &str, numbers: [u64; 3], members: &[Ipv6Addr], until: u64) -> Result<Vec<String>, Said> {
        let account = Account { name, granted: numbers[0], used_in: numbers[1], used_out: numbers[2], members, until };
        let seated = futures_lite(seats.put(account))?;
        Ok(seated.into_iter().map(|(_, seat)| seat).collect())
    }

    /// The answer of a carrier's, which never waits.
    fn futures_lite<T>(answer: Answer<'_, T>) -> Result<T, Said> {
        tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(answer)
    }

    fn seats() -> Seats {
        Seats::new(Session { until: NOW + 7200, cap: 1_000_000, used: 0 })
    }

    /// A put raises an account's numbers and never lowers them, moves its
    /// end later and never earlier or away, and replaces its members; a
    /// member is carried while it has bytes and time left, and its use is
    /// counted to it and to the session.
    #[test]
    fn an_account_is_held_as_the_daemon_holds_one() {
        let seats = seats();
        let (one, two) = (a("fd01::1"), a("fd02::2"));
        assert_eq!(put(&seats, "p1", [1000, 10, 20], &[one], NOW + 3600), Ok(vec!["v4".into()]));
        assert_eq!(seats.carries(one, NOW), Some(("p1".into(), true)));
        assert_eq!(seats.carries(two, NOW), None);
        put(&seats, "p1", [500, 5, 5], &[one, two], NOW + 1800).unwrap();
        let usage = futures_lite(seats.usage()).unwrap();
        assert_eq!(usage, vec![Usage { name: "p1".into(), used_in: 10, used_out: 20 }], "never lowered");
        assert_eq!(seats.carries(one, NOW + 3599).map(|(name, _)| name), Some("p1".into()), "its end not earlier");
        assert_eq!(seats.carries(one, NOW + 3600), None, "its end come");
        put(&seats, "p1", [1000, 0, 0], &[one, two], 0).unwrap();
        assert_eq!(seats.carries(one, NOW + 3600), None, "nor away");
        put(&seats, "p1", [1000, 0, 0], &[one, two], NOW + 5400).unwrap();
        assert!(seats.carries(two, NOW + 5000).is_some(), "moved later");
        assert!(seats.carries(two, NOW + 7200).is_none(), "the session over");

        seats.count("p1", 400, 500);
        assert_eq!(seats.session().used, 900);
        assert!(seats.carries(one, NOW).is_some(), "930 of 1000");
        seats.count("p1", 70, 0);
        assert_eq!(seats.carries(one, NOW), None, "used up");
        seats.count("nobody", 1000, 1000);
        assert_eq!(seats.session().used, 970, "what no account holds counts nowhere");
        assert_eq!(seats.room(), Some(Room { until: NOW + 7200, bytes: 1_000_000 - 970 }));

        put(&seats, "p1", [2000, 0, 0], &[two], NOW + 5400).unwrap();
        assert_eq!(seats.carries(one, NOW), None, "taken out");
        assert!(seats.carries(two, NOW).is_some(), "a top-up");
        futures_lite(seats.drop("p1")).unwrap();
        futures_lite(seats.drop("p1")).unwrap();
        assert_eq!((seats.held(), seats.carries(two, NOW)), (0, None));
    }

    /// Nobody is carried once the session carried its cap, whatever its
    /// packages have left.
    #[test]
    fn nobody_is_carried_past_the_session_cap() {
        let seats = Seats::new(Session { until: NOW + 7200, cap: 1000, used: 990 });
        let one = a("fd01::1");
        put(&seats, "p1", [1_000_000, 0, 0], &[one], NOW + 3600).unwrap();
        assert!(seats.carries(one, NOW).is_some());
        assert_eq!(seats.holder(v4_of(one)), Some(one), "where its replies go");
        let ending = Seats::new(seats.session());
        put(&ending, "p1", [1_000_000, 0, 0], &[one], NOW + 3600).unwrap();
        ending.stop();
        assert_eq!(ending.carries(one, NOW), None, "the session ending");
        assert_eq!(ending.room(), Some(Room { until: NOW + 7200, bytes: 0 }), "nothing sold either");
        seats.count("p1", 5, 5);
        assert_eq!(seats.carries(one, NOW), None, "the cap carried");
        assert_eq!(seats.room(), Some(Room { until: NOW + 7200, bytes: 0 }));
    }

    /// An address is in one account at a time; the first to have an inner
    /// IPv4 address keeps it till it leaves; the accounts held are bounded.
    #[test]
    fn an_address_sits_in_one_account_and_an_ipv4_address_with_one_member() {
        let seats = seats();
        // The same 22 bits after `fd`: the same inner IPv4 address.
        let (first, second) = (a("fd12:3456::1"), a("fd12:3456::2"));
        assert_eq!(v4_of(first), v4_of(second));
        put(&seats, "p1", [1000, 0, 0], &[first], NOW + 3600).unwrap();
        assert_eq!(put(&seats, "p2", [1000, 0, 0], &[first], NOW + 3600), Err(Said::No(format!("elsewhere {first}"))));
        assert_eq!(seats.held(), 1, "refused, not made");
        assert_eq!(futures_lite(seats.check(second)), Ok(Seat::Free { v4: false }));
        assert_eq!(put(&seats, "p2", [1000, 0, 0], &[second], NOW + 3600), Ok(vec!["no4".into()]));
        assert_eq!(seats.carries(second, NOW), Some(("p2".into(), false)));
        assert_eq!(futures_lite(seats.check(first)), Ok(Seat::Member { account: "p1".into(), v4: true }));
        futures_lite(seats.drop("p1")).unwrap();
        assert_eq!(futures_lite(seats.check(first)), Ok(Seat::Free { v4: true }), "free again");
        assert_eq!(put(&seats, "p2", [1000, 0, 0], &[second], NOW + 3600), Ok(vec!["v4".into()]));

        let many: Vec<Ipv6Addr> = (0..=MOST_MEMBERS as u16).map(|n| Ipv6Addr::new(0xfd99, 0, 0, 0, 0, 0, 0, n)).collect();
        assert_eq!(put(&seats, "p3", [1, 0, 0], &many, NOW + 60), Err(Said::No("members".into())));
        for n in seats.held()..MOST_ACCOUNTS {
            put(&seats, &format!("q{n}"), [1, 0, 0], &[], NOW + 60).unwrap();
        }
        assert_eq!(put(&seats, "full", [1, 0, 0], &[], NOW + 60), Err(Said::No("too-many-accounts".into())));
        put(&seats, "q10", [2, 0, 0], &[], NOW + 60).unwrap();
    }
}
