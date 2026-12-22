//! The advert (docs/selling-internet.md, *A session*): while selling, the
//! phone announces itself on the Wi-Fi it sells on as fips-exit's exits do
//! on theirs (`ADVERT_MDNS=on`): a DNS-SD service, `_fips-exit._udp`, whose
//! TXT record carries its advert, a Nostr event signed with the node's key,
//! in pieces. A buyer's exit search reads it as it reads one from a relay
//! (`exitfind`). It is never put on Nostr.
//!
//! Announced on the interface of the Wi-Fi sold on alone, never on the
//! uplink. It says what is on offer now: the packages that fit what is left
//! of the session (fips-exit's `Site::offered`), the ways of paying (a
//! token, under a room), and it expires at the session's end. It is
//! withdrawn while nothing is offered (paused, no mint reached, no package
//! fitting) and when the session ends.

use std::net::IpAddr;
use std::time::{Duration, Instant};

use fips_exit_payd::Site;
use fips_exit_proto::{self as proto, Access, Advert, Method, Package, Terms};
use nostr_sdk::prelude::*;

/// The service announced, as the exit search browses it.
const SERVICE: &str = crate::exitfind::MDNS_SERVICE;
/// The longest piece of the event in one TXT string, as fips-exit cuts it
/// (`MDNS_PIECE`): a string holds 255 bytes, with its key.
const PIECE: usize = 240;
/// The longest service name: a DNS label.
const NAME_BYTES: usize = 63;
/// How long after an announcement that failed it is tried again, where
/// what is to be announced did not change.
const AGAIN: Duration = Duration::from_secs(60);
/// How long a withdrawn announcement's daemon lives on: past the repeat of
/// its goodbye, which mdns-sd sends 120 ms after the first.
const GOODBYE_AGAIN: Duration = Duration::from_millis(500);

/// What the session offers at `now`, as an advert: none while nothing is.
/// Its mints are those reached within a week, as fips-exit's advert names
/// them (its `terms` command, `Mint::known`): one never reached (its
/// address wrong, say) takes nothing, and is named nowhere.
pub fn of(site: &Site, until: u64, now: u64) -> Option<Advert> {
    let methods = site.methods().iter().filter_map(|word| Method::from_word(word)).collect();
    let mints = site.desk.as_ref().map_or_else(Vec::new, |desk| {
        desk.wallets.mints.iter().filter(|mint| mint.known()).map(|mint| mint.name.clone()).collect()
    });
    let offer = Offer {
        name: &site.config.name,
        price_msat_per_gb: site.config.price_msat_per_gb,
        methods,
        mints,
        packages: site.offered(now),
    };
    advert(offer, until, now)
}

/// What is on offer, as the payment service says it.
struct Offer<'a> {
    name: &'a str,
    price_msat_per_gb: u64,
    methods: Vec<Method>,
    mints: Vec<String>,
    packages: Vec<Package>,
}

/// The advert of `offer`, valid until `until`, as written at `now`: none
/// where nothing can be paid with or at, no package is offered, or no
/// client would list it.
fn advert(offer: Offer, until: u64, now: u64) -> Option<Advert> {
    if offer.methods.is_empty() || offer.mints.is_empty() || offer.packages.is_empty() {
        return None;
    }
    let terms = Terms {
        price_msat_per_gb: offer.price_msat_per_gb,
        methods: offer.methods,
        port: super::PAY_PORT,
        mints: offer.mints,
        packages: offer.packages,
    };
    let advert = Advert {
        access: Access::Paid,
        name: proto::tidy(offer.name, proto::MAX_NAME),
        about: String::new(),
        country: None,
        operator: None,
        uplink_mbit: None,
        up_permille: None,
        active_packages: None,
        expires: until,
        terms: Some(terms),
    };
    advert.tags(now).is_ok().then_some(advert)
}

