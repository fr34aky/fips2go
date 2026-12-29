//! Engine: one embedded FIPS node per process, started/stopped from JNI.
//!
//! `start()` builds the node from an in-memory config, wires the app-owned
//! TUN seam, hands the node's UDP sockets to the protect hook, runs the node
//! on a dedicated current-thread tokio runtime, and spawns the fd pump. `stop()` unwinds it
//! all and closes the dup'd fd last.

use std::os::unix::io::RawFd;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use crate::SocketProtect;
use crate::config::ShimConfig;
use crate::control::Control;
use fips::control::read_handle::ControlReadHandle;
use crate::dns::DnsProxy;
use crate::forward::Forwarder;
use crate::pump::{Pump, PumpConfig};

/// Clearnet forwarder MTU — matches the tunnel MTU.
const FORWARD_MTU: u16 = 1280;

/// How long `start()` waits for the node to reach a started state.
const START_TIMEOUT: Duration = Duration::from_secs(60);

/// The in-process FIPS DNS responder (`dns.enabled` default bind).
const LOCAL_RESPONDER: &str = "[::1]:5354";

/// The DNS server address advertised into the tunnel (`fd00::53`).
///
/// It must sit inside the routed `fd00::/8` range but must NOT be the node's
/// own `/128` tun address: a packet to the interface's own address is
/// delivered locally by the kernel and never written to the TUN fd, so our
/// reader would never see the query. A sentinel that isn't assigned to the
/// interface is instead routed *out* the fd, where the pump peels off
/// `:53` traffic to the DNS proxy. Kept in sync with the Kotlin side via
/// [`dns_server_string`] (exposed over JNI).
pub const DNS_SENTINEL: [u8; 16] = [0xfd, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x53];

/// The sentinel as an IPv6 string, for `VpnService.Builder.addDnsServer`.
pub fn dns_server_string() -> String {
    std::net::Ipv6Addr::from(DNS_SENTINEL).to_string()
}

/// Cap the FMP encrypt/decrypt worker pools for mobile before the node
/// starts. FIPS reads `FIPS_ENCRYPT_WORKERS` / `FIPS_DECRYPT_WORKERS` at
/// every `start()` (else `available_parallelism()` → ~8 each). We set them
/// here on every engine start, so a changed setting applies on the next
/// connect — except for a key that was already in the environment before
/// the first start, which is someone else's choice and is left alone.
///
/// Called under `LIFECYCLE` before the node thread is spawned, so no FIPS
/// reader of these keys is running. Other threads of the process are alive
/// (always were: the JVM's), and `setenv` is not safe against a concurrent
/// `getenv` elsewhere, so the write is skipped whenever the value already
/// matches — it happens on the first start and after a settings change only.
fn apply_worker_thread_caps(worker_threads: usize) {
    const KEYS: [&str; 2] = ["FIPS_ENCRYPT_WORKERS", "FIPS_DECRYPT_WORKERS"];
    // Which keys came from outside, decided once, before we write any.
    static EXTERNAL: std::sync::OnceLock<[bool; 2]> = std::sync::OnceLock::new();
    let external = EXTERNAL.get_or_init(|| KEYS.map(|key| std::env::var_os(key).is_some()));
    let wanted = worker_threads.to_string();
    for (key, external) in KEYS.iter().zip(external) {
        if *external {
            tracing::info!(key, "worker pool size taken from the environment, setting ignored");
            continue;
        }
        if std::env::var_os(key).is_some_and(|v| v == wanted.as_str()) {
            continue;
        }
        // SAFETY: no reader of these keys is running — see doc comment.
        unsafe { std::env::set_var(key, &wanted) };
    }
    tracing::info!(worker_threads, "capped FMP worker pools for mobile");
}

/// Where the node's control socket goes when the config names no place
/// (`control_path`): the system's temporary directory, one file per start.
/// The app always names one — an app cannot write to Android's temporary
/// directory — so this is for the host (tests, the smoke run).
fn default_control_path() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    std::env::temp_dir()
        .join(format!(
            "fips2go-{}-{}.sock",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ))
        .to_string_lossy()
        .into_owned()
}

