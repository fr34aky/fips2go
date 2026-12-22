//! Finding exit nodes: the adverts exits publish on Nostr, and announce on
//! the local network.
//!
//! An exit that wants to be found publishes one event, signed with its own
//! fips key (`exit-node/advert.py`, where the format is specified). A fips
//! identity is a Nostr key, so the advert's author IS the exit: the npub
//! this module hands to the app is the one the node will route to, and
//! nobody else can advertise that exit. That is all an advert proves. Its
//! name and note are whatever the operator typed, and "open" is a claim.
//!
//! Where it looks:
//!
//! - The **mesh relays** from Settings (`exit_mesh_relays`, by default the
//!   one exits publish to, and `names_mesh_relays`; `ws://<npub>.fips`),
//!   each through its own loopback listener ([`MeshRelayProxy`]) for the
//!   length of one search. These answer with no internet at all, which is
//!   the case the feature exists for.
//! - The **public relays** exits publish to ([`ADVERT_RELAYS`]), or the
//!   user's own relays alone if they named any, only while Android reports
//!   a validated Internet: without one they would only be waited for.
//! - The **local network**, for three seconds of the search ([`LAN_WAIT`]),
//!   by mDNS: an exit with fips-exit's `ADVERT_MDNS=on` announces a DNS-SD
//!   service there, [`MDNS_SERVICE`], whose TXT record carries the same
//!   signed advert in pieces ([`announced`]; fips-exit's
//!   `payd/proto/vectors/mdns.json`, copied to `exitfind_mdns_vector.json`).
//!   What is announced counts only as a relay's event does, and such an exit
//!   is marked `announced_here`, which is all that is known: anyone on the
//!   network can announce a copy of any exit's current advert. Listened to
//!   on the interfaces the app names, those of every Wi-Fi (or Ethernet) it
//!   is on: its main Wi-Fi, the FIPS Hotspot's `!FIPS` beside it, a Wi-Fi
//!   with no internet; and not at all on mobile data alone: asking there
//!   says on that network that something looks for exits.
//!
//! Only ever on request (the Internet route screen's button): asking a
//! public relay for exit adverts tells it that this address is looking for
//! an exit.
//!
//! **Run by** ([`crate::runby`]): an advert may name the organization that
//! runs the exit (its `operator` tag), which is shown only where that
//! operator's own newest list names the exit too. Each relay is asked, on
//! the same connection and after its adverts, for the lists of the operators
//! its own adverts name, of those that hold: by author, so that lists anyone
//! can publish cannot crowd a company's out, and so that the question says
//! only what the adverts every client gets say. The newest list of each
//! operator shown is kept in the directory the app names, and counts where
//! no relay gives a newer one.
//!
//! Nothing found here is used by itself. The app lists it; the user adds an
//! exit and then selects it, as with one typed by hand.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use fips_exit_proto as proto;
use nostr_sdk::prelude::*;

use crate::meshhttp::MeshLink;
use crate::meshtcp::MeshRelayProxy;
use crate::runby::{self, Known};

/// NIP-78 application data, marked `fips-exit`: see `fips_exit_proto`.
const KIND: u16 = proto::KIND;
const D_TAG: &str = proto::D_TAG;
/// Adverts listed at most. Anyone can publish one; the list is for a person.
pub const MAX_ADVERTS: usize = 100;

/// The public relays exits publish to by default:
/// `fips_exit_proto::DEFAULT_RELAYS` without its first entry, the relay on
/// the mesh, which the app's Settings hold
/// (`ConfigStore.DEFAULT_EXIT_MESH_RELAYS`). Written out here so that
/// `exit-node/advert.py`'s test can hold its `default` (the two together)
/// equal to it; this module's test holds both equal to fips-exit's.
pub const ADVERT_RELAYS: [&str; 5] = [
    "wss://nos.lol",
    "wss://relay.snort.social",
    "wss://relay.nostr.net",
    "wss://nostr.bitcoiner.social",
    "wss://relay.primal.net",
];

/// The service exits announce themselves as on a local network (fips-exit's
/// `ADVERT_MDNS=on`), with their signed advert in its TXT record.
pub const MDNS_SERVICE: &str = "_fips-exit._udp.local.";
/// How long the local network is listened to, while the relays are asked.
pub const LAN_WAIT: Duration = Duration::from_secs(3);
/// The most pieces, and bytes, of one announced advert that are read (a
/// piece is at most 255 bytes, a TXT string's), and the most announcements
/// read: as fips-exit-pay reads them.
const MAX_PIECES: usize = 64;
const MAX_ANNOUNCED: usize = 8 * 1024;
const MAX_ANNOUNCEMENTS: usize = 500;

/// The event an announcement's TXT record carries (`get` is its value of a
/// key): its pieces `e0`, `e1`, ... joined, as fips-exit-pay reads them.
/// `None` for a record of another version, none, or one too large.
pub fn announced(get: &dyn Fn(&str) -> Option<Vec<u8>>) -> Option<Vec<u8>> {
    if get("v")? != b"1" {
        return None;
    }
    let mut text = Vec::new();
    for i in 0..MAX_PIECES {
        let Some(piece) = get(&format!("e{i}")) else {
            break;
        };
        text.extend_from_slice(&piece);
        if text.len() > MAX_ANNOUNCED {
            return None;
        }
    }
    (!text.is_empty()).then_some(text)
}

/// What is announced on these networks within `wait`: each announcement's
/// event, read and checked as a relay's is ([`raw_of`]), and each once, of
/// all of them together ([`merged`]). Listened to on `interfaces` alone (the
/// Wi-Fi's and Ethernet's the app names), so neither into the VPN's own TUN
/// nor on mobile data. One mDNS daemon for each network: a daemon keeps one
/// record of a name, and two networks can each have an exit of the same
/// name, which no one network's mDNS sets apart.
fn lan_raws(wait: Duration, interfaces: Vec<String>) -> Vec<Raw> {
    let listening: Vec<_> = interfaces
        .into_iter()
        .filter_map(|interface| {
            std::thread::Builder::new()
                .name("fips-exit-lan".into())
                .spawn(move || heard_on(wait, interface))
                .ok()
        })
        .collect();
    merged(listening.into_iter().map(|thread| thread.join().unwrap_or_default()))
}

/// What is announced on `interface` within `wait`, each announcement once
/// ([`heard`]): if mDNS cannot be held to that interface, nothing is
/// listened to.
fn heard_on(wait: Duration, interface: String) -> Vec<(EventId, Raw)> {
    let daemon = match mdns_sd::ServiceDaemon::new() {
        Ok(daemon) => daemon,
        Err(e) => {
            tracing::warn!(error = %e, "the local network not listened to for exits");
            return Vec::new();
        }
    };
    if let Err(e) = daemon.disable_interface(mdns_sd::IfKind::Predicate(mdns_sd::IfPredicate::new(
        move |i| i.name != interface,
    ))) {
        tracing::warn!(error = %e, "the local network not listened to for exits");
        let _ = daemon.shutdown();
        return Vec::new();
    }
    let Ok(browsing) = daemon.browse(MDNS_SERVICE) else {
        let _ = daemon.shutdown();
        return Vec::new();
    };
    let deadline = std::time::Instant::now() + wait;
    let mut heard_here = Vec::new();
    let mut seen = HashSet::new();
    while let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) {
        match browsing.recv_timeout(left) {
            Ok(mdns_sd::ServiceEvent::ServiceResolved(service)) => {
                let txt = service.get_properties();
                let get = |key: &str| txt.get_property_val(key).flatten().map(<[u8]>::to_vec);
                heard_here.extend(heard(&mut seen, &get));
            }
            Ok(_) => {}
            // Over, or the daemon gone.
            Err(_) => break,
        }
    }
    let _ = daemon.shutdown();
    heard_here
}

/// An announcement resolved (`get` is its TXT record's value of a key): the
/// advert it carries, marked as announced here, with its event's id, where
/// it is one, signed by its author, and new. Each once by that id (it is
/// resolved again per address and on updates); none past
/// [`MAX_ANNOUNCEMENTS`] of those read, which only adverts signed count
/// toward: what anyone announces unsigned uses up nothing.
fn heard(seen: &mut HashSet<EventId>, get: &dyn Fn(&str) -> Option<Vec<u8>>) -> Option<(EventId, Raw)> {
    if seen.len() >= MAX_ANNOUNCEMENTS {
        return None;
    }
    let event = Event::from_json(announced(get)?).ok()?;
    if seen.contains(&event.id) {
        return None;
    }
    let raw = raw_of(&event)?;
    seen.insert(event.id);
    Some((event.id, Raw { lan: true, ..raw }))
}

/// What each network had announced, as one: each announcement once, though
/// heard on two networks, and at most [`MAX_ANNOUNCEMENTS`].
fn merged(networks: impl Iterator<Item = Vec<(EventId, Raw)>>) -> Vec<Raw> {
    let mut seen = HashSet::new();
    let mut raws = Vec::new();
    for (id, raw) in networks.flatten() {
        if raws.len() < MAX_ANNOUNCEMENTS && seen.insert(id) {
            raws.push(raw);
        }
    }
    raws
}

/// One exit's advert, as the app shows it.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Advert {
    pub npub: String,
    /// The operator's name for it, possibly empty.
    pub name: String,
    /// The operator's note, possibly empty.
    pub about: String,
    /// `"open"`, `"allow-list"` or `"paid"`: what the operator says.
    pub access: String,
    /// Where the operator says it is: ISO 3166-1 alpha-2, if it says.
    pub country: Option<String>,
    /// What it costs, for a paid exit: what the operator says. The exit is
    /// asked for its own terms before anything is paid.
    pub terms: Option<Terms>,
    /// Unix seconds the advert was made, and until when it is valid.
    pub created_at: u64,
    pub expires: u64,
    /// Whether an advert of it that holds was announced on this network:
    /// what is known, not where the exit is (see the module's note).
    pub announced_here: bool,
    /// The key (hex) of the organization the advert says runs the exit: a
    /// claim, until that operator's own list names the exit too.
    #[serde(skip)]
    pub names: Option<String>,
    /// Who runs it, where both say it ([`runby`]); `None` otherwise, which
    /// makes an exit no less.
    pub operator: Option<RunBy>,
    /// What the exit says of itself, where it says anything: the operator's
    /// word, as `fips-exit-pay find --json`'s `says`.
    pub says: Option<Says>,
    /// What this phone's own sessions say of it ([`crate::history`]),
    /// where it used it.
    pub history: Option<Shown>,
    /// Unix seconds this phone first listed it, where that is noted.
    pub known_since: Option<u64>,
    /// Of this phone's paid purchases there in the last 90 days, how many
    /// were given tokens and how many not, by the exit's doing, as the shop
    /// kept them ([`crate::tokens::counted`]; `fips-exit-pay find --json`'s
    /// `tokens`); none where it kept none.
    pub tokens: Option<Purchases>,
    /// The relays that gave an advert of it, as the search named them (a
    /// mesh relay by its `ws://<npub>.fips` URL): what one of them has of
    /// its certificates is all it has ([`crate::others`]).
    pub carried_by: Vec<String>,
}

