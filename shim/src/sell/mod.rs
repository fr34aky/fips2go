//! Selling internet on a local network (docs/selling-internet.md): the
//! phone as a paid exit for the fips peers on the Wi-Fi it sells on, for a
//! session. Behind the `sell` feature.
//!
//! The payment service is fips-exit's (`fips_exit_payd`), linked as a
//! library without BIP-353 names, its buyers forgotten a week after their
//! packages end, on the phone's fips address, port [`PAY_PORT`], to the
//! peers on one Wi-Fi alone, the FIPS Hotspot's `!FIPS` or the phone's own
//! without internet, as the session was started ([`local`]). Its carrier is
//! the phone's ([`carrier::Seats`]), which says what the session has room
//! for: only packages that end by the session's end and fit in its data are
//! sold. The buyers who paid are carried out of the phone's uplink
//! ([`forward`]), to where buyers may go ([`reach`]), and have names
//! resolved on the phone's address ([`dns`]). The phone announces what it
//! offers on that Wi-Fi by mDNS, as fips-exit's exits do ([`advert`]).
//!
//! Selling lives beside the node, not in it: the node is started again
//! when a hotspot comes or goes, and the engine lends selling its mesh link
//! while it runs ([`attach`]). What the service keeps is in its directory
//! (the packages, its wallet), and what the session carried in
//! `session.json` there, so selling goes on after the app was stopped. A
//! session ends by itself at its end.

mod advert;
pub mod carrier;
mod dns;
mod earnings;
mod forward;
mod listen;
pub mod local;
mod pauses;
mod ping;
pub mod reach;
mod share;

use std::collections::HashSet;
use std::net::{Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, TryLockError};
use std::time::Duration;

use fips_exit_payd::{Config, Exit, Limits, Service};
use serde_json::{Value, json};

use crate::meshhttp::MeshLink;
use advert::Announcer;
use carrier::{Seats, Session};
use dns::DNS_PORT;
use forward::Carry;
use local::Lan;
use pauses::{Pacer, Phone, Rules, Step, Why};
use reach::Networks;

/// Where the payment service answers, as fips-exit's does.
pub const PAY_PORT: u16 = 5170;
/// The node's second transport (`config.rs`), bound to the Wi-Fi sold on:
/// `!FIPS`, or the phone's own without internet.
const HOTSPOT: &str = "hotspot";
/// How often who is on the Wi-Fi is looked at again.
const REFRESH: Duration = Duration::from_secs(2);
/// How long a session waits for the Wi-Fi sold on as it begins, before that
/// is a reason to pause: the app finds it out ten seconds after it started,
/// and the node starts again with its transport there. Shorter in tests.
const COMES: Duration = Duration::from_secs(if cfg!(test) { 6 } else { 30 });
/// What the session is written down to have carried, ahead of what it
/// has: written again only once it carried half of that, so that a phone
/// that dies between two writes comes back counting more than it carried,
/// never less, by little, and writes once for every so many bytes.
const KEPT_AHEAD: u64 = 32 << 20;
/// How long the channels of a session that ends may take to be closed, each
/// at its mint ([`Service::close_channels`], which takes 5 seconds more for
/// what is on its way into the wallet then): one stopped by hand, which the
/// owner sees; one that ends by itself; and one the node goes under, which
/// the app waits 10 seconds for. No time, where nothing was paid by channel.
const CLOSES: Duration = Duration::from_secs(30);
const CLOSES_ITSELF: Duration = Duration::from_secs(60);
const CLOSES_HALTED: Duration = Duration::from_secs(3);
/// The shortest session: a package of 10 minutes, and the sale's margin.
const LEAST_SESSION: u64 = 15 * 60;
/// The longest: a day.
const MOST_SESSION: u64 = 86_400;

/// What the engine lends selling while it runs.
struct Attached {
    mesh: Arc<MeshLink>,
    /// The resolvers the phone asks, over its uplink.
    upstreams: Vec<SocketAddr>,
}

static ATTACHED: Mutex<Option<Attached>> = Mutex::new(None);

/// The Wi-Fi the engine has a transport bound to, while it runs on one, and
/// whether that is the phone's own ([`Start::local`]), not `!FIPS`.
static LAN: Mutex<Option<(Lan, bool)>> = Mutex::new(None);

/// The uplink's NAT64 prefixes as Android has them
/// (`LinkProperties.getNat64Prefix`), given by the app: refused as those
/// the phone's resolvers give are, where these are not the carrier's.
static GIVEN_NAT64: Mutex<Prefixes> = Mutex::new(Vec::new());

/// How the phone is, as the app last said (`sell("phone", …)`): none
/// until it says.
static PHONE: Mutex<Option<Phone>> = Mutex::new(None);

/// Whether the app paused the session (the node going), and resumes it
/// itself: no pause of its own is resumed by the look around.
static HELD: AtomicBool = AtomicBool::new(false);