/// Lock a mutex whether or not a thread panicked while holding it. Nothing
/// guarded here is left half-written by a panic (the `ENGINE` slot is only
/// ever replaced whole), and refusing a poisoned lock would turn one caught
/// panic into an engine that can never be stopped or queried again.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Clears a "busy" flag when dropped, so a panic cannot leave it set.
struct ClearOnDrop(&'static AtomicBool);

impl Drop for ClearOnDrop {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

static ENGINE: Mutex<Option<Engine>> = Mutex::new(None);

/// Serializes start / stop / network_changed end-to-end. Without it, a start
/// can run while a previous engine is still tearing down (the `ENGINE` slot
/// is already empty mid-stop) and race the old node for `[::1]:5354` — the
/// new node then starts DEGRADED with no `.fips` responder (observed
/// on-device: `Address already in use` → every `.fips` lookup SERVFAILs).
/// Never held by status/query reads, so UI polls stay responsive.
static LIFECYCLE: Mutex<()> = Mutex::new(());
/// Guards the (lock-free) startup window so `status()`/`stop()` from the UI
/// thread never block behind a slow `start()` holding the `ENGINE` mutex.
static STARTING: AtomicBool = AtomicBool::new(false);

struct Engine {
    /// Which start this is (see [`STARTS`]); read by the tests.
    #[cfg_attr(not(test), allow(dead_code))]
    start: u64,
    running: Arc<AtomicBool>,
    stop_tx: Option<tokio::sync::oneshot::Sender<()>>,
    node_thread: Option<std::thread::JoinHandle<()>>,
    pump: Option<Pump>,
    forwarder: Option<Forwarder>,
    /// Node state, read from memory: status and every `show_*` query, which
    /// Kotlin polls on its main thread. The one hook the fips fork still
    /// carries for the shim's own sake (upstream keeps this handle private).
    read_handle: ControlReadHandle,
    /// The node's control socket, for the `connect` command (Diagnostics'
    /// manual dial of mDNS-seen peers): a command has to reach the rx loop.
    control: Arc<Control>,
    npub: String,
    address: String,
    /// Our dup of the VpnService TUN fd; closed after the pump joins.
    tun_fd: RawFd,
    /// Kept so [`network_changed`] can tell a new tunnel (same config: swap
    /// the pump's fd) from a changed config (restart the node).
    config_json: String,
    protect: Option<SocketProtect>,
    /// Wakes the node's medium-change detector (`node.netmon.*`) — see
    /// [`network_hint`]. Per node: refreshed on every (re)start.
    netmon: fips::NetmonTrigger,
    /// Live view of the Nostr relay pool (URL + connection state). The pool
    /// can only be awaited on the node runtime, so a task there refreshes
    /// this slot — but only when poked by `status_json` (the UI's 2 s poll
    /// while the Overview is on screen), never on its own timer: nothing
    /// should wake the data-path runtime for a value nobody is reading.
    /// Empty while Nostr is disabled.
    relay_status: Arc<Mutex<Vec<fips::nostr::RelayStatusView>>>,
    relay_refresh: Arc<tokio::sync::Notify>,
    /// What [`mesh_http_get_json`] borrows to speak TCP over the mesh from
    /// inside the process (the Mesh names sync).
    mesh: Arc<crate::meshhttp::MeshLink>,
    /// Public domain names over fips, when on; its caches are flushed on a
    /// network hint since "offline" and "online" decisions differ.
    names: Option<Arc<crate::names::Names>>,
    /// Exit-node selection (internet traffic via an exit, or the phone's
    /// own connection); switched in place by [`network_changed`].
    exit: Arc<crate::exit::ExitSwitch>,
    /// What looks at the session with the exit and writes its history
    /// ([`crate::history::spawn`]), where one is kept.
    recorder: Option<std::thread::JoinHandle<()>>,
    /// What writes down that the exit is in use ([`crate::exitsused`]).
    used: Option<std::thread::JoinHandle<()>>,
}

/// What `start()` reports back to Kotlin.
#[derive(serde::Serialize)]
pub struct StartInfo {
    pub npub: String,
    pub address: String,
}

pub fn is_running() -> bool {
    lock(&ENGINE).is_some()
}

/// Start the embedded node. `tun_fd` is borrowed (dup'd internally); the
/// caller keeps ownership of its own fd. `protect` receives the fd of each
/// UDP listen socket of the node and of every socket the shim itself dials
/// (wire it to `VpnService.protect`).
///
/// The `ENGINE` mutex is held only for the final install, not for the whole
/// (possibly slow) node startup — `status()` polls stay responsive.
pub fn start(
    config_json: &str,
    tun_fd: RawFd,
    protect: Option<SocketProtect>,
) -> Result<StartInfo, String> {
    let _lifecycle = lock(&LIFECYCLE);
    // Where one runs, this start is refused, and changes nothing of it.
    if lock(&ENGINE).is_some() {
        return start_locked(config_json, tun_fd, protect);
    }
    // Known before the node is there to be asked for anything, and until
    // [`stop`]: not forgotten where [`network_changed`] starts it again.
    let session = ShimConfig::from_json(config_json)?;
    let session = match session.private_session {
        true => Some(crate::config::derive_identity(&session.nsec)?.npub),
        false => None,
    };
    crate::session::set(session.as_deref());
    let started = start_locked(config_json, tun_fd, protect);
    if started.is_err() && lock(&ENGINE).is_none() {
        crate::session::set(None);
    }
    started
}

/// [`start`] body; caller must hold [`LIFECYCLE`].
fn start_locked(
    config_json: &str,
    tun_fd: RawFd,
    protect: Option<SocketProtect>,
) -> Result<StartInfo, String> {
    if lock(&ENGINE).is_some() {
        return Err("already running".into());
    }
    if STARTING.swap(true, Ordering::SeqCst) {
        return Err("start already in progress".into());
    }
    let _starting = ClearOnDrop(&STARTING);
    let (engine, info) = start_inner(config_json, tun_fd, protect)?;
    *lock(&ENGINE) = Some(engine);
    Ok(info)
}

fn start_inner(
    config_json: &str,
    tun_fd: RawFd,
    protect: Option<SocketProtect>,
) -> Result<(Engine, StartInfo), String> {
    let shim_config = ShimConfig::from_json(config_json)?;
    crate::init_logging(shim_config.log_level.as_deref());
    apply_worker_thread_caps(shim_config.worker_threads);
    #[allow(unused_mut)]
    let (mut fips_config, pinned_servers) = shim_config.to_fips_config_and_servers()?;
    // The app's radio exists on Android only. Anywhere else (host tests)
    // fips would open the machine's own Bluetooth adapter instead.
    #[cfg(not(target_os = "android"))]
    {
        fips_config.transports.ble = Default::default();
    }
    // Whatever a previous node left: its slot is not this node's.
    crate::ble::GLOBAL.detach();
    #[allow(unused_variables)]
    let has_ble = !fips_config.transports.ble.is_empty();

    // The control socket is how the shim sends the running node a command.
    let control = Arc::new(Control::new(
        shim_config
            .control_path
            .clone()
            .unwrap_or_else(default_control_path),
    ));
    fips_config.node.control.enabled = true;
    fips_config.node.control.socket_path = control.path().to_string_lossy().into_owned();

    // The servers of pinned public domains have no address of their own:
    // that fips found none for one is said once in this run, not at every
    // retry.
    crate::logbuf::set_addressless_peers(pinned_servers);
    // The identity goes beside the configuration: without it fips would run
    // the node with a new key (`ShimConfig::identity`).
    let mut node = fips::Node::with_identity(shim_config.identity()?, fips_config)
        .map_err(|e| format!("node init: {e}"))?;
    // The Bluetooth seam, before start(): the transport is built over this
    // slot, and runs with or without a radio in it (`ble.rs`).
    // Armed for any Bluetooth transport in the config, so one declared in
    // `fips_yaml` gets its radio too.
    #[cfg(target_os = "android")]
    if has_ble {
        let slot = node.enable_app_owned_ble_radio();
        crate::ble::GLOBAL.attach(Arc::new(crate::ble::android::Slot(slot)));
    }
    let npub = node.npub();
    let our_fips_addr = *node.identity().address();
    let address = our_fips_addr.to_ipv6().to_string();

    // The Android seam: app-owned TUN channels, before start().
    let (outbound_tx, inbound_rx) = node.enable_app_owned_tun();
    // Keep a clone for rebuilds on network change (the original is moved into
    // the DNS proxy below).
    let engine_protect = protect.clone();
    // The node's UDP sockets, one per transport instance that binds. The
    // hook is what moves the FIPS Hotspot instance's socket onto the hotspot
    // network (Kotlin's `protectFd` tells it by its bound address); for the
    // others `VpnService.protect` changes nothing while this app's UID is
    // outside its own tunnel or captured for `fd00::/8` only, which is
    // always. fips's other sockets (TCP transport, netmon probes, STUN, and
    // the hole-punch sockets a traversed link runs over) are not announced
    // and for the same reason need not be.
    let udp_sockets = node.enable_app_owned_udp_fd();
    let read_handle = node.control_read_handle();
    let node_protect = protect.clone();
    let netmon = node.netmon_trigger();

    let relay_status: Arc<Mutex<Vec<fips::nostr::RelayStatusView>>> = Arc::default();
    let relay_slot = relay_status.clone();
    let relay_refresh = Arc::new(tokio::sync::Notify::new());
    let relay_wake = relay_refresh.clone();
    // Node thread: current-thread runtime, same shape as the fips binary.
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    // The go for the rx loop: sent once `start` has the node's report.
    let (go_tx, go_rx) = tokio::sync::oneshot::channel::<()>();
    let node_thread = std::thread::Builder::new()
        .name("fips-node".into())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = ready_tx.send(Err(format!("tokio runtime: {e}")));
                    return;
                }
            };
            runtime.block_on(async move {
                if let Err(e) = node.start().await {
                    let _ = ready_tx.send(Err(format!("node start: {e}")));
                    return;
                }
                // Every UDP transport that bound has sent its fd by now.
                // Handled here, before the rx loop: a FIPS Hotspot peer is
                // found by mDNS, which runs in that loop, so the hotspot
                // socket is on its network before the node dials through
                // it. (A configured peer is dialed inside `start`, through
                // the main socket, for which the hook changes nothing.)
                //
                // Here and nowhere later, on purpose. The fd is a borrow,
                // good while the transport runs, and on this thread right
                // after `start` it is. fips sends one again only when a
                // stopped node is started again, which the engine never
                // does (it builds a new node); reading the channel from
                // another thread at some later time would hand the hook a
                // number that may by then belong to a different socket.
                while let Ok(socket) = udp_sockets.try_recv() {
                    tracing::debug!(fd = socket.fd, instance = ?socket.instance, "node UDP socket");
                    if let Some(hook) = &node_protect {
                        hook(socket.fd);
                    }
                }
                // The processor needs the started transports' MTU floor.
                let reported = ready_tx.send(Ok(node.tun_packet_processor())).is_ok();
                // Into the rx loop only on `start`'s explicit go. It may
                // have given up on this node (START_TIMEOUT): then nobody
                // took the report, or the go never comes (its sender is
                // dropped). The rx loop is where the control socket is
                // bound, and a node nobody owns must not take that path
                // from the next start and unlink it on its way out.
                if !reported || go_rx.await.is_err() {
                    tracing::warn!("node stopped before its rx loop: its start was given up");
                    if let Err(e) = node.stop().await {
                        tracing::warn!(error = %e, "stopping the abandoned node");
                    }
                    return;
                }
                // Relay-pool refresher for the UI: the pool lives inside the
                // Nostr runtime, which only this runtime may await on. Runs
                // once per status poll (Notify permit), so it costs nothing
                // while no screen is asking.
                let relay_poll = node.nostr_rendezvous_arc().map(|nostr| {
                    tokio::spawn(async move {
                        loop {
                            let rows = nostr.relay_status().await;
                            *lock(&relay_slot) = rows;
                            relay_wake.notified().await;
                        }
                    })
                });
                let result = node
                    .run_rx_loop_with_shutdown(async {
                        let _ = stop_rx.await;
                    })
                    .await;
                if let Err(e) = result {
                    tracing::error!(error = %e, "rx loop exited with error");
                }
                if let Some(task) = relay_poll {
                    task.abort();
                }
                node.finish_shutdown().await;
            });
            // A plain `drop(runtime)` waits for ALL blocking-pool tasks
            // (nostr-sdk / DNS lookups use spawn_blocking, and a stray one
            // can sit in a long syscall timeout) — which hangs this thread,
            // and with it `stop()`'s join and the app's disconnect. Bound
            // the wait; stragglers are abandoned as detached threads.
            runtime.shutdown_timeout(Duration::from_secs(2));
            tracing::info!("node thread exited");
        })
        .map_err(|e| format!("spawn node thread: {e}"))?;

    let processor = match ready_rx.recv_timeout(START_TIMEOUT) {
        Ok(Ok(processor)) => {
            let _ = go_tx.send(());
            processor
        }
        Ok(Err(e)) => {
            let _ = node_thread.join();
            return Err(e);
        }
        Err(RecvTimeoutError::Timeout) => {
            // Not joined (it may never return). When its start does
            // complete, the node thread gets no go (`go_tx` is dropped
            // here) and stops the node before its rx loop.
            return Err("node start timed out".into());
        }
        Err(RecvTimeoutError::Disconnected) => {
            let _ = node_thread.join();
            return Err("node thread died during start".into());
        }
    };

    // Own a dup of the fd so Kotlin's ParcelFileDescriptor lifetime and ours
    // are independent.
    let owned_fd = unsafe { libc::fcntl(tun_fd, libc::F_DUPFD_CLOEXEC, 0) };
    if owned_fd < 0 {
        let _ = stop_tx.send(());
        let _ = node_thread.join();
        return Err(format!("dup tun fd: {}", std::io::Error::last_os_error()));
    }

    let running = Arc::new(AtomicBool::new(true));
    let (writer_tx, writer_rx) = std::sync::mpsc::channel();
    // In slots from here on, so a later failure can take them for
    // `abort_start` and success can take them for the engine.
    let (mut stop_tx_slot, mut node_slot) = (Some(stop_tx), Some(node_thread));

    // Exit node: chosen before the pump moves a single packet, so selected
    // apps' internet traffic never starts out through the phone. A bad npub
    // fails the start rather than quietly falling back to the phone.
    let exit = Arc::new(crate::exit::ExitSwitch::new(
        *our_fips_addr.as_bytes(),
        LOCAL_RESPONDER.parse().unwrap(),
    ));
    if let Some(path) = shim_config.exit_history_path.as_deref() {
        exit.record().keep(std::path::Path::new(path));
    }
    if let Err(e) = take_exit(&shim_config).and_then(|()| exit.set(shim_config.exit_node.as_deref())) {
        abort_start(stop_tx_slot.take(), &running, None, node_slot.take(), owned_fd);
        return Err(e);
    }

    let divert = Arc::new(crate::meshhttp::Divert::default());
    let mesh = Arc::new(crate::meshhttp::MeshLink {
        our_addr: our_fips_addr.to_ipv6(),
        processor: processor.clone(),
        outbound_tx: outbound_tx.clone(),
        divert: divert.clone(),
        responder: LOCAL_RESPONDER.parse().unwrap(),
        running: running.clone(),
    });

    // Selling, where the build has it, answers on this node's address by
    // way of its link, serves the peers on its second Wi-Fi, and resolves for
    // them where the phone does. Not on a private session's node.
    #[cfg(feature = "sell")]
    crate::sell::attach(
        Some(mesh.clone()).filter(|_| !shim_config.private_session),
        shim_config.hotspot.as_ref(),
        shim_config.upstream_addrs(),
    );

    // Public domain names over fips: needs the mesh link for step 3. A
    // failure to set it up (unreadable pin file) costs the feature, never
    // the connection.
    let names = match shim_config.names_pins_path.as_deref() {
        Some(path) => match crate::names::Names::start(&shim_config, mesh.clone(), path) {
            Ok(n) => {
                tracing::info!(pins = path, "public domain names over fips on");
                // A rebind rebuilt the resolver; Kotlin last spoke when the
                // answer changed, which may be long ago.
                n.set_internet_validated(INTERNET_VALIDATED.load(Ordering::SeqCst));
                // Pins only while an exit is selected (`select_exit`).
                n.set_exit_selected(exit.selected().is_some());
                Some(n)
            }
            Err(e) => {
                tracing::warn!(error = %e, "public domain names over fips off");
                None
            }
        },
        None => None,
    };

    let dns = Arc::new(DnsProxy {
        local_responder: LOCAL_RESPONDER.parse().unwrap(),
        upstreams: shim_config.upstream_addrs(),
        writer_tx: writer_tx.clone(),
        protect: engine_protect.clone(),
        hosts: crate::dns::hosts_reloader(shim_config.hosts_path.as_deref()),
        names: names.clone().map(|n| n as Arc<dyn crate::names::Lookup>),
        exit: Some(crate::dns::ExitDns {
            switch: exit.clone(),
            link: Some(mesh.clone()),
        }),
        in_flight: Default::default(),
    });

    // Clearnet forwarder (split-tunnel): non-mesh packets from the pump go
    // through a userspace stack and out on protected sockets.
    let (mut forwarder, forward_tx) = if shim_config.forward_clearnet {
        let (forward_tx, forward_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(1024);
        let forwarder = Forwarder::spawn(
            forward_rx,
            writer_tx.clone(),
            engine_protect.clone(),
            running.clone(),
            FORWARD_MTU,
            Some(crate::forward::DnsOverTcp {
                addr: (std::net::Ipv6Addr::from(DNS_SENTINEL), 53).into(),
                proxy: dns.clone(),
            }),
        )
        .map_err(|e| {
            abort_start(stop_tx_slot.take(), &running, None, node_slot.take(), owned_fd);
            format!("spawn forwarder: {e}")
        })?;
        (Some(forwarder), Some(forward_tx))
    } else {
        (None, None)
    };

    let filter = if shim_config.inbound_filter {
        tracing::info!(
            allowed_ports = ?shim_config.inbound_ports,
            "inbound firewall on (default-deny; replies + ICMPv6 pass)"
        );
        Some(std::sync::Arc::new(crate::filter::InboundFilter::new(
            shim_config.inbound_ports.clone(),
        )))
    } else {
        tracing::warn!("inbound firewall disabled — all mesh traffic reaches local ports");
        None
    };

    let pump = Pump::spawn(PumpConfig {
        tun_fd: owned_fd,
        running: running.clone(),
        processor,
        outbound_tx,
        inbound_rx,
        divert,
        filter,
        dns_addr: DNS_SENTINEL,
        dns,
        forward_tx,
        exit: exit.clone(),
        writer_tx,
        writer_rx,
    })
    .map_err(|e| {
        abort_start(stop_tx_slot.take(), &running, forwarder.take(), node_slot.take(), owned_fd);
        format!("spawn pump: {e}")
    })?;
    let (stop_tx, node_thread) = (stop_tx_slot.take(), node_slot.take());

    let used = exits_used(&shim_config).and_then(|used| {
        let exit = exit.clone();
        crate::exitsused::spawn(used, shim_config.private_session, move || exit.selected(), running.clone())
            .map_err(|e| tracing::warn!(error = %e, "which exits are used is not written down"))
            .ok()
    });

    // The history of the sessions through exits, where one is kept: a
    // recorder that fails to start costs the history, not the connection.
    let recorder = shim_config.exit_history_path.as_ref().and_then(|_| {
        let ask = Arc::new(crate::history::MeshAsk { mesh: mesh.clone(), switch: exit.clone() });
        // Online while the node has a peer; where its status does not say,
        // taken as online.
        let status = read_handle.clone();
        let online = Box::new(move || {
            status
                .query("show_status", None)
                .and_then(|v| v.get("data")?.get("peer_count")?.as_u64())
                .is_none_or(|peers| peers > 0)
        });
        crate::history::spawn(exit.clone(), ask, online, running.clone())
            .map_err(|e| tracing::warn!(error = %e, "the exit history recorder did not start"))
            .ok()
    });

    tracing::info!(npub = %npub, address = %address, "fips engine started");
    let engine = Engine {
        start: STARTS.fetch_add(1, Ordering::SeqCst),
        running,
        stop_tx,
        node_thread,
        pump: Some(pump),
        forwarder,
        read_handle,
        control,
        npub: npub.clone(),
        address: address.clone(),
        tun_fd: owned_fd,
        config_json: config_json.to_string(),
        protect: engine_protect,
        netmon,
        relay_status,
        relay_refresh,
        mesh,
        names,
        exit,
        recorder,
        used,
    };
    Ok((engine, StartInfo { npub, address }))
}

/// Stop the engine: drain the node, stop the pump, close our fd. Idempotent.
pub fn stop() {
    let _lifecycle = lock(&LIFECYCLE);
    stop_locked();
    crate::session::set(None);
}

/// [`stop`] body; caller must hold [`LIFECYCLE`].
fn stop_locked() {
    let engine = lock(&ENGINE).take();
    let Some(mut engine) = engine else {
        return;
    };
    tracing::info!("fips engine stopping");
    crate::ble::GLOBAL.detach();
    #[cfg(feature = "sell")]
    crate::sell::attach(None, None, Vec::new());
    if let Some(stop_tx) = engine.stop_tx.take() {
        let _ = stop_tx.send(());
    }
    engine.running.store(false, Ordering::Relaxed);
    if let Some(pump) = engine.pump.take() {
        pump.join(); // reader exits and drops forward_tx
    }
    if let Some(forwarder) = engine.forwarder.take() {
        // join() signals the forwarder's shutdown Notify: accept() can pend
        // indefinitely while ipstack drains old flows, so the closed device
        // alone must not be relied on to end the loop.
        forwarder.join();
    }
    if let Some(handle) = engine.node_thread.take() {
        let _ = handle.join();
    }
    // The session with the exit ends with the engine, into the history;
    // the recorder, woken, stops.
    engine.exit.finish(crate::history::unix_now());
    if let Some(recorder) = engine.recorder.take() {
        let _ = recorder.join();
    }
    if let Some(used) = engine.used.take() {
        used.thread().unpark();
        let _ = used.join();
    }
    unsafe { libc::close(engine.tun_fd) };
    tracing::info!("fips engine stopped");
}

