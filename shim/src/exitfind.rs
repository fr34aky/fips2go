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
//!   on the one interface the app names, the Wi-Fi's (or Ethernet's) it is
//!   on, and not at all on mobile data alone: asking there says on that
//!   network that something looks for exits.
//!
//! Only ever on request (the Internet route screen's button): asking a
//! public relay for exit adverts tells it that this address is looking for
//! an exit.
//!
//! Nothing found here is used by itself. The app lists it; the user adds an
//! exit and then selects it, as with one typed by hand.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use fips_exit_proto as proto;
use nostr_sdk::prelude::*;

use crate::meshhttp::MeshLink;
use crate::meshtcp::MeshRelayProxy;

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
pub const ADVERT_RELAYS: [&str; 6] = [
    "wss://nos.lol",
    "wss://offchain.pub",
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
/// kept: as fips-exit-pay reads them.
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

/// What is announced on this network within `wait`: each announcement's
/// event, read and checked as a relay's is ([`raw_of`]). Listened to on
/// `interface` alone (the Wi-Fi's or Ethernet's the app names), so neither
/// into the VPN's own TUN nor on mobile data: if that cannot be set, nothing
/// is listened to.
fn lan_raws(wait: Duration, interface: String) -> Vec<Raw> {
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
    let mut raws = Vec::new();
    // Each announcement once (it is resolved again per address and on
    // updates), and no work past the cap.
    let mut seen: HashSet<String> = HashSet::new();
    while let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) {
        match browsing.recv_timeout(left) {
            Ok(mdns_sd::ServiceEvent::ServiceResolved(service)) => {
                if raws.len() >= MAX_ANNOUNCEMENTS || !seen.insert(service.fullname.clone()) {
                    continue;
                }
                let txt = service.get_properties();
                let get = |key: &str| txt.get_property_val(key).flatten().map(<[u8]>::to_vec);
                let raw = announced(&get)
                    .and_then(|json| Event::from_json(json).ok())
                    .and_then(|event| raw_of(&event));
                if let Some(raw) = raw {
                    raws.push(Raw { lan: true, ..raw });
                }
            }
            Ok(_) => {}
            // Over, or the daemon gone.
            Err(_) => break,
        }
    }
    let _ = daemon.shutdown();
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
    pub days: u32,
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
            .map(|package| Package {
                id: package.id,
                bytes: package.bytes,
                sat: package.sat,
                days: package.days,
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
    })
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
/// asked for, open exits first, then paid ones, then allow-list ones, each
/// the most recently published first, at most [`MAX_ADVERTS`]. The country
/// is applied to each exit's newest advert, so that one it said once and no
/// longer says does not list it; and before the list is cut, so that the
/// exits of a country are not cut away by those of others.
pub fn select(raws: &[Raw], own_npub: &str, now: u64, country: Option<&str>) -> Vec<Advert> {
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
        rank(&a.access)
            .cmp(&rank(&b.access))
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
}

/// Ask the relays for exit adverts, and listen on `lan_interface` (the
/// Wi-Fi's or Ethernet's the app names; none on mobile data) for those
/// announced there.
/// Blocking, up to about `timeout`. `mesh_relays` are `ws://<npub>.fips…`
/// URLs; `public_relays` are asked only when `online`. With a `country`,
/// only exits that say they are there are listed; it is not sent to any
/// relay.
#[allow(clippy::too_many_arguments)]
pub fn find(
    link: &Arc<MeshLink>,
    mesh_relays: &[String],
    public_relays: &[String],
    online: bool,
    own_npub: &str,
    country: Option<&str>,
    lan_interface: Option<&str>,
    timeout: Duration,
) -> Result<Found, String> {
    if country.is_some_and(|code| !proto::is_country(code)) {
        return Err("not a country: two capital letters, ISO 3166-1 (DE, IS, US, …)".into());
    }
    // The listeners live for this search only.
    let proxies: Vec<MeshRelayProxy> = mesh_relays
        .iter()
        .filter_map(|url| match MeshRelayProxy::start(link.clone(), url) {
            Ok(p) => Some(p),
            Err(e) => {
                tracing::warn!(error = %e, "mesh relay not asked for exit adverts");
                None
            }
        })
        .collect();
    let mut urls: Vec<String> = proxies.iter().map(|p| p.local_url.clone()).collect();
    let mesh_count = urls.len();
    let public: &[String] = if online { public_relays } else { &[] };
    urls.extend(public.iter().cloned());
    // The local network, listened to meanwhile: with no relay to ask too.
    let heard = match lan_interface {
        Some(interface) => {
            let interface = interface.to_string();
            Some(
                std::thread::Builder::new()
                    .name("fips-exit-lan".into())
                    .spawn(move || lan_raws(LAN_WAIT, interface))
                    .map_err(|e| format!("thread: {e}"))?,
            )
        }
        None => None,
    };
    let mut raws = if urls.is_empty() {
        Vec::new()
    } else {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("runtime: {e}"))?;
        rt.block_on(fetch(&urls, country.is_some(), timeout))
    };
    let lan = heard
        .map(|thread| thread.join().unwrap_or_default())
        .unwrap_or_default();
    let lan_count = lan.len();
    raws.extend(lan);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let exits = select(&raws, own_npub, now, country);
    let announced_here = exits.iter().filter(|exit| exit.announced_here).count();
    tracing::info!(
        mesh_relays = mesh_count,
        public_relays = public.len(),
        events = raws.len(),
        announced = lan_count,
        exits = exits.len(),
        "looked for exit adverts"
    );
    Ok(Found {
        exits,
        mesh_relays: mesh_count,
        public_relays: public.len(),
        announced_here,
        country: country.map(str::to_string),
    })
}