/// What an exit says of itself in its advert (fips-exit's
/// `docs/reputation.md`, *The exit's own figures*): its uplink in Mbit/s,
/// how much of the last 30 days it was up, in per mille, as its own
/// hourly runs found it, and at least how many packages bought there are
/// live, a paid exit's band of them (fips-exit-proto's `ACTIVE_BANDS`:
/// never the number, nothing under 5). Any may be missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Says {
    pub uplink_mbit: Option<u32>,
    pub up_permille: Option<u16>,
    pub active_packages: Option<u32>,
}

/// Of this phone's purchases at an exit, those given tokens and those not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Purchases {
    pub given: usize,
    pub none: usize,
}

/// What the shop kept of this phone's purchases at `npub` in `shop_dir`, as
/// [`Purchases`], at `now`; none where it kept none.
fn purchases(shop_dir: &Path, npub: &str, now: u64) -> Option<Purchases> {
    let (given, none) = crate::tokens::counted(&crate::shop::Kept::at(shop_dir, npub).reports(), now);
    ((given, none) != (0, 0)).then_some(Purchases { given, none })
}

/// What this phone's history says of an exit, as fips-exit's
/// `fips-exit-pay find --json` says it: `state` is `worked`, `none` or
/// `avoid` (fips-exit-proto's `history::Standing`); `last` and `unserved`
/// unix seconds; `mbit_s` to a tenth.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Shown {
    pub state: &'static str,
    pub sessions: usize,
    pub reached: usize,
    pub last: u64,
    pub latency_ms: Option<u64>,
    pub mbit_s: Option<f64>,
    pub drops: u64,
    /// Of its packages that are over: false where those it did not serve
    /// as paid weigh more, in the sat this phone paid, than those it did;
    /// true where it served them all; none otherwise, or where none is over.
    pub served_as_paid: Option<bool>,
    /// When it last stopped carrying while it said this phone's package
    /// was live, of a package it did not serve as paid.
    pub unserved: Option<u64>,
    /// Its packages that are over, and were in use: how many it served as
    /// paid, and how many not. A paid session that names no package is one
    /// of its own.
    pub packages_served: usize,
    pub packages_unserved: usize,
    /// The package in use, not judged yet.
    pub running: Option<Running>,
}

/// The package in use: its time in use and, of that, unserved, and paused,
/// in seconds. It is judged on its time not paused (fips-exit-proto,
/// `InUse::served`), and so is its share unserved shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Running {
    pub seconds: u64,
    pub unserved_seconds: u64,
    pub paused_seconds: u64,
}

impl Shown {
    pub fn of(summary: &proto::history::Summary) -> Shown {
        Shown {
            state: summary.standing.word(),
            sessions: summary.sessions,
            reached: summary.reached,
            last: summary.last,
            latency_ms: summary.latency_ms,
            mbit_s: summary.peak_bps.map(|bps| (bps as f64 / 1e5).round() / 10.0),
            drops: summary.drops,
            served_as_paid: summary.served_as_paid,
            unserved: summary.unserved,
            packages_served: summary.packages_served,
            packages_unserved: summary.packages_unserved,
            running: summary.running.map(|running| Running {
                seconds: running.seconds,
                unserved_seconds: running.unserved_seconds,
                paused_seconds: running.paused_seconds,
            }),
        }
    }
}

/// Of the exits that `raws` advertise, what `sessions` say of each, in the
/// window before `now`: by npub, of those this phone used. Each package
/// weighs the sat this phone paid into it, as the shop keeps that in
/// `shop_dir` (`shop::Kept::bought`); each the same where none is kept.
fn summaries(
    raws: &[Raw],
    sessions: &[proto::history::Session],
    now: u64,
    shop_dir: Option<&Path>,
) -> HashMap<String, proto::history::Summary> {
    if sessions.is_empty() {
        return HashMap::new();
    }
    let npubs: HashSet<&str> = raws.iter().map(|raw| raw.npub.as_str()).collect();
    npubs
        .into_iter()
        .filter_map(|npub| {
            let peer = fips::fips_core::identity::PeerIdentity::from_npub(npub).ok()?;
            let exit = std::net::Ipv6Addr::from(*peer.address().as_bytes());
            // An npub, read as one: it names no other file.
            let bought = shop_dir
                .map(|dir| crate::shop::Kept::at(dir, npub).bought())
                .unwrap_or_default();
            let sat_of = |package: &str| bought.get(package).copied();
            let summary = proto::history::summary_weighed(sessions, exit, now, &sat_of)?;
            Some((npub.to_string(), summary))
        })
        .collect()
}

/// The file in the keep directory that says when each exit was first
/// listed: `<npub> <first> <last>` a line, unix seconds, as
/// `fips-exit-pay find` keeps its own; the [`SEEN_KEPT`] listed last.
const SEEN: &str = "seen";
const SEEN_KEPT: usize = 1000;