/// Undo a start that failed after the node came up: what `stop_locked` does,
/// for the parts that exist so far. The error paths used to close the fd and
/// return, which left the node draining on its own after `LIFECYCLE` was
/// released — a retry could then meet it still holding `[::1]:5354` and
/// start with no `.fips` responder, the very race `LIFECYCLE` is there to
/// prevent — and left `running` set for whatever had already started.
fn abort_start(
    stop_tx: Option<tokio::sync::oneshot::Sender<()>>,
    running: &AtomicBool,
    forwarder: Option<Forwarder>,
    node_thread: Option<std::thread::JoinHandle<()>>,
    owned_fd: RawFd,
) {
    if let Some(stop_tx) = stop_tx {
        let _ = stop_tx.send(());
    }
    running.store(false, Ordering::Relaxed);
    if let Some(forwarder) = forwarder {
        forwarder.join();
    }
    if let Some(handle) = node_thread {
        let _ = handle.join();
    }
    unsafe { libc::close(owned_fd) };
}

/// Numbers each engine start, so a test can tell a kept node from a new one.
static STARTS: AtomicU64 = AtomicU64::new(0);

/// Follow a rebind from Kotlin: a new tunnel (its `::/0` route or allowed
/// apps changed, both fixed at `establish()`) or a changed config (the FIPS
/// Hotspot transport overlay).
///
/// With the config unchanged only the tunnel is new, and the node never sees
/// it: the pump's reader and writer move onto `tun_fd` ([`Pump::swap_fd`])
/// and the node, its links and sessions carry on. A changed config, or a swap
/// that fails, restarts the node on `tun_fd` — fips has no runtime way to add
/// or drop a transport. Either way we dup the fd; the Kotlin
/// `ParcelFileDescriptor` keeps owning it. No-op when not running.
///
/// `config_json`: when `Some`, replaces the stored config for the rebuilt
/// node — Kotlin regenerates it on every rebind so per-network state (the
/// FIPS Hotspot transport overlay) rides the same coalesced path; `None`
/// keeps the config from the previous start.
///
/// A call that arrives while another is at work waits for it and is then
/// applied. It used to return `Ok` at once on the assumption that the one
/// in flight would see the latest state — but each call carries its own fd
/// and config, so the later tunnel was simply dropped and the engine left
/// on the earlier one, which Kotlin then closes. Kotlin serialises its
/// rebinds on one worker, so this never ran; `LIFECYCLE` now makes the
/// order hold here too instead of depending on that.
pub fn network_changed(tun_fd: RawFd, config_json: Option<&str>) -> Result<(), String> {
    let result = {
        let _lifecycle = lock(&LIFECYCLE);
        // Snapshot what we need to rebuild; bail if not running (e.g. a
        // disconnect won the lock first).
        let rebuild = {
            let slot = lock(&ENGINE);
            slot.as_ref()
                .map(|e| (e.config_json.clone(), e.protect.clone()))
        };
        match rebuild {
            None => Ok(()),
            Some((stored_config, protect)) => {
                let config_json = match config_json {
                    Some(new) if another_session(new, &stored_config) => {
                        tracing::error!("a private session keeps its key and its exit; the new config is not applied");
                        &stored_config
                    }
                    Some(new) => new,
                    None => &stored_config,
                };
                // Same config: what changed is the tunnel (its IPv6 route or
                // its allowed apps, both fixed at `establish()`), which the
                // node never sees — it exchanges packets with the pump. Move
                // the pump onto the new fd and keep the node, its links and
                // sessions. A changed config (a FIPS Hotspot joined or left)
                // still rebuilds the node, and so does a swap that fails.
                // A config that differs only in `exit_node` is the same node:
                // switch the exit in place, then swap the tunnel (Kotlin
                // rebuilds it, since its IPv6 routes follow the exit). An
                // exit that cannot be selected takes the restart path, whose
                // start refuses it — never the old route.
                let mut same_node = config_json == stored_config;
                if !same_node && same_but_exit(config_json, &stored_config) {
                    let parts = lock(&ENGINE)
                        .as_ref()
                        .map(|e| (e.exit.clone(), e.names.clone()));
                    let switched = match (parts, ShimConfig::from_json(config_json)) {
                        (Some((exit, names)), Ok(c)) => {
                            // The one that is left was used up to now.
                            if let (Some(used), Some(left)) = (exits_used(&c), exit.selected()) {
                                let _ = used.note(&left, c.private_session, crate::history::unix_now());
                            }
                            take_exit(&c).and_then(|()| {
                                select_exit(&exit, names.as_deref(), c.exit_node.as_deref())
                            })
                        }
                        (None, _) => Err("engine gone".into()),
                        (_, Err(e)) => Err(e),
                    };
                    match switched {
                        Ok(()) => {
                            if let Some(engine) = lock(&ENGINE).as_mut() {
                                engine.config_json = config_json.to_string();
                            }
                            same_node = true;
                        }
                        Err(e) => tracing::error!(error = %e, "exit node change failed"),
                    }
                }
                let swapped = if same_node {
                    swap_tun_locked(tun_fd)
                        .map_err(|e| {
                            tracing::warn!(error = %e, "tunnel swap failed; restarting node on the tun fd");
                        })
                        .is_ok()
                } else {
                    tracing::info!("config changed; restarting node on the tun fd");
                    false
                };
                if swapped {
                    Ok(())
                } else {
                    stop_locked();
                    start_locked(config_json, tun_fd, protect).map(|_| ())
                }
            }
        }
    };
    if let Err(e) = &result {
        tracing::error!(error = %e, "node rebuild after network change failed");
    }
    result
}

/// Where it is kept which exits were used, if it is.
fn exits_used(config: &ShimConfig) -> Option<crate::exitsused::Used> {
    let history = config.exit_history_path.as_deref().map(std::path::Path::new);
    config.exits_used_path.as_deref().map(|path| crate::exitsused::Used::at(std::path::Path::new(path), history))
}

/// The exit of `config`, if it has one, is about to be used: refused where
/// a key of the other kind was there of late ([`crate::exitsused`]).
fn take_exit(config: &ShimConfig) -> Result<(), String> {
    let exit = config.exit_node.as_deref().filter(|exit| !exit.trim().is_empty());
    let (Some(used), Some(exit)) = (exits_used(config), exit) else { return Ok(()) };
    let (npub, _) = crate::config::resolve_npub(exit).map_err(|e| format!("exit node: {e}"))?;
    used.take(&npub, config.private_session, crate::history::unix_now())
}

/// Switch the running engine's exit, keeping the names resolver in step:
/// while an exit is selected the DNS proxy hands it pinned names only, and
/// it answers those from the pins (offline) — online it would ask the
/// phone's upstreams for the domain's TXT record, around the exit. Offline
/// goes on before the exit, online comes back after it, so no pinned query
/// is ever looked up online with an exit selected.
fn select_exit(
    exit: &crate::exit::ExitSwitch,
    names: Option<&crate::names::Names>,
    npub: Option<&str>,
) -> Result<(), String> {
    let selecting = npub.is_some_and(|n| !n.trim().is_empty());
    if selecting && let Some(n) = names {
        n.set_exit_selected(true);
    }
    let result = exit.set(npub);
    if let Some(n) = names {
        n.set_exit_selected(exit.selected().is_some());
    }
    result
}

/// Whether going from one config to the other would begin or end a private
/// session, or change its key or its exit, in a tunnel that stays up: the
/// apps' connections would show whoever carries them that the two are one.
/// A session begins and ends with the tunnel.
fn another_session(a: &str, b: &str) -> bool {
    let of = |json: &str| {
        let v = serde_json::from_str::<serde_json::Value>(json).unwrap_or_default();
        let private = v["private_session"] == true;
        (private, v["nsec"].clone(), v["exit_node"].as_str().unwrap_or_default().to_string())
    };
    let (a, b) = (of(a), of(b));
    (a.0 || b.0) && a != b
}

/// True when two config JSONs differ at most in `exit_node`, and in
/// `exit_mesh_relays`, which only a search reads (from the stored config,
/// which this path updates).
fn same_but_exit(a: &str, b: &str) -> bool {
    let strip = |s: &str| {
        serde_json::from_str::<serde_json::Value>(s).ok().map(|mut v| {
            if let Some(o) = v.as_object_mut() {
                o.remove("exit_node");
                o.remove("exit_mesh_relays");
            }
            v
        })
    };
    matches!((strip(a), strip(b)), (Some(x), Some(y)) if x == y)
}

/// Move the running engine's pump onto `tun_fd` (dup'd here) and close the
/// old dup. The node keeps running; its medium-change detector and the names
/// resolver are told the network moved, since a new tunnel usually comes
/// with a new underlying network. Holds `LIFECYCLE` (caller) and `ENGINE`.
fn swap_tun_locked(tun_fd: RawFd) -> Result<(), String> {
    let owned_fd = unsafe { libc::fcntl(tun_fd, libc::F_DUPFD_CLOEXEC, 0) };
    if owned_fd < 0 {
        return Err(format!("dup tun fd: {}", std::io::Error::last_os_error()));
    }
    // The swap waits for the old reader and writer (up to SWAP_TIMEOUT), so
    // it runs with the pump taken out of the slot: the UI thread's
    // isRunning/status and the network callback's hint read ENGINE, and
    // must not wait for it. LIFECYCLE (held by the caller) keeps start and
    // stop out meanwhile; nothing else touches the pump.
    let mut pump = {
        let mut slot = lock(&ENGINE);
        let Some(pump) = slot.as_mut().and_then(|e| e.pump.take()) else {
            unsafe { libc::close(owned_fd) };
            return Err("not running".into());
        };
        pump
    };
    let swapped = pump.swap_fd(owned_fd);
    let mut slot = lock(&ENGINE);
    let engine = slot.as_mut().expect("held by LIFECYCLE");
    // Back in the slot either way: after a failed swap the restart joins it.
    engine.pump = Some(pump);
    if let Err(e) = swapped {
        unsafe { libc::close(owned_fd) };
        return Err(e);
    }
    let old_fd = std::mem::replace(&mut engine.tun_fd, owned_fd);
    unsafe { libc::close(old_fd) };
    engine.netmon.poke();
    if let Some(names) = &engine.names {
        names.network_changed();
    }
    tracing::info!("tunnel replaced; node kept running");
    Ok(())
}

/// Wake the node's medium-change detector now: Kotlin calls this from the
/// `ConnectivityManager` callback when the underlying network changed but
/// nothing needs a rebind (same `::/0` decision, no hotspot transition).
///
/// The detector's own kernel event source is refused to an app on Android
/// (the netlink group bind fails under the app SELinux policy, observed on a
/// Pixel 9 Pro: "Kernel medium-change events unavailable; falling back to
/// polling"), which leaves it on a 5 s poll. `ConnectivityManager` knows the
/// exact moment the default network moved, so this turns a poll-period
/// latency into a debounce-period one. Cheap and non-blocking (a `Notify`
/// permit); safe on the main thread. No-op when not running.
pub fn network_hint() {
    let slot = lock(&ENGINE);
    if let Some(engine) = slot.as_ref() {
        engine.netmon.poke();
        if let Some(names) = &engine.names {
            names.network_changed();
        }
    }
}

/// Whether a validated (captive-portal-free) Internet network exists, as
/// Kotlin last said. Remembered here because a rebind rebuilds the names
/// resolver, which starts out assuming the Internet is there; Kotlin only
/// speaks up when the answer changes.
static INTERNET_VALIDATED: AtomicBool = AtomicBool::new(true);

/// Kotlin calls this at start and whenever the answer changes. Applied to
/// the running resolver now and to every resolver built later.
pub fn names_online(validated: bool) {
    INTERNET_VALIDATED.store(validated, Ordering::SeqCst);
    let slot = lock(&ENGINE);
    if let Some(engine) = slot.as_ref()
        && let Some(names) = &engine.names
    {
        names.set_internet_validated(validated);
    }
}

/// Compact status JSON for the UI. Always answers, running or not, from
/// memory: Kotlin calls this on its main thread. `relays` lists the Nostr
/// relay pool with per-relay connection state (empty when Nostr is off or
/// the node has not published a snapshot yet); each call also asks the node
/// runtime for a fresh snapshot, served by the next call.
pub fn status_json() -> String {
    let slot = lock(&ENGINE);
    let value = match slot.as_ref() {
        None => serde_json::json!({ "running": false }),
        Some(engine) => serde_json::json!({
            "running": true,
            "npub": engine.npub,
            "address": engine.address,
            "status": engine.read_handle.query("show_status", None)
                .and_then(|mut v| v.get_mut("data").map(serde_json::Value::take)),
            "relays": lock(&engine.relay_status).clone(),
            "exit": engine.exit.selected_counted().map(|(npub, counted)| {
                serde_json::json!({
                    "npub": npub,
                    "inner_ipv4": engine.exit.inner().to_string(),
                    "sent": counted.sent,
                    "received": counted.received,
                    "since": counted.since,
                })
            }),
        }),
    };
    if let Some(engine) = slot.as_ref() {
        engine.relay_refresh.notify_one();
    }
    value.to_string()
}

/// Generic read-only query passthrough (any snapshot-served `show_*`), from
/// memory like [`status_json`].
/// The running node's npub and fips address, where one runs.
pub fn identity() -> Option<(String, String)> {
    lock(&ENGINE).as_ref().map(|engine| (engine.npub.clone(), engine.address.clone()))
}