/// Why the session is paused, as its look around last found.
static PAUSED_FOR: Mutex<Vec<Why>> = Mutex::new(Vec::new());

/// Held while the look around pauses or resumes, and while the app does:
/// a resume of the look around's never lands after a pause of the app's.
static PACING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Whether the phone was found hot at the last look, of this session or
/// the one before: heat holds until it cools, a session started again
/// (the node rebound) included.
static HOT: AtomicBool = AtomicBool::new(false);

/// Whether the last session ended at its cap, until one starts or the app
/// stops selling: what `status` says of it, so that the app does not start
/// it again.
static ENDED_AT_CAP: AtomicBool = AtomicBool::new(false);

/// Held while the selling wallet is opened, by a session or alone
/// ([`earnings`]), and while what it holds is moved: its file is one
/// wallet's at a time. Taken after [`TURN`], never before it. What ends a
/// session does not take it, and what starts one waits [`TILL_WAIT`] for it
/// and no longer: a node that goes does not wait for a mint.
static TILL: Mutex<()> = Mutex::new(());
const TILL_WAIT: Duration = if cfg!(test) { Duration::from_millis(200) } else { Duration::from_secs(2) };
/// How long a start waits for a session that ends.
const TURN_WAIT: Duration = Duration::from_secs(5);
/// Why a session does not start then. The app compares it (`SellStore`), and
/// tries again.
const MOVING: &str = "what was earned is being moved to the wallet: try again in a moment";

/// Set while what a session was paid by channel is collected without one
/// ([`earnings::close`]), and how many starts wait for that: it makes way.
static COLLECTS: AtomicBool = AtomicBool::new(false);
static WAITING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// How long a start waits for it: one round of it, and a little.
const COLLECTS_WAIT: Duration = Duration::from_secs(17);
/// Why a session does not start then, or while one that ended is at it. The
/// app compares it too.
const COLLECTING: &str = "what buyers paid by channel is being collected: try again in a moment";

/// What the bridge needs for each packet, while selling.
struct Gate {
    ours: Ipv6Addr,
    allowed: HashSet<Ipv6Addr>,
    seats: Arc<Seats>,
    /// The payment service's connections.
    to_stack: tokio::sync::mpsc::Sender<Vec<u8>>,
    /// The buyers' tunnels.
    to_tunnel: tokio::sync::mpsc::Sender<Vec<u8>>,
    /// The buyers' queries.
    to_dns: tokio::sync::mpsc::Sender<Vec<u8>>,
}

/// Whether anything is sold: looked at by the bridge for every packet,
/// before anything else of this module.
static ON: AtomicBool = AtomicBool::new(false);
static GATE: RwLock<Option<Gate>> = RwLock::new(None);

/// A session under way.
struct Selling {
    /// Which this is: what ends itself at its end ends no other.
    id: u64,
    runtime: tokio::runtime::Runtime,
    service: Arc<Service>,
    seats: Arc<Seats>,
    carry: Arc<Carry>,
    announcer: Arc<Mutex<Announcer>>,
    dir: PathBuf,
    /// [`Start::local`].
    local: bool,
}