/// `advert` as an event of `keys`, dated `now`, signed.
fn event(advert: &Advert, keys: &Keys, now: u64) -> Option<Event> {
    let tags: Vec<Tag> = advert.tags(now).ok()?.into_iter().map(Tag::parse).collect::<Result<_, _>>().ok()?;
    EventBuilder::new(Kind::from(proto::KIND), "")
        .tags(tags)
        .custom_created_at(Timestamp::from(now))
        .sign_with_keys(keys)
        .ok()
}

/// The TXT record that announces `event`, as fips-exit writes it
/// (`mdns_txt`): `v=1`, `npub=`, and the event in pieces `e0`, `e1`, ...,
/// written in ASCII (JSON's `\u` escapes), so that no piece is cut inside a
/// character.
fn txt(event: &Event) -> Vec<(String, String)> {
    let text = ascii(&event.as_json());
    let npub = event.pubkey.to_bech32().unwrap_or_default();
    let mut txt = vec![("v".to_string(), "1".to_string()), ("npub".to_string(), npub)];
    for (i, piece) in text.as_bytes().chunks(PIECE).enumerate() {
        txt.push((format!("e{i}"), String::from_utf8_lossy(piece).into_owned()));
    }
    txt
}

/// JSON with every character past ASCII written as its `\u` escapes, as
/// Python's `json.dumps` writes it: what is past ASCII in JSON is in its
/// strings, where an escape stands for it.
fn ascii(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    for c in json.chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            for unit in c.encode_utf16(&mut [0; 2]) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    out
}

/// The service's name, as people browsing see it: the advert's name, or
/// the start of the npub, within a DNS label, as fips-exit names it
/// (`mdns_name`).
fn service_name(name: &str, npub: &str) -> String {
    let mut name = if name.is_empty() { format!("fips exit {}", npub.get(..16).unwrap_or(npub)) } else { name.to_string() };
    while name.len() > NAME_BYTES {
        name.pop();
    }
    name
}

/// The announcement: what is announced, and where.
#[derive(Default)]
pub struct Announcer {
    /// What was last to be announced: the address on the Wi-Fi sold on, and
    /// the advert.
    wanted: Option<(IpAddr, Advert)>,
    /// The daemon that answers for it, and the service's full name.
    daemon: Option<(mdns_sd::ServiceDaemon, String)>,
    /// When it was last tried, where that failed.
    failed: Option<Instant>,
    /// Closed for good: the session is over.
    closed: bool,
}

impl Announcer {
    /// Whether an advert is announced now.
    pub fn announced(&self) -> bool {
        self.daemon.is_some()
    }

    /// Announce `wanted`'s advert at its address, signed by `keys` (asked
    /// for only then) and dated `now`; with nothing wanted, withdraw it.
    /// Nothing, where that is announced already, or once closed; tried
    /// again at the next call where there was no key (the node is being
    /// started again, after selling was lent its link), and after
    /// [`AGAIN`] where it failed otherwise.
    pub fn set(&mut self, wanted: Option<(IpAddr, Advert)>, keys: impl FnOnce() -> Option<Keys>, now: u64) {
        let again = self.failed.is_some_and(|at| at.elapsed() >= AGAIN);
        if self.closed || (wanted == self.wanted && !again) {
            return;
        }
        self.withdraw();
        self.wanted = wanted.clone();
        let Some((at, advert)) = wanted else { return };
        let Some(keys) = keys() else {
            self.wanted = None;
            return;
        };
        let announced = event(&advert, &keys, now)
            .ok_or_else(|| "not signed".to_string())
            .and_then(|event| {
                let npub = event.pubkey.to_bech32().unwrap_or_default();
                announce(at, &service_name(&advert.name, &npub), &npub, &txt(&event)).map_err(|e| e.to_string())
            });
        match announced {
            Ok(daemon) => {
                tracing::info!(%at, packages = advert.terms.as_ref().map_or(0, |terms| terms.packages.len()), "selling: announced");
                self.daemon = Some(daemon);
            }
            Err(e) => {
                tracing::warn!(%at, error = %e, "selling: not announced");
                self.failed = Some(Instant::now());
            }
        }
    }