/// The running node's keys, for what selling signs as the node (its
/// advert), where one runs: read from its config each time, not kept. None
/// in a private session: nothing is said in public under its key.
#[cfg(feature = "sell")]
pub fn keys() -> Option<nostr_sdk::Keys> {
    let config = lock(&ENGINE).as_ref().map(|engine| engine.config_json.clone())?;
    let config = ShimConfig::from_json(&config).ok().filter(|config| !config.private_session)?;
    nostr_sdk::Keys::parse(config.nsec.trim()).ok()
}

pub fn query_json(command: &str, params_json: &str) -> String {
    let slot = lock(&ENGINE);
    let Some(engine) = slot.as_ref() else {
        return r#"{"status":"error","message":"not running"}"#.to_string();
    };
    let params = if params_json.trim().is_empty() {
        None
    } else {
        match serde_json::from_str(params_json) {
            Ok(v) => Some(v),
            Err(e) => {
                return serde_json::json!({
                    "status": "error",
                    "message": format!("bad params: {e}"),
                })
                .to_string();
            }
        }
    };
    match engine.read_handle.query(command, params) {
        Some(response) => response.to_string(),
        None => serde_json::json!({
            "status": "error",
            "message": format!("unknown or non-snapshot command: {command}"),
        })
        .to_string(),
    }
}

/// Manual dial (Diagnostics "Connect" on an mDNS-seen peer): round-trip a
/// `connect` command through the node's rx_loop, over its control socket.
/// Blocking, up to [`crate::control::COMMAND_TIMEOUT`] — call off the UI
/// thread. The `ENGINE` lock is dropped before the round-trip so status
/// polls never queue behind a slow handshake initiation.
pub fn connect_peer_json(npub: &str, address: &str) -> String {
    let handle = lock(&ENGINE).as_ref().map(|e| e.control.clone());
    let Some(handle) = handle else {
        return r#"{"status":"error","message":"not running"}"#.to_string();
    };
    let params = serde_json::json!({
        "npub": npub,
        "address": address,
        "transport": "udp",
    });
    match handle.request("connect", Some(params), crate::control::COMMAND_TIMEOUT) {
        Ok(response) => response.to_string(),
        Err(e) => serde_json::json!({ "status": "error", "message": e }).to_string(),
    }
}

/// Can the selected exit be used right now? Two echoes to its fips address
/// through the node ([`crate::meshudp::ping_sized`]): a small one, and one
/// that is a full-size mesh packet. Blocking, up to twice `timeout` — call
/// off the UI thread; the `ENGINE` lock is not held while it runs. Answers
/// `{"exit": <npub> | null, "reachable": <bool>, "full_size": <bool>}` or
/// `{"error": "..."}`.
///
/// `reachable` with `full_size` false is the state nothing else in the app
/// shows: the exit answers, its DNS answers, the route card says "through
/// exit node", and no page loads, because the route between the two loses
/// packets near 1280 bytes (a hop that carries less, and a node on the way
/// too old to split for it). Seen on a Pixel 9 Pro against a node on an
/// older fips: echoes up to 1198 bytes arrived, none from 1228.
pub fn exit_probe_json(timeout: Duration) -> String {
    let error = |message: String| serde_json::json!({ "error": message }).to_string();
    let Some((link, exit)) = lock(&ENGINE)
        .as_ref()
        .map(|e| (e.mesh.clone(), e.exit.clone()))
    else {
        return error("not connected".into());
    };
    let (Some(npub), Some(addr)) = (exit.selected(), exit.selected_addr()) else {
        return serde_json::json!({ "exit": null, "reachable": false, "full_size": false })
            .to_string();
    };
    let ping = |payload| crate::meshudp::ping_sized(&link, addr, payload, timeout);
    // The small one first: without it a failed large one says nothing.
    let reachable = match ping(24) {
        Ok(answered) => answered,
        Err(e) if e.restarted => return error("the engine restarted".into()),
        Err(_) => false,
    };
    let full_size = reachable && ping(crate::meshudp::FULL_PAYLOAD).unwrap_or(false);
    serde_json::json!({ "exit": npub, "reachable": reachable, "full_size": full_size }).to_string()
}

/// The relays on the mesh Settings names: those for finding exits (by
/// default the one exits publish to), then those for public names.
fn mesh_relays(config: &ShimConfig) -> Vec<String> {
    let mut mesh: Vec<String> = config.exit_mesh_relays.clone();
    for url in &config.names_mesh_relays {
        if !mesh.contains(url) {
            mesh.push(url.clone());
        }
    }
    mesh
}

/// What is not asked of anybody under a private session's key.
pub const NOT_IN_A_SESSION: &str = "not in a private session: end it first";

/// `exitsBarred`: the exits a private session (or, without `session`, the
/// lasting identity) is not to use now, each with until when (unix
/// seconds), as `path` has it, or before there is one the `history` of the
/// lasting identity's sessions: `{"npub1…": 1800000000}`.
pub fn exits_barred_json(path: &str, history: &str, session: bool) -> String {
    let history = Some(history).filter(|path| !path.is_empty()).map(std::path::Path::new);
    let used = crate::exitsused::Used::at(std::path::Path::new(path), history);
    match used.barred(session, crate::history::unix_now()) {
        Ok(barred) => serde_json::json!(barred).to_string(),
        Err(e) => serde_json::json!({ "error": e }).to_string(),
    }
}

/// `updateCheck`: [`crate::update::check_json`], asking besides the public
/// relays, while the node runs, the relays on the mesh Settings names
/// ([`mesh_relays`]), each through a loopback listener of its own for the
/// length of the check. They hold the same signed events (RELEASING.md,
/// step 7) and are what is left without the internet. Each learns that
/// this node checks for updates of the app.
pub fn update_check_json(abi: &str, cert: &str, timeout: Duration) -> String {
    // A private session's node asks nobody but its exit for anything.
    let running = lock(&ENGINE)
        .as_ref()
        .filter(|_| crate::session::tag().is_none())
        .map(|e| (e.mesh.clone(), e.config_json.clone()));
    let proxies: Vec<crate::meshtcp::MeshRelayProxy> = match running {
        Some((link, config_json)) => match ShimConfig::from_json(&config_json) {
            Ok(config) => mesh_relays(&config)
                .iter()
                .filter_map(|url| {
                    match crate::meshtcp::MeshRelayProxy::start(link.clone(), url) {
                        Ok(proxy) => Some(proxy),
                        Err(e) => {
                            tracing::warn!(error = %e, "mesh relay not asked for updates");
                            None
                        }
                    }
                })
                .collect(),
            Err(e) => {
                tracing::warn!(error = %e, "no mesh relays asked for updates");
                Vec::new()
            }
        },
        None => Vec::new(),
    };
    let urls: Vec<String> = proxies.iter().map(|p| p.local_url.clone()).collect();
    crate::update::check_json(abi, cert, timeout, &urls)
}

/// `updateFromMirror`: [`crate::update::from_mirror`] over the running
/// node: `{"ok": true}` once `dest` holds the file, or `{"error": "...",
/// "unreachable": <bool>, "restarted": <bool>}`.
pub fn update_mirror_json(mirror: &str, sha256: &str, size: u64, dest: &str, stall: Duration) -> String {
    if crate::session::tag().is_some() {
        // A mirror is often the user's own box.
        return serde_json::json!({ "error": NOT_IN_A_SESSION, "unreachable": true, "restarted": false }).to_string();
    }
    let Some(link) = lock(&ENGINE).as_ref().map(|e| e.mesh.clone()) else {
        return serde_json::json!({ "error": "not connected", "unreachable": true, "restarted": false })
            .to_string();
    };
    match crate::update::from_mirror(&link, mirror, sha256, size, std::path::Path::new(dest), stall) {
        Ok(()) => serde_json::json!({ "ok": true }).to_string(),
        Err(e) => serde_json::json!({
            "error": e.message,
            "unreachable": e.unreachable,
            "restarted": e.restarted,
        })
        .to_string(),
    }
}

/// The most interfaces a search listens on: a phone holds a main Wi-Fi, a
/// second one, Ethernet; more is not one.
const MOST_LAN_INTERFACES: usize = 8;

/// The interfaces the app names for a search (a JSON array of their names),
/// as names a Linux interface can have (1 to 15 bytes, no `/`, no space),
/// each once, and at most [`MOST_LAN_INTERFACES`]: none where it is not
/// such an array.
fn lan_interfaces(json: &str) -> Vec<String> {
    let named: Vec<String> = serde_json::from_str(json).unwrap_or_default();
    let mut interfaces: Vec<String> = Vec::new();
    for name in named {
        let fits = (1..=15).contains(&name.len()) && !name.chars().any(|c| c == '/' || c.is_whitespace() || c.is_control());
        if fits && !interfaces.contains(&name) && interfaces.len() < MOST_LAN_INTERFACES {
            interfaces.push(name);
        }
    }
    interfaces
}

/// Look for exit adverts on the relays, and on the local network (see
/// [`crate::exitfind`]). Blocking, up to about `timeout` — call off the UI
/// thread, holding a Wi-Fi multicast lock for the search; the `ENGINE` lock
/// is not held while searching. `country` (`""` for any) lists only exits
/// that say they are there; `lan_interfaces_json` the interfaces of every
/// Wi-Fi (or Ethernet) the phone is on, a JSON array, listened to for exits
/// announced there (`[]`: none, as on mobile data alone; see
/// [`lan_interfaces`]). Answers `{"exits": [{npub, name, about, access,
/// country, terms, created_at, expires, announced_here, operator}],
/// "mesh_relays": n, "public_relays": n, "announced_here": n, "country": <the
/// one asked for, or null>, "relays_reached": n}` or
/// `{"error": "..."}`; `access` is `open`,
/// `allow-list` or `paid`, `country` an ISO 3166-1 code or null,
/// `terms` (a paid exit's, else null) `{price_msat_per_gb, methods, port,
/// packages: [{id, bytes, sat, days | seconds}]}`, and `operator` (else null) the
/// organization that runs the exit where its advert names it and its newest
/// list names the exit too, `{npub, name, about, list_at, current}`:
/// `current` false where that list is the one kept here, newer than any a
/// relay gave ([`crate::runby`]). `relays_reached` is how many relays
/// answered at all.
/// `keep_dir` is where the operators' lists are kept (the app's own files),
/// empty for nowhere; `own_exits_json` the npubs of the user's exit list, a
/// JSON array: the lists of the operators their adverts name stay kept.
pub fn find_exits_json(
    timeout: Duration,
    country: &str,
    lan_interfaces_json: &str,
    keep_dir: &str,
    shop_dir: &str,
    own_exits_json: &str,
) -> String {
    let error = |message: String| serde_json::json!({ "error": message }).to_string();
    if crate::session::tag().is_some() {
        return error(NOT_IN_A_SESSION.into());
    }
    let Some((link, config_json, own_npub)) = lock(&ENGINE)
        .as_ref()
        .map(|e| (e.mesh.clone(), e.config_json.clone(), e.npub.clone()))
    else {
        return error("not connected".into());
    };
    let config = match ShimConfig::from_json(&config_json) {
        Ok(c) => c,
        Err(e) => return error(e),
    };
    // On the mesh: the relays set for finding exits (by default the one
    // exits publish to), then those for public names. On the internet:
    // where exits publish by default, or, where the user named relays of
    // their own, those alone — a relay asked learns that this address
    // looks for an exit, and such a user chose whom to tell.
    let mesh = mesh_relays(&config);
    let public = exit_public_relays(&config);
    let online = INTERNET_VALIDATED.load(Ordering::SeqCst);
    let own_exits: Option<Vec<String>> = serde_json::from_str(own_exits_json).ok();
    let keep_dir = Some(keep_dir.trim()).filter(|dir| !dir.is_empty()).map(std::path::Path::new);
    let shop_dir = Some(shop_dir.trim()).filter(|dir| !dir.is_empty()).map(std::path::Path::new);
    match crate::exitfind::find(
        &link,
        &mesh,
        &public,
        online,
        &own_npub,
        Some(country.trim()).filter(|code| !code.is_empty()),
        &lan_interfaces(lan_interfaces_json),
        keep_dir,
        own_exits.as_deref(),
        config.exit_history_path.as_deref().map(std::path::Path::new),
        shop_dir,
        timeout,
    ) {
        Ok(found) => serde_json::to_string(&found).unwrap_or_else(|e| error(e.to_string())),
        Err(e) => error(e),
    }
}

/// The public relays asked for exits: where exits publish by default, or,
/// where the user named relays of their own, those alone.
fn exit_public_relays(config: &ShimConfig) -> Vec<String> {
    if config.nostr_relays.is_empty() {
        crate::exitfind::ADVERT_RELAYS.iter().map(|url| url.to_string()).collect()
    } else {
        config.nostr_relays.clone()
    }
}