static SELLING: Mutex<Option<Selling>> = Mutex::new(None);
/// Set with what [`SELLING`] held taken from it, until what that ran on is
/// gone: its wallet is not opened by another meanwhile ([`earnings`]).
static ENDING: AtomicBool = AtomicBool::new(false);
static SESSIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Set while a session that ended collects what buyers paid by channel: what
/// `status` says of it, and why none starts.
static CLOSING: AtomicBool = AtomicBool::new(false);
/// One start or stop at a time, whole: a session starts only once the one
/// before has let go of its directory.
static TURN: Mutex<()> = Mutex::new(());

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// [`lock`], waited for so long at the most.
fn lock_within<T>(mutex: &Mutex<T>, most: Duration) -> Option<MutexGuard<'_, T>> {
    let begun = std::time::Instant::now();
    loop {
        match mutex.try_lock() {
            Ok(guard) => return Some(guard),
            Err(TryLockError::Poisoned(poisoned)) => return Some(poisoned.into_inner()),
            Err(TryLockError::WouldBlock) if begun.elapsed() >= most => return None,
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The engine's mesh link, the Wi-Fi it has a second transport on and the
/// resolvers it asks, as it starts; nothing, as it stops.
pub fn attach(mesh: Option<Arc<MeshLink>>, wifi: Option<&crate::config::HotspotConfig>, upstreams: Vec<SocketAddr>) {
    let lan = wifi.and_then(|wifi| {
        let lan = Lan { transport: HOTSPOT.to_string(), addr: wifi.addr.parse().ok()?, prefix_len: wifi.prefix_len };
        Some((lan, wifi.local))
    });
    *lock(&LAN) = lan.filter(|_| mesh.is_some());
    *lock(&ATTACHED) = mesh.map(|mesh| Attached { mesh, upstreams });
}

/// The bridge's hook, for each packet from the mesh to this phone, while
/// selling. From a peer on the Wi-Fi sold on: a TCP packet to port
/// [`PAY_PORT`] is the payment service's; and from one carried (a member
/// of a package with bytes and time left), a UDP packet to port
/// [`DNS_PORT`] is a query, and a tunnel's packet (next header 4 or 41, or
/// a fragment of one) is carried. The service's and the queries are
/// dropped from anyone else; a tunnel's packet is given back, as one from
/// an exit this phone uses is, and every other packet.
pub fn claim(packet: Vec<u8>) -> Option<Vec<u8>> {
    if !ON.load(Ordering::Relaxed) {
        return Some(packet);
    }
    let Some(kind) = kind(&packet) else { return Some(packet) };
    let gate = GATE.read().unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(gate) = gate.as_ref() else { return Some(packet) };
    if packet[24..40] != gate.ours.octets() {
        return Some(packet);
    }
    let from = Ipv6Addr::from(<[u8; 16]>::try_from(&packet[8..24]).unwrap_or_default());
    let local = gate.allowed.contains(&from);
    let carried = || local && gate.seats.carries(from, now()).is_some();
    match kind {
        Kind::Service if local => {
            let _ = gate.to_stack.try_send(packet);
        }
        Kind::Service => tracing::trace!(%from, "selling: the payment service is for the peers on the Wi-Fi sold on"),
        Kind::Query if carried() => {
            let _ = gate.to_dns.try_send(packet);
        }
        Kind::Query => {}
        Kind::Tunnel if carried() => {
            let _ = gate.to_tunnel.try_send(packet);
        }
        Kind::Tunnel => return Some(packet),
    }
    None
}

/// What a packet to this phone is to selling.
enum Kind {
    Service,
    Query,
    Tunnel,
}

/// What `packet` is to selling, where it is IPv6 and anything to it: TCP
/// to port [`PAY_PORT`], UDP to [`DNS_PORT`] (with no extension header), a
/// tunnel's.
fn kind(packet: &[u8]) -> Option<Kind> {
    if packet.len() < 48 || packet[0] >> 4 != 6 {
        return None;
    }
    let port = u16::from_be_bytes([packet[42], packet[43]]);
    match i32::from(packet[6]) {
        6 if packet.len() >= 60 && port == PAY_PORT => Some(Kind::Service),
        17 if port == DNS_PORT => Some(Kind::Query),
        fips_exit_net::PROTO_IPV4 | fips_exit_net::PROTO_IPV6 => Some(Kind::Tunnel),
        44 if crate::fragment::is_fragment_of(packet, 4) || crate::fragment::is_fragment_of(packet, 41) => {
            Some(Kind::Tunnel)
        }
        _ => None,
    }
}

/// Send what the payment service's stack wrote into the mesh, by the
/// engine's link: nothing while no engine runs.
fn to_the_mesh(mut packet: Vec<u8>) {
    let Some(mesh) = lock(&ATTACHED).as_ref().map(|attached| attached.mesh.clone()) else { return };
    if matches!(mesh.processor.process(&mut packet), fips::TunPacketAction::Forward) {
        let _ = mesh.outbound_tx.try_send(packet);
    }
}

/// What a session is started with (`sell("start", …)`).
#[derive(Debug, serde::Deserialize)]
struct Start {
    /// Where the service keeps what it keeps: the app's own storage.
    dir: String,
    /// When the session ends, in unix seconds.
    until: u64,
    /// The most bytes it carries in all: the mobile data it may use.
    bytes: u64,
    price_msat_per_gb: u64,
    /// As fips-exit's `PACKAGES`: `id:size:sat:term`, by spaces.
    packages: String,
    mints: Vec<String>,
    #[serde(default)]
    name: String,
    /// The battery level it pauses below, unless charging ([`pauses::BATTERY`]
    /// where none is given; 0 never).
    #[serde(default)]
    pause_battery: Option<u8>,
    /// Whether it may sell mobile data while roaming.
    #[serde(default)]
    roaming: bool,
    /// Whether it sells on the phone's own Wi-Fi, which has no internet, and
    /// not on `!FIPS`: on the other nobody is served.
    #[serde(default)]
    local: bool,
    /// Started by hand: a new session, whatever was written down of one
    /// with the same end (that ended at its cap, say). Not given, the
    /// same session goes on.
    #[serde(default)]
    new: bool,
}

/// The session's carried bytes, as `session.json` keeps them.
#[derive(Debug, serde::Serialize, serde::Deserialize, PartialEq)]
struct Kept {
    until: u64,
    cap: u64,
    used: u64,
}

fn kept_path(dir: &Path) -> PathBuf {
    dir.join("session.json")
}

/// What the session that ends at `until` was written down to have
/// carried, where the app was stopped in it: none for another session.
fn kept_for(dir: &Path, until: u64) -> Option<u64> {
    std::fs::read(kept_path(dir))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Kept>(&bytes).ok())
        .filter(|kept| kept.until == until)
        .map(|kept| kept.used)
}

/// Write down that `session` carried `used`: what it did, as it stops, or
/// more, ahead of it ([`KEPT_AHEAD`]).
fn keep(dir: &Path, session: Session, used: u64) {
    let kept = Kept { until: session.until, cap: session.cap, used };
    let path = kept_path(dir);
    let fresh = path.with_extension("json.new");
    let written = serde_json::to_vec(&kept)
        .map_err(io_error)
        .and_then(|bytes| std::fs::write(&fresh, bytes))
        .and_then(|()| std::fs::rename(&fresh, &path));
    if let Err(e) = written {
        tracing::warn!(error = %e, "selling: what the session carried could not be kept");
    }
}

fn io_error(e: serde_json::Error) -> std::io::Error {
    std::io::Error::other(e)
}

/// The payment service's config: fips-exit's settings, as its daemon reads
/// them, so that they are checked as there. A mint is one the app's wallet
/// takes money of, where what is earned goes ([`earnings`]), and is written
/// as that writes it: what is sold and handed out there is kept by its
/// name, which is the same in every session then.
fn config(start: &Start) -> Result<Config, String> {
    let mut mints: Vec<String> = Vec::new();
    for mint in &start.mints {
        let mint = crate::wallet::written(mint).map_err(|e| format!("MINTS: {mint}: {e}"))?;
        if !mints.contains(&mint) {
            mints.push(mint);
        }
    }
    let settings: std::collections::HashMap<String, String> = [
        ("ACCESS", "paid".to_string()),
        ("PRICE_MSAT_PER_GB", start.price_msat_per_gb.to_string()),
        ("PACKAGES", start.packages.clone()),
        ("MINTS", mints.join(" ")),
        // By channel too, at each mint once the service found that it does
        // what a channel rests on: it needs 64 sat there for that, so a
        // phone that never sold begins with tokens alone.
        ("CHANNEL_MINTS", mints.join(" ")),
        ("PAY_PORT", PAY_PORT.to_string()),
        ("FORGET_BUYERS", "on".to_string()),
        ("ADVERT_NAME", start.name.clone()),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_string(), value))
    .collect();
    match Config::from_settings(&settings) {
        Ok(Some(config)) if config.packages.is_empty() => Err("no package to sell".into()),
        Ok(Some(config)) if config.mints.is_empty() => Err("no mint to be paid at".into()),
        Ok(Some(config)) => Ok(config),
        Ok(None) => Err("not a paid exit".into()),
        Err(e) => Err(e.to_string()),
    }
}