/// Note that the exits `npubs` were listed at `now`, in `dir`; when each
/// was first listed, as noted.
fn seen(dir: &Path, npubs: &[&str], now: u64) -> std::io::Result<HashMap<String, u64>> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let file = dir.join(SEEN);
    std::fs::create_dir_all(dir)?;
    let mut noted: HashMap<String, (u64, u64)> = HashMap::new();
    let text = match std::fs::read(&file) {
        Ok(bytes) => match String::from_utf8(bytes) {
            Ok(text) => text,
            // Not text: set aside, for whoever looks, not written over;
            // the notes start again.
            Err(_) => {
                std::fs::rename(&file, dir.join(format!("{SEEN}.unread")))?;
                tracing::warn!("the exits' first sightings could not be read: set aside, noted again from now");
                String::new()
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    for line in text.lines() {
        let words: Vec<&str> = line.split_ascii_whitespace().collect();
        if let [npub, first, last] = words[..]
            && npub.starts_with("npub1")
            && npub.bytes().all(|b| b.is_ascii_alphanumeric())
            && let (Ok(first), Ok(last)) = (first.parse::<u64>(), last.parse::<u64>())
        {
            noted.insert(npub.to_string(), (first.min(last), last));
        }
    }
    for npub in npubs {
        let seen = noted.entry(npub.to_string()).or_insert((now, now));
        seen.1 = seen.1.max(now);
    }
    let firsts = npubs
        .iter()
        .filter_map(|npub| Some((npub.to_string(), noted.get(*npub)?.0)))
        .collect();
    let mut kept: Vec<(String, (u64, u64))> = noted.into_iter().collect();
    kept.sort_by(|a, b| b.1 .1.cmp(&a.1 .1).then_with(|| a.0.cmp(&b.0)));
    kept.truncate(SEEN_KEPT);
    let text: String = kept
        .iter()
        .map(|(npub, (first, last))| format!("{npub} {first} {last}\n"))
        .collect();
    let new = dir.join(format!(".{SEEN}.new"));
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
        std::fs::rename(&new, &file)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    written.map(|()| firsts)
}

/// The organization that runs an exit: its advert names it, and its newest
/// list names the exit. The name and the note are its word.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct RunBy {
    pub npub: String,
    /// Its name for itself, possibly empty.
    pub name: String,
    /// Its note, possibly empty.
    pub about: String,
    /// Unix seconds its list was signed.
    pub list_at: u64,
    /// Whether a relay gave that list in this search; otherwise it is the one
    /// kept on this phone, newer than any a relay gave.
    pub current: bool,
}

/// A paid exit's terms, as its advert says them.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Terms {
    /// Millisatoshi per gigabyte (10^9 bytes).
    pub price_msat_per_gb: u64,
    /// The ways of paying on offer that this app knows the words of.
    pub methods: Vec<String>,
    /// The payment service's TCP port on the exit's fips address.
    pub port: u16,
    /// Prepaid packages: what each gives, for how much, for how long.
    pub packages: Vec<Package>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Package {
    pub id: String,
    pub bytes: u64,
    pub sat: u64,
    /// Its term: in days, or in seconds (a phone's packages of hours, in
    /// a `package-seconds` tag). One of the two, the other not said.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub days: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seconds: Option<u32>,
}

/// A received event, reduced to what [`advert_of`] reads. Its signature has
/// been checked by then.
pub struct Raw {
    pub npub: String,
    pub kind: u16,
    pub created_at: u64,
    pub tags: Vec<Vec<String>>,
    /// Announced on this network, not given by a relay.
    pub lan: bool,
}

/// The advert in `raw`, if it is one this app can use now: the right kind,
/// and then whatever `fips_exit_proto` reads from its tags, which is the
/// one reader fips-exit's publishers are held to (`vectors/advert.json`
/// there): the marker, this app's contract version (`exit.rs`), a known
/// access word, valid at `now`, a country that is one, and a paid exit's
/// terms all there and in order. Name and note are tidied there too: one
/// line, nothing hidden that could reorder what is shown next to it.
/// `None` for anything else: an advert is untrusted input, and one that is
/// odd is not shown rather than half shown.
pub fn advert_of(raw: &Raw, now: u64) -> Option<Advert> {
    if raw.kind != KIND {
        return None;
    }
    let read = proto::Advert::read(&raw.tags, raw.created_at, now)?;
    let terms = read.terms.map(|terms| Terms {
        price_msat_per_gb: terms.price_msat_per_gb,
        methods: terms
            .methods
            .iter()
            .map(|method| method.word().to_string())
            .collect(),
        port: terms.port,
        packages: terms
            .packages
            .into_iter()
            .map(|package| {
                let (days, seconds) = match package.term {
                    proto::Term::Days(days) => (Some(days), None),
                    proto::Term::Seconds(seconds) => (None, Some(seconds)),
                };
                Package {
                    id: package.id,
                    bytes: package.bytes,
                    sat: package.sat,
                    days,
                    seconds,
                }
            })
            .collect(),
    });
    Some(Advert {
        npub: raw.npub.clone(),
        name: read.name,
        about: read.about,
        access: read.access.word().to_string(),
        country: read.country,
        terms,
        created_at: raw.created_at,
        expires: read.expires,
        announced_here: false,
        names: read.operator,
        operator: None,
        says: (read.uplink_mbit.is_some() || read.up_permille.is_some() || read.active_packages.is_some())
            .then_some(Says {
                uplink_mbit: read.uplink_mbit,
                up_permille: read.up_permille,
                active_packages: read.active_packages,
            }),
        history: None,
        known_since: None,
        tokens: None,
        carried_by: Vec::new(),
    })
}

/// Who runs each exit of `list`, where its advert names an operator whose
/// list, among `lists`, names the exit too.
pub fn with_operators(list: &mut [Advert], lists: &HashMap<String, (Known, bool)>) {
    for advert in list {
        let Ok(exit) = PublicKey::from_bech32(&advert.npub) else {
            continue;
        };
        advert.operator = runby::run_by(advert.names.as_deref(), &exit.to_hex(), lists).and_then(|(known, current)| {
            Some(RunBy {
                npub: PublicKey::from_hex(&known.operator).ok()?.to_bech32().ok()?,
                name: known.list.name.clone(),
                about: known.list.about.clone(),
                list_at: known.created_at,
                current: *current,
            })
        });
    }
}

/// The operator (key, hex) that the advert in `raw` names, if it holds at
/// `now`, so that what nobody signed, or what is out of date, asks for
/// nothing.
fn named_operator(raw: &Raw, now: u64) -> Option<String> {
    advert_of(raw, now)?.names.filter(|key| PublicKey::from_hex(key).is_ok())
}

/// For each of the user's own exits (`own`, keys, hex) whose newest advert
/// among `raws` holds at `now`: the operator it names, or none, and its date
/// ([`runby::Named`]). The newest first, then read, as fips-exit's client
/// takes it (`newest_adverts` in `find.rs` there), since both keep what it
/// names in one file: an exit whose newest advert does not hold, run out or
/// in a form this app cannot read, counts nothing, not its older one.
fn named_by_own(raws: &[Raw], own: &[String], now: u64) -> runby::Named {
    let advert = |raw: &&Raw| {
        raw.kind == KIND
            && raw.tags.iter().any(|tag| tag.len() > 1 && tag[0] == "d" && tag[1] == D_TAG)
    };
    let mut newest: HashMap<String, &Raw> = HashMap::new();
    for raw in raws.iter().filter(advert) {
        let Ok(key) = PublicKey::from_bech32(&raw.npub) else {
            continue;
        };
        let exit = key.to_hex();
        if own.contains(&exit) && newest.get(&exit).is_none_or(|have| raw.created_at > have.created_at) {
            newest.insert(exit, raw);
        }
    }
    newest
        .into_iter()
        .filter_map(|(exit, raw)| {
            let advert = advert_of(raw, now)?;
            Some((exit, (advert.names, advert.created_at)))
        })
        .collect()
}

/// Where an exit stands in the list: those that serve anyone (open), then
/// those that serve anyone who pays, then those that serve whom their
/// operator added.
fn rank(access: &str) -> u8 {
    match access {
        "open" => 0,
        "paid" => 1,
        _ => 2,
    }
}

/// The list to show: one advert per exit (its newest), never this node's
/// own, only those whose newest advert says they are in `country` if one is
/// asked for; by what this phone's history says of each (`standing`:
/// *worked for you* first, *avoid* last, as `fips-exit-pay find` orders
/// them), then open exits first, then paid ones, then allow-list ones, each
/// the most recently published first; at most [`MAX_ADVERTS`]. The country
/// is applied to each exit's newest advert, so that one it said once and no
/// longer says does not list it; and before the list is cut, so that the
/// exits of a country are not cut away by those of others.
pub fn select(
    raws: &[Raw],
    own_npub: &str,
    now: u64,
    country: Option<&str>,
    standing: &dyn Fn(&str) -> proto::history::Standing,
) -> Vec<Advert> {
    // Exits of which an advert that holds was announced here: not merely
    // something they once signed.
    let here: HashSet<&str> = raws
        .iter()
        .filter(|raw| raw.lan && advert_of(raw, now).is_some())
        .map(|raw| raw.npub.as_str())
        .collect();
    let mut newest: HashMap<&str, Advert> = HashMap::new();
    for raw in raws {
        if raw.npub == own_npub {
            continue;
        }
        let Some(advert) = advert_of(raw, now) else {
            continue;
        };
        match newest.get(raw.npub.as_str()) {
            Some(have) if have.created_at >= advert.created_at => {}
            _ => {
                newest.insert(raw.npub.as_str(), advert);
            }
        }
    }
    let mut list: Vec<Advert> = newest
        .into_values()
        .filter(|advert| country.is_none_or(|wanted| advert.country.as_deref() == Some(wanted)))
        .map(|advert| Advert {
            announced_here: here.contains(advert.npub.as_str()),
            ..advert
        })
        .collect();
    list.sort_by(|a, b| {
        standing(&a.npub)
            .cmp(&standing(&b.npub))
            .then(rank(&a.access).cmp(&rank(&b.access)))
            .then(b.created_at.cmp(&a.created_at))
            .then(a.npub.cmp(&b.npub))
    });
    list.truncate(MAX_ADVERTS);
    list
}

/// What a search asked and found.
#[derive(Debug, serde::Serialize)]
pub struct Found {
    pub exits: Vec<Advert>,
    /// Relays asked, by kind: so the app can say "no mesh relay is set"
    /// instead of "nothing found".
    pub mesh_relays: usize,
    pub public_relays: usize,
    /// Of the exits listed, those announced on this network.
    pub announced_here: usize,
    /// The country asked for, if one was.
    pub country: Option<String>,
    /// Relays that answered: none, and an exit's operator can only be one
    /// whose list was kept here.
    pub relays_reached: usize,
    /// Those relays, as the search named them: asked again for what others
    /// can see of the exits listed ([`crate::others`]).
    pub relays_answered: Vec<String>,
}

/// Ask the relays for exit adverts, and listen on `lan_interfaces` (every
/// Wi-Fi's and Ethernet's the app names; none on mobile data alone) for
/// those announced there.
/// Blocking, up to about `timeout`. `mesh_relays` are `ws://<npub>.fips…`
/// URLs; `public_relays` are asked only when `online`. With a `country`,
/// only exits that say they are there are listed; it is not sent to any
/// relay. The operators' lists are kept in `keep_dir`, if one is named; the
/// operators that run one of `own_exits` (the user's exit list, npubs; none
/// where it could not be read) stay kept. What this phone's sessions say of
/// each exit is read from `history` (fips2go's exit history), each package
/// weighed by what the shop kept in `shop_dir` was paid for it, and when it
/// was first listed is noted in `keep_dir`.
#[allow(clippy::too_many_arguments)]
pub fn find(
    link: &Arc<MeshLink>,
    mesh_relays: &[String],
    public_relays: &[String],
    online: bool,
    own_npub: &str,
    country: Option<&str>,
    lan_interfaces: &[String],
    keep_dir: Option<&Path>,
    own_exits: Option<&[String]>,
    history: Option<&Path>,
    shop_dir: Option<&Path>,
    timeout: Duration,
) -> Result<Found, String> {
    if country.is_some_and(|code| !proto::is_country(code)) {
        return Err("not a country: two capital letters, ISO 3166-1 (DE, IS, US, …)".into());
    }
    // The listeners live for this search only.
    // Each with the URL Settings names it by.
    let proxies: Vec<(&String, MeshRelayProxy)> = mesh_relays
        .iter()
        .filter_map(|url| match MeshRelayProxy::start(link.clone(), url) {
            Ok(p) => Some((url, p)),
            Err(e) => {
                tracing::warn!(error = %e, "mesh relay not asked for exit adverts");
                None
            }
        })
        .collect();
    let mut urls: Vec<String> = proxies.iter().map(|(_, p)| p.local_url.clone()).collect();
    let mesh_count = urls.len();
    let public: &[String] = if online { public_relays } else { &[] };
    urls.extend(public.iter().cloned());
    // The local network, listened to meanwhile: with no relay to ask too.
    let heard = if lan_interfaces.is_empty() {
        None
    } else {
        let interfaces = lan_interfaces.to_vec();
        Some(
            std::thread::Builder::new()
                .name("fips-exit-lan".into())
                .spawn(move || lan_raws(LAN_WAIT, interfaces))
                .map_err(|e| format!("thread: {e}"))?,
        )
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let fetched = if urls.is_empty() {
        Fetched::default()
    } else {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("runtime: {e}"))?;
        rt.block_on(fetch(&urls, country.is_some(), timeout, now))
    };
    let Fetched { mut raws, lists, reached, carried, answered } = fetched;
    // A mesh relay by its own URL, not its listener's.
    let named = |url: &String| -> String {
        proxies.iter().find(|(_, p)| p.local_url == *url).map_or_else(|| url.clone(), |(named, _)| (*named).clone())
    };
    let lan = heard
        .map(|thread| thread.join().unwrap_or_default())
        .unwrap_or_default();
    let lan_count = lan.len();
    raws.extend(lan);
    // What this phone's own sessions say of each: the order, and the line.
    let sessions = history.map(crate::history::sessions_in).unwrap_or_default();
    let summaries = summaries(&raws, &sessions, now, shop_dir);
    let standing = |npub: &str| {
        summaries
            .get(npub)
            .map_or(proto::history::Standing::None, |summary| summary.standing)
    };
    let mut exits = select(&raws, own_npub, now, country, &standing);
    for exit in &mut exits {
        exit.carried_by = carried.get(&exit.npub).map(|urls| urls.iter().map(named).collect()).unwrap_or_default();
        exit.history = summaries.get(&exit.npub).map(Shown::of);
        // An npub, read as one (`select`): it names no other file.
        exit.tokens = shop_dir.and_then(|dir| purchases(dir, &exit.npub, now));
    }
    if let Some(dir) = keep_dir {
        let listed: Vec<&str> = exits.iter().map(|exit| exit.npub.as_str()).collect();
        match seen(dir, &listed, now) {
            Ok(firsts) => {
                for exit in &mut exits {
                    exit.known_since = firsts.get(&exit.npub).copied();
                }
            }
            Err(e) => tracing::warn!(error = %e, "when exits were first listed is not noted"),
        }
    }
    let announced_here = exits.iter().filter(|exit| exit.announced_here).count();
    // Who runs each: the lists the relays gave and those kept, the newer of
    // each operator.
    let kept: Vec<Known> = keep_dir.map(runby::kept).unwrap_or_default().into_iter().map(|kept| kept.known).collect();
    let found = runby::newest(lists);
    let given: Vec<Known> = found.values().cloned().collect();
    let lists = runby::merged(found, kept);
    with_operators(&mut exits, &lists);
    if let Some(dir) = keep_dir {
        let shown: Vec<String> = exits
            .iter()
            .filter(|exit| exit.operator.is_some())
            .filter_map(|exit| exit.names.clone())
            .collect();
        let shown: Vec<&str> = shown.iter().map(String::as_str).collect();
        let npubs = own_exits.unwrap_or_default();
        let own: Vec<String> = npubs
            .iter()
            .filter_map(|npub| PublicKey::from_bech32(npub).ok())
            .map(|key| key.to_hex())
            .collect();
        // A list not read whole takes nothing away from what is kept.
        let own_whole = own_exits.is_some() && own.len() == npubs.len();
        let named = named_by_own(&raws, &own, now);
        let given: Vec<&Known> = given.iter().collect();
        if let Err(e) = runby::keep(dir, &given, &shown, &named, &own, own_whole, now) {
            tracing::warn!(error = %e, "the operators' lists not kept");
        }
    }
    tracing::info!(
        mesh_relays = mesh_count,
        public_relays = public.len(),
        relays_reached = reached,
        events = raws.len(),
        announced = lan_count,
        exits = exits.len(),
        run_by = exits.iter().filter(|exit| exit.operator.is_some()).count(),
        "looked for exit adverts"
    );
    Ok(Found {
        exits,
        mesh_relays: mesh_count,
        public_relays: public.len(),
        announced_here,
        country: country.map(str::to_string),
        relays_reached: reached,
        relays_answered: answered.iter().map(named).collect(),
    })
}

/// The tags an advert has once: of each, the first is kept, as
/// `fips_exit_proto` reads it.
const ONCE: [&str; 14] = [
    "d",
    "v",
    "access",
    "name",
    "about",
    "country",
    "operator",
    "uplink",
    "up",
    "active",
    "price",
    "pay",
    "port",
    "expiration",
];
/// The tags a paid advert may have several of, and how many it may have.
/// One more than that is kept, so that the reader sees there are too many
/// and refuses the advert, as it would have with all of them. Packages in
/// days and in seconds share one limit: one more of each still says so.
const MANY: [(&str, usize); 3] = [
    ("mint", proto::MAX_MINTS + 1),
    ("package", proto::MAX_PACKAGES + 1),
    ("package-seconds", proto::MAX_PACKAGES + 1),
];
/// Words kept of a tag, its name among them: `pay` names the ways of paying
/// (one more than the reader takes, as above), a package (`package`, or
/// `package-seconds`) has four values, every other tag one.
fn words_kept(name: &str) -> usize {
    match name {
        "pay" => 1 + proto::MAX_METHODS + 1,
        "package" | "package-seconds" => 5,
        _ => 2,
    }
}
/// A value is cut here before anything looks at it: the longest real one,
/// `about`, is 200 characters, and a mint 256 bytes. One cut at this length
/// is still too long for whatever limit the reader holds it to.
const MAX_TAG_BYTES: usize = 1024;
/// Events read from the relays in one search, all relays together.
const MAX_EVENTS: usize = 2000;

/// What [`advert_of`] needs of a received event, and nothing more. `None`
/// when the signature does not verify: the pool checks too, but an advert is
/// only its signature, so this is the line that must not be lost.
fn raw_of(event: &Event) -> Option<Raw> {
    event.verify().ok()?;
    Some(Raw {
        npub: event.pubkey.to_bech32().ok()?,
        kind: event.kind.as_u16(),
        created_at: event.created_at.as_secs(),
        tags: kept(event.tags.iter().map(|tag| tag.as_slice())),
        lan: false,
    })
}

/// Of an event's `tags`, what an advert is read from: the first of each tag
/// it has once, as many of those it has several of as the reader would
/// take and one more, each cut to the words it has and each word to
/// [`MAX_TAG_BYTES`]. Whether an advert is listed is decided on what is
/// kept as it would be on all of it: a tag that is there without its value
/// is kept without it, to be refused for that. Only a name or a note padded
/// with more than [`MAX_TAG_BYTES`] of what is not shown reads shorter than
/// all of it would: it is cut before it is tidied. Whatever a relay sends,
/// a record stays small.
fn kept<'a>(tags: impl Iterator<Item = &'a [String]>) -> Vec<Vec<String>> {
    let mut kept: Vec<Vec<String>> = Vec::new();
    for tag in tags {
        let Some(name) = tag.first() else { continue };
        let room = match MANY.iter().find(|(many, _)| many == name) {
            Some((_, most)) => kept.iter().filter(|t| &t[0] == name).count() < *most,
            None => ONCE.contains(&name.as_str()) && !kept.iter().any(|t| &t[0] == name),
        };
        if !room {
            continue;
        }
        let words = tag.iter().take(words_kept(name)).map(|word| {
            let mut end = word.len().min(MAX_TAG_BYTES);
            while !word.is_char_boundary(end) {
                end -= 1;
            }
            word[..end].to_string()
        });
        kept.push(words.collect());
    }
    kept
}