    /// Take the announcement away: the daemon says goodbye for it, and
    /// stops. What is wanted next is announced, though it is what was.
    pub fn withdraw(&mut self) {
        self.wanted = None;
        self.failed = None;
        if let Some((daemon, fullname)) = self.daemon.take() {
            // The goodbye now, and its repeat 120 ms later (mdns-sd's), which
            // stopping the daemon at once would never send: its records stay
            // 75 minutes in a cache that misses the goodbye. Not waited for.
            let goodbye = daemon.unregister(&fullname);
            let stopping = std::thread::Builder::new().name("fips-sell-bye".into()).spawn(move || {
                if let Ok(goodbye) = goodbye {
                    let _ = goodbye.recv_timeout(Duration::from_secs(1));
                }
                std::thread::sleep(GOODBYE_AGAIN);
                let _ = daemon.shutdown();
            });
            if let Err(e) = stopping {
                tracing::warn!(error = %e, "selling: the announcement's goodbye said once");
            }
            tracing::info!("selling: announcement withdrawn");
        }
    }

    /// Take the announcement away for good: the session ends.
    pub fn close(&mut self) {
        self.withdraw();
        self.closed = true;
    }
}

impl Drop for Announcer {
    fn drop(&mut self) {
        self.withdraw();
    }
}