/// Start a session: `params` as [`Start`]. The node must be running: the
/// service answers on its address.
fn start(params: &Value) -> Result<Value, String> {
    let start: Start = serde_json::from_value(params.clone()).map_err(|e| format!("what was asked: {e}"))?;
    // Its buyers would pay, and be shown, a key that is to be forgotten.
    if crate::session::tag().is_some() {
        return Err(crate::engine::NOT_IN_A_SESSION.into());
    }
    // Not waited for: the app tries again.
    if CLOSING.load(Ordering::SeqCst) {
        return Err(COLLECTING.into());
    }
    let _turn = lock_within(&TURN, TURN_WAIT).ok_or(COLLECTING)?;
    if lock(&SELLING).is_some() {
        return Err("selling already".into());
    }
    let (most, why) = match COLLECTS.load(Ordering::SeqCst) {
        true => (COLLECTS_WAIT, COLLECTING),
        false => (TILL_WAIT, MOVING),
    };
    WAITING.fetch_add(1, Ordering::SeqCst);
    let till = lock_within(&TILL, most);
    WAITING.fetch_sub(1, Ordering::SeqCst);
    let _till = till.ok_or(why)?;
    let now = now();
    // The same session again, after the app was stopped in it, goes on
    // while it has time left; a new one is bounded.
    let before = kept_for(Path::new(&start.dir), start.until).filter(|_| start.until > now && !start.new);
    if (before.is_none() && start.until < now + LEAST_SESSION) || start.until > now + MOST_SESSION {
        return Err("a session ends in 15 minutes at the least, and within a day".into());
    }
    // One that carried its cap is over, not to go on.
    if before.is_some_and(|used| used >= start.bytes) {
        return Err("the session's data is used up".into());
    }
    let (npub, address) = crate::engine::identity().ok_or("the node is not running")?;
    let ours: Ipv6Addr = address.parse().map_err(|_| "the node's address")?;
    let config = config(&start)?;
    let dir = PathBuf::from(&start.dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let exit = Exit { npub, address: ours, name: config.name.clone(), about: String::new(), country: None };
    let session = Session { until: start.until, cap: start.bytes, used: before.unwrap_or(0) };
    let seats = Arc::new(Seats::new(session));
    let mark = session.used.saturating_add(KEPT_AHEAD);
    let id = SESSIONS.fetch_add(1, Ordering::SeqCst);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("fips-sell")
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let service = opened(&runtime, config, exit, &dir, &seats, mark)?;
    let upstreams = lock(&ATTACHED).as_ref().map(|attached| attached.upstreams.clone()).unwrap_or_default();
    let networks = Arc::new(RwLock::new(not_asked(Networks::of_the_phone())));
    let to_mesh: Arc<dyn Fn(Vec<u8>) + Send + Sync> = Arc::new(to_the_mesh);
    let carry = Arc::new(Carry::new(seats.clone(), ours, networks.clone(), to_mesh.clone()));
    let (to_stack, inbound) = tokio::sync::mpsc::channel(1024);
    runtime.spawn(listen::serve(inbound, Box::new(to_the_mesh), service.clone(), ours));
    let (to_tunnel, tunnels) = tokio::sync::mpsc::channel(4096);
    runtime.spawn(forward::serve(tunnels, carry.clone()));
    let (to_dns, queries) = tokio::sync::mpsc::channel(256);
    runtime.spawn(dns::serve(queries, upstreams.clone(), ours, to_mesh));
    let announcer = Arc::new(Mutex::new(Announcer::default()));
    let rules = Rules { battery: start.pause_battery.unwrap_or(pauses::BATTERY), roaming: start.roaming };
    // A pause the app left goes on as the phone is, from the first look.
    HELD.store(false, Ordering::SeqCst);
    lock(&PAUSED_FOR).clear();
    let around = Around {
        id,
        seats: seats.clone(),
        service: service.clone(),
        announcer: announcer.clone(),
        dir: dir.clone(),
        rules,
        local: start.local,
    };
    runtime.spawn(look_around(around, mark, networks, upstreams));
    *GATE.write().unwrap_or_else(|poisoned| poisoned.into_inner()) =
        Some(Gate { ours, allowed: HashSet::new(), seats: seats.clone(), to_stack, to_tunnel, to_dns });
    ON.store(true, Ordering::SeqCst);
    ENDED_AT_CAP.store(false, Ordering::SeqCst);
    tracing::info!(until = start.until, bytes = start.bytes, "selling started");
    *lock(&SELLING) = Some(Selling { id, runtime, service, seats, carry, announcer, dir, local: start.local });
    Ok(json!({}))
}

/// The payment service for the session `seats` hold, started in `dir`;
/// only then is what the session carries written down ahead of it, from
/// `mark` on ([`KEPT_AHEAD`]), before anything is carried: a start that
/// fails carried nothing, and leaves what was written down as it was.
fn opened(
    runtime: &tokio::runtime::Runtime,
    config: Config,
    exit: Exit,
    dir: &Path,
    seats: &Arc<Seats>,
    mark: u64,
) -> Result<Arc<Service>, String> {
    let service = runtime.block_on(Service::start(config, exit, dir, seats.clone(), Limits::default()))?;
    keep(dir, seats.session(), mark);
    Ok(Arc::new(service))
}

/// How often the uplink's NAT64 prefixes are asked for again, where its
/// interfaces did not change.
const NAT64_AGAIN: Duration = Duration::from_secs(300);

/// What the look around a session looks after.
struct Around {
    /// The session's.
    id: u64,
    seats: Arc<Seats>,
    service: Arc<Service>,
    announcer: Arc<Mutex<Announcer>>,
    dir: PathBuf,
    rules: Rules,
    /// [`Start::local`].
    local: bool,
}

/// While selling: who is on the Wi-Fi sold on, and the networks the phone
/// is on, every [`REFRESH`], with the uplink's NAT64 prefixes as its
/// resolvers (`upstreams`) give them, asked again as the interfaces change
/// and every [`NAT64_AGAIN`], and as Android has them ([`GIVEN_NAT64`]);
/// the session paused while a reason to pause holds, as the phone is and the
/// owner decided ([`pauses`]), and resumed once none does; what is
/// offered, announced on that Wi-Fi; what the session carried, written
/// down ahead of it from `mark` on ([`KEPT_AHEAD`]); and at its end, or
/// once it carried its cap, the session stopped.
async fn look_around(around: Around, mut mark: u64, networks: Arc<RwLock<Networks>>, upstreams: Vec<SocketAddr>) {
    let Around { id, seats, service, announcer, dir, rules, local } = around;
    let mut pacer = Pacer::default();
    let began = std::time::Instant::now();
    // Whether the Wi-Fi sold on was there since.
    let mut came = false;
    // The interfaces last asked about, what the resolvers found, and when.
    let mut asked: Option<(Networks, Prefixes, std::time::Instant)> = None;
    // The resolvers being asked, beside the looks, and where IPv6 went out.
    let mut asking: Option<(Networks, tokio::task::JoinHandle<Option<Prefixes>>)> = None;
    loop {
        let session = seats.session();
        if now() >= session.until || session.used >= session.cap {
            if session.used >= session.cap {
                tracing::info!(used = session.used, cap = session.cap, "selling: the session carried its cap");
                ENDED_AT_CAP.store(true, Ordering::SeqCst);
            }
            // Not on this runtime, which stopping shuts down.
            let _ = std::thread::Builder::new().name("fips-sell-end".into()).spawn(move || {
                end(Some(id), None, CLOSES_ITSELF);
            });
            return;
        }
        let lan = sold_on(local);
        let at = lan.as_ref().map(|lan| lan.addr);
        let allowed = match lan {
            Some(lan) => {
                let peers = serde_json::from_str(&crate::engine::query_json("show_peers", "")).unwrap_or_default();
                local::allowed(&peers, &lan)
            }
            None => HashSet::new(),
        };
        if let Some(gate) = GATE.write().unwrap_or_else(|poisoned| poisoned.into_inner()).as_mut() {
            gate.allowed = allowed;
        }
        let on = Networks::of_the_phone();
        let as_known = |known: Option<Prefixes>| match known {
            Some(found) => on.clone().with_nat64(with_given(found)),
            None => not_asked(on.clone()),
        };
        let publish = |on: Networks| *networks.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = on;
        if let Some((then, task)) = asking.take_if(|(_, task)| task.is_finished()) {
            // No answer: what was known there goes on; where nothing was, no
            // IPv6 yet, and they are asked again.
            let known = asked.take().filter(|(before, ..)| before.same_way_out(&then)).map(|(_, found, _)| found);
            let found = task.await.ok().flatten().or(known);
            asked = found.map(|found| (then, found, std::time::Instant::now()));
        }
        // What the resolvers found where IPv6 goes out now, if they were
        // asked there: another interface that comes or goes changes nothing.
        let known = asked.as_ref().filter(|(then, ..)| then.same_way_out(&on)).map(|(_, found, _)| found.clone());
        publish(as_known(known));
        let fresh = |(then, _, when): &(Networks, Prefixes, std::time::Instant)| {
            then.same_interfaces(&on) && when.elapsed() < NAT64_AGAIN
        };
        if on.ipv6() && asking.is_none() && !asked.as_ref().is_some_and(fresh) {
            let upstreams = upstreams.clone();
            asking = Some((on.clone(), tokio::spawn(async move { dns::nat64(&upstreams).await })));
        }
        came |= at.is_some();
        let coming = !came && began.elapsed() < COMES;
        pace(&mut pacer, &service, &announcer, (at.is_some(), coming), rules).await;
        let session = seats.session();
        {
            // What is offered read under the lock that a pause's withdrawal
            // takes: an offer read before the pause is announced before it
            // is withdrawn, never after.
            let mut announcer = lock(&announcer);
            let wanted = at.zip(advert::of(&service.site, session.until, now()));
            announcer.set(wanted, crate::engine::keys, now());
        }
        if session.used.saturating_add(KEPT_AHEAD / 2) >= mark {
            mark = session.used.saturating_add(KEPT_AHEAD);
            keep(&dir, session, mark);
        }
        tokio::time::sleep(REFRESH).await;
    }
}

/// The Wi-Fi a session sells on, while the engine has it: the phone's own
/// (`local`) or `!FIPS`, whichever it was started for.
fn sold_on(local: bool) -> Option<Lan> {
    lock(&LAN).clone().filter(|(_, own)| *own == local).map(|(lan, _)| lan)
}

/// Pause the session or resume it, as `pacer` finds it is to be, on the
/// Wi-Fi sold on or not, or still to come there (`wifi`: [`COMES`]; what is
/// paused already is not resumed for that), as the phone is, with the
/// owner's `rules`. Nothing, until the app said how the phone is.
async fn pace(pacer: &mut Pacer, service: &Service, announcer: &Mutex<Announcer>, wifi: (bool, bool), rules: Rules) {
    let Some(phone) = lock(&PHONE).clone() else { return };
    let _pacing = PACING.lock().await;
    let paused = service.site.store.paused().ok().flatten().is_some();
    let (there, coming) = wifi;
    let why = pauses::why(&phone, there || (coming && !paused), rules, HOT.load(Ordering::SeqCst));
    HOT.store(why.contains(&Why::Heat), Ordering::SeqCst);
    match pacer.next(&why, paused, HELD.load(Ordering::SeqCst), std::time::Instant::now()) {
        Step::Pause => {
            let answer = service.command("pause").await;
            if answer.starts_with("ok") {
                lock(announcer).withdraw();
                tracing::info!(?why, "selling paused");
            } else {
                tracing::warn!(answer, "selling: no pause");
            }
        }
        Step::Resume => {
            let answer = service.command("resume").await;
            tracing::info!(answer, "selling resumed");
        }
        Step::Stay => {}
    }
    *lock(&PAUSED_FOR) = pacer.paused_for().to_vec();
}

/// How the phone is (a [`Phone`]), in place of what the app said before.
fn phone(params: &Value) -> Result<Value, String> {
    let phone: Phone = serde_json::from_value(params.clone()).map_err(|e| format!("what was said: {e}"))?;
    *lock(&PHONE) = Some(phone);
    Ok(json!({}))
}

/// NAT64 prefixes: each a network and its length.
type Prefixes = Vec<(Ipv6Addr, u8)>;

/// `on`, before its uplink's resolvers were asked for its NAT64 prefixes:
/// no IPv6 is begun till then, as it could reach the carrier's own hosts
/// through one.
fn not_asked(on: Networks) -> Networks {
    on.with_way_out(None).with_nat64(with_given(Vec::new()))
}

/// The NAT64 prefixes `found` by the resolvers, with those Android gave.
fn with_given(mut found: Prefixes) -> Prefixes {
    for prefix in lock(&GIVEN_NAT64).iter() {
        if !found.contains(prefix) {
            found.push(*prefix);
        }
    }
    found
}

/// Android's NAT64 prefixes for the uplink (`{"prefixes": ["64:ff9b::/96",
/// …]}`), in place of those it gave before; none, for an uplink with none.
fn nat64(params: &Value) -> Result<Value, String> {
    let prefixes = params["prefixes"].as_array().ok_or("no prefixes")?;
    let mut given = Vec::with_capacity(prefixes.len());
    for prefix in prefixes {
        let text = prefix.as_str().ok_or("a prefix is text")?;
        let (net, len) = text.split_once('/').ok_or_else(|| format!("not a prefix: {text:.60}"))?;
        let net: Ipv6Addr = net.parse().map_err(|_| format!("not a prefix: {text:.60}"))?;
        let len: u8 = len.parse().ok().filter(|len| *len <= 96).ok_or_else(|| format!("not a NAT64 prefix: {text:.60}"))?;
        given.push((net, len));
    }
    *lock(&GIVEN_NAT64) = given;
    Ok(json!({}))
}

/// End the session: what buyers paid by channel is collected
/// ([`Service::close_channels`]), the service stops, and what it carried is
/// written down. Nothing, where none is under way. `forget` (stopped by hand: the
/// session is over): what it carried is taken away instead, so that one
/// started with the same end is a new session, not this one going on;
/// that of the session in `dir`, where none is under way.
fn stop(forget: bool, dir: Option<&str>) -> Value {
    end(None, forget.then_some(dir.map(PathBuf::from)), if forget { CLOSES } else { CLOSES_HALTED });
    ENDED_AT_CAP.store(false, Ordering::SeqCst);
    json!({})
}

/// While [`end`] is at it: [`ENDING`] and [`CLOSING`] are set no more once
/// this is gone.
struct Ending;

impl Drop for Ending {
    fn drop(&mut self) {
        CLOSING.store(false, Ordering::SeqCst);
        ENDING.store(false, Ordering::SeqCst);
    }
}

/// End the session under way, where it is `only` (or any): its end. With
/// `forget`, what it carried is taken away rather than written down: the
/// ended session's, or else that of the directory given. Its channels have
/// `closes` to be closed in ([`CLOSES`]): one that is not is tried again by
/// the next session, and without one ([`earnings::close`]).
fn end(only: Option<u64>, forget: Option<Option<PathBuf>>, closes: Duration) {
    let _turn = lock(&TURN);
    let taken = {
        let mut selling = lock(&SELLING);
        match selling.as_ref() {
            Some(under_way) if only.is_none_or(|id| id == under_way.id) => {
                ENDING.store(true, Ordering::SeqCst);
                let owed = earnings::owed(&under_way.service.site.store, now());
                CLOSING.store(owed.is_ok_and(|owed| owed["sat"] != 0), Ordering::SeqCst);
                selling.take()
            }
            _ => None,
        }
    };
    let _ending = Ending;
    if let Some(Selling { runtime, service, seats, announcer, dir, .. }) = taken {
        // Nothing more is sold, nor anybody carried. The service still
        // answers: a payer asks what became of its channel.
        lock(&announcer).close();
        seats.stop();
        match runtime.block_on(service.close_channels(closes)) {
            Ok(0) => {}
            Ok(left) => tracing::warn!(left, "selling: channels paid into are not collected yet"),
            Err(e) => tracing::warn!(error = %e, "selling: the channels could not be closed"),
        }
        // The bridge, before the stack goes: nothing more for that.
        ON.store(false, Ordering::SeqCst);
        *GATE.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        drop(service);
        // The look around, which writes what is carried down ahead, stopped
        // first: what is written now is not written over.
        runtime.shutdown_timeout(Duration::from_secs(2));
        let session = seats.session();
        if forget.is_some() {
            forget_kept(&dir);
        } else {
            keep(&dir, session, session.used);
        }
        tracing::info!("selling stopped");
    } else if let Some(Some(dir)) = forget {
        forget_kept(&dir);
    }
}

/// What the session in `dir` carried, taken away.
fn forget_kept(dir: &Path) {
    match std::fs::remove_file(kept_path(dir)) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => tracing::warn!(error = %e, "selling: what the session carried could not be taken away"),
    }
}

