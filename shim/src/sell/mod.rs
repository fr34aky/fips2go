//! Selling internet on a local network (docs/selling-internet.md): the
//! phone as a paid exit for the fips peers on the Wi-Fi it sells on, for a
//! session. Behind the `sell` feature.
//!
//! This part is the payment service: fips-exit's (`fips_exit_payd`),
//! linked as a library without BIP-353 names, its buyers forgotten a week
//! after their packages end, on the phone's fips address, port
//! [`PAY_PORT`], to the peers on the FIPS Hotspot's `!FIPS` alone
//! ([`local`]). Its carrier is the phone's ([`carrier::Seats`]), which says
//! what the session has room for: only packages that end by the session's
//! end and fit in its data are sold. Nothing is carried yet; the
//! forwarding is the next part.
//!
//! Selling lives beside the node, not in it: the node is started again
//! when a hotspot comes or goes, and the engine lends selling its mesh link
//! while it runs ([`attach`]). What the service keeps is in its directory
//! (the packages, its wallet), and what the session carried in
//! `session.json` there, so selling goes on after the app was stopped. A
//! session ends by itself at its end.

pub mod carrier;
mod listen;
pub mod local;

use std::collections::HashSet;
use std::net::Ipv6Addr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::Duration;

use fips_exit_payd::{Config, Exit, Limits, Service};
use serde_json::{Value, json};

use crate::meshhttp::MeshLink;
use carrier::{Seats, Session};
use local::Lan;

/// Where the payment service answers, as fips-exit's does.
pub const PAY_PORT: u16 = 5170;
/// The transport bound to the FIPS Hotspot (`config.rs`): the Wi-Fi sold
/// on, as a second Wi-Fi.
const HOTSPOT: &str = "hotspot";
/// How often who is on the Wi-Fi is looked at again.
const REFRESH: Duration = Duration::from_secs(2);
/// What the session is written down to have carried, ahead of what it
/// has: written again only once it carried half of that, so that a phone
/// that dies between two writes comes back counting more than it carried,
/// never less, by little, and writes once for every so many bytes.
const KEPT_AHEAD: u64 = 32 << 20;
/// The shortest session: a package of 10 minutes, and the sale's margin.
const LEAST_SESSION: u64 = 15 * 60;
/// The longest: a day.
const MOST_SESSION: u64 = 86_400;

/// What the engine lends selling while it runs.
struct Attached {
    mesh: Arc<MeshLink>,
    lan: Option<Lan>,
}

static ATTACHED: Mutex<Option<Attached>> = Mutex::new(None);

/// What the bridge needs for each packet, while selling.
struct Gate {
    ours: Ipv6Addr,
    allowed: HashSet<Ipv6Addr>,
    to_stack: tokio::sync::mpsc::Sender<Vec<u8>>,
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
    dir: PathBuf,
}

static SELLING: Mutex<Option<Selling>> = Mutex::new(None);
static SESSIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// One start or stop at a time, whole: a session starts only once the one
/// before has let go of its directory.
static TURN: Mutex<()> = Mutex::new(());

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The engine's mesh link, and the hotspot it has (`addr`, `prefix_len`),
/// as it starts; nothing, as it stops.
pub fn attach(mesh: Option<Arc<MeshLink>>, hotspot: Option<(&str, u8)>) {
    let lan = hotspot.and_then(|(addr, prefix_len)| {
        Some(Lan { transport: HOTSPOT.to_string(), addr: addr.parse().ok()?, prefix_len })
    });
    *lock(&ATTACHED) = mesh.map(|mesh| Attached { mesh, lan });
}

/// The bridge's hook, for each packet from the mesh: a TCP packet to this
/// phone's port [`PAY_PORT`] is the payment service's while selling, from
/// a peer on the Wi-Fi sold on, and dropped from anyone else. Every other
/// packet is given back.
pub fn claim(packet: Vec<u8>) -> Option<Vec<u8>> {
    if !ON.load(Ordering::Relaxed) || !to_the_service(&packet) {
        return Some(packet);
    }
    let gate = GATE.read().unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(gate) = gate.as_ref() else { return Some(packet) };
    if packet[24..40] != gate.ours.octets() {
        return Some(packet);
    }
    let from = Ipv6Addr::from(<[u8; 16]>::try_from(&packet[8..24]).unwrap_or_default());
    if gate.allowed.contains(&from) {
        let _ = gate.to_stack.try_send(packet);
    } else {
        tracing::trace!(%from, "selling: the payment service is for the peers on the Wi-Fi sold on");
    }
    None
}