/// Operators whose lists are asked for in one question, and lists asked for
/// each: a relay keeps an author's newest, and some keep more. A full answer
/// may have left an operator out, crowded by others' older lists: those it
/// left out are asked again, in as many questions as this at most, within
/// the search's time.
const OPERATORS_ASKED: usize = 50;
const LISTS_EACH: usize = 2;
const LIST_QUESTIONS: usize = 10;

/// What the relays gave: the adverts (each event once), the lists of the
/// operators each relay's own adverts name (each holds, not yet the newest of
/// its operator), and how many relays answered at all; which relays gave an
/// advert of each exit (npub), and those that answered (as dialled).
#[derive(Default)]
struct Fetched {
    raws: Vec<Raw>,
    lists: Vec<Known>,
    reached: usize,
    carried: HashMap<String, Vec<String>>,
    answered: Vec<String>,
}

/// What one relay gave: the adverts no other relay had given, the newest
/// list of each operator asked of it, and whether it was reached; the
/// exits (npubs) it gave an advert of, given before or not.
#[derive(Default)]
struct Answered {
    url: String,
    raws: Vec<Raw>,
    lists: HashMap<String, Known>,
    reached: bool,
    carried: Vec<String>,
}

/// What the relays of one search have sent so far, all together: the events
/// read, at most [`MAX_EVENTS`], and the ids of the adverts kept.
#[derive(Clone, Default)]
struct Read {
    events: Arc<AtomicUsize>,
    kept: Arc<Mutex<HashSet<EventId>>>,
}

/// The adverts the relays at `urls` send, and the lists of the operators
/// they name. A relay is asked for its newest [`MAX_ADVERTS`] × 4 adverts,
/// or, where only one country is wanted (which a relay cannot be asked for:
/// it indexes no such tag), for as many as one search reads at most,
/// [`MAX_EVENTS`]; that one country's exits may be further down a relay's
/// list than the newest. What a relay holds beyond what it sends is not seen
/// either way. The relays are asked all at once, each on its own connection,
/// for its adverts and then for the lists of the operators those of them
/// that hold at `now` name ([`ask`]).
async fn fetch(urls: &[String], one_country: bool, timeout: Duration, now: u64) -> Fetched {
    let client = Client::default();
    let mut added = Vec::new();
    for url in urls {
        // A relay the library will not take is one relay fewer, not a
        // failed search; one named twice is asked once.
        match client.add_relay(url.as_str()).await {
            Ok(true) => added.push(url.clone()),
            Ok(false) => {}
            Err(e) => tracing::debug!(error = %e, "relay not asked for exit adverts"),
        }
    }
    client.connect().await;
    let filter = Filter::new()
        .kind(Kind::from(KIND))
        .identifier(D_TAG)
        // More than is shown: several relays hold the same adverts, and
        // expired ones are still stored by relays that ignore NIP-40.
        .limit(if one_country {
            MAX_EVENTS
        } else {
            MAX_ADVERTS * 4
        });
    let deadline = tokio::time::Instant::now() + timeout;
    let read = Read::default();
    let mut asked = tokio::task::JoinSet::new();
    for url in added {
        asked.spawn(ask(client.clone(), url, filter.clone(), deadline, read.clone(), now));
    }
    let mut fetched = Fetched::default();
    while let Some(answered) = asked.join_next().await {
        let Ok(answered) = answered else { continue };
        fetched.raws.extend(answered.raws);
        fetched.lists.extend(answered.lists.into_values());
        fetched.reached += usize::from(answered.reached);
        if answered.reached {
            fetched.answered.push(answered.url.clone());
        }
        for npub in answered.carried {
            fetched.carried.entry(npub).or_default().push(answered.url.clone());
        }
    }
    client.shutdown().await;
    fetched
}