/// The session as it stands: `{"selling": false}` (with `"ended": "cap"`
/// where the last one ended at its cap, and `"closing": true` while what it
/// was paid by channel is collected), or its end, its cap
/// and what it carried, the packages held, the buyers' connections, the
/// peers on the Wi-Fi, whether the phone is on the Wi-Fi sold on (`wifi`),
/// whether it is paused and why (`paused_for`: [`Why`]), whether it is
/// announced, when the first channel paid into is to be closed (`closes`),
/// and what an earlier session was paid by channel at a mint that is not
/// this one's, which it does not collect (`left`: [`earnings::owed`]).
fn status() -> Value {
    let selling = lock(&SELLING);
    let Some(selling) = selling.as_ref() else {
        let mut status = json!({ "selling": false });
        if ENDED_AT_CAP.load(Ordering::SeqCst) {
            status["ended"] = json!("cap");
        }
        if CLOSING.load(Ordering::SeqCst) {
            status["closing"] = json!(true);
        }
        return status;
    };
    let session = selling.seats.session();
    let (closes, left) = earnings::closes_and_left(&selling.service.site, now());
    let peers = GATE.read().unwrap_or_else(|poisoned| poisoned.into_inner()).as_ref().map_or(0, |gate| gate.allowed.len());
    json!({
        "selling": true,
        "until": session.until,
        "bytes": session.cap,
        "used": session.used,
        "packages": selling.seats.held(),
        "connections": selling.carry.open(),
        "peers": peers,
        "wifi": sold_on(selling.local).is_some(),
        "paused": selling.service.site.store.paused().ok().flatten().is_some(),
        "paused_for": *lock(&PAUSED_FOR),
        "announced": lock(&selling.announcer).announced(),
        "closes": closes,
        "left": left,
    })
}