/// `othersOf`: what others can see of the exits a search listed
/// ([`crate::others`]), asked of the relays that answered it, each of the
/// exits it carried (`found_json` is [`find_exits_json`]'s answer, as the
/// app keeps it): those on the mesh that Settings still names, each through
/// a loopback listener of its own, and the public ones only while Android
/// reports a validated Internet, as the block explorers. The blocks checked are kept in `keep_dir`; `npub`,
/// the user's own as set in Settings (empty: none), is whose follow list is
/// asked of the public relays where a report shown is named. Blocking, up
/// to about `timeout`, and a few seconds more for the follow list; call off
/// the UI thread. Answers [`crate::others::json_of`], or `{"error"}`.
pub fn others_json(found_json: &str, timeout: Duration, keep_dir: &str, npub: &str) -> String {
    use crate::others::{Asking, HeaderOf, Listed};
    use nostr_sdk::{FromBech32, PublicKey};
    let error = |message: String| serde_json::json!({ "error": message }).to_string();
    if crate::session::tag().is_some() {
        return error(NOT_IN_A_SESSION.into());
    }
    let Ok(found) = serde_json::from_str::<serde_json::Value>(found_json) else {
        return error("not a search's answer".into());
    };
    let Some((link, config_json)) = lock(&ENGINE).as_ref().map(|e| (e.mesh.clone(), e.config_json.clone())) else {
        return error("not connected".into());
    };
    let config = match ShimConfig::from_json(&config_json) {
        Ok(c) => c,
        Err(e) => return error(e),
    };
    let online = INTERNET_VALIDATED.load(Ordering::SeqCst);
    let strings = |value: &serde_json::Value| -> Vec<String> {
        value.as_array().into_iter().flatten().filter_map(|url| url.as_str()).map(str::to_string).collect()
    };
    let answered = strings(&found["relays_answered"]);
    // The listeners live for this question only.
    let proxies: Vec<(String, crate::meshtcp::MeshRelayProxy)> = mesh_relays(&config)
        .into_iter()
        .filter(|url| answered.contains(url))
        .filter_map(|url| match crate::meshtcp::MeshRelayProxy::start(link.clone(), &url) {
            Ok(proxy) => Some((url, proxy)),
            Err(e) => {
                tracing::warn!(error = %e, "mesh relay not asked what others see of the exits");
                None
            }
        })
        .collect();
    let mut asking: Vec<Asking> = proxies
        .iter()
        .map(|(url, proxy)| Asking { dial: proxy.local_url.clone(), named: url.clone(), public: false, answered: true })
        .collect();
    if online {
        for url in exit_public_relays(&config) {
            let answered = answered.contains(&url);
            asking.push(Asking { dial: url.clone(), named: url, public: true, answered });
        }
    }
    let listed: Vec<Listed> = found["exits"]
        .as_array()
        .into_iter()
        .flatten()
        .take(crate::exitfind::MAX_ADVERTS)
        .filter_map(|exit| {
            let key = PublicKey::from_bech32(exit["npub"].as_str()?).ok()?.to_bytes();
            Some(Listed { key, paid: exit["access"] == "paid", carried_by: strings(&exit["carried_by"]) })
        })
        .collect();
    let user = Some(npub.trim()).filter(|npub| !npub.is_empty()).and_then(|npub| PublicKey::from_bech32(npub).ok());
    let until = std::time::Instant::now() + timeout;
    let header: Option<HeaderOf> = match online.then(fips_exit_pay::explorer::tls_config) {
        Some(Ok(tls)) => Some(Arc::new(move |height| fips_exit_pay::explorer::header(height, &tls, until))),
        Some(Err(e)) => {
            tracing::warn!(error = %e, "the block explorers not asked");
            None
        }
        None => None,
    };
    let keep_dir = Some(keep_dir.trim()).filter(|dir| !dir.is_empty());
    let kept = fips_exit_pay::kept::Kept::at(keep_dir, &|_| None);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(runtime) => runtime,
        Err(e) => return error(format!("runtime: {e}")),
    };
    let user = user.map(PublicKey::to_bytes);
    let others = runtime.block_on(crate::others::others(&asking, &listed, header, &kept, user, now, timeout));
    for (url, why) in &others.failed {
        tracing::info!(relay = %url, why = %why, "of what others see of the exits");
    }
    tracing::info!(
        relays = asking.iter().filter(|asked| asked.answered).count(),
        exits = listed.len(),
        reports = others.seen.iter().filter(|seen| seen.reports.as_ref().is_some_and(|r| r.count > 0)).count(),
        aged = others.seen.iter().filter(|seen| seen.age.is_some()).count(),
        "asked what others see of the exits"
    );
    crate::others::json_of(&listed, &others).to_string()
}

/// How long a purchase waits for the relays to give the certificates of
/// the exit's token keys ([`crate::tokens`]).
const CERTIFICATES_WAIT: Duration = Duration::from_secs(8);