/// Ask the relay at `url` for adverts, and then, on the same connection and
/// before `deadline`, for the lists of the operators those of its adverts
/// that hold at `now` name: a relay is asked for the lists its own adverts
/// name, not for those named on other relays (an exit carries its operator's
/// list to the relays it publishes to, every hour). `read` is what all the
/// relays of the search have sent so far.
async fn ask(
    client: Client,
    url: String,
    filter: Filter,
    deadline: tokio::time::Instant,
    read: Read,
    now: u64,
) -> Answered {
    let mut answered = Answered { url: url.clone(), ..Answered::default() };
    let most = filter.limit.unwrap_or(MAX_EVENTS);
    // The operators this relay's own adverts name, kept or not: those are
    // asked of it. Each a key, at most one per event it sent.
    let mut named: Vec<String> = Vec::new();
    // Streamed, so the count is ours to bound: the library limits a
    // message's size, not how many a relay sends. Each event is reduced at
    // once to the few short tags an advert has ([`raw_of`]), so what the
    // relays can make this hold is a bounded number of small records,
    // whatever they send: every event counts toward [`MAX_EVENTS`], of all
    // the relays together, kept or not, and its kind is looked at before its
    // signature is checked.
    if let Some(left) = deadline.checked_duration_since(tokio::time::Instant::now()) {
        match client.stream_events_from([url.as_str()], filter, left).await {
            Ok(mut stream) => {
                let mut received = 0;
                while let Some(event) = stream.next().await {
                    received += 1;
                    let all = read.events.fetch_add(1, Ordering::Relaxed) + 1;
                    if all > MAX_EVENTS {
                        tracing::debug!("stopped reading exit adverts at the search's limit");
                        break;
                    }
                    if event.kind == Kind::from(KIND)
                        && let Some(raw) = raw_of(&event)
                    {
                        if let Some(key) = named_operator(&raw, now)
                            && !named.contains(&key)
                        {
                            named.push(key);
                        }
                        if !answered.carried.contains(&raw.npub) && answered.carried.len() < MAX_EVENTS {
                            answered.carried.push(raw.npub.clone());
                        }
                        let new = {
                            let mut kept = read.kept.lock().unwrap_or_else(|e| e.into_inner());
                            kept.len() < MAX_EVENTS && kept.insert(event.id)
                        };
                        if new {
                            answered.raws.push(raw);
                        }
                    }
                    if received >= most {
                        tracing::debug!("stopped reading a relay's exit adverts at the limit");
                        break;
                    }
                }
            }
            Err(e) => tracing::debug!(error = %e, "no exit adverts fetched"),
        }
    }
    answered.reached = client.relay(url.as_str()).await.is_ok_and(|relay| relay.stats().success() > 0);
    let mut left: Vec<&str> = named.iter().map(String::as_str).collect();
    for _ in 0..LIST_QUESTIONS {
        let Some(time) = deadline.checked_duration_since(tokio::time::Instant::now()) else {
            break;
        };
        if left.is_empty() || time.is_zero() {
            break;
        }
        let question: Vec<&str> = left.iter().take(OPERATORS_ASKED).copied().collect();
        let authors: Vec<PublicKey> = question.iter().filter_map(|key| PublicKey::from_hex(key).ok()).collect();
        // Never a question without authors, which a relay may read as any.
        if authors.is_empty() {
            break;
        }
        let most = question.len() * LISTS_EACH;
        let filter = Filter::new()
            .kind(Kind::from(KIND))
            .authors(authors)
            .identifier(runby::D_TAG)
            .limit(most);
        let mut given = 0;
        let mut authors_given: Vec<String> = Vec::new();
        match client.stream_events_from([url.as_str()], filter, time).await {
            Ok(mut stream) => {
                while let Some(event) = stream.next().await {
                    given += 1;
                    let author = event.pubkey.to_hex();
                    // Only the lists asked for: what else a relay sends is
                    // passed over before its signature is checked.
                    if question.contains(&author.as_str()) {
                        if let Some(known) = runby::known_of(&event, now)
                            && answered.lists.get(&author).is_none_or(|have| known.newer(have))
                        {
                            answered.lists.insert(author.clone(), known);
                        }
                        authors_given.push(author);
                    }
                    if given >= most {
                        break;
                    }
                }
            }
            Err(e) => {
                tracing::debug!(error = %e, "no operators' lists fetched");
                break;
            }
        }
        // Asked again: those a full answer may have crowded out.
        let full = given >= most;
        let before = left.len();
        left.retain(|key| !question.contains(key) || (full && !authors_given.iter().any(|given| given == key)));
        if left.len() == before {
            break;
        }
    }
    answered
}

#[cfg(test)]
mod tests {
    use super::*;

    /// fips-exit's announcement of an advert on the local network
    /// (`payd/proto/vectors/mdns.json` there): the event, and the strings
    /// of the TXT record its `fips-exit advert` writes for it.
    fn mdns_vector() -> (serde_json::Value, HashMap<String, Vec<u8>>) {
        let vector: serde_json::Value =
            serde_json::from_str(include_str!("exitfind_mdns_vector.json")).unwrap();
        let txt = vector["txt"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| {
                let (k, v) = s.as_str().unwrap().split_once('=').unwrap();
                (k.to_string(), v.as_bytes().to_vec())
            })
            .collect();
        (vector["event"].clone(), txt)
    }

    fn raw_announced(txt: &HashMap<String, Vec<u8>>) -> Option<Raw> {
        announced(&|key| txt.get(key).cloned())
            .and_then(|json| Event::from_json(json).ok())
            .and_then(|event| raw_of(&event))
    }