/// One of the payment service's commands (`pause`, `resume`, `packages`,
/// `wallet`, …), answered as its operator's socket answers it. A pause
/// takes the advert away at once, not at the next look around.
fn command(line: &str) -> Result<Value, String> {
    // Not held while it is answered: a command can wait on a mint.
    let (runtime, service, announcer) = {
        let selling = lock(&SELLING);
        let selling = selling.as_ref().ok_or("not selling")?;
        (selling.runtime.handle().clone(), selling.service.clone(), selling.announcer.clone())
    };
    let word = line.split_whitespace().next();
    // A pause or a resume not while the look around makes one; held from
    // before it is asked: the look around resumes no pause of the app's.
    let _pacing = matches!(word, Some("pause" | "resume")).then(|| runtime.block_on(PACING.lock()));
    if word == Some("pause") {
        HELD.store(true, Ordering::SeqCst);
    }
    let answer = runtime.block_on(service.command(line));
    match word {
        Some("pause") if answer.starts_with("ok") => lock(&announcer).withdraw(),
        Some("pause") => HELD.store(false, Ordering::SeqCst),
        Some("resume") if answer.starts_with("ok") => HELD.store(false, Ordering::SeqCst),
        _ => {}
    }
    Ok(json!({ "answer": answer }))
}