/// The tags an advert has once: of each, the first is kept, as
/// `fips_exit_proto` reads it.
const ONCE: [&str; 10] = [
    "d",
    "v",
    "access",
    "name",
    "about",
    "country",
    "price",
    "pay",
    "port",
    "expiration",
];
/// The tags a paid advert may have several of, and how many it may have.
/// One more than that is kept, so that the reader sees there are too many
/// and refuses the advert, as it would have with all of them.
const MANY: [(&str, usize); 2] = [
    ("mint", proto::MAX_MINTS + 1),
    ("package", proto::MAX_PACKAGES + 1),
];
/// Words kept of a tag, its name among them: `pay` names the ways of paying
/// (one more than the reader takes, as above), `package` has four values,
/// every other tag one.
fn words_kept(name: &str) -> usize {
    match name {
        "pay" => 1 + proto::MAX_METHODS + 1,
        "package" => 5,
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

/// The adverts the relays at `urls` send. A relay is asked for its newest
/// [`MAX_ADVERTS`] × 4, or, where only one country is wanted (which a relay
/// cannot be asked for: it indexes no such tag), for as many as one search
/// reads at most, [`MAX_EVENTS`]; that one country's exits may be further
/// down a relay's list than the newest. What a relay holds beyond what it
/// sends is not seen either way.
async fn fetch(urls: &[String], one_country: bool, timeout: Duration) -> Vec<Raw> {
    let client = Client::default();
    for url in urls {
        // A relay the library will not take is one relay fewer, not a
        // failed search.
        if let Err(e) = client.add_relay(url.as_str()).await {
            tracing::debug!(error = %e, "relay not asked for exit adverts");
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
    // Streamed, so the count is ours to bound: the library limits a
    // message's size, not how many a relay sends. Each event is reduced at
    // once to the few short tags an advert has ([`raw_of`]), so what a relay
    // can make this hold is `MAX_EVENTS` small records, whatever it sends.
    let mut raws = Vec::new();
    match client.stream_events(filter, timeout).await {
        Ok(mut stream) => {
            // Every event counts toward the limit, kept or not, and its kind
            // is looked at before its signature is checked: a relay that
            // sends what is not an advert ends the reading as soon as one
            // that sends adverts would.
            let mut received = 0;
            while let Some(event) = stream.next().await {
                received += 1;
                if event.kind == Kind::from(KIND)
                    && let Some(raw) = raw_of(&event)
                {
                    raws.push(raw);
                }
                if received >= MAX_EVENTS {
                    tracing::debug!("stopped reading exit adverts at the limit");
                    break;
                }
            }
        }
        Err(e) => tracing::debug!(error = %e, "no exit adverts fetched"),
    }
    client.shutdown().await;
    raws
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
            }
        );
        let a = advert_of(&with("access", Some("allow-list")), NOW).unwrap();
        assert_eq!(a.access, "allow-list");
        // Name and note are optional; a country is read where it is one.
        let a = advert_of(&with("name", None), NOW).unwrap();
        assert_eq!(a.name, "");
        let a = advert_of(&with("country", Some("CH")), NOW).unwrap();
        assert_eq!(a.country.as_deref(), Some("CH"));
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
                    days: 30
                },
                Package {
                    id: "5gb".into(),
                    bytes: 5_000_000_000,
                    sat: 6000,
                    days: 90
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
        let list = select(&raws, ME, NOW, None);
        let names: Vec<&str> = list.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["c", "b", "A paid exit", "new a"]);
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
        let list = select(&raws, ME, NOW, Some("IS"));
        let found: Vec<&str> = list.iter().map(|a| a.npub.as_str()).collect();
        assert_eq!(found, ["npub1exit", "npub1is"], "the open one first");
        assert_eq!(select(&raws, ME, NOW, Some("FR")), []);
        assert_eq!(select(&raws, ME, NOW, None).len(), MAX_ADVERTS);
    }

    /// An exit is found by the country its newest advert says, and not by
    /// one an older advert of its said.
    #[test]
    fn a_country_is_the_one_an_exits_newest_advert_says() {
        let raws = vec![
            paid("npub1moved", NOW - 900, "DE"),
            paid("npub1moved", NOW - 60, "FR"),
        ];
        assert_eq!(select(&raws, ME, NOW, Some("DE")), []);
        let in_fr = select(&raws, ME, NOW, Some("FR"));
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
            (count("mint"), count("package")),
            (proto::MAX_MINTS + 1, proto::MAX_PACKAGES + 1)
        );
        assert_eq!((count("p"), count("lonely")), (0, 0));
        assert_eq!(
            raw.tags.len(),
            5 + proto::MAX_MINTS + 1 + proto::MAX_PACKAGES + 1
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
                .filter(|t| t[0] == "package")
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
        let raws = rt.block_on(fetch(&[url], false, Duration::from_secs(5)));
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let list = select(&raws, ME, now, None);
        println!("EVENTS {} ADVERTS {}", raws.len(), serde_json::to_string(&list).unwrap());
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
        assert_eq!(select(&raws, ME, NOW, None).len(), MAX_ADVERTS);
    }
}