/// Something asked of a paid exit's payment service (see [`crate::shop`]):
/// `action` with `params_json`, at the exit `npub` whose service listens
/// on `port`, keeping what is kept in `dir`. Blocking, each request up to
/// `timeout`; call off the UI thread. Answers the action's JSON, or
/// `{"error": "...", "waiting": <bool>}` (`waiting`: the same again later
/// may end otherwise).
///
/// Actions: `terms`; `buy` `{package, method: cashu|bolt11|onchain, token?,
/// add?, sat, bytes, days}` (as shown) or `{..., again: true}` (a token sent
/// again); `order` `{order, waited?}`; `new_key` `{order}`; `package`;
/// `members` `{add?: [..], remove?: [..]}`; `join`; `leave`; `key` (the key
/// kept for the package used here, to be shown).
/// The answers to `buy` and `order` carry `tokens` where the purchase
/// asked for report tokens or was kept without them ([`crate::tokens`]):
/// `{state: asked|waiting|given|none, count?, sat?, why?, by_exit?}`.
pub fn shop_json(
    action: &str,
    npub: &str,
    port: u16,
    params_json: &str,
    dir: &str,
    timeout: Duration,
) -> String {
    use crate::shop::{Answer, Failed, Kept, Shop, Stop};
    let error = |said: String, waiting: bool| {
        serde_json::json!({ "error": said, "waiting": waiting }).to_string()
    };
    let Some(link) = lock(&ENGINE).as_ref().map(|e| e.mesh.clone()) else {
        return error("not connected".into(), false);
    };
    let (npub, address) = match crate::config::resolve_npub(npub) {
        Ok(v) => v,
        Err(e) => return error(e, false),
    };
    let Ok(addr) = address.parse::<std::net::Ipv6Addr>() else {
        return error(format!("bad mesh address {address}"), false);
    };
    if port == 0 || dir.is_empty() {
        return error("bad port or directory".into(), false);
    }
    let params: serde_json::Value = match params_json.trim() {
        "" => serde_json::json!({}),
        text => match serde_json::from_str(text) {
            Ok(v) => v,
            Err(e) => return error(format!("bad params: {e}"), false),
        },
    };
    let exit = lock(&ENGINE).as_ref().and_then(|e| Some(e.exit.selected_counted()?.0));
    if let Err(why) = crate::session::allowed(action, &params, &npub, exit.as_deref()) {
        return error(why, false);
    }
    // No tokens for reports are asked for in a session: they are kept long
    // after it, with its purchase.
    let reports = crate::session::tag().is_none();
    // Nor does the lasting identity speak with an exit a session was at.
    let config = lock(&ENGINE).as_ref().and_then(|e| ShimConfig::from_json(&e.config_json).ok());
    if let Some(used) = config.as_ref().and_then(exits_used)
        && let Err(why) = used.take(&npub, !reports, crate::history::unix_now())
    {
        return error(why, false);
    }
    let dir = crate::session::shop_dir(dir);
    let dir = dir.to_string_lossy();
    let dir: &str = &dir;
    // The service answers to its own name only.
    let host = vec![("Host".to_string(), format!("{npub}.fips:{port}"))];
    let ask = |method: &str,
               path: &str,
               body: Option<&serde_json::Value>|
     -> Result<Answer, Failed> {
        let method = crate::meshhttp::Method::named(method)
            .ok_or_else(|| Failed::NotSent("bad method".into()))?;
        let body = body.map(|b| b.to_string()).unwrap_or_default();
        let answered = crate::meshhttp::request(
            &link,
            method,
            &npub,
            (addr, port),
            path,
            &host,
            body.as_bytes(),
            timeout,
        );
        let response = answered.map_err(|e| match e.sent {
            false => Failed::NotSent(e.message),
            true => Failed::NotKnown(e.message),
        })?;
        match serde_json::from_slice::<serde_json::Value>(&response.body) {
            Ok(body) if body.is_object() => Ok(Answer {
                status: response.status,
                body,
            }),
            _ if (400..500).contains(&response.status) => Err(Failed::Refused(format!(
                "the exit refused, with {}, and not in its service's words: is this its payment service, at its own port?",
                response.status
            ))),
            _ => Err(Failed::NotKnown(format!(
                "the exit answered with {} and no JSON",
                response.status
            ))),
        }
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // The certificates of the exit's token keys, read at a purchase from
    // the relays the exit search asks (`find_exits_json`): what a relay
    // asked learns is that this phone buys from some exit, not which.
    let certificates = |period: u64| {
        let Some((link, config_json)) = lock(&ENGINE).as_ref().map(|e| (e.mesh.clone(), e.config_json.clone())) else {
            return (Vec::new(), 0, 0);
        };
        let Ok(config) = ShimConfig::from_json(&config_json) else { return (Vec::new(), 0, 0) };
        let public: Vec<String> = if config.nostr_relays.is_empty() {
            crate::exitfind::ADVERT_RELAYS.iter().map(|url| url.to_string()).collect()
        } else {
            config.nostr_relays.clone()
        };
        let online = INTERNET_VALIDATED.load(Ordering::SeqCst);
        crate::tokens::certificates(&link, &mesh_relays(&config), &public, online, period, CERTIFICATES_WAIT)
    };
    let shop = Shop {
        ask: &ask,
        npub: &npub,
        kept: Kept::at(std::path::Path::new(dir), &npub),
        now,
        pace: crate::shop::PACE,
        exit: <nostr_sdk::PublicKey as nostr_sdk::prelude::FromBech32>::from_bech32(&npub)
            .ok()
            .map(|key| key.to_bytes())
            .filter(|_| reports),
        certificates: &certificates,
    };
    let string = |field: &str| params[field].as_str().unwrap_or_default().to_string();
    let done: Result<serde_json::Value, Stop> = match action {
        "terms" => {
            // This phone's count, where this exit is the one traffic goes to.
            let counted = || {
                lock(&ENGINE).as_ref().and_then(|e| {
                    let (selected, c) = e.exit.selected_counted()?;
                    (selected == npub).then_some((c.sent + c.received, c.generation))
                })
            };
            // And whether this phone has internet, as Android says: where it
            // has none, the wallet pays with change.
            shop.terms(&counted).map(|mut terms| {
                terms["online"] = serde_json::json!(INTERNET_VALIDATED.load(Ordering::SeqCst));
                terms
            })
        }
        "buy" => {
            // A token of the wallet's, sent again: what an app up to 0.22.0
            // kept its purchase under.
            if let (Some(was), Some(token)) = (params["was"].as_str(), params["token"].as_str()) {
                shop.renamed(was, token);
            }
            shop.buy_giving(
                &string("package"),
                &string("method"),
                params["token"].as_str(),
                params["add"].as_bool() == Some(true),
                match params["again"].as_bool() == Some(true) {
                    true => crate::shop::Shown::Again,
                    false => crate::shop::Shown::Offer {
                        sat: params["sat"].as_u64().unwrap_or(0),
                        bytes: params["bytes"].as_u64().unwrap_or(0),
                        // A package whose term is in seconds says `seconds`.
                        term: {
                            let number = |key: &str| params[key].as_u64().map(|n| u32::try_from(n).unwrap_or(u32::MAX));
                            match number("seconds") {
                                Some(seconds) => fips_exit_proto::Term::Seconds(seconds),
                                None => fips_exit_proto::Term::Days(number("days").unwrap_or(0)),
                            }
                        },
                    },
                },
                params.get("change").filter(|change| change.is_object()),
            )
        }
        // The keys the exit's mints sign with now, for a wallet with no
        // internet; and whether this phone has internet now.
        "mint_keys" => {
            let online = INTERNET_VALIDATED.load(Ordering::SeqCst);
            shop.mint_keys().map(|keys| serde_json::json!({ "keys": keys, "online": online }))
        }
        "order" => shop.order(&string("order"), params["waited"].as_bool() == Some(true)),
        "new_key" => shop
            .new_key(&string("order"))
            .map(|key| serde_json::json!({ "key": key })),
        "package" => shop.package(None),
        "members" => shop.package(Some(&params)),
        "join" => shop.join(),
        "leave" => shop.leave(),
        "key" => Ok(match shop.kept.key() {
            Some((package, key)) => serde_json::json!({ "package": package, "key": key }),
            None => serde_json::json!({ "package": null, "key": null }),
        }),
        #[cfg(feature = "channels")]
        channel if channel.starts_with("channel") => {
            channel_json(channel, &shop, &params, npub.as_str(), port, dir, timeout)
        }
        other => Err(Stop {
            said: format!("no such action: {other:.40}"),
            waiting: false,
        }),
    };
    match done {
        Ok(v) => v.to_string(),
        Err(stop) => error(stop.said, stop.waiting),
    }
}

/// The channel's actions of [`shop_json`] (see [`crate::channel`]), in a
/// build with the `channels` feature: `channel` (where it is); `channel_open`
/// `{token?, sat?, hours?, add?}`; `channel_pay` `{sat}`; `channel_keep`
/// `{on, ahead_mb?}` (paying as it is used, in a thread of its own);
/// `channel_keep_step` `{ahead_mb?, price?}` (one look of that); `channel_close`;
/// `channel_forget`.
#[cfg(feature = "channels")]
fn channel_json(
    action: &str,
    shop: &crate::shop::Shop,
    params: &serde_json::Value,
    npub: &str,
    port: u16,
    dir: &str,
    timeout: Duration,
) -> Result<serde_json::Value, crate::shop::Stop> {
    use crate::channel::{AHEAD_MB, Payer};
    let journal = fips_exit_pay::kept::Kept::at(Some(&format!("{dir}/channels")), &|_| None);
    let payer = Payer { shop, journal };
    let ahead = params["ahead_mb"].as_u64().unwrap_or(AHEAD_MB).clamp(1, 10_000) * 1_000_000;
    match action {
        "channel" => payer.shown(),
        "channel_open" => payer.open(
            params["token"].as_str(),
            params["sat"].as_u64(),
            params["hours"].as_u64(),
            params["add"].as_bool() == Some(true),
            params.get("keyset").filter(|keyset| keyset.is_object()),
        ),
        "channel_pay" => payer.pay(params["sat"].as_u64().unwrap_or(0)),
        "channel_keep_step" => payer.keep_step(ahead, params["price"].as_u64()),
        "channel_keep" => {
            if params["on"].as_bool() != Some(true) {
                crate::channel::stop_keeping(npub);
                return Ok(serde_json::json!({ "keeping": false }));
            }
            // Only a channel that is open is paid through.
            payer.shown()?["channel"]["state"]
                .as_str()
                .filter(|state| *state == "open")
                .ok_or_else(|| crate::shop::failed("no channel is open at this exit"))?;
            // Each step pays at the price there is now, and pays no more by
            // itself where the exit names another.
            let price = shop.terms_of()?["price_msat_per_gb"]
                .as_u64()
                .filter(|price| *price > 0)
                .ok_or_else(|| crate::shop::failed("the exit names no price"))?;
            let (npub, dir) = (npub.to_string(), dir.to_string());
            let step = serde_json::json!({ "ahead_mb": ahead / 1_000_000, "price": price }).to_string();
            let looked = npub.clone();
            crate::channel::keep(&looked, move || {
                let answer = shop_json("channel_keep_step", &npub, port, &step, &dir, timeout);
                serde_json::from_str(&answer).unwrap_or_default()
            });
            Ok(serde_json::json!({ "keeping": true }))
        }
        "channel_close" => payer.close(),
        "channel_forget" => payer.forget(),
        other => Err(crate::shop::failed(format!("no such action: {other:.40}"))),
    }
}

/// `GET http://[<npub's address>]:<port><path>` over the mesh, from inside
/// the process: [`mesh_http_json`] with nothing to send.
pub fn mesh_http_get_json(
    npub: &str,
    port: u16,
    path: &str,
    headers_json: &str,
    timeout: Duration,
) -> String {
    mesh_http_json("GET", npub, port, path, headers_json, "", timeout)
}

/// `GET` or `POST http://[<npub's address>]:<port><path>` over the mesh,
/// from inside the process (see [`crate::meshhttp`]). Blocking — call off
/// the UI thread; the `ENGINE` lock is not held while fetching.
/// `headers_json` is an object of extra request headers (a `Host` in it
/// names the service where it answers to a name only); `body` is what a
/// POST sends, as JSON unless a `Content-Type` says otherwise. Answers
/// `{"status": <code>, "body": "<text>"}` or `{"error": "...",
/// "unreachable": <bool>, "restarted": <bool>, "sent": <bool>}` —
/// `unreachable` meaning the node could not be reached at all, as opposed to
/// answering badly; `restarted` that this engine stopped or was rebuilt
/// under the request (a rebind), which says nothing about the far node;
/// `sent` that some of the request had gone when it failed, so the far side
/// may have acted on it (`false`: it cannot have). `sent` is read first by
/// whoever must not ask twice: a request that was taken and not answered in
/// time is `unreachable` as well, as the names sync has always been told.
pub fn mesh_http_json(
    method: &str,
    npub: &str,
    port: u16,
    path: &str,
    headers_json: &str,
    body: &str,
    timeout: Duration,
) -> String {
    let error = |message: String, unreachable: bool| {
        serde_json::json!({ "error": message, "unreachable": unreachable, "restarted": false, "sent": false })
            .to_string()
    };
    // Whoever it is that is asked, it is the user's own business: a server
    // that knows the lasting identity would know the session with it.
    if crate::session::tag().is_some() {
        return error(NOT_IN_A_SESSION.into(), false);
    }
    let Some(method) = crate::meshhttp::Method::named(method) else {
        return error("only GET and POST are spoken".into(), false);
    };
    let Some(link) = lock(&ENGINE).as_ref().map(|e| e.mesh.clone()) else {
        return error("not connected".into(), false);
    };
    let (npub, address) = match crate::config::resolve_npub(npub) {
        Ok(v) => v,
        Err(e) => return error(e, false),
    };
    let Ok(addr) = address.parse() else {
        return error(format!("bad mesh address {address}"), false);
    };
    if port == 0 || !path.starts_with('/') || path.contains([' ', '\r', '\n']) {
        return error("bad port or path".into(), false);
    }
    let headers_json = if headers_json.trim().is_empty() {
        "{}"
    } else {
        headers_json
    };
    let headers: Vec<(String, String)> =
        match serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(headers_json) {
            Ok(map) => map
                .into_iter()
                .filter_map(|(k, v)| v.as_str().map(|v| (k, v.to_string())))
                .collect(),
            Err(e) => return error(format!("bad headers: {e}"), false),
        };
    let sent = crate::meshhttp::request(
        &link,
        method,
        &npub,
        (addr, port),
        path,
        &headers,
        body.as_bytes(),
        timeout,
    );
    match sent {
        Ok(r) => serde_json::json!({
            "status": r.status,
            "body": String::from_utf8_lossy(&r.body),
        })
        .to_string(),
        Err(e) => serde_json::json!({
            "error": e.message,
            "unreachable": e.unreachable,
            "restarted": e.restarted,
            "sent": e.sent,
        })
        .to_string(),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Every Wi-Fi the app names is listened on, each once; a name no
    /// interface can have, or anything but a list of names, is none.
    #[test]
    fn a_search_listens_on_the_interfaces_named() {
        assert_eq!(lan_interfaces(r#"["wlan0","wlan1","eth0","wlan0"]"#), ["wlan0", "wlan1", "eth0"]);
        assert_eq!(
            lan_interfaces(r#"["", "wlan 0", "a/b", "sixteen-letters!", "tab\t", "p2p-wlan0-0"]"#),
            ["p2p-wlan0-0"]
        );
        let many: Vec<String> = (0..20).map(|n| format!("wlan{n}")).collect();
        assert_eq!(lan_interfaces(&serde_json::to_string(&many).unwrap()), many[..MOST_LAN_INTERFACES]);
        for none in ["", "[]", "wlan0", "{}", "[1, 2]", "null"] {
            assert!(lan_interfaces(none).is_empty(), "{none}");
        }
    }

    #[test]
    fn only_an_exit_change_keeps_the_node() {
        let base = r#"{"nsec":"x","peers":[],"exit_node":null}"#;
        let exit = r#"{"exit_node":"npub1abc","peers":[],"nsec":"x"}"#;
        let other = r#"{"nsec":"x","peers":[],"exit_node":"npub1abc","hotspot":{}}"#;
        assert!(same_but_exit(base, exit));
        assert!(same_but_exit(r#"{"nsec":"x"}"#, exit.replace(r#""peers":[],"#, "").as_str()));
        assert!(!same_but_exit(base, other));
        assert!(!same_but_exit(base, "not json"));
        // The relays a search asks are not the node's either.
        let relays = r#"{"nsec":"x","peers":[],"exit_node":null,"exit_mesh_relays":["ws://a.fips"]}"#;
        assert!(same_but_exit(base, relays));
    }

    #[test]
    fn a_panic_under_a_lock_or_flag_leaves_both_usable() {
        static FLAG: AtomicBool = AtomicBool::new(false);
        let slot = Arc::new(Mutex::new(7));
        let held = slot.clone();
        let panicked = std::thread::spawn(move || {
            let _guard = lock(&held);
            FLAG.store(true, Ordering::SeqCst);
            let _busy = ClearOnDrop(&FLAG);
            panic!("while holding the lock");
        })
        .join();
        assert!(panicked.is_err());
        assert!(slot.is_poisoned());
        assert_eq!(*lock(&slot), 7);
        assert!(!FLAG.load(Ordering::SeqCst));
    }

    /// The engine is a process singleton, and cargo runs tests in parallel:
    /// every test that starts one holds this for its whole run.
    static ENGINE_TEST: Mutex<()> = Mutex::new(());

    pub(crate) fn engine_test_lock() -> std::sync::MutexGuard<'static, ()> {
        ENGINE_TEST.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// With Nostr on and the pool pointed at a loopback websocket server,
    /// `status_json` reports that relay as connected within a few seconds —
    /// the Overview's relay list end to end, minus the UI. No public
    /// network: the relay list is overridden and STUN points at a dead
    /// loopback port.
    #[test]
    fn status_reports_loopback_relay_connected() {
        let _serial = engine_test_lock();
        // Minimal "relay": accept the upgrade, swallow frames.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                std::thread::spawn(move || {
                    if let Ok(mut ws) = tungstenite::accept(stream) {
                        while ws.read().is_ok() {}
                    }
                });
            }
        });

        let identity = crate::config::generate_identity();
        let relay = format!("ws://127.0.0.1:{port}");
        let config = serde_json::json!({
            "nsec": identity.nsec,
            "enable_nostr": true,
            "nostr_relays": [relay],
            "stun_servers": ["127.0.0.1:9"],
            "enable_fips_dns": false,
            "forward_clearnet": false,
            "battery_saver": false,
            "log_level": "warn",
        })
        .to_string();

        let mut fds = [0i32; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let [read_fd, write_fd] = fds;
        start(&config, read_fd, None).unwrap_or_else(|e| panic!("start: {e}"));

        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let mut last;
        let connected = loop {
            last = status_json();
            let status: serde_json::Value = serde_json::from_str(&last).unwrap();
            let relays = status["relays"].as_array().cloned().unwrap_or_default();
            if relays.len() == 1 && relays[0]["connected"] == true {
                assert_eq!(relays[0]["url"], relay);
                assert_eq!(relays[0]["status"], "Connected");
                break true;
            }
            if std::time::Instant::now() > deadline {
                break false;
            }
            std::thread::sleep(Duration::from_millis(250));
        };
        stop();
        unsafe { libc::close(write_fd) };
        unsafe { libc::close(read_fd) };
        assert!(connected, "loopback relay never reported connected: {last}");
    }

    /// A private session's node, asked for with everything on: it links to
    /// its one static peer, which has never heard of it, and tells the Nostr
    /// relay it was given nothing, not so much as a connection. Its key and
    /// its exit stay what they are while the tunnel is up.
    #[test]
    fn a_private_session_joins_by_its_peer_and_tells_no_relay() {
        let _serial = engine_test_lock();
        let relay = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        relay.set_nonblocking(true).unwrap();
        let port = std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        // The peer: a node of its own thread, with nobody configured.
        let peer = fips::Identity::generate();
        let peer_npub = peer.npub();
        let (stop_peer, stopped) = tokio::sync::oneshot::channel::<()>();
        let (up, is_up) = std::sync::mpsc::channel();
        let peer_thread = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async move {
                let mut config = fips::Config::new();
                config.transports.udp = fips::config::TransportInstances::Single(fips::config::UdpConfig {
                    bind_addr: Some(format!("127.0.0.1:{port}")),
                    ..Default::default()
                });
                config.tun.enabled = true;
                config.dns.enabled = false;
                config.node.control.enabled = false;
                config.node.rendezvous.nostr.enabled = false;
                config.node.rendezvous.lan.enabled = false;
                let mut node = fips::Node::with_identity(peer, config).unwrap();
                let _tun = node.enable_app_owned_tun();
                node.start().await.unwrap();
                up.send(()).unwrap();
                let _ = node.run_rx_loop_with_shutdown(async { drop(stopped.await) }).await;
                node.finish_shutdown().await;
            });
        });
        is_up.recv_timeout(Duration::from_secs(20)).expect("the peer runs");

        let session = crate::config::generate_identity();
        let config = |nsec: &str, private: bool, exit: Option<&str>| {
            serde_json::json!({
                "nsec": nsec,
                "private_session": private,
                "exit_node": exit,
                "peers": [{ "npub": peer_npub, "endpoint": format!("127.0.0.1:{port}") }],
                "enable_nostr": true,
                "nostr_discovery": true,
                "nostr_relays": [format!("ws://{}", relay.local_addr().unwrap())],
                "stun_servers": ["127.0.0.1:9"],
                "enable_lan_mdns": true,
                "enable_fips_dns": false,
                "log_level": "warn",
            })
            .to_string()
        };
        let mut fds = [0i32; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let [read_fd, write_fd] = fds;
        start(&config(&session.nsec, true, None), read_fd, None).unwrap_or_else(|e| panic!("start: {e}"));

        let peers = || {
            let v: serde_json::Value = serde_json::from_str(&query_json("show_peers", "")).unwrap();
            v["data"]["peers"].as_array().cloned().unwrap_or_default()
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !peers().iter().any(|p| p["npub"] == peer_npub && p["connectivity"] == "connected") {
            assert!(std::time::Instant::now() < deadline, "never linked: {:?}", peers());
            std::thread::sleep(Duration::from_millis(100));
        }
        #[cfg(feature = "sell")]
        assert!(keys().is_none(), "nothing is sold under its key");
        let node = lock(&ENGINE).as_ref().unwrap().start;
        let other = crate::config::generate_identity();
        for wrong in [
            config(&other.nsec, true, None),
            config(&session.nsec, false, None),
            config(&session.nsec, true, Some(&other.npub)),
        ] {
            network_changed(read_fd, Some(&wrong)).unwrap();
            assert_eq!(lock(&ENGINE).as_ref().unwrap().start, node, "the same node");
            assert_eq!(identity().unwrap().0, session.npub);
        }
        // Started again for another network, it is the same session.
        assert!(crate::session::tag().is_some());
        let asked_shop = shop_json("terms", &other.npub, 5170, "", "/nowhere", Duration::from_secs(1));
        assert!(asked_shop.contains("its own exit alone"), "{asked_shop}");
        assert!(start(&config(&other.nsec, false, None), read_fd, None).is_err(), "one runs");
        assert!(crate::session::tag().is_some());
        // Longer than the relay's own test above takes to be connected to.
        std::thread::sleep(Duration::from_secs(3));
        let asked = relay.accept();
        stop();
        assert!(crate::session::tag().is_none());
        let _ = stop_peer.send(());
        peer_thread.join().unwrap();
        unsafe { libc::close(write_fd) };
        unsafe { libc::close(read_fd) };
        assert!(asked.is_err(), "the relay was connected to");
    }

    #[test]
    fn a_session_begins_and_ends_with_the_tunnel() {
        let of = |private: bool, nsec: &str, exit: &str| {
            serde_json::json!({ "private_session": private, "nsec": nsec, "exit_node": exit, "peers": [] }).to_string()
        };
        // Without one, a key and an exit are changed as before.
        assert!(!another_session(&of(false, "a", ""), &of(false, "b", "x")));
        assert!(!another_session(r#"{"nsec":"a"}"#, &of(false, "a", "")));
        assert!(!another_session(&of(true, "a", "x"), &of(true, "a", "x")));
        for other in [of(false, "a", "x"), of(true, "b", "x"), of(true, "a", "y"), of(true, "a", ""), "{}".into()] {
            assert!(another_session(&of(true, "a", "x"), &other), "{other}");
            assert!(another_session(&other, &of(true, "a", "x")), "{other}");
        }
    }

    /// The exit of a session is none of the lasting identity's for a while,
    /// and the other way: not for its traffic, nor for a word with its shop.
    #[test]
    fn an_exit_is_not_used_by_both_kinds_of_key() {
        let _serial = engine_test_lock();
        let path = std::env::temp_dir().join(format!("fips2go-engine-exits-used-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let of = crate::config::generate_identity;
        let (one, two, peer, at_session, at_lasting) = (of(), of(), of(), of(), of());
        let config = |nsec: &str, private: bool, exit: Option<&str>| {
            serde_json::json!({
                "nsec": nsec,
                "private_session": private,
                "exit_node": exit,
                "exits_used_path": path.to_string_lossy(),
                "peers": [{ "npub": peer.npub, "endpoint": "127.0.0.1:9", "transport": "udp" }],
                "enable_nostr": false,
                "enable_fips_dns": false,
                "forward_clearnet": false,
                "log_level": "warn",
            })
            .to_string()
        };
        let mut fds = [0i32; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let [read_fd, write_fd] = fds;
        let shop = |exit: &str| shop_json("terms", exit, 5170, "", "/nowhere", Duration::from_millis(200));

        start(&config(&one.nsec, false, Some(&at_lasting.npub)), read_fd, None).unwrap();
        stop();
        let refused = start(&config(&two.nsec, true, Some(&at_lasting.npub)), read_fd, None).err().expect("refused");
        assert!(refused.contains("usual npub") && !is_running() && crate::session::tag().is_none(), "{refused}");
        start(&config(&two.nsec, true, Some(&at_session.npub)), read_fd, None).unwrap();
        let find = find_exits_json(Duration::from_millis(200), "", "[]", "", "", "[]");
        assert!(find.contains(NOT_IN_A_SESSION), "{find}");
        // Nor are names synced with it, or the internet sold.
        let names = mesh_http_get_json(&peer.npub, 80, "/api/hosts", "", Duration::from_millis(200));
        assert!(names.contains(NOT_IN_A_SESSION), "{names}");
        #[cfg(feature = "sell")]
        {
            let asked = serde_json::json!({ "dir": "", "until": crate::history::unix_now() + 3600, "bytes": 1,
                                            "price_msat_per_gb": 1, "packages": "a:1GB:1:1h", "mints": [] });
            assert_eq!(crate::sell::act("start", &asked)["error"], NOT_IN_A_SESSION);
        }
        stop();
        assert!(start(&config(&one.nsec, false, Some(&at_session.npub)), read_fd, None).is_err());

        start(&config(&one.nsec, false, None), read_fd, None).unwrap();
        assert!(shop(&at_session.npub).contains("private session of late"));
        assert!(!shop(&at_lasting.npub).contains("of late"));
        // Changed while it runs, the node does not go on with the old route.
        assert!(network_changed(read_fd, Some(&config(&one.nsec, false, Some(&at_session.npub)))).is_err());
        assert!(!is_running());
        stop();
        let barred: serde_json::Value = serde_json::from_str(&exits_barred_json(&path.to_string_lossy(), "", false)).unwrap();
        assert!(barred[&at_session.npub].is_u64() && barred[&at_lasting.npub].is_null(), "{barred}");
        unsafe {
            libc::close(read_fd);
            libc::close(write_fd);
        }
        let _ = std::fs::remove_file(&path);
    }

    /// Full lifecycle on the host: a pipe stands in for the TUN fd, a
    /// loopback UDP transport stands in for the network. Start → status →
    /// query → stop, twice (restartability).
    #[test]
    fn engine_lifecycle_on_host() {
        let _serial = engine_test_lock();
        let identity = crate::config::generate_identity();
        let config = serde_json::json!({
            "nsec": identity.nsec,
            "peers": [],
            "enable_nostr": false,
            "enable_fips_dns": false, // avoid [::1]:5354 collisions on the host
            "forward_clearnet": false, // no tun/clearnet in the host test
            "battery_saver": false, // fips's default timers
            "log_level": "warn",
        })
        .to_string();

        for round in 0..2 {
            let mut fds = [0i32; 2];
            assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
            let [read_fd, write_fd] = fds;

            let protected = Arc::new(AtomicBool::new(false));
            let sink = protected.clone();
            let info = start(
                &config,
                read_fd,
                Some(Arc::new(move |_fd| {
                    sink.store(true, Ordering::Relaxed);
                })),
            )
            .unwrap_or_else(|e| panic!("start (round {round}): {e}"));
            assert_eq!(info.npub, identity.npub);
            assert!(is_running());
            #[cfg(feature = "sell")]
            {
                use nostr_sdk::ToBech32;
                let keys = keys().expect("the node's keys");
                assert_eq!(keys.public_key().to_bech32().unwrap(), identity.npub, "the node's own");
            }
            assert!(
                protected.load(Ordering::Relaxed),
                "protect hook saw the UDP socket"
            );
            assert!(start(&config, read_fd, None).is_err(), "double start");

            let status: serde_json::Value = serde_json::from_str(&status_json()).unwrap();
            assert_eq!(status["running"], true);
            assert_eq!(status["address"], identity.address);
            assert!(
                status["status"].is_object(),
                "show_status snapshot present: {status}"
            );
            assert!(
                status["relays"].as_array().is_some_and(|r| r.is_empty()),
                "relay list present and empty with Nostr off: {status}"
            );

            // The netmon hint must be callable at any time without effect on
            // the lifecycle (a poke is a `Notify` permit, nothing more).
            network_hint();

            let peers = query_json("show_stats_list", "");
            let peers: serde_json::Value = serde_json::from_str(&peers).unwrap();
            assert_eq!(peers["status"], "ok");

            // The mDNS-sightings query is snapshot-served (empty registry on
            // the host — no LAN discovery in this test, only the shape).
            let lan = query_json("show_lan_peers", "");
            let lan: serde_json::Value = serde_json::from_str(&lan).unwrap();
            assert_eq!(lan["status"], "ok");
            assert!(
                lan["data"]["lan_peers"].is_array(),
                "lan_peers array: {lan}"
            );

            // Command round-trip through the rx_loop: a bad npub must come
            // back as the NODE's error — proves the control socket is bound
            // and served. The client's own failures (no socket, refused,
            // timed out) are errors too, and all begin "control socket".
            // The node binds the socket on a task of its own after `start`
            // returns; the client waits 2 s for it, a loaded machine may
            // need longer, so ask until the node has had 20 s.
            let asked = std::time::Instant::now();
            let bad = loop {
                let bad = connect_peer_json("npub1notvalid", "127.0.0.1:1");
                let bad: serde_json::Value = serde_json::from_str(&bad).unwrap();
                let from_client = bad["message"]
                    .as_str()
                    .is_some_and(|m| m.starts_with("control socket"));
                if !from_client || asked.elapsed() > Duration::from_secs(20) {
                    break bad;
                }
            };
            assert_eq!(bad["status"], "error", "bad npub rejected: {bad}");
            let message = bad["message"].as_str().unwrap_or_default();
            assert!(
                !message.is_empty() && !message.starts_with("control socket"),
                "the node answered, not the client: {bad}"
            );

            stop();
            assert!(!is_running());
            #[cfg(feature = "sell")]
            assert!(keys().is_none(), "no node, no keys");
            stop(); // idempotent
            unsafe { libc::close(write_fd) };
            unsafe { libc::close(read_fd) };
        }
    }

    /// A new tunnel with the same config (an IPv6-route flip, a changed app
    /// selection) moves the pump onto the new fd and keeps the node: same
    /// engine, and traffic flows through the new fd both ways — a packet
    /// read from it reaches the node, whose ICMPv6 answer is written back to
    /// it. A changed config still rebuilds the node.
    #[test]
    fn a_new_tunnel_with_the_same_config_keeps_the_node() {
        let _serial = engine_test_lock();
        let identity = crate::config::generate_identity();
        let config = serde_json::json!({
            "nsec": identity.nsec,
            "peers": [],
            "enable_nostr": false,
            "enable_fips_dns": false,
            "forward_clearnet": false,
            "battery_saver": false,
            "log_level": "warn",
        })
        .to_string();
        let pair = || {
            let mut fds = [0i32; 2];
            assert_eq!(
                unsafe {
                    libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET, 0, fds.as_mut_ptr())
                },
                0
            );
            (fds[0], fds[1])
        };
        let engine_id = || lock(&ENGINE).as_ref().expect("running").start;

        let (old_tun, old_app) = pair();
        start(&config, old_tun, None).unwrap_or_else(|e| panic!("start: {e}"));
        let first = engine_id();

        let (new_tun, new_app) = pair();
        network_changed(new_tun, None).expect("swap");
        assert_eq!(engine_id(), first, "same node after the swap");

        // A mesh destination nobody serves: the node answers Destination
        // Unreachable from its own address, on the new fd.
        let src: std::net::Ipv6Addr = identity.address.parse().unwrap();
        let dst: std::net::Ipv6Addr = "fd12:3456::1".parse().unwrap();
        let probe = crate::packet::build_ipv6_udp(src.octets(), dst.octets(), 40000, 9, b"swap");
        let sent = unsafe { libc::write(new_app, probe.as_ptr().cast(), probe.len()) };
        assert_eq!(sent, probe.len() as isize);
        let mut pfd = libc::pollfd {
            fd: new_app,
            events: libc::POLLIN,
            revents: 0,
        };
        assert_eq!(
            unsafe { libc::poll(&mut pfd, 1, 5000) },
            1,
            "an answer on the new fd"
        );
        let mut buf = [0u8; 2048];
        let n = unsafe { libc::read(new_app, buf.as_mut_ptr().cast(), buf.len()) };
        assert!(n >= 40, "an IPv6 packet");
        assert_eq!(buf[6], 58, "ICMPv6");
        assert_eq!(buf[40], 1, "Destination Unreachable");

        // The old fd is no longer served: a probe written to it gets nothing.
        let sent = unsafe { libc::write(old_app, probe.as_ptr().cast(), probe.len()) };
        assert_eq!(sent, probe.len() as isize);
        let mut old = libc::pollfd {
            fd: old_app,
            events: libc::POLLIN,
            revents: 0,
        };
        assert_eq!(
            unsafe { libc::poll(&mut old, 1, 500) },
            0,
            "nothing on the old fd"
        );

        // A changed config rebuilds the node.
        let changed = config.replace("\"log_level\":\"warn\"", "\"log_level\":\"error\"");
        assert_ne!(changed, config);
        network_changed(new_tun, Some(&changed)).expect("restart");
        assert_ne!(engine_id(), first, "a new node for a new config");

        stop();
        for fd in [old_tun, old_app, new_tun, new_app] {
            unsafe { libc::close(fd) };
        }
    }

    /// An exit node that cannot be reached blocks: DNS gets SERVFAIL and the
    /// phone's own upstream resolver hears nothing, while mesh traffic keeps
    /// its own path. Switching back to the phone keeps the node and sends
    /// DNS to the upstream again.
    #[test]
    fn an_unreachable_exit_blocks_but_the_mesh_still_works() {
        let _serial = engine_test_lock();
        let identity = crate::config::generate_identity();
        let exit = crate::config::generate_identity();
        let upstream = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        upstream
            .set_read_timeout(Some(std::time::Duration::from_millis(500)))
            .unwrap();
        let config = |exit_node: Option<&str>| {
            serde_json::json!({
                "nsec": identity.nsec,
                "peers": [],
                "enable_nostr": false,
                "enable_fips_dns": true,
                "forward_clearnet": false,
                "battery_saver": false,
                "log_level": "warn",
                "dns_upstreams": [upstream.local_addr().unwrap().to_string()],
                "exit_node": exit_node,
            })
            .to_string()
        };
        let mut fds = [0i32; 2];
        assert_eq!(
            unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET, 0, fds.as_mut_ptr()) },
            0
        );
        let [tun, app] = fds;
        start(&config(Some(&exit.npub)), tun, None).unwrap_or_else(|e| panic!("start: {e}"));
        struct StopOnDrop(i32, i32);
        impl Drop for StopOnDrop {
            fn drop(&mut self) {
                stop();
                unsafe { libc::close(self.0) };
                unsafe { libc::close(self.1) };
            }
        }
        let _stop = StopOnDrop(tun, app);
        let status: serde_json::Value = serde_json::from_str(&status_json()).unwrap();
        assert_eq!(status["exit"]["npub"], exit.npub);

        let me: std::net::Ipv6Addr = identity.address.parse().unwrap();
        let read_reply = |timeout_ms: i32| -> Option<Vec<u8>> {
            let mut pfd = libc::pollfd { fd: app, events: libc::POLLIN, revents: 0 };
            if unsafe { libc::poll(&mut pfd, 1, timeout_ms) } != 1 {
                return None;
            }
            let mut buf = vec![0u8; 4096];
            let n = unsafe { libc::read(app, buf.as_mut_ptr().cast(), buf.len()) };
            buf.truncate(n.max(0) as usize);
            Some(buf)
        };
        let send = |pkt: &[u8]| {
            assert_eq!(unsafe { libc::write(app, pkt.as_ptr().cast(), pkt.len()) }, pkt.len() as isize);
        };
        let dns_query = crate::packet::build_ipv6_udp(
            me.octets(),
            DNS_SENTINEL,
            40999,
            53,
            &[0x12, 0x34, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 7, b'e', b'x', b'a', b'm', b'p', b'l', b'e', 3, b'c', b'o', b'm', 0, 0, 1, 0, 1],
        );

        // DNS: SERVFAIL from the proxy, nothing at the phone's upstream.
        send(&dns_query);
        let reply = read_reply(15_000).expect("a DNS reply");
        let parsed = crate::packet::parse_ipv6_udp(&reply).expect("IPv6/UDP");
        assert_eq!(parsed.payload[3] & 0x0f, 2, "SERVFAIL");
        let mut buf = [0u8; 512];
        assert!(upstream.recv_from(&mut buf).is_err(), "the upstream must not be asked");

        // Mesh traffic is not the exit's: the node answers for itself.
        let dst: std::net::Ipv6Addr = "fd12:3456::1".parse().unwrap();
        send(&crate::packet::build_ipv6_udp(me.octets(), dst.octets(), 40000, 9, b"mesh"));
        let reply = loop {
            let r = read_reply(5000).expect("the node's answer");
            if r.len() > 40 && r[6] == 58 {
                break r;
            }
        };
        assert_eq!(reply[40], 1, "Destination Unreachable from the node");

        // Back to the phone: same node, DNS goes upstream again.
        let first = lock(&ENGINE).as_ref().unwrap().start;
        let (tun2, app2) = {
            let mut f = [0i32; 2];
            assert_eq!(
                unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET, 0, f.as_mut_ptr()) },
                0
            );
            (f[0], f[1])
        };
        network_changed(tun2, Some(&config(None))).expect("switch");
        assert_eq!(lock(&ENGINE).as_ref().unwrap().start, first, "same node");
        let status: serde_json::Value = serde_json::from_str(&status_json()).unwrap();
        assert!(status["exit"].is_null());
        assert_eq!(unsafe { libc::write(app2, dns_query.as_ptr().cast(), dns_query.len()) }, dns_query.len() as isize);
        upstream
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        assert!(upstream.recv_from(&mut buf).is_ok(), "the upstream is asked again");
        unsafe {
            libc::close(tun2);
            libc::close(app2);
        }
    }

    /// A start refused for a bad exit npub stops the node it had started
    /// (`abort_start`): nothing is left running, and the next start gets the
    /// `.fips` responder port and comes up.
    #[test]
    fn a_bad_exit_npub_fails_the_start_and_leaves_nothing_behind() {
        let _serial = engine_test_lock();
        let identity = crate::config::generate_identity();
        let config = |exit_node: Option<&str>| {
            serde_json::json!({
                "nsec": identity.nsec,
                "peers": [],
                "enable_nostr": false,
                "enable_fips_dns": true,
                "forward_clearnet": false,
                "battery_saver": false,
                "log_level": "warn",
                "exit_node": exit_node,
            })
            .to_string()
        };
        let pair = || {
            let mut fds = [0i32; 2];
            assert_eq!(
                unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET, 0, fds.as_mut_ptr()) },
                0
            );
            (fds[0], fds[1])
        };
        let (tun, app) = pair();
        let Err(err) = start(&config(Some("npub1typo")), tun, None) else {
            panic!("started with a bad exit npub");
        };
        assert!(err.contains("exit node"), "{err}");
        assert!(!is_running());
        assert!(lock(&ENGINE).is_none());

        let (tun2, app2) = pair();
        start(&config(None), tun2, None).unwrap_or_else(|e| panic!("the next start: {e}"));
        assert!(is_running());
        stop();
        for fd in [tun, app, tun2, app2] {
            unsafe { libc::close(fd) };
        }
    }

    /// A rebind that arrives while another is at work is applied after it,
    /// not dropped: the engine ends up on the later call's tunnel.
    #[test]
    fn a_rebind_during_a_rebind_is_applied() {
        let _serial = engine_test_lock();
        let identity = crate::config::generate_identity();
        let config = serde_json::json!({
            "nsec": identity.nsec,
            "peers": [],
            "enable_nostr": false,
            "enable_fips_dns": false,
            "forward_clearnet": false,
            "battery_saver": false,
            "log_level": "warn",
        })
        .to_string();
        let pair = || {
            let mut fds = [0i32; 2];
            assert_eq!(
                unsafe {
                    libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET, 0, fds.as_mut_ptr())
                },
                0
            );
            (fds[0], fds[1])
        };
        let (first_tun, first_app) = pair();
        start(&config, first_tun, None).unwrap_or_else(|e| panic!("start: {e}"));
        let first = lock(&ENGINE).as_ref().expect("running").start;

        // The first rebind restarts the node (a changed config), which takes
        // long enough for the second to arrive in the middle of it.
        let changed = config.replace("\"log_level\":\"warn\"", "\"log_level\":\"error\"");
        let (second_tun, second_app) = pair();
        let restart = {
            let changed = changed.clone();
            std::thread::spawn(move || network_changed(second_tun, Some(&changed)))
        };
        // Under way once the old engine is out of the slot. (Or already
        // over, on a fast host: the later rebind is then merely the next
        // one, and must be applied all the same.)
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while lock(&ENGINE).as_ref().is_some_and(|e| e.start == first) {
            assert!(std::time::Instant::now() < deadline, "the restart never began");
            std::thread::yield_now();
        }
        let (third_tun, third_app) = pair();
        network_changed(third_tun, Some(&changed)).expect("the later rebind");
        restart.join().unwrap().expect("the earlier rebind");

        // The node answers on the later tunnel.
        let src: std::net::Ipv6Addr = identity.address.parse().unwrap();
        let dst: std::net::Ipv6Addr = "fd12:3456::1".parse().unwrap();
        let probe = crate::packet::build_ipv6_udp(src.octets(), dst.octets(), 40000, 9, b"late");
        let sent = unsafe { libc::write(third_app, probe.as_ptr().cast(), probe.len()) };
        assert_eq!(sent, probe.len() as isize);
        let mut pfd = libc::pollfd {
            fd: third_app,
            events: libc::POLLIN,
            revents: 0,
        };
        assert_eq!(
            unsafe { libc::poll(&mut pfd, 1, 5000) },
            1,
            "an answer on the later tunnel"
        );

        stop();
        for fd in [first_tun, first_app, second_tun, second_app, third_tun, third_app] {
            unsafe { libc::close(fd) };
        }
    }

    /// The FIPS Hotspot overlay must bring up BOTH UDP transports. The config
    /// test next door only proves the two instances are *described* on one
    /// port; nothing bound them, which is how a fips change (reuse flags moved
    /// after bind) shipped in 0.4.0 unnoticed: on a phone the main transport
    /// failed with EADDRINUSE, the node started DEGRADED on the hotspot
    /// transport alone, and joining "!FIPS" took it off the rest of the mesh.
    /// 127.0.0.1 stands in for the hotspot interface address.
    #[test]
    fn hotspot_overlay_starts_both_transports() {
        let _serial = engine_test_lock();
        let identity = crate::config::generate_identity();
        let config = serde_json::json!({
            "nsec": identity.nsec,
            "peers": [],
            "enable_nostr": false,
            "enable_fips_dns": false,
            "forward_clearnet": false,
            "battery_saver": false,
            "log_level": "warn",
            "hotspot": { "addr": "127.0.0.1", "prefix_len": 8 },
        })
        .to_string();

        let mut fds = [0i32; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let [read_fd, write_fd] = fds;
        // The protect hook must be handed both sockets, and be able to tell
        // the hotspot one by its bound address: that is how Kotlin's
        // `protectFd` finds the socket to move onto the hotspot network.
        let seen: Arc<Mutex<Vec<std::net::SocketAddr>>> = Arc::default();
        let sink = seen.clone();
        let hook: crate::SocketProtect = Arc::new(move |fd| {
            use std::os::fd::{FromRawFd, IntoRawFd};
            // Borrowed: read the address, give the fd back unclosed.
            let socket = unsafe { std::net::UdpSocket::from_raw_fd(fd) };
            if let Ok(addr) = socket.local_addr() {
                lock(&sink).push(addr);
            }
            let _ = socket.into_raw_fd();
        });
        start(&config, read_fd, Some(hook)).expect("start with the hotspot overlay");
        // Stop the engine however this test ends: a panic that left it running
        // would fail every other engine test with "already running".
        struct StopOnDrop(i32, i32);
        impl Drop for StopOnDrop {
            fn drop(&mut self) {
                stop();
                unsafe { libc::close(self.1) };
                unsafe { libc::close(self.0) };
            }
        }
        let _stop = StopOnDrop(read_fd, write_fd);
        {
            let seen = lock(&seen);
            assert_eq!(seen.len(), 2, "one fd per UDP instance: {seen:?}");
            assert_eq!(
                seen.iter().filter(|a| a.ip().to_string() == "127.0.0.1").count(),
                1,
                "the hotspot instance's socket, bound to its address: {seen:?}"
            );
            assert_eq!(seen[0].port(), seen[1].port(), "one shared port: {seen:?}");
        }

        // `show_transports` is served from the tick-published snapshot, which
        // is empty until the first tick (1 s here).
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let reply = loop {
            let reply: serde_json::Value =
                serde_json::from_str(&query_json("show_transports", "")).unwrap();
            assert_eq!(reply["status"], "ok", "show_transports: {reply}");
            let published = reply["data"]["transports"]
                .as_array()
                .is_some_and(|t| !t.is_empty());
            if published || std::time::Instant::now() > deadline {
                break reply;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        };
        let transports = reply["data"]["transports"]
            .as_array()
            .unwrap_or_else(|| panic!("transports array: {reply}"));
        let udp: Vec<_> = transports.iter().filter(|t| t["type"] == "udp").collect();
        assert_eq!(udp.len(), 2, "main + hotspot must both be up: {reply}");
        for t in &udp {
            assert_eq!(
                t["state"], "up",
                "every UDP instance must have started: {reply}"
            );
        }

        let ports: std::collections::HashSet<u16> = udp
            .iter()
            .map(|t| {
                t["local_addr"]
                    .as_str()
                    .and_then(|a| a.parse::<std::net::SocketAddr>().ok())
                    .unwrap_or_else(|| panic!("local_addr on a started transport: {t}"))
                    .port()
            })
            .collect();
        assert_eq!(
            ports.len(),
            1,
            "one shared port across both instances: {reply}"
        );
    }
}