/// `sell(action, params)` for the app: `start` ([`Start`]), `stop`
/// (`{"forget"?, "dir"?}`: [`stop`]), `status`, `phone` ([`phone`]),
/// `nat64` ([`nat64`]), `earnings` ([`earnings::held`]), `collect`
/// ([`earnings::collect`]), `owed` ([`earnings::still_owed`]), `close`
/// ([`earnings::close`]), or `command` (`{"line": …}`). An error is
/// `{"error": …}`.
pub fn act(action: &str, params: &Value) -> Value {
    let done = match action {
        "start" => start(params),
        "stop" => Ok(stop(params["forget"].as_bool() == Some(true), params["dir"].as_str())),
        "status" => Ok(status()),
        "nat64" => nat64(params),
        "phone" => phone(params),
        "earnings" => earnings::held(params),
        "collect" => earnings::collect(params),
        "owed" => earnings::still_owed(params),
        "close" => earnings::close(params),
        "command" => match params["line"].as_str() {
            Some(line) => command(line),
            None => Err("no line".into()),
        },
        other => Err(format!("no such action: {other:.40}")),
    };
    done.unwrap_or_else(|e| json!({ "error": e }))
}

#[cfg(all(test, feature = "channels"))]
mod by_channel_tests;
#[cfg(test)]
mod tests;