/// Whether `packet` is IPv6 TCP, with no extension header, to port
/// [`PAY_PORT`].
fn to_the_service(packet: &[u8]) -> bool {
    packet.len() >= 40 + 20
        && packet[0] >> 4 == 6
        && packet[6] == 6
        && u16::from_be_bytes([packet[42], packet[43]]) == PAY_PORT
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
/// them, so that they are checked as there.
fn config(start: &Start) -> Result<Config, String> {
    let settings: std::collections::HashMap<String, String> = [
        ("ACCESS", "paid".to_string()),
        ("PRICE_MSAT_PER_GB", start.price_msat_per_gb.to_string()),
        ("PACKAGES", start.packages.clone()),
        ("MINTS", start.mints.join(" ")),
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
    let _turn = lock(&TURN);
    if lock(&SELLING).is_some() {
        return Err("selling already".into());
    }
    let now = now();
    // The same session again, after the app was stopped in it, goes on
    // while it has time left; a new one is bounded.
    let before = kept_for(Path::new(&start.dir), start.until).filter(|_| start.until > now);
    if (before.is_none() && start.until < now + LEAST_SESSION) || start.until > now + MOST_SESSION {
        return Err("a session ends in 15 minutes at the least, and within a day".into());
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
    keep(&dir, session, mark);
    let id = SESSIONS.fetch_add(1, Ordering::SeqCst);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("fips-sell")
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let service = runtime
        .block_on(Service::start(config, exit, &dir, seats.clone(), Limits::default()))
        .map(Arc::new)?;
    let (to_stack, inbound) = tokio::sync::mpsc::channel(1024);
    runtime.spawn(listen::serve(inbound, Box::new(to_the_mesh), service.clone(), ours));
    runtime.spawn(look_around(id, seats.clone(), dir.clone(), mark));
    *GATE.write().unwrap_or_else(|poisoned| poisoned.into_inner()) =
        Some(Gate { ours, allowed: HashSet::new(), to_stack });
    ON.store(true, Ordering::SeqCst);
    tracing::info!(until = start.until, bytes = start.bytes, "selling started");
    *lock(&SELLING) = Some(Selling { id, runtime, service, seats, dir });
    Ok(json!({}))
}

/// While selling: who is on the Wi-Fi sold on, every [`REFRESH`]; what
/// the session carried, written down ahead of it from `mark` on
/// ([`KEPT_AHEAD`]); and at its end, the session `id` stopped.
async fn look_around(id: u64, seats: Arc<Seats>, dir: PathBuf, mut mark: u64) {
    loop {
        if now() >= seats.session().until {
            // Not on this runtime, which stopping shuts down.
            let _ = std::thread::Builder::new().name("fips-sell-end".into()).spawn(move || {
                end(Some(id));
            });
            return;
        }
        let lan = lock(&ATTACHED).as_ref().and_then(|attached| attached.lan.clone());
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
        let session = seats.session();
        if session.used.saturating_add(KEPT_AHEAD / 2) >= mark {
            mark = session.used.saturating_add(KEPT_AHEAD);
            keep(&dir, session, mark);
        }
        tokio::time::sleep(REFRESH).await;
    }
}

/// End the session: the service stops, and what it carried is written
/// down. Nothing, where none is under way.
fn stop() -> Value {
    end(None);
    json!({})
}

/// End the session under way, where it is `only` (or any): its end.
fn end(only: Option<u64>) {
    let _turn = lock(&TURN);
    let taken = {
        let mut selling = lock(&SELLING);
        match selling.as_ref() {
            Some(under_way) if only.is_none_or(|id| id == under_way.id) => selling.take(),
            _ => None,
        }
    };
    if let Some(Selling { runtime, service, seats, dir, .. }) = taken {
        // The bridge first: nothing more for a stack that is going.
        ON.store(false, Ordering::SeqCst);
        *GATE.write().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        let session = seats.session();
        keep(&dir, session, session.used);
        drop(service);
        runtime.shutdown_timeout(Duration::from_secs(2));
        tracing::info!("selling stopped");
    }
}

/// The session as it stands: `{"selling": false}`, or its end, its cap
/// and what it carried, the packages held, the peers on the Wi-Fi, and
/// whether it is paused.
fn status() -> Value {
    let selling = lock(&SELLING);
    let Some(selling) = selling.as_ref() else { return json!({ "selling": false }) };
    let session = selling.seats.session();
    let peers = GATE.read().unwrap_or_else(|poisoned| poisoned.into_inner()).as_ref().map_or(0, |gate| gate.allowed.len());
    json!({
        "selling": true,
        "until": session.until,
        "bytes": session.cap,
        "used": session.used,
        "packages": selling.seats.held(),
        "peers": peers,
        "paused": selling.service.site.store.paused().ok().flatten().is_some(),
    })
}

/// One of the payment service's commands (`pause`, `resume`, `packages`,
/// `wallet`, …), answered as its operator's socket answers it.
fn command(line: &str) -> Result<Value, String> {
    // Not held while it is answered: a command can wait on a mint.
    let (runtime, service) = {
        let selling = lock(&SELLING);
        let selling = selling.as_ref().ok_or("not selling")?;
        (selling.runtime.handle().clone(), selling.service.clone())
    };
    let answer = runtime.block_on(service.command(line));
    Ok(json!({ "answer": answer }))
}

/// `sell(action, params)` for the app: `start` ([`Start`]), `stop`,
/// `status`, or `command` (`{"line": …}`). An error is `{"error": …}`.
pub fn act(action: &str, params: &Value) -> Value {
    let done = match action {
        "start" => start(params),
        "stop" => Ok(stop()),
        "status" => Ok(status()),
        "command" => match params["line"].as_str() {
            Some(line) => command(line),
            None => Err("no line".into()),
        },
        other => Err(format!("no such action: {other:.40}")),
    };
    done.unwrap_or_else(|e| json!({ "error": e }))
}

#[cfg(test)]
mod tests;