/// A daemon that announces `txt` as `name` on the interface whose address
/// is `at`, and on no other, and the service's full name.
fn announce(
    at: IpAddr,
    name: &str,
    npub: &str,
    txt: &[(String, String)],
) -> Result<(mdns_sd::ServiceDaemon, String), mdns_sd::Error> {
    // The host is the phone on that Wi-Fi; the port is none, as fips-exit's:
    // the exit is reached over the mesh, by its npub.
    let host = format!("fips-{}.local.", npub.get(5..21).unwrap_or("exit"));
    let mut info = mdns_sd::ServiceInfo::new(SERVICE, name, &host, at, 0, txt)?;
    info.set_interfaces(vec![mdns_sd::IfKind::Addr(at)]);
    let fullname = info.get_fullname().to_string();
    let daemon = mdns_sd::ServiceDaemon::new()?;
    let held = daemon
        .disable_interface(mdns_sd::IfKind::Predicate(mdns_sd::IfPredicate::new(move |i| i.ip() != at)))
        .and_then(|()| daemon.register(info));
    if let Err(e) = held {
        let _ = daemon.shutdown();
        return Err(e);
    }
    Ok((daemon, fullname))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::Term;

    const NOW: u64 = 1_800_000_000;

    fn package(id: &str, hours: u32) -> Package {
        Package { id: id.into(), bytes: 1_000_000_000, sat: 150, term: Term::Seconds(hours * 3600) }
    }

    fn offer(name: &str) -> Offer<'_> {
        Offer {
            name,
            price_msat_per_gb: 2_000_000,
            methods: vec![Method::Cashu],
            mints: vec!["https://mint.example.org".into()],
            packages: vec![package("1gb-3h", 3), package("500mb-1h", 1)],
        }
    }

    /// The TXT record is written from the event as fips-exit's script
    /// writes it: its vector, made there, comes out string for string.
    #[test]
    fn an_advert_is_announced_as_fips_exit_announces_it() {
        let vector: serde_json::Value = serde_json::from_str(include_str!("../exitfind_mdns_vector.json")).unwrap();
        let event = Event::from_json(vector["event"].to_string()).unwrap();
        let written: Vec<String> = txt(&event).into_iter().map(|(key, value)| format!("{key}={value}")).collect();
        let expected: Vec<String> =
            vector["txt"].as_array().unwrap().iter().map(|s| s.as_str().unwrap().to_string()).collect();
        assert_eq!(written, expected);
        assert!(written.iter().all(|string| string.len() <= 255 && string.is_ascii()));
    }

    /// What the phone announces is read back by a buyer's exit search as
    /// the advert it is: its offer, by the node's key, till the session's
    /// end.
    #[test]
    fn an_announced_advert_is_read_by_the_exit_search() {
        let until = NOW + 4 * 3600;
        let advert = advert(offer("Café ☕ on the bus"), until, NOW).unwrap();
        let keys = Keys::generate();
        let event = event(&advert, &keys, NOW).unwrap();
        let txt = txt(&event);
        let get = |key: &str| txt.iter().find(|(k, _)| k == key).map(|(_, value)| value.as_bytes().to_vec());
        let read = Event::from_json(crate::exitfind::announced(&get).unwrap()).unwrap();
        read.verify().unwrap();
        assert_eq!(read.pubkey, keys.public_key());
        assert_eq!(get("npub").unwrap(), keys.public_key().to_bech32().unwrap().as_bytes());
        let tags: Vec<Vec<String>> = read.tags.iter().map(|tag| tag.as_slice().to_vec()).collect();
        let read = Advert::read(&tags, read.created_at.as_secs(), NOW).unwrap();
        assert_eq!(read, advert);
        assert_eq!((read.access, read.expires, read.name.as_str()), (Access::Paid, until, "Café ☕ on the bus"));
        assert_eq!(read.terms.unwrap().port, super::super::PAY_PORT);
    }

    /// Nothing is announced where nothing can be bought: no way to pay
    /// (paused, no mint reached), no package fitting the session, or a
    /// session over; a name too long is cut, as clients would.
    #[test]
    fn an_advert_says_only_what_can_be_bought() {
        assert!(advert(offer("A phone"), NOW + 3600, NOW).is_some());
        assert_eq!(advert(Offer { methods: Vec::new(), ..offer("A phone") }, NOW + 3600, NOW), None);
        assert_eq!(advert(Offer { packages: Vec::new(), ..offer("A phone") }, NOW + 3600, NOW), None);
        assert_eq!(advert(Offer { mints: Vec::new(), ..offer("A phone") }, NOW + 3600, NOW), None, "no mint reached");
        assert_eq!(advert(offer("A phone"), NOW, NOW), None, "over");
        let long = "x".repeat(60);
        assert_eq!(advert(offer(&long), NOW + 3600, NOW).unwrap().name.len(), proto::MAX_NAME);
    }

    /// The service is named by the advert's name, or by the npub, within a
    /// DNS label.
    #[test]
    fn the_service_is_named_as_fips_exit_names_it() {
        let npub = "npub1lycg5qvjtrp3qjf5f7zl382j9x6nrjz9sdhenvyxq8c3808qxmus6gq266";
        assert_eq!(service_name("A phone", npub), "A phone");
        assert_eq!(service_name("", npub), "fips exit npub1lycg5qvjtrp");
        let cut = service_name(&"é".repeat(40), npub);
        assert!(cut.len() <= NAME_BYTES && cut.chars().all(|c| c == 'é'), "{cut}");
    }

    /// Announced, on loopback alone; withdrawn, and the same offer announced
    /// again after it (a pause, and going on); closed, for good.
    #[test]
    fn an_advert_is_announced_and_withdrawn() {
        let at: IpAddr = "127.0.0.1".parse().unwrap();
        let wanted = Some((at, advert(offer("A phone"), NOW + 3600, NOW).unwrap()));
        let keys = Keys::generate();
        let mut announcer = Announcer::default();
        announcer.set(wanted.clone(), || Some(keys.clone()), NOW);
        assert!(announcer.announced());
        announcer.set(wanted.clone(), || panic!("signed again, for the same"), NOW);
        announcer.withdraw();
        assert!(!announcer.announced());
        announcer.set(wanted.clone(), || Some(keys.clone()), NOW);
        assert!(announcer.announced(), "the same offer, after a withdrawal");
        announcer.set(None, || panic!("the key, for nothing"), NOW);
        assert!(!announcer.announced(), "nothing on offer");
        announcer.set(wanted.clone(), || Some(keys.clone()), NOW);
        announcer.close();
        announcer.set(wanted, || Some(keys.clone()), NOW);
        assert!(!announcer.announced(), "closed");
    }

    /// Announced on a real network and heard there, by hand:
    /// `FIPS_ANNOUNCE_AT=<an address of this host's Wi-Fi> cargo test
    /// --features sell announced_on_a_network -- --ignored`. It announces a
    /// throwaway key's advert on that network for a few seconds, which
    /// `avahi-browse -rt _fips-exit._udp` also shows meanwhile.
    #[test]
    #[ignore = "announces on a real network"]
    fn announced_on_a_network() {
        let at: IpAddr = std::env::var("FIPS_ANNOUNCE_AT").expect("FIPS_ANNOUNCE_AT").parse().unwrap();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        let advert = advert(offer("A phone, by hand"), now + 3600, now).unwrap();
        let keys = Keys::generate();
        let mut announcer = Announcer::default();
        announcer.set(Some((at, advert.clone())), || Some(keys.clone()), now);
        assert!(announcer.announced());
        let browser = mdns_sd::ServiceDaemon::new().unwrap();
        let elsewhere = mdns_sd::IfKind::Predicate(mdns_sd::IfPredicate::new(move |i| i.ip() != at));
        browser.disable_interface(elsewhere).unwrap();
        let browsing = browser.browse(SERVICE).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let heard = loop {
            let left = deadline.checked_duration_since(Instant::now()).expect("not heard in 10 seconds");
            if let Ok(mdns_sd::ServiceEvent::ServiceResolved(service)) = browsing.recv_timeout(left) {
                let txt = service.get_properties();
                let get = |key: &str| txt.get_property_val(key).flatten().map(<[u8]>::to_vec);
                let event = crate::exitfind::announced(&get).and_then(|json| Event::from_json(json).ok());
                if let Some(event) = event.filter(|event| event.pubkey == keys.public_key()) {
                    break (event, service.get_fullname().to_string());
                }
            }
        };
        heard.0.verify().unwrap();
        assert!(heard.1.starts_with("A phone, by hand."), "{}", heard.1);
        std::thread::sleep(Duration::from_secs(5));
        announcer.withdraw();
        let _ = browser.shutdown();
    }

    /// With nothing to announce, nothing is, and the node's key is not
    /// asked for; without a key (the node starting again) it is asked for
    /// again at the next call, and after a withdrawal (a pause, and the
    /// same offer after it); once closed, nothing is.
    #[test]
    fn an_advert_is_announced_again_after_a_withdrawal_and_never_once_closed() {
        let mut announcer = Announcer::default();
        announcer.set(None, || panic!("the key, for nothing"), NOW);
        assert!(!announcer.announced());
        let wanted = Some(("192.0.2.1".parse().unwrap(), advert(offer("A phone"), NOW + 3600, NOW).unwrap()));
        let asked = std::cell::Cell::new(0);
        // No key to sign with: tried, and not announced.
        let no_key = || {
            asked.set(asked.get() + 1);
            None
        };
        announcer.set(wanted.clone(), no_key, NOW);
        announcer.set(wanted.clone(), no_key, NOW);
        assert_eq!(asked.get(), 2, "tried again at once: the node is starting");
        announcer.withdraw();
        announcer.set(wanted.clone(), no_key, NOW);
        assert_eq!(asked.get(), 3, "the same, after a withdrawal");
        announcer.close();
        announcer.set(wanted, no_key, NOW);
        assert_eq!(asked.get(), 3, "closed");
        assert!(!announcer.announced());
    }
}