    #[test]
    fn an_announcement_is_read_as_fips_exit_writes_it() {
        let (event, txt) = mdns_vector();
        let json = announced(&|key| txt.get(key).cloned()).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&json).unwrap(),
            event
        );
        let raw = raw_announced(&txt).expect("the announced advert holds");
        assert_eq!(
            txt["npub"],
            raw.npub.as_bytes(),
            "the npub beside it is its author's"
        );
        let advert =
            advert_of(&raw, event["created_at"].as_u64().unwrap() + 60).expect("an advert");
        assert_eq!(
            (advert.name.as_str(), advert.access.as_str()),
            ("Zürich ☕", "allow-list")
        );
        // A piece missing, another version, none at all: nothing.
        let mut gap = txt.clone();
        gap.remove("e1");
        assert!(raw_announced(&gap).is_none());
        let mut other = txt.clone();
        other.insert("v".into(), b"2".to_vec());
        assert!(raw_announced(&other).is_none());
        assert_eq!(announced(&|key| (key == "v").then(|| b"1".to_vec())), None);
        // A piece changed after signing: read, and not taken.
        let mut changed = txt.clone();
        let e0 = String::from_utf8(changed["e0"].clone()).unwrap().replacen(
            "1800000000",
            "1800000001",
            1,
        );
        changed.insert("e0".into(), e0.into_bytes());
        assert!(announced(&|key| changed.get(key).cloned()).is_some());
        assert!(raw_announced(&changed).is_none());
        // Up to the limit, and not past it.
        let object = |bytes: usize| {
            let text = format!("{{\"a\":\"{}\"}}", "x".repeat(bytes - 8));
            move |key: &str| match key {
                "v" => Some(b"1".to_vec()),
                _ => {
                    let i: usize = key.strip_prefix('e')?.parse().ok()?;
                    text.as_bytes().chunks(255).nth(i).map(<[u8]>::to_vec)
                }
            }
        };
        assert!(announced(&object(MAX_ANNOUNCED)).is_some());
        assert_eq!(announced(&object(MAX_ANNOUNCED + 1)), None);
        const { assert!(MAX_ANNOUNCED < MAX_PIECES * 255) };
    }

    /// The TXT record fips-exit writes for `event` (`e0`, `e1`, … of 255
    /// bytes each).
    fn txt_of(event: &Event) -> HashMap<String, Vec<u8>> {
        let json = event.as_json();
        let mut txt: HashMap<String, Vec<u8>> =
            json.as_bytes().chunks(255).enumerate().map(|(i, piece)| (format!("e{i}"), piece.to_vec())).collect();
        txt.insert("v".into(), b"1".to_vec());
        txt
    }

    /// Heard: each announcement once, however often it is resolved; two
    /// exits each, though their names be one; what is not a signed advert
    /// uses up nothing; none past the cap. Heard on two networks: once.
    #[test]
    fn each_announcement_heard_is_read_once() {
        let (_, vector) = mdns_vector();
        let event = |keys: &Keys| {
            EventBuilder::new(Kind::from(KIND), "")
                .tags([Tag::identifier(D_TAG), Tag::parse(["name", "fips-exit"]).unwrap()])
                .sign_with_keys(keys)
                .unwrap()
        };
        let (one, two) = (Keys::generate(), Keys::generate());
        let mut seen = HashSet::new();
        let read = |seen: &mut HashSet<EventId>, txt: &HashMap<String, Vec<u8>>| {
            heard(seen, &|key| txt.get(key).cloned()).map(|(_, raw)| (raw.npub, raw.lan))
        };
        let npub = |keys: &Keys| keys.public_key().to_bech32().unwrap();
        let first = read(&mut seen, &vector).expect("fips-exit's announcement");
        assert!(first.1, "marked as announced here");
        assert_eq!(read(&mut seen, &vector), None, "resolved again");
        let (of_one, of_two) = (event(&one), event(&two));
        assert_eq!(read(&mut seen, &txt_of(&of_one)), Some((npub(&one), true)));
        assert_eq!(read(&mut seen, &txt_of(&of_two)), Some((npub(&two), true)), "the same name");
        assert_eq!(read(&mut seen, &txt_of(&of_two)), None);
        // A newer advert of the same exit is another announcement.
        let newer = EventBuilder::new(Kind::from(KIND), "")
            .tags([Tag::identifier(D_TAG)])
            .custom_created_at(Timestamp::from(of_one.created_at.as_secs() + 1))
            .sign_with_keys(&one)
            .unwrap();
        assert_eq!(read(&mut seen, &txt_of(&newer)), Some((npub(&one), true)));
        // Any number of announcements that are not signed adverts: nothing
        // is used up. One signed by another than its author is none either.
        for n in 0..2 * MAX_ANNOUNCEMENTS {
            let junk: HashMap<String, Vec<u8>> =
                [("v".to_string(), b"1".to_vec()), ("e0".to_string(), format!("{{\"n\":{n}}}").into_bytes())].into();
            assert_eq!(read(&mut seen, &junk), None);
        }
        let mut forged: serde_json::Value = serde_json::from_str(&event(&Keys::generate()).as_json()).unwrap();
        forged["pubkey"] = serde_json::json!(one.public_key().to_hex());
        let forged = Event::from_json(forged.to_string()).unwrap();
        assert_eq!(read(&mut seen, &txt_of(&forged)), None);
        assert_eq!(seen.len(), 4);
        let late = event(&Keys::generate());
        assert_eq!(read(&mut seen, &txt_of(&late)), Some((late.pubkey.to_bech32().unwrap(), true)), "after any junk");
        // Past the cap of adverts read, nothing more is.
        let mut full: HashSet<EventId> = (0..MAX_ANNOUNCEMENTS as u32)
            .map(|n| {
                let mut id = [0u8; 32];
                id[..4].copy_from_slice(&n.to_be_bytes());
                EventId::from_byte_array(id)
            })
            .collect();
        assert_eq!(read(&mut full, &txt_of(&event(&Keys::generate()))), None);
        // Two networks: each advert once, and at most the cap of all.
        let on = |events: &[&Event]| -> Vec<(EventId, Raw)> {
            let mut seen = HashSet::new();
            events.iter().filter_map(|e| heard(&mut seen, &|key| txt_of(e).get(key).cloned())).collect()
        };
        let both = merged([on(&[&of_one, &of_two]), on(&[&of_two, &of_one])].into_iter());
        assert_eq!(both.iter().map(|raw| raw.npub.clone()).collect::<Vec<_>>(), [npub(&one), npub(&two)]);
        let many: Vec<Event> = (0..MAX_ANNOUNCEMENTS).map(|_| event(&Keys::generate())).collect();
        let many: Vec<&Event> = many.iter().chain([&of_one, &of_two]).collect();
        assert_eq!(on(&many).len(), MAX_ANNOUNCEMENTS, "a network's cap");
        let (first, second) = many.split_at(MAX_ANNOUNCEMENTS / 2 + 10);
        assert_eq!(merged([on(first), on(second), on(first)].into_iter()).len(), MAX_ANNOUNCEMENTS);
    }

    #[test]
    fn what_was_announced_here_is_marked() {
        let exp = (NOW + 3600).to_string();
        let tags: &[&[&str]] = &[
            &["d", D_TAG],
            &["v", "1"],
            &["access", "open"],
            &["expiration", &exp],
        ];
        let from_relay = raw("npub1far", NOW - 10, tags);
        let both_relay = raw("npub1both", NOW - 20, tags);
        let both_here = Raw {
            lan: true,
            ..raw("npub1both", NOW - 30, tags)
        };
        let only_here = Raw {
            lan: true,
            ..raw("npub1near", NOW - 40, tags)
        };
        let list = select(
            &[from_relay, both_relay, both_here, only_here],
            ME,
            NOW,
            None,
            &|_| proto::history::Standing::None,
        );
        let marked: Vec<(&str, bool)> = list
            .iter()
            .map(|a| (a.npub.as_str(), a.announced_here))
            .collect();
        assert_eq!(
            marked,
            [
                ("npub1far", false),
                ("npub1both", true),
                ("npub1near", true)
            ]
        );
        // The newest advert is the one listed, wherever it came from.
        assert_eq!(list[1].created_at, NOW - 20);
        // An exit listed from a relay, of which only an advert that no longer
        // holds was announced here (expired): not marked.
        let gone = (NOW - 1).to_string();
        let expired: &[&[&str]] = &[
            &["d", D_TAG],
            &["v", "1"],
            &["access", "open"],
            &["expiration", &gone],
        ];
        let list = select(
            &[
                raw("npub1stale", NOW - 10, tags),
                Raw {
                    lan: true,
                    ..raw("npub1stale", NOW - 7200, expired)
                },
            ],
            ME,
            NOW,
            None,
            &|_| proto::history::Standing::None,
        );
        assert_eq!((list.len(), list[0].announced_here), (1, false));
    }

    #[test]
    fn the_relays_exits_publish_to_are_fips_exits() {
        assert_eq!(&ADVERT_RELAYS[..], &proto::DEFAULT_RELAYS[1..]);
        // And the relay on the mesh is the app's default for finding exits:
        // in DEFAULT_EXIT_MESH_RELAYS itself, not anywhere in the file.
        let app = include_str!("../../android/app/src/main/java/org/fips/android/ConfigStore.kt");
        let declared = &app[app.find("val DEFAULT_EXIT_MESH_RELAYS =").expect("the app's default")..];
        let declared = &declared[..declared.find("\n\n").unwrap_or(declared.len())];
        assert!(declared.contains(&format!("\"{}\"", proto::DEFAULT_RELAYS[0])), "{declared}");
    }

    const NOW: u64 = 1_800_000_000;
    const ME: &str = "npub1me";

    fn raw(npub: &str, created_at: u64, tags: &[&[&str]]) -> Raw {
        Raw {
            npub: npub.to_string(),
            kind: KIND,
            created_at,
            tags: tags
                .iter()
                .map(|t| t.iter().map(|s| s.to_string()).collect())
                .collect(),
            lan: false,
        }
    }

    /// A well-formed advert with one tag replaced, added or (`value` None)
    /// removed.
    fn with(tag: &str, value: Option<&str>) -> Raw {
        let expires = (NOW + 3600).to_string();
        let mut tags: Vec<Vec<String>> = [
            ["d", D_TAG],
            ["v", "1"],
            ["access", "open"],
            ["name", "My exit"],
            ["about", "Zurich"],
            ["expiration", &expires],
        ]
        .iter()
        .map(|t| t.iter().map(|s| s.to_string()).collect())
        .collect();
        tags.retain(|t| t[0] != tag);
        if let Some(v) = value {
            tags.push(vec![tag.to_string(), v.to_string()]);
        }
        Raw {
            npub: "npub1exit".into(),
            kind: KIND,
            created_at: NOW - 60,
            tags,
            lan: false,
        }
    }

    /// Which operator each of the user's exits names is read from its own
    /// newest advert, where it holds: not another exit's, and not an older
    /// one of its own, even where the newest has run out (it counts nothing
    /// then, as in fips-exit's client); an exit whose advert is not among
    /// those seen is not in the answer at all, so what was known of it stays.
    #[test]
    fn the_users_exits_name_their_operators_in_their_newest_adverts() {
        let mine = Keys::generate().public_key();
        let other = Keys::generate().public_key();
        let unseen = Keys::generate().public_key();
        let (a, b) = (Keys::generate().public_key().to_hex(), Keys::generate().public_key().to_hex());
        let advert = |key: &PublicKey, created_at: u64, operator: Option<&str>| {
            let mut raw = with("operator", operator);
            raw.npub = key.to_bech32().unwrap();
            raw.created_at = created_at;
            raw
        };
        let expired = {
            let mut raw = advert(&mine, NOW - 10, None);
            raw.tags.retain(|tag| tag[0] != "expiration");
            raw.tags.push(vec!["expiration".into(), (NOW - 5).to_string()]);
            raw
        };
        let mut raws = vec![
            advert(&mine, NOW - 300, Some(&a)),
            advert(&mine, NOW - 100, Some(&b)),
            advert(&other, NOW, Some(&a)),
        ];
        let own = vec![mine.to_hex(), unseen.to_hex()];
        let named = named_by_own(&raws, &own, NOW);
        assert_eq!(named, HashMap::from([(mine.to_hex(), (Some(b.clone()), NOW - 100))]));
        // Its newest has run out: not its older one either.
        raws.push(expired);
        assert!(named_by_own(&raws, &own, NOW).is_empty());
        // Its newest advert names nobody now.
        let raws = vec![advert(&mine, NOW - 300, Some(&a)), advert(&mine, NOW - 100, None)];
        assert_eq!(named_by_own(&raws, &own, NOW), HashMap::from([(mine.to_hex(), (None, NOW - 100))]));
        // What a relay's advert names is what is asked of it.
        assert_eq!(named_operator(&advert(&other, NOW, Some(&a)), NOW), Some(a));
    }

    /// A paid exit's advert, as fips-exit writes one.
    fn paid(npub: &str, created_at: u64, country: &str) -> Raw {
        let exp = (NOW + 3600).to_string();
        raw(
            npub,
            created_at,
            &[
                &["d", D_TAG],
                &["v", "1"],
                &["access", "paid"],
                &["name", "A paid exit"],
                &["country", country],
                &["price", "2000000"],
                &["pay", "bolt11", "cashu", "a-way-not-known-yet"],
                &["port", "5170"],
                &["mint", "https://mint.example.org"],
                &["package", "1gb", "1000000000", "1500", "30"],
                &["package", "5gb", "5000000000", "6000", "90"],
                &["expiration", &exp],
            ],
        )
    }

    #[test]
    fn purchases_without_tokens_are_counted_from_what_the_shop_kept() {
        let dir = std::env::temp_dir().join(format!("fips2go-exitfind-purchases-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let npub = "npub1purchases";
        assert_eq!(purchases(&dir, npub, NOW), None);
        let kept = crate::shop::Kept::at(&dir, npub);
        let paid = |why: &str, by_exit: bool| {
            let mut entry = crate::tokens::without(1500, NOW - 86_400, why, by_exit);
            entry["package"] = serde_json::json!("p0123456789abcdef");
            entry
        };
        kept.change_reports(NOW, |reports| {
            reports.push(paid("the exit gives no tokens", true));
            reports.push(paid("no relay answered", false));
        })
        .unwrap();
        assert_eq!(purchases(&dir, npub, NOW), Some(Purchases { given: 0, none: 1 }));
        // Another exit's purchases are its own.
        assert_eq!(purchases(&dir, "npub1other", NOW), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_well_formed_advert_is_read() {
        let a = advert_of(&with("", None), NOW).unwrap();
        assert_eq!(
            a,
            Advert {
                npub: "npub1exit".into(),
                name: "My exit".into(),
                about: "Zurich".into(),
                access: "open".into(),
                country: None,
                terms: None,
                created_at: NOW - 60,
                expires: NOW + 3600,
                announced_here: false,
                names: None,
                operator: None,
                says: None,
                history: None,
                known_since: None,
        tokens: None,
                carried_by: Vec::new(),
            }
        );
        // An operator named is a claim, read as the key it is; never shown as
        // running the exit until its list says so too.
        let key = "0a".repeat(32);
        let a = advert_of(&with("operator", Some(&key)), NOW).unwrap();
        assert_eq!((a.names.as_deref(), a.operator), (Some(key.as_str()), None));
        let a = advert_of(&with("access", Some("allow-list")), NOW).unwrap();
        assert_eq!(a.access, "allow-list");
        // Name and note are optional; a country is read where it is one.
        let a = advert_of(&with("name", None), NOW).unwrap();
        assert_eq!(a.name, "");
        let a = advert_of(&with("country", Some("CH")), NOW).unwrap();
        assert_eq!(a.country.as_deref(), Some("CH"));
        // What it says of itself, each figure on its own; one out of bounds
        // says nothing, and the exit is listed without it.
        let a = advert_of(&with("uplink", Some("100")), NOW).unwrap();
        assert_eq!(a.says, Some(Says { uplink_mbit: Some(100), up_permille: None, active_packages: None }));
        let mut both = with("uplink", Some("1000"));
        both.tags.push(vec!["up".into(), "995".into()]);
        let a = advert_of(&both, NOW).unwrap();
        assert_eq!(a.says, Some(Says { uplink_mbit: Some(1000), up_permille: Some(995), active_packages: None }));
        let json = serde_json::to_value(&a).unwrap();
        assert_eq!(json["says"], serde_json::json!({ "uplink_mbit": 1000, "up_permille": 995, "active_packages": null }));
        let a = advert_of(&with("up", Some("1001")), NOW).unwrap();
        assert_eq!(a.says, None);
        assert_eq!(serde_json::to_value(&a).unwrap()["says"], serde_json::Value::Null);
        // A paid exit's live packages, by band; one that is not a band, or
        // said by an exit that does not sell, says nothing.
        let busy = |band: &str| {
            let mut raw = paid("npub1paid", NOW - 60, "DE");
            raw.tags.push(vec!["active".into(), band.into()]);
            advert_of(&raw, NOW).unwrap().says
        };
        assert_eq!(busy("25"), Some(Says { uplink_mbit: None, up_permille: None, active_packages: Some(25) }));
        assert_eq!(busy("7"), None);
        assert_eq!(busy("1"), None);
        assert_eq!(advert_of(&with("active", Some("25")), NOW).unwrap().says, None, "an open exit sells nothing");
        let json = serde_json::to_value(advert_of(&{
            let mut raw = paid("npub1paid", NOW - 60, "DE");
            raw.tags.push(vec!["active".into(), "100".into()]);
            raw
        }, NOW).unwrap())
        .unwrap();
        assert_eq!(json["says"]["active_packages"], 100);
    }

    #[test]
    fn a_paid_advert_is_read_with_its_terms() {
        let a = advert_of(&paid("npub1paid", NOW - 60, "DE"), NOW).unwrap();
        assert_eq!(
            (a.access.as_str(), a.country.as_deref()),
            ("paid", Some("DE"))
        );
        let terms = a.terms.unwrap();
        assert_eq!(terms.price_msat_per_gb, 2_000_000);
        assert_eq!(
            terms.methods,
            ["bolt11", "cashu"],
            "a way of paying not known yet is passed over"
        );
        assert_eq!(terms.port, 5170);
        assert_eq!(
            terms.packages,
            [
                Package {
                    id: "1gb".into(),
                    bytes: 1_000_000_000,
                    sat: 1500,
                    days: Some(30),
                    seconds: None,
                },
                Package {
                    id: "5gb".into(),
                    bytes: 5_000_000_000,
                    sat: 6000,
                    days: Some(90),
                    seconds: None,
                },
            ]
        );
        // The JSON the app reads.
        let json =
            serde_json::to_value(advert_of(&paid("npub1paid", NOW - 60, "DE"), NOW)).unwrap();
        assert_eq!(json["terms"]["packages"][1]["sat"], 6000);
        assert_eq!(json["country"], "DE");
        assert!(serde_json::to_value(advert_of(&with("", None), NOW)).unwrap()["terms"].is_null());
    }

    /// Packages sold for hours (`package-seconds`, fips-exit after 0.18.0,
    /// as an exit on a phone sells them): read with their term in seconds,
    /// in the advert's order; the JSON says `seconds`, and no `days`.
    #[test]
    fn packages_sold_for_hours_are_read_with_their_term() {
        let exp = (NOW + 3600).to_string();
        let hours = raw(
            "npub1hours",
            NOW - 60,
            &[
                &["d", D_TAG],
                &["v", "1"],
                &["access", "paid"],
                &["price", "2000000"],
                &["pay", "cashu"],
                &["port", "5170"],
                &["mint", "https://mint.example.org"],
                &["package-seconds", "3h", "1000000000", "150", "10800"],
                &["package", "1gb", "1000000000", "1500", "30"],
                &["expiration", &exp],
            ],
        );
        let a = advert_of(&hours, NOW).unwrap();
        let packages = a.terms.as_ref().unwrap().packages.clone();
        assert_eq!(
            packages,
            [
                Package { id: "3h".into(), bytes: 1_000_000_000, sat: 150, days: None, seconds: Some(10_800) },
                Package { id: "1gb".into(), bytes: 1_000_000_000, sat: 1500, days: Some(30), seconds: None },
            ]
        );
        let json = serde_json::to_value(a).unwrap();
        assert_eq!(
            json["terms"]["packages"][0],
            serde_json::json!({ "id": "3h", "bytes": 1_000_000_000u64, "sat": 150, "seconds": 10_800 })
        );
    }

    #[test]
    fn anything_odd_is_not_shown() {
        let past = (NOW - 1).to_string();
        let far = (NOW + 60 * 86400).to_string();
        for (tag, value) in [
            ("d", Some("something-else")),
            ("d", None),
            ("v", Some("2")),
            ("v", None),
            ("access", Some("rented")),
            ("access", None),
            // Paid, without what a paid exit must say.
            ("access", Some("paid")),
            ("expiration", None),
            ("expiration", Some(past.as_str())),
            ("expiration", Some(far.as_str())),
            ("expiration", Some("soon")),
            // A country that is none is a claim not to be filtered by.
            ("country", Some("de")),
            ("country", Some("EU")),
        ] {
            assert_eq!(advert_of(&with(tag, value), NOW), None, "{tag} = {value:?}");
        }
        let mut other_kind = with("", None);
        other_kind.kind = 1;
        assert_eq!(advert_of(&other_kind, NOW), None);
        let mut from_the_future = with("", None);
        from_the_future.created_at = NOW + 3600;
        assert_eq!(advert_of(&from_the_future, NOW), None);
    }

    /// The operator's text ends up on a line in a list: one line, bounded,
    /// and unable to rearrange what stands next to it. (The reader's own
    /// cases are in the vectors, below.)
    #[test]
    fn operator_text_is_tidied() {
        let a = advert_of(&with("about", Some("  two\n\tlines \u{202E}here ")), NOW).unwrap();
        assert_eq!(a.about, "two lines here");
        let a = advert_of(&with("about", Some(&"é".repeat(1000))), NOW).unwrap();
        assert_eq!(a.about.chars().count(), proto::MAX_ABOUT);
        let a = advert_of(&with("name", Some("Zürich ☕")), NOW).unwrap();
        assert_eq!(a.name, "Zürich ☕");
    }

    /// fips-exit's vectors (`exitfind_vectors.json`, its
    /// `payd/proto/vectors/advert.json` at the pinned revision): what is kept
    /// of a case's tags ([`kept`]) is read as all of them are, every case.
    /// (None pads a name or a note past [`MAX_TAG_BYTES`]: see [`kept`].)
    #[test]
    fn what_is_kept_of_an_event_is_read_as_all_of_it_is() {
        let vectors: serde_json::Value =
            serde_json::from_str(include_str!("exitfind_vectors.json")).unwrap();
        let cases = vectors["read"].as_array().unwrap();
        assert!(cases.len() >= 90, "{}", cases.len());
        let (mut listed, mut refused) = (0, 0);
        for case in cases {
            let name = case["case"].as_str().unwrap();
            let tags: Vec<Vec<String>> = serde_json::from_value(case["tags"].clone()).unwrap();
            let (created_at, now) = (
                case["created_at"].as_u64().unwrap(),
                case["now"].as_u64().unwrap(),
            );
            let all = proto::Advert::read(&tags, created_at, now);
            let reduced = kept(tags.iter().map(Vec::as_slice));
            assert_eq!(
                proto::Advert::read(&reduced, created_at, now),
                all,
                "{name}"
            );
            let raw = Raw {
                npub: "npub1x".into(),
                kind: KIND,
                created_at,
                tags,
                lan: false,
            };
            assert_eq!(
                advert_of(&raw, now).is_some(),
                !case["advert"].is_null(),
                "{name}"
            );
            if all.is_some() {
                listed += 1
            } else {
                refused += 1
            }
        }
        assert!(listed > 10 && refused > 10, "{listed} {refused}");
    }

    #[test]
    fn the_list_has_one_advert_per_exit_open_then_paid_then_allow_list_and_never_ourselves() {
        let exp = (NOW + 3600).to_string();
        let advert = |npub: &str, at: u64, access: &str, name: &str| {
            raw(
                npub,
                at,
                &[
                    &["d", D_TAG],
                    &["v", "1"],
                    &["access", access],
                    &["name", name],
                    &["expiration", &exp],
                ],
            )
        };
        let mut raws = vec![
            advert("npub1a", NOW - 500, "allow-list", "old a"),
            advert("npub1a", NOW - 100, "allow-list", "new a"),
            advert("npub1b", NOW - 900, "open", "b"),
            advert("npub1c", NOW - 50, "open", "c"),
            advert(ME, NOW - 10, "open", "this phone"),
            raw("npub1junk", NOW - 10, &[&["d", D_TAG]]),
        ];
        raws.push(paid("npub1p", NOW - 5, "DE"));
        let list = select(&raws, ME, NOW, None, &|_| proto::history::Standing::None);
        let names: Vec<&str> = list.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["c", "b", "A paid exit", "new a"]);
    }

    /// What this phone's history says orders the list before anything
    /// else, as `fips-exit-pay find` orders it: an exit that worked for it
    /// first, one to avoid last, and before the list is cut.
    #[test]
    fn exits_that_worked_come_first_and_those_to_avoid_last() {
        use proto::history::Standing;
        let mut raws: Vec<Raw> = (0..MAX_ADVERTS + 5)
            .map(|i| paid(&format!("npub1p{i}"), NOW - 10 - i as u64, "DE"))
            .collect();
        raws.push(with("", None));
        let last = format!("npub1p{}", MAX_ADVERTS + 4);
        let standing = |npub: &str| match npub {
            "npub1exit" => Standing::Avoid,
            npub if npub == last => Standing::Worked,
            _ => Standing::None,
        };
        let list = select(&raws, ME, NOW, None, &standing);
        assert_eq!(list.len(), MAX_ADVERTS);
        assert_eq!(list[0].npub, last, "worked: first, though published last");
        assert!(
            !list.iter().any(|a| a.npub == "npub1exit"),
            "avoid: last, so cut first, though open"
        );
    }

    /// When each exit was first listed is kept, as `fips-exit-pay find`
    /// keeps it: the first time stays; a line that does not read is
    /// dropped.
    #[test]
    fn when_an_exit_was_first_listed_is_kept() {
        let dir = std::env::temp_dir().join(format!("fips2go-seen-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(SEEN), "npub1old 100 200\nnot a line\nnpub1x 5\n").unwrap();
        let firsts = seen(&dir, &["npub1a", "npub1old"], 1000).unwrap();
        assert_eq!((firsts["npub1a"], firsts["npub1old"]), (1000, 100));
        let firsts = seen(&dir, &["npub1a", "npub1b"], 2000).unwrap();
        assert_eq!((firsts["npub1a"], firsts["npub1b"]), (1000, 2000));
        let text = std::fs::read_to_string(dir.join(SEEN)).unwrap();
        assert_eq!(text, "npub1a 1000 2000\nnpub1b 2000 2000\nnpub1old 100 1000\n");
        // A file that is not text is set aside, and the notes start again.
        std::fs::write(dir.join(SEEN), b"npub1a 1 2\n\xff\n").unwrap();
        let firsts = seen(&dir, &["npub1a"], 3000).unwrap();
        assert_eq!(firsts["npub1a"], 3000);
        assert_eq!(std::fs::read(dir.join(format!("{SEEN}.unread"))).unwrap(), b"npub1a 1 2\n\xff\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What is shown of an exit is what the history's summary says, its
    /// speed in Mbit/s to a tenth.
    #[test]
    fn an_exits_history_is_shown_as_fips_exit_says_it() {
        let exit = fips::Identity::generate();
        let addr = std::net::Ipv6Addr::from(*exit.address().as_bytes());
        let line = |start: u64, extra: &str| {
            proto::history::Session::read(&format!(
                "start={start} end={} exit={addr} reached=1 latency_ms=42 peak_bps=18040000 drops=1 \
                 seconds=60 bytes_to=1 bytes_from=2{extra}",
                start + 60
            ))
            .unwrap()
        };
        let sessions = vec![line(NOW - 7200, " paid=1"), line(NOW - 3600, "")];
        let raws = vec![raw(&exit.npub(), NOW - 10, &[])];
        let summed = summaries(&raws, &sessions, NOW, None);
        let shown = Shown::of(&summed[&exit.npub()]);
        assert_eq!(
            shown,
            Shown {
                state: "worked",
                sessions: 2,
                reached: 2,
                last: NOW - 3600 + 60,
                latency_ms: Some(42),
                mbit_s: Some(18.0),
                drops: 2,
                served_as_paid: Some(true),
                unserved: None,
                packages_served: 1,
                packages_unserved: 0,
                running: None,
            }
        );
        assert!(summaries(&raws, &[], NOW, None).is_empty());
        // The package in use, paused for a while: its time paused is said,
        // for its share unserved to be of the rest.
        let until = NOW + 86_400;
        let running = [line(
            NOW - 120,
            &format!(" paid=1 package=p3333333333333333 until={until} unserved_seconds=5 pauses=1 paused_seconds=30"),
        )];
        let shown = Shown::of(&summaries(&raws, &running, NOW, None)[&exit.npub()]);
        assert_eq!(shown.running, Some(Running { seconds: 60, unserved_seconds: 5, paused_seconds: 30 }));
        let json = serde_json::to_value(shown).unwrap();
        assert_eq!(json["running"]["paused_seconds"], 30);
    }

    /// Each package weighs what the shop kept was paid for it: one not
    /// served as paid that cost more makes the exit one to avoid; the same
    /// two, weighing the same, do not.
    #[test]
    fn packages_weigh_what_was_paid_for_them() {
        let exit = fips::Identity::generate();
        let addr = std::net::Ipv6Addr::from(*exit.address().as_bytes());
        let line = |start: u64, extra: &str| {
            proto::history::Session::read(&format!(
                "start={start} end={} exit={addr} reached=1 drops=0 seconds=1000 bytes_to=1 \
                 bytes_from=2 over=1 {extra}",
                start + 1000
            ))
            .unwrap()
        };
        let sessions = vec![
            line(NOW - 7200, "package=p1111111111111111"),
            line(
                NOW - 3600,
                "package=p2222222222222222 unserved=1799996500 unserved_seconds=500",
            ),
        ];
        let raws = vec![raw(&exit.npub(), NOW - 10, &[])];
        let state = |summed: &HashMap<String, proto::history::Summary>| {
            summed[&exit.npub()].standing.word()
        };
        assert_eq!(state(&summaries(&raws, &sessions, NOW, None)), "worked");
        let dir = std::env::temp_dir().join(format!("fips2go-bought-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let kept = crate::shop::Kept::at(&dir, &exit.npub());
        kept.keep_bought("p1111111111111111", "o0000000000000001", 100)
            .unwrap();
        kept.keep_bought("p2222222222222222", "o0000000000000002", 1000)
            .unwrap();
        assert_eq!(
            state(&summaries(&raws, &sessions, NOW, Some(&dir))),
            "avoid"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A country is asked for before the list is cut: the exits of one
    /// country are found among many more of others.
    #[test]
    fn a_country_is_applied_before_the_list_is_cut() {
        let mut raws: Vec<Raw> = (0..MAX_ADVERTS * 3)
            .map(|i| paid(&format!("npub1de{i}"), NOW - 10, "DE"))
            .collect();
        raws.push(paid("npub1is", NOW - 900, "IS"));
        raws.push(with("country", Some("IS")));
        let list = select(&raws, ME, NOW, Some("IS"), &|_| proto::history::Standing::None);
        let found: Vec<&str> = list.iter().map(|a| a.npub.as_str()).collect();
        assert_eq!(found, ["npub1exit", "npub1is"], "the open one first");
        assert_eq!(select(&raws, ME, NOW, Some("FR"), &|_| proto::history::Standing::None), []);
        assert_eq!(select(&raws, ME, NOW, None, &|_| proto::history::Standing::None).len(), MAX_ADVERTS);
    }

    /// An exit is found by the country its newest advert says, and not by
    /// one an older advert of its said.
    #[test]
    fn a_country_is_the_one_an_exits_newest_advert_says() {
        let raws = vec![
            paid("npub1moved", NOW - 900, "DE"),
            paid("npub1moved", NOW - 60, "FR"),
        ];
        assert_eq!(select(&raws, ME, NOW, Some("DE"), &|_| proto::history::Standing::None), []);
        let in_fr = select(&raws, ME, NOW, Some("FR"), &|_| proto::history::Standing::None);
        assert_eq!((in_fr.len(), in_fr[0].country.as_deref()), (1, Some("FR")));
    }

    /// Of a received event only an advert's own tags are kept: the first of
    /// each it has once, one more of those it has several of than the
    /// reader takes, each cut to its words and each word to a bound.
    /// Whatever a relay sends, a record stays small.
    #[test]
    fn only_an_adverts_tags_are_kept_and_they_are_bounded() {
        let keys = Keys::generate();
        let long = "é".repeat(4000);
        let mut tags = vec![
            Tag::identifier(D_TAG),
            Tag::parse(["v", "1"]).unwrap(),
            Tag::parse(["access", "open"]).unwrap(),
            Tag::parse(["access", "allow-list"]).unwrap(),
            Tag::parse(["about", long.as_str(), "and", "more"]).unwrap(),
            Tag::parse(["p", "something else entirely"]).unwrap(),
            Tag::parse(["lonely"]).unwrap(),
            Tag::parse([
                "pay", "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l",
            ])
            .unwrap(),
        ];
        for n in 0..50 {
            tags.push(Tag::parse(["mint", &format!("https://m{n}.example")]).unwrap());
            tags.push(
                Tag::parse(["package", &format!("p{n}"), "1", "1", "1", "extra", "words"]).unwrap(),
            );
            tags.push(Tag::parse(["package-seconds", &format!("s{n}"), "1", "1", "60", "extra"]).unwrap());
        }
        let event = EventBuilder::new(Kind::from(KIND), "ignored content")
            .tags(tags)
            .sign_with_keys(&keys)
            .unwrap();
        let raw = raw_of(&event).unwrap();
        assert_eq!(raw.npub, keys.public_key().to_bech32().unwrap());
        assert_eq!(raw.kind, KIND);
        let count = |name: &str| raw.tags.iter().filter(|t| t[0] == name).count();
        assert_eq!(
            (
                count("d"),
                count("v"),
                count("access"),
                count("about"),
                count("pay")
            ),
            (1, 1, 1, 1, 1)
        );
        assert_eq!(
            (count("mint"), count("package"), count("package-seconds")),
            (proto::MAX_MINTS + 1, proto::MAX_PACKAGES + 1, proto::MAX_PACKAGES + 1)
        );
        assert_eq!((count("p"), count("lonely")), (0, 0));
        assert_eq!(
            raw.tags.len(),
            5 + proto::MAX_MINTS + 1 + 2 * (proto::MAX_PACKAGES + 1)
        );
        let access = raw.tags.iter().find(|t| t[0] == "access").unwrap();
        assert_eq!(access[1], "open", "the first of a repeated tag");
        let about = raw.tags.iter().find(|t| t[0] == "about").unwrap();
        assert_eq!(about.len(), 2, "a name and a value");
        assert!(about[1].len() <= MAX_TAG_BYTES && about[1].len() > MAX_TAG_BYTES - 4);
        assert!(
            about[1].chars().all(|c| c == 'é'),
            "cut on a character boundary"
        );
        let pay = raw.tags.iter().find(|t| t[0] == "pay").unwrap();
        assert_eq!(pay.len(), 1 + proto::MAX_METHODS + 1);
        assert!(
            raw.tags
                .iter()
                .filter(|t| t[0] == "package" || t[0] == "package-seconds")
                .all(|t| t.len() == 5)
        );
        // And so many ways of paying, or mints, refuse the advert, as all of
        // them would.
        assert_eq!(proto::Advert::read(&raw.tags, raw.created_at, NOW), None);
    }

    /// Against a real relay holding adverts from `exit-node/advert.py`: set
    /// `EXITFIND_RELAY=ws://127.0.0.1:10547` (e.g. `nak serve`) and run
    /// `cargo test exitfind::tests::reads_adverts_from_a_relay -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn reads_adverts_from_a_relay() {
        let url = std::env::var("EXITFIND_RELAY").expect("EXITFIND_RELAY");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let fetched = rt.block_on(fetch(&[url], false, Duration::from_secs(5), now));
        let mut list = select(&fetched.raws, ME, now, None, &|_| proto::history::Standing::None);
        with_operators(&mut list, &runby::merged(runby::newest(fetched.lists.clone()), Vec::new()));
        println!(
            "EVENTS {} LISTS {} REACHED {} ADVERTS {}",
            fetched.raws.len(),
            fetched.lists.len(),
            fetched.reached,
            serde_json::to_string(&list).unwrap()
        );
        assert!(!list.is_empty(), "no advert read from the relay");
    }

    #[test]
    fn the_list_is_bounded() {
        let exp = (NOW + 3600).to_string();
        let raws: Vec<Raw> = (0..MAX_ADVERTS + 50)
            .map(|i| {
                raw(
                    &format!("npub1{i}"),
                    NOW - 100,
                    &[
                        &["d", D_TAG],
                        &["v", "1"],
                        &["access", "open"],
                        &["expiration", &exp],
                    ],
                )
            })
            .collect();
        assert_eq!(select(&raws, ME, NOW, None, &|_| proto::history::Standing::None).len(), MAX_ADVERTS);
    }
}
