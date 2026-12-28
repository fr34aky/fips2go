//! Shim configuration (JSON from Kotlin) → in-memory `fips::Config`.

use serde::{Deserialize, Serialize};

/// Configuration the Kotlin side sends to `start()` as JSON.
#[derive(Debug, Clone, Deserialize)]
pub struct ShimConfig {
    /// Node identity secret (nsec bech32 or hex). Made by
    /// [`generate_identity`] and kept on the Kotlin side.
    pub nsec: String,
    /// This node runs for a private session (fips-exit,
    /// docs/private-sessions.md): `nsec` is the session's, and nothing may
    /// tie it to the phone's lasting identity. Whatever else is asked for,
    /// [`Self::from_json`] turns off what would, so a setting of the app's
    /// that is passed on by mistake does no harm.
    #[serde(default)]
    pub private_session: bool,
    /// Static peers to connect to on start.
    #[serde(default)]
    pub peers: Vec<PeerEntry>,
    /// Exit node (npub) for internet traffic: IPv4 is carried over fips to
    /// it ([`crate::exit`]), IPv6 internet traffic is dropped. Absent or
    /// empty: the phone's own connection (the forwarder). Mesh traffic is
    /// unaffected either way.
    #[serde(default)]
    pub exit_node: Option<String>,
    /// Upstream resolvers for non-`.fips` DNS (host:port). All device DNS is
    /// routed to us while the VPN is up, so these carry the normal traffic.
    #[serde(default = "default_dns_upstreams")]
    pub dns_upstreams: Vec<String>,
    /// Enable Nostr rendezvous (relay discovery + NAT traversal).
    #[serde(default)]
    pub enable_nostr: bool,
    /// Open peer discovery over Nostr (fips `policy: open`): dial nodes that
    /// advertise in the app namespace, not only configured ones. Off by
    /// default. fips's own bounds are server-sized (a queue of 64, links up
    /// to `max_peers` = 128), so the shim ceilings the overlay pool at
    /// [`Self::nostr_discovery_max_peers`] — every link is a heartbeat every
    /// 20 s on a phone. Needs `enable_nostr`.
    #[serde(default)]
    pub nostr_discovery: bool,
    /// Ceiling on peers found by open discovery (queued, connecting or
    /// connected), see [`Self::nostr_discovery`]. `0` falls back to the
    /// default rather than "unlimited".
    #[serde(default = "default_nostr_discovery_max_peers")]
    pub nostr_discovery_max_peers: usize,
    /// Run the in-process FIPS DNS responder on `[::1]:5354` (the `.fips`
    /// half of the DNS proxy). On by default; the host test suite turns it
    /// off to avoid colliding with a daemon on the same machine.
    #[serde(default = "default_true")]
    pub enable_fips_dns: bool,
    /// Cap for the FMP encrypt/decrypt worker thread pools. Unset lets FIPS
    /// default to `available_parallelism()` (8+8 on a Pixel 9 Pro — far more
    /// than a phone needs and a needless battery/wakeup cost). The shim caps
    /// both pools to this before the node starts; `0` gives one encrypt worker
    /// and in-line decrypt on the rx_loop (fewest threads).
    #[serde(default = "default_worker_threads")]
    pub worker_threads: usize,
    /// Forward non-mesh (clearnet) traffic through the userspace stack so
    /// captured apps keep normal internet (the split-tunnel forwarder). On by
    /// default; the host tests disable it (no clearnet to forward).
    #[serde(default = "default_true")]
    pub forward_clearnet: bool,
    /// Relax node timers for mobile to cut CPU/radio wakeups: link heartbeat
    /// 10→20s, link-dead 30→60s. Heartbeat stays under the ~30s
    /// aggressive-NAT UDP timeout so mappings don't expire. fips's own tick is
    /// fixed at 1s (it relaxed that to 5s too, until fips removed the
    /// setting). On by default; pair with a battery-optimization exemption so
    /// Doze doesn't kill the service.
    #[serde(default = "default_true")]
    pub battery_saver: bool,
    /// mDNS LAN peer discovery. Off by default: the required MulticastLock
    /// disables the Wi-Fi chip's hardware multicast filtering, so every LAN
    /// multicast frame (Chromecast, SSDP, …) then wakes the CPU — a real
    /// battery cost on chatty networks. The Kotlin side only holds the lock
    /// while this is enabled AND the underlying network is Wi-Fi.
    #[serde(default)]
    pub enable_lan_mdns: bool,
    /// Bluetooth (BLE) as a transport: nodes in radio range find each other
    /// and link with no network at all. Off by default. The radio is the
    /// app's (`ble.rs`); this only adds the transport to the node, which
    /// then runs with or without a radio installed. Ignored (with a warning)
    /// in `fips_yaml` mode — declare `transports.ble` in the YAML instead.
    #[serde(default)]
    pub ble: bool,
    /// tracing filter, e.g. "info" or "fips=debug".
    #[serde(default)]
    pub log_level: Option<String>,
    /// Nostr relays (used for both advert and DM relays) when `enable_nostr`
    /// is set. Empty → FIPS built-in defaults.
    #[serde(default)]
    pub nostr_relays: Vec<String>,
    /// STUN servers for NAT traversal. Empty → FIPS built-in defaults.
    #[serde(default)]
    pub stun_servers: Vec<String>,
    /// UDP transport bind address (e.g. "0.0.0.0:2121"). Empty → ephemeral
    /// "0.0.0.0:0" (pure-client, no fixed inbound port).
    #[serde(default)]
    pub udp_bind: Option<String>,
    /// TCP transport bind address (e.g. "0.0.0.0:8443"). Empty → no TCP
    /// transport.
    #[serde(default)]
    pub tcp_bind: Option<String>,
    /// Stateful inbound firewall on the mesh→app TUN path (see
    /// `filter.rs`). Default ON: new inbound flows are denied unless their
    /// destination port is in [`Self::inbound_ports`]; replies to
    /// outbound-initiated flows always pass, and of ICMPv6 only echo
    /// requests, echo replies to an app's ping and errors about a recorded
    /// flow pass (the rest is dropped). fips itself needs no
    /// inbound TUN ports (the mesh protocol rides the UDP underlay), so the
    /// default allowlist is empty.
    #[serde(default = "default_true")]
    pub inbound_filter: bool,
    /// TCP/UDP destination ports open to unsolicited inbound mesh traffic.
    #[serde(default)]
    pub inbound_ports: Vec<u16>,
    /// FIPS Hotspot: the device joined a local-only secondary Wi-Fi network
    /// (SSID "!FIPS") and this is our interface address on it. Adds a second,
    /// dial-scoped UDP transport bound to that address on the SAME port as
    /// the main transport (both instances set `share_port`, which is what makes
    /// fips put SO_REUSEPORT/SO_REUSEADDR on BEFORE bind — by default it sets
    /// them after, and the second instance then fails with EADDRINUSE; Linux
    /// delivers unicast to the most-specific bound socket), so the
    /// single mDNS-advertised port works on every interface, and forces LAN
    /// mDNS on. The Kotlin side sets this while the hotspot network is up and
    /// `Network.bindSocket`s the matching fd in `protectFd`. Ignored (with a
    /// warning) in `fips_yaml` advanced mode — declare the instance in the
    /// YAML instead.
    #[serde(default)]
    pub hotspot: Option<HotspotConfig>,
    /// App-owned hosts file mapping readable names to npubs (`home npub1…`,
    /// one per line — the format of fips's `/etc/fips/hosts`), so covered
    /// apps can use `home.fips`. fips only reads its hardcoded system path,
    /// which an Android app cannot write, so the DNS proxy resolves these
    /// names itself (see `dns.rs`). The file is re-read when its mtime
    /// changes: an edit takes effect on the next query, no node restart.
    #[serde(default)]
    pub hosts_path: Option<String>,
    /// Where the node binds its control socket, the Unix socket the shim
    /// sends it commands through (`control.rs`): a file in the app's private
    /// directory. Unset, the engine picks one in the system's temporary
    /// directory, which an Android app cannot write to.
    #[serde(default)]
    pub control_path: Option<String>,
    /// The history of this phone's sessions through exits
    /// (`history.rs`): a file in the app's private directory, which the
    /// list of exits reads. Unset, none is kept.
    #[serde(default)]
    pub exit_history_path: Option<String>,
    /// Where it is kept which exits were used of late, and by which kind of
    /// key ([`crate::exitsused`]): read and written in a private session
    /// too, which is kept from an exit by it. Unset, nothing is kept.
    #[serde(default)]
    pub exits_used_path: Option<String>,
    /// Public domain names over fips (`names.rs`): the app-private pin file
    /// (`domain → server npub`, JSON, same schema as the desktop daemon's).
    /// Set = the feature is on; the file is created on the first verified
    /// binding. The DNS proxy then checks every non-`.fips` name for a
    /// binding before forwarding it — a name without one is forwarded
    /// exactly as before.
    #[serde(default)]
    pub names_pins_path: Option<String>,
    /// Keep a direct link to up to this many servers of pinned public
    /// domains (the most recently verified first), dialed from their Nostr
    /// adverts like a bootstrap. A domain's server is usually several hops
    /// away, and after a connect the mesh took up to 30 s to find one
    /// (Pixel 9 Pro, 2026-10-24) — past the 3.5 s lookup budget, so the app
    /// got the public address. A direct peer needs no discovery: its
    /// identity arrives with the handshake and the link is the route. Each
    /// costs one kept-alive link. 0 = off; needs `names_pins_path` and
    /// `enable_nostr`.
    #[serde(default = "default_names_server_peers")]
    pub names_server_peers: usize,
    /// Nostr relays reachable over the mesh (`ws://[fd…]:port`), asked for
    /// claims when the legacy DNS is unreachable. Empty: offline lookups
    /// resolve only pinned domains.
    #[serde(default)]
    pub names_mesh_relays: Vec<String>,
    /// Relays on the mesh asked for exit adverts (`ws://<npub>.fips[:port]`),
    /// besides `names_mesh_relays`: Settings → "Mesh relays for finding
    /// exits", which holds the relay exits publish to by default. Reached
    /// once the node is connected, and only for a search.
    #[serde(default)]
    pub exit_mesh_relays: Vec<String>,
    /// Offline, resolve a domain whose claim cannot be verified (no pin, no
    /// DNSSEC proof) — logged as UNVERIFIED on every use. Off by default.
    #[serde(default)]
    pub names_allow_unverified_offline: bool,
    /// Witnesses (npubs) whose attestations count offline for a domain with
    /// no pin and no proof (fips-pub-domains spec §3.2); nobody else's are
    /// fetched, and only from the mesh relays. Empty: attestations unused.
    #[serde(default)]
    pub names_witnesses: Vec<String>,
    /// How many of them must attest a server (*k*); 0 turns attestations
    /// off. Absent: the library default (2).
    #[serde(default)]
    pub names_attestation_threshold: Option<usize>,
    /// Validate the `_fips-dns` TXT record with DNSSEC and accept the DNSSEC
    /// proof carried in a claim (fips-pub-domains spec §4, §5.5). Off, the
    /// record is taken from plain DNS answers (one resolver's suffices,
    /// method `dns-single`) and a domain never seen resolves offline
    /// through witnesses alone. Absent: the library default (on).
    #[serde(default)]
    pub names_dnssec: Option<bool>,
    /// Advanced: a full `fips.yaml`. When non-empty it becomes the base
    /// `fips::Config` (all fips parameters — transports, node.*, rendezvous,
    /// dns, lookup, …); the shim then forces the non-negotiable Android bits
    /// (Keystore identity, app-owned TUN) and layers on the
    /// runtime knobs it owns. When empty, the structured fields above build the
    /// config programmatically.
    #[serde(default)]
    pub fips_yaml: Option<String>,
}

/// Resolve the main and hotspot bind addresses to a shared concrete port.
///
/// The main transport keeps its configured host; the hotspot instance binds
/// the interface address on the SAME port so the single mDNS-advertised port
/// is valid on every interface. When the configured port is 0 (the default
/// pure-client posture), a throwaway wildcard bind picks a free port. The
/// probe socket is dropped before fips binds, so there is a tiny window in
/// which another process could take the port; fips would then fail to start
/// that instance loudly. Returns `(main_bind, hotspot_bind, dial_prefix)`.
fn hotspot_binds(udp_bind: &str, hs: &HotspotConfig) -> Result<(String, String, String), String> {
    let addr: std::net::IpAddr = hs
        .addr
        .trim()
        .parse()
        .map_err(|e| format!("bad hotspot addr {:?}: {e}", hs.addr))?;
    let max_len: u8 = if addr.is_ipv4() { 32 } else { 128 };
    if hs.prefix_len > max_len {
        return Err(format!("bad hotspot prefix_len {}", hs.prefix_len));
    }
    let main: std::net::SocketAddr = udp_bind
        .parse()
        .map_err(|e| format!("bad udp_bind {udp_bind:?}: {e}"))?;
    let port = if main.port() != 0 {
        main.port()
    } else {
        std::net::UdpSocket::bind((main.ip(), 0))
            .and_then(|s| s.local_addr())
            .map(|a| a.port())
            .map_err(|e| format!("port probe: {e}"))?
    };
    let hotspot_bind = std::net::SocketAddr::new(addr, port).to_string();
    let main_bind = std::net::SocketAddr::new(main.ip(), port).to_string();
    let dial_prefix = format!("{}/{}", addr, hs.prefix_len);
    Ok((main_bind, hotspot_bind, dial_prefix))
}

/// Interface address on the joined FIPS Hotspot network (see
/// [`ShimConfig::hotspot`]).
#[derive(Debug, Clone, Deserialize)]
pub struct HotspotConfig {
    /// Our address on the hotspot link, e.g. "192.168.49.23".
    pub addr: String,
    /// On-link prefix length from `LinkProperties`, e.g. 24.
    pub prefix_len: u8,
    /// Not the FIPS Hotspot but the phone's own Wi-Fi, which has no
    /// internet and is sold on (docs/selling-internet.md, *Networks*).
    #[serde(default)]
    pub local: bool,
}

/// Resolve an npub to its `.fips` mesh address (pure computation). Returns
/// `(npub, address)`.
pub fn resolve_npub(npub: &str) -> Result<(String, String), String> {
    let peer = fips::fips_core::identity::PeerIdentity::from_npub(npub.trim())
        .map_err(|e| format!("invalid npub: {e}"))?;
    Ok((peer.npub(), peer.address().to_ipv6().to_string()))
}

#[derive(Debug, Clone, Deserialize)]
pub struct PeerEntry {
    /// Peer identity (npub bech32 or hex).
    pub npub: String,
    /// Transport endpoint, e.g. "203.0.113.7:21200".
    pub endpoint: String,
    /// Transport kind: "udp" (default) or "tcp".
    #[serde(default = "default_transport")]
    pub transport: String,
}

fn default_transport() -> String {
    "udp".to_string()
}

fn default_true() -> bool {
    true
}

/// Mobile default: one encrypt worker + one decrypt worker (2 threads vs the
/// ~16 `available_parallelism()` would spawn). Plenty for phone-scale mesh
/// traffic and much lighter on battery.
fn default_worker_threads() -> usize {
    1
}

fn default_names_server_peers() -> usize {
    2
}

/// Three open-discovery links on top of the configured bootstraps: enough
/// that the mesh is reachable when every bootstrap is down, small enough
/// that the heartbeats do not show on the battery graph.
fn default_nostr_discovery_max_peers() -> usize {
    3
}

fn default_dns_upstreams() -> Vec<String> {
    vec!["1.1.1.1:53".to_string(), "9.9.9.9:53".to_string()]
}

/// Identity triple handed to Kotlin (it persists `nsec`, shows `npub`, and
/// uses `address` for `VpnService.Builder.addAddress`/`addDnsServer`).
#[derive(Debug, Serialize)]
pub struct IdentityInfo {
    pub nsec: String,
    pub npub: String,
    pub address: String,
    /// The node's inner IPv4 address ([`crate::exit::inner_ipv4`]): the
    /// tunnel's IPv4 address, so an exit node sees the source it expects.
    pub inner_ipv4: String,
}

/// Bluetooth links a phone holds at once (`ShimConfig::ble`).
pub const BLE_MAX_CONNECTIONS: usize = 3;

/// The node identity of a secret key (nsec bech32 or hex). Never makes one:
/// a key that is empty or only white space is an error, as anything else
/// that is not a key is. It used to make one then, so a restore that
/// Kotlin's guard took for a key and `trim` for white space (U+0085), or a
/// Java string JNI could not read (it arrives empty), offered a new
/// identity as the one restored. [`generate_identity`] makes one.
pub fn derive_identity(nsec: &str) -> Result<IdentityInfo, String> {
    identity_of(nsec).map(|identity| identity_info(&identity))
}

/// The identity of a secret key, as [`derive_identity`] reads it.
fn identity_of(nsec: &str) -> Result<fips::Identity, String> {
    let nsec = nsec.trim();
    if nsec.is_empty() {
        return Err("no key".to_string());
    }
    fips::Identity::from_secret_str(nsec).map_err(|e| format!("invalid nsec: {e}"))
}

/// A new node identity, with a new secret key.
pub fn generate_identity() -> IdentityInfo {
    identity_info(&fips::Identity::generate())
}

fn identity_info(identity: &fips::Identity) -> IdentityInfo {
    IdentityInfo {
        nsec: fips::fips_core::identity::encode_nsec(&identity.keypair().secret_key()),
        npub: identity.npub(),
        address: identity.address().to_ipv6().to_string(),
        inner_ipv4: crate::exit::inner_ipv4(identity.address().as_bytes()).to_string(),
    }
}

impl ShimConfig {
    pub fn from_json(json: &str) -> Result<Self, String> {
        let config: Self = serde_json::from_str(json).map_err(|e| format!("config parse: {e}"))?;
        if config.private_session { config.of_a_private_session() } else { Ok(config) }
    }

    /// This config with nothing in it that makes a session's key known, or
    /// known to belong to the phone:
    ///
    /// - Nostr off altogether, and not its advert alone: fips publishes the
    ///   list of its inbox relays under the npub all the same. No discovery
    ///   on the local network or by Bluetooth either. So the node is on the
    ///   mesh by its static peers alone.
    /// - Never linked to its exit: a peer has the phone's IP address, and an
    ///   exit that has it knows which sessions are one user's.
    /// - None of the user's own names, pins, history and open ports, which
    ///   are the lasting identity's.
    /// - Without an exit, no internet for the apps, rather than by the
    ///   phone's own connection.
    fn of_a_private_session(mut self) -> Result<Self, String> {
        if self.fips_yaml.as_deref().is_some_and(|yaml| !yaml.trim().is_empty()) {
            return Err("a private session does not run on a fips.yaml".into());
        }
        self.exit_node = self.exit_node.filter(|exit| !exit.trim().is_empty());
        if let Some(exit) = &self.exit_node {
            let (exit, _) = resolve_npub(exit).map_err(|e| format!("exit node: {e}"))?;
            // Compared as keys: a peer may be given in hex.
            self.peers.retain(|peer| resolve_npub(&peer.npub).is_ok_and(|(npub, _)| npub != exit));
        } else {
            self.forward_clearnet = false;
            self.dns_upstreams.clear();
        }
        if self.peers.is_empty() {
            return Err("a private session needs a peer that is not its exit".into());
        }
        self.enable_nostr = false;
        self.nostr_discovery = false;
        self.nostr_relays.clear();
        self.enable_lan_mdns = false;
        self.ble = false;
        self.hotspot = None;
        self.udp_bind = None;
        self.tcp_bind = None;
        self.inbound_filter = true;
        self.inbound_ports.clear();
        self.hosts_path = None;
        self.exit_history_path = None;
        self.names_pins_path = None;
        self.names_mesh_relays.clear();
        self.names_witnesses.clear();
        self.exit_mesh_relays.clear();
        Ok(self)
    }

    /// The node's identity, from the key in the Keystore. fips takes it
    /// beside its configuration (`Node::with_identity`), not in it: the
    /// configuration has no key of its own any more, and a node made
    /// without one would run with a new key at every start.
    pub fn identity(&self) -> Result<fips::Identity, String> {
        identity_of(&self.nsec)
    }

    /// Build the in-memory `fips::Config` the same way `fips.yaml` would:
    /// one wildcard-ephemeral UDP transport, in-process DNS responder on
    /// `[::1]:5354`, app-owned TUN, no key files. The control socket is
    /// off here; the engine turns it on at a path of its choosing.
    pub fn to_fips_config(&self) -> Result<fips::Config, String> {
        self.to_fips_config_and_servers().map(|(config, _)| config)
    }

    /// [`Self::to_fips_config`], and the servers of pinned public domains
    /// it made peers of: they have no address of their own, and fips dials
    /// them from their Nostr adverts (the engine tells the log, `logbuf`).
    pub fn to_fips_config_and_servers(&self) -> Result<(fips::Config, Vec<String>), String> {
        let identity = derive_identity(&self.nsec)?;

        // Advanced mode: a full fips.yaml is the base; only force the Android
        // non-negotiables on top (structured fips fields are not applied).
        if let Some(yaml) = self
            .fips_yaml
            .as_ref()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            let mut config: fips::Config =
                serde_yaml::from_str(yaml).map_err(|e| format!("fips.yaml parse: {e}"))?;
            config.tun.enabled = true; // app-owned seam
            config.node.control.enabled = false; // no unix control socket
            if config.transports.udp.is_empty() {
                config.transports.udp =
                    fips::config::TransportInstances::Single(fips::config::UdpConfig {
                        bind_addr: Some("0.0.0.0:0".to_string()),
                        ..Default::default()
                    });
            }
            if self.hotspot.is_some() {
                tracing::warn!(
                    "hotspot overlay is ignored in fips_yaml mode — declare a dial-scoped \
                     UDP instance in the YAML instead"
                );
            }
            if self.ble {
                tracing::warn!(
                    "ble is ignored in fips_yaml mode — declare transports.ble in the YAML instead"
                );
            }
            if self.nostr_discovery {
                tracing::warn!(
                    "nostr_discovery is ignored in fips_yaml mode — set \
                     node.rendezvous.nostr.policy: open in the YAML instead"
                );
            }
            config
                .validate()
                .map_err(|e| format!("config validate: {e}"))?;
            return Ok((config, Vec::new()));
        }

        let mut config = fips::Config::new();
        let own_address = identity.address;
        let udp_bind = self
            .udp_bind
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "0.0.0.0:0".to_string());
        config.transports.udp = match &self.hotspot {
            None => fips::config::TransportInstances::Single(fips::config::UdpConfig {
                bind_addr: Some(udp_bind),
                ..Default::default()
            }),
            Some(hs) => {
                let (main_bind, hotspot_bind, dial_prefix) =
                    hotspot_binds(&udp_bind, hs).map_err(|e| format!("hotspot config: {e}"))?;
                tracing::info!(
                    main = %main_bind,
                    hotspot = %hotspot_bind,
                    prefix = %dial_prefix,
                    "FIPS Hotspot: second dial-scoped UDP transport"
                );
                let mut map = std::collections::HashMap::new();
                map.insert(
                    "main".to_string(),
                    fips::config::UdpConfig {
                        bind_addr: Some(main_bind),
                        // BOTH instances: whichever binds second is the one
                        // that needs the flags before its bind, and the start
                        // order is fips's business, not ours.
                        share_port: Some(true),
                        ..Default::default()
                    },
                );
                map.insert(
                    "hotspot".to_string(),
                    fips::config::UdpConfig {
                        bind_addr: Some(hotspot_bind),
                        dial_prefixes: Some(vec![dial_prefix]),
                        share_port: Some(true),
                        ..Default::default()
                    },
                );
                fips::config::TransportInstances::Named(map)
            }
        };
        if let Some(tcp) = self.tcp_bind.clone().filter(|s| !s.trim().is_empty()) {
            config.transports.tcp =
                fips::config::TransportInstances::Single(fips::config::TcpConfig {
                    bind_addr: Some(tcp),
                    ..Default::default()
                });
        }
        config.tun.enabled = true; // satisfied by the app-owned seam
        config.dns.enabled = self.enable_fips_dns; // in-process responder, [::1]:5354
        config.node.control.enabled = false;
        config.node.rendezvous.nostr.enabled = self.enable_nostr;
        if self.nostr_discovery && !self.enable_nostr {
            tracing::warn!("nostr_discovery needs enable_nostr; ignored");
        }
        if self.enable_nostr && self.nostr_discovery {
            let cap = match self.nostr_discovery_max_peers {
                0 => default_nostr_discovery_max_peers(),
                n => n,
            };
            let nostr = &mut config.node.rendezvous.nostr;
            nostr.policy = fips::config::NostrRendezvousPolicy::Open;
            // Both bounds: the queue can never hold more than the pool may
            // grow by, and the pool itself is ceilinged (fips fork knob).
            nostr.open_discovery_max_pending = cap;
            nostr.open_discovery_max_peers = cap;
            tracing::info!(max_peers = cap, "Nostr open peer discovery enabled");
        }
        // Joining a FIPS Hotspot without LAN discovery would be pointless, so
        // the hotspot overlay forces mDNS on for the duration of the join
        // (the Kotlin side holds the MulticastLock accordingly).
        if self.ble {
            config.transports.ble =
                fips::config::TransportInstances::Single(fips::config::BleConfig {
                    // A neighbour found by its advert is linked to: that is
                    // the point of looking. (fips's default is to link only
                    // to configured peers.)
                    auto_connect: Some(true),
                    // Every held link costs radio time for its keep-alives,
                    // connected to anything or not. fips's default is 7.
                    max_connections: Some(BLE_MAX_CONNECTIONS),
                    ..Default::default()
                });
            tracing::info!("Bluetooth transport enabled");
        }
        let lan_mdns = self.enable_lan_mdns || self.hotspot.is_some();
        config.node.rendezvous.lan.enabled = lan_mdns;
        if lan_mdns {
            // Keep the tunnel's own addresses out of the mDNS adverts:
            // the node's mesh ULA is an identity disclosure on the LAN, and
            // so, in part, is the tunnel's IPv4 address, which is derived
            // from it (`inner_ipv4`; unreachable from other hosts anyway).
            let own_addr: std::net::Ipv6Addr = own_address
                .parse()
                .map_err(|e| format!("own address unparseable: {e}"))?;
            config.node.rendezvous.lan.exclude_addrs = vec![
                own_addr.into(),
                crate::exit::inner_ipv4(&own_addr.octets()).into(),
            ];
            tracing::info!("LAN mDNS discovery enabled (tunnel addrs excluded)");
        }
        if !self.nostr_relays.is_empty() {
            config.node.rendezvous.nostr.advert_relays = self.nostr_relays.clone();
            config.node.rendezvous.nostr.dm_relays = self.nostr_relays.clone();
        }
        if !self.stun_servers.is_empty() {
            config.node.rendezvous.nostr.stun_servers = self.stun_servers.clone();
        }
        if self.battery_saver {
            // Fewer radio wakeups on mobile; heartbeat stays < the ~30s
            // aggressive-NAT UDP timeout so mappings don't expire. The node's
            // own tick is fixed at one second by fips (a link rekey must cut
            // over within one), so it is not ours to relax.
            config.node.heartbeat_interval_secs = 20;
            config.node.link_dead_timeout_secs = 60;
            tracing::info!(
                heartbeat_secs = config.node.heartbeat_interval_secs,
                link_dead_secs = config.node.link_dead_timeout_secs,
                "battery saver: relaxed node timers",
            );
        }
        for peer in &self.peers {
            let mut peer_config = fips::config::PeerConfig::new(
                peer.npub.clone(),
                peer.transport.clone(),
                peer.endpoint.clone(),
            );
            // The static address is still dialed first; the peer's Nostr
            // advert is appended as a fallback, so a bootstrap that moves to
            // a new IP or port is found again without a config change. fips
            // rejects `via_nostr` on a peer while Nostr is off, hence the tie.
            peer_config.via_nostr = self.enable_nostr;
            config.peers.push(peer_config);
        }
        let mut servers = Vec::new();
        if self.enable_nostr
            && let Some(pins) = self.names_pins_path.as_deref()
        {
            let configured: Vec<&str> = config.peers.iter().map(|p| p.npub.as_str()).collect();
            servers = pinned_servers(pins, self.names_server_peers, &identity.npub, &configured);
            if !servers.is_empty() {
                tracing::info!(servers = ?servers, "peering directly with the servers of pinned public domains");
            }
            for npub in &servers {
                // No address: fips dials the server from its Nostr advert
                // (allowed with `via_nostr`), as it re-finds a bootstrap.
                config.peers.push(fips::config::PeerConfig {
                    npub: npub.clone(),
                    via_nostr: true,
                    ..Default::default()
                });
            }
        }
        config
            .validate()
            .map_err(|e| format!("config validate: {e}"))?;
        Ok((config, servers))
    }

    /// Parsed upstream resolver addresses (invalid entries dropped with a log).
    pub fn upstream_addrs(&self) -> Vec<std::net::SocketAddr> {
        self.dns_upstreams
            .iter()
            .filter_map(|s| match s.parse() {
                Ok(addr) => Some(addr),
                Err(_) => {
                    tracing::warn!(upstream = %s, "ignoring unparseable DNS upstream");
                    None
                }
            })
            .collect()
    }
}

/// Up to `max` distinct servers of the domains pinned in `path`, the most
/// recently verified first (ties by key, so a restart picks the same set),
/// leaving out this node and peers configured already (compared by key, so
/// a peer given in hex is still recognised). Only pins verified by DNSSEC or
/// by several agreeing resolvers count: a single resolver's answer or
/// attestations are enough to resolve a name, not to keep a link to its
/// server — a hostile resolver could otherwise make its own node a
/// permanent peer of the phone. A pin file that cannot be read gives none:
/// the extra links are a convenience, never a reason not to start.
fn pinned_servers(path: &str, max: usize, own: &str, configured: &[&str]) -> Vec<String> {
    use pubdom_core::{Method, Npub, PinStore};
    if max == 0 {
        return Vec::new();
    }
    let mut pins = match pubdom_resolve::FilePinStore::open(path) {
        Ok(p) => p.list(),
        Err(e) => {
            tracing::warn!(error = %e, "pin file unreadable; no direct links to pinned servers");
            return Vec::new();
        }
    };
    pins.retain(|p| matches!(p.method, Method::Dnssec | Method::Dns));
    pins.sort_by(|a, b| {
        b.verified_at
            .cmp(&a.verified_at)
            .then_with(|| a.npub.to_string().cmp(&b.npub.to_string()))
    });
    let known: Vec<Npub> = configured
        .iter()
        .chain(std::iter::once(&own))
        .filter_map(|n| Npub::parse_any(n).ok())
        .collect();
    let mut out: Vec<Npub> = Vec::new();
    for pin in pins {
        if !known.contains(&pin.npub) && !out.contains(&pin.npub) {
            out.push(pin.npub);
        }
        if out.len() == max {
            break;
        }
    }
    out.iter().map(Npub::to_string).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The public-names knobs the app sends: absent means the library's
    /// defaults (no witnesses, k left to the resolver), present is taken
    /// as is — the JSON contract with `ConfigStore.buildConfigJson`.
    #[test]
    fn names_knobs_parse_absent_and_present() {
        let nsec = generate_identity().nsec;
        let base = format!(r#"{{"nsec": "{nsec}""#);
        let c = ShimConfig::from_json(&format!("{base}}}")).unwrap();
        assert!(c.names_pins_path.is_none());
        assert!(c.names_witnesses.is_empty());
        assert_eq!(c.names_attestation_threshold, None);
        assert_eq!(c.names_dnssec, None);
        let c = ShimConfig::from_json(&format!(
            r#"{base}, "names_pins_path": "/p/pins.json", "names_mesh_relays": ["ws://x.fips:80"],
                "names_witnesses": ["npub1abc", "not-an-npub"], "names_attestation_threshold": 1,
                "names_dnssec": false}}"#
        ))
        .unwrap();
        assert_eq!(c.names_dnssec, Some(false));
        assert_eq!(c.names_pins_path.as_deref(), Some("/p/pins.json"));
        assert_eq!(c.names_mesh_relays, vec!["ws://x.fips:80"]);
        assert!(c.exit_mesh_relays.is_empty());
        let exits = ShimConfig::from_json(&format!(r#"{base}, "exit_mesh_relays": ["ws://y.fips"]}}"#)).unwrap();
        assert_eq!(exits.exit_mesh_relays, vec!["ws://y.fips"]);
        assert!(exits.names_mesh_relays.is_empty());
        assert_eq!(
            c.names_witnesses.len(),
            2,
            "validated by names.rs, not here"
        );
        assert_eq!(c.names_attestation_threshold, Some(1));
    }

    #[test]
    fn identity_roundtrip() {
        let generated = generate_identity();
        let rederived = derive_identity(&generated.nsec).unwrap();
        assert_eq!(generated.npub, rederived.npub);
        assert_eq!(generated.address, rederived.address);
        assert_eq!(generated.inner_ipv4, rederived.inner_ipv4);
        assert!(generated.address.starts_with("fd"), "fips fd::/8 address");
        let padded = derive_identity(&format!(" \n{}\t", generated.nsec)).unwrap();
        assert_eq!(padded.npub, generated.npub, "a pasted key is trimmed");
    }

    /// Only `generate_identity` makes a key. Whatever is not a key is an
    /// error, white space of every kind included: Kotlin's `isBlank()` and
    /// Rust's `trim()` disagree on some (U+0085 is white space to Rust only),
    /// and a restore must never come back as a new identity. A config with
    /// no key does not start a node on a random one either.
    #[test]
    fn deriving_never_generates() {
        for key in ["", " ", "\n\t", "\u{85}", "\u{2028}\u{3000}", "nsec1", "not a key"] {
            assert!(derive_identity(key).is_err(), "{key:?} is not a key");
        }
        assert_ne!(generate_identity().npub, generate_identity().npub);
        let shim = ShimConfig::from_json(r#"{"nsec": ""}"#).unwrap();
        assert!(shim.to_fips_config().is_err(), "no key, no node");
    }

    /// Every configured peer follows its Nostr advert as a fallback once
    /// Nostr is on — and never while it is off, which fips's validation
    /// would reject.
    #[test]
    fn peers_follow_their_nostr_advert_when_nostr_is_on() {
        let nsec = generate_identity().nsec;
        let peer = generate_identity().npub;
        for (nostr, expect) in [(true, true), (false, false)] {
            let json = format!(
                r#"{{"nsec": "{nsec}", "enable_nostr": {nostr}, "enable_fips_dns": false,
                     "peers": [{{"npub": "{peer}", "endpoint": "boot.example:2121"}}]}}"#
            );
            let config = ShimConfig::from_json(&json)
                .unwrap()
                .to_fips_config()
                .unwrap();
            assert_eq!(config.peers.len(), 1);
            assert_eq!(config.peers[0].via_nostr, expect, "enable_nostr={nostr}");
        }
    }

    /// Servers of pinned public domains join the configured peers, dialed
    /// from their adverts: the most recently verified first, up to the
    /// knob, without this node, a peer configured already, or a server
    /// twice. Never without Nostr (fips rejects `via_nostr` then).
    #[test]
    fn pinned_servers_become_peers_found_by_their_adverts() {
        use pubdom_core::{Binding, Method, Npub, PinStore};
        let me = generate_identity();
        let boot = generate_identity().npub;
        let [a, b, c, weak] = std::array::from_fn(|_| generate_identity().npub);
        let dir = std::env::temp_dir().join(format!("pins-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("names-pins.json");
        {
            let store = pubdom_resolve::FilePinStore::open(&path).unwrap();
            for (domain, npub, at, method) in [
                ("old.example", &c, 10, Method::Dns),
                ("new.example", &a, 30, Method::Dnssec),
                ("also-a.example", &a, 25, Method::Dnssec),
                ("mid.example", &b, 20, Method::Dnssec),
                ("boot.example", &boot, 40, Method::Dnssec),
                ("me.example", &me.npub, 50, Method::Dnssec),
                // The newest, but one resolver's word: no link for it.
                ("weak.example", &weak, 60, Method::DnsSingle),
            ] {
                store.put(Binding {
                    domain: domain.into(),
                    npub: Npub::parse(npub).unwrap(),
                    port: 5355,
                    method,
                    verified_at: at,
                });
            }
        }
        let build = |nostr: bool, extra: &str| {
            let json = format!(
                r#"{{"nsec": "{}", "enable_nostr": {nostr}, "enable_fips_dns": false,
                     "peers": [{{"npub": "{boot}", "endpoint": "boot.example:2121"}}],
                     "names_pins_path": "{}"{extra}}}"#,
                me.nsec,
                path.display()
            );
            ShimConfig::from_json(&json).unwrap().to_fips_config_and_servers().unwrap()
        };

        let (config, servers) = build(true, "");
        let npubs: Vec<&str> = config.peers.iter().map(|p| p.npub.as_str()).collect();
        assert_eq!(npubs, [boot.as_str(), a.as_str(), b.as_str()], "newest two, deduplicated");
        for server in &config.peers[1..] {
            assert!(server.addresses.is_empty() && server.via_nostr, "{server:?}");
        }
        // What the engine tells the log: those servers, not the bootstrap.
        assert_eq!(servers, [a.clone(), b.clone()]);
        assert_eq!(build(true, r#", "names_server_peers": 0"#).0.peers.len(), 1, "off");
        assert!(build(true, r#", "names_server_peers": 0"#).1.is_empty());
        assert_eq!(build(true, r#", "names_server_peers": 9"#).0.peers.len(), 4, "all three");
        assert_eq!(build(false, "").0.peers.len(), 1, "no Nostr, no advert to dial from");
        assert!(build(false, "").1.is_empty());
        // A configured peer given in hex is the same key as its pin.
        let a_hex = Npub::parse(&a).unwrap().to_hex();
        let picked = pinned_servers(path.to_str().unwrap(), 9, &me.npub, &[a_hex.as_str()]);
        assert_eq!(picked, [boot.clone(), b.clone(), c.clone()], "newest first, a and weak left out");
        assert!(!picked.contains(&a), "the hex peer's pin is left out");
        assert!(!picked.contains(&weak), "a single resolver's pin is left out");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The discovery toggle flips fips to `policy: open` with BOTH bounds
    /// set to the phone-sized cap; off (the default) leaves fips's
    /// `configured_only` policy and its server-sized bounds untouched.
    #[test]
    fn nostr_discovery_toggle_sets_open_policy_with_a_capped_pool() {
        use fips::config::NostrRendezvousPolicy;
        let nsec = generate_identity().nsec;
        let build = |nostr: bool, extra: &str| {
            let json = format!(
                r#"{{"nsec": "{nsec}", "enable_nostr": {nostr}, "enable_fips_dns": false{extra}}}"#
            );
            let config = ShimConfig::from_json(&json)
                .unwrap()
                .to_fips_config()
                .unwrap();
            config.node.rendezvous.nostr
        };
        let off = build(true, "");
        assert_eq!(off.policy, NostrRendezvousPolicy::ConfiguredOnly);
        assert_eq!(off.open_discovery_max_peers, 0);
        let server_sized =
            fips::config::NostrRendezvousConfig::default().open_discovery_max_pending;
        assert_eq!(
            off.open_discovery_max_pending, server_sized,
            "fips's own queue bound kept"
        );

        let on = build(true, r#", "nostr_discovery": true"#);
        assert_eq!(on.policy, NostrRendezvousPolicy::Open);
        assert_eq!(on.open_discovery_max_peers, 3);
        assert_eq!(on.open_discovery_max_pending, 3);

        let five = build(
            true,
            r#", "nostr_discovery": true, "nostr_discovery_max_peers": 5"#,
        );
        assert_eq!(five.open_discovery_max_peers, 5);
        let zero = build(
            true,
            r#", "nostr_discovery": true, "nostr_discovery_max_peers": 0"#,
        );
        assert_eq!(zero.open_discovery_max_peers, 3, "0 is not unlimited");

        // Without Nostr there is nothing to discover through: inert.
        let no_nostr = build(false, r#", "nostr_discovery": true"#);
        assert_eq!(no_nostr.policy, NostrRendezvousPolicy::ConfiguredOnly);
        assert_eq!(no_nostr.open_discovery_max_peers, 0);
        assert_eq!(no_nostr.open_discovery_max_pending, server_sized);
    }

    /// Everything on, as the app might pass it on by mistake: nothing of it
    /// is left in a private session's node.
    #[test]
    fn a_private_session_has_nothing_that_makes_it_known() {
        let (session, exit, peer) = (generate_identity(), generate_identity(), generate_identity());
        let json = |exit_node: Option<&str>, peers: &[&str]| {
            let peers: Vec<_> =
                peers.iter().map(|npub| serde_json::json!({ "npub": npub, "endpoint": "192.0.2.1:2121" })).collect();
            serde_json::json!({
                "nsec": session.nsec, "private_session": true, "exit_node": exit_node, "peers": peers,
                "enable_nostr": true, "nostr_discovery": true, "nostr_relays": ["wss://relay.example"],
                "enable_lan_mdns": true, "ble": true, "hotspot": { "addr": "192.168.49.23", "prefix_len": 24 },
                "udp_bind": "0.0.0.0:2121", "tcp_bind": "0.0.0.0:2121",
                "inbound_filter": false, "inbound_ports": [22], "hosts_path": "/hosts",
                "exit_history_path": "/history", "names_pins_path": "/pins",
                "names_mesh_relays": ["ws://a.fips"], "names_witnesses": [peer.npub],
                "exit_mesh_relays": ["ws://a.fips"],
            })
            .to_string()
        };
        let shim = ShimConfig::from_json(&json(Some(&exit.npub), &[&exit.npub, &peer.npub])).unwrap();
        assert_eq!(shim.peers.iter().map(|p| &p.npub).collect::<Vec<_>>(), [&peer.npub], "not the exit");
        assert!(shim.forward_clearnet && !shim.dns_upstreams.is_empty(), "by the exit");
        assert!(shim.inbound_filter && shim.inbound_ports.is_empty());
        assert!(shim.hosts_path.is_none() && shim.exit_history_path.is_none() && shim.names_pins_path.is_none());
        assert!(shim.names_mesh_relays.is_empty() && shim.names_witnesses.is_empty() && shim.exit_mesh_relays.is_empty());
        let fips = shim.to_fips_config().unwrap();
        assert!(!fips.node.rendezvous.nostr.enabled && !fips.node.rendezvous.lan.enabled);
        assert!(fips.transports.ble.is_empty() && fips.transports.tcp.is_empty());
        assert!(fips.peers.iter().all(|p| !p.via_nostr));

        // The exit's key in hex is the exit all the same.
        let hex: String = fips::fips_core::identity::PeerIdentity::from_npub(&exit.npub)
            .unwrap()
            .pubkey()
            .serialize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        for peers in [vec![], vec![exit.npub.as_str()], vec![hex.as_str()]] {
            let why = ShimConfig::from_json(&json(Some(&exit.npub), &peers)).unwrap_err();
            assert!(why.contains("not its exit"), "{why}");
        }
        // No exit, no internet: not by the phone's own connection.
        for none in [None, Some(" ")] {
            let shim = ShimConfig::from_json(&json(none, &[&peer.npub])).unwrap();
            assert!(!shim.forward_clearnet && shim.dns_upstreams.is_empty() && shim.exit_node.is_none());
        }
        let yaml = json(None, &[&peer.npub]).replacen('{', r#"{"fips_yaml":"node: {}","#, 1);
        assert!(ShimConfig::from_json(&yaml).unwrap_err().contains("fips.yaml"));
    }

    #[test]
    fn config_builds_and_validates() {
        let json = r#"{
            "nsec": "",
            "peers": [{"npub": "", "endpoint": "192.0.2.1:21200"}],
            "enable_nostr": false
        }"#;
        // Empty npub is invalid — validate must reject it.
        let shim = {
            let mut c = ShimConfig::from_json(json).unwrap();
            let id = generate_identity();
            c.nsec = id.nsec.clone();
            c.peers[0].npub = generate_identity().npub;
            c
        };
        let config = shim.to_fips_config().unwrap();
        assert!(config.dns.enabled);
        assert!(!config.node.control.enabled);
        assert_eq!(config.peers.len(), 1);
        assert_eq!(shim.upstream_addrs().len(), 2, "default upstreams parse");
        assert_eq!(shim.worker_threads, 1, "mobile worker cap defaults to 1");
        assert!(!config.node.rendezvous.lan.enabled, "mDNS defaults off");
    }

    /// `ble` adds one Bluetooth transport that links to what it finds and
    /// holds few links; without the knob there is none.
    #[test]
    fn ble_knob_adds_the_transport() {
        let id = generate_identity();
        let config = |ble: bool| {
            let json = format!(r#"{{ "nsec": "{}", "ble": {ble} }}"#, id.nsec);
            ShimConfig::from_json(&json)
                .unwrap()
                .to_fips_config()
                .unwrap()
        };
        assert!(config(false).transports.ble.is_empty());
        let on = config(true);
        assert_eq!(on.transports.ble.len(), 1);
        let (_, ble) = on.transports.ble.iter().next().unwrap();
        assert!(ble.auto_connect() && ble.scan() && ble.advertise() && ble.accept_connections());
        assert_eq!(ble.max_connections(), BLE_MAX_CONNECTIONS);
        assert_eq!(on.transports.udp.len(), 1, "UDP is still there");
    }

    /// `enable_lan_mdns` flips the fips knob and excludes both tunnel
    /// addresses (the node's own mesh ULA and the clearnet-source IPv4)
    /// from the mDNS adverts.
    #[test]
    fn lan_mdns_knob_excludes_tunnel_addrs() {
        let id = generate_identity();
        let json = format!(r#"{{ "nsec": "{}", "enable_lan_mdns": true }}"#, id.nsec);
        let config = ShimConfig::from_json(&json)
            .unwrap()
            .to_fips_config()
            .unwrap();
        assert!(config.node.rendezvous.lan.enabled);
        let excl = &config.node.rendezvous.lan.exclude_addrs;
        assert_eq!(excl.len(), 2);
        assert!(excl.contains(&id.address.parse().unwrap()), "own mesh ULA");
        assert!(excl.contains(&id.inner_ipv4.parse().unwrap()), "the tunnel's IPv4");
    }

    #[test]
    fn worker_threads_override_parses() {
        let shim = ShimConfig::from_json(r#"{"nsec": "", "worker_threads": 3}"#).unwrap();
        assert_eq!(shim.worker_threads, 3);
    }

    /// The hotspot overlay yields two named UDP instances sharing one
    /// concrete port — "main" on the configured wildcard host, "hotspot"
    /// dial-scoped to the link prefix — and forces LAN mDNS on.
    #[test]
    fn hotspot_overlay_builds_two_instances_on_shared_port() {
        let id = generate_identity();
        let json = format!(
            r#"{{ "nsec": "{}", "hotspot": {{ "addr": "192.168.49.23", "prefix_len": 24 }} }}"#,
            id.nsec
        );
        let config = ShimConfig::from_json(&json)
            .unwrap()
            .to_fips_config()
            .unwrap();

        let instances: std::collections::HashMap<_, _> = config
            .transports
            .udp
            .iter()
            .map(|(name, cfg)| (name.unwrap_or("").to_string(), cfg.clone()))
            .collect();
        assert_eq!(instances.len(), 2);

        let main: std::net::SocketAddr = instances["main"].bind_addr().parse().unwrap();
        let hotspot: std::net::SocketAddr = instances["hotspot"].bind_addr().parse().unwrap();
        assert!(main.ip().is_unspecified(), "main stays wildcard");
        assert_eq!(
            hotspot.ip(),
            "192.168.49.23".parse::<std::net::IpAddr>().unwrap()
        );
        assert_ne!(main.port(), 0, "shared port must be concrete");
        assert_eq!(
            main.port(),
            hotspot.port(),
            "one mDNS-advertised port for all interfaces"
        );

        assert_eq!(instances["hotspot"].dial_prefixes(), ["192.168.49.23/24"]);
        assert!(instances["main"].dial_prefixes().is_empty());
        // Without it on BOTH, the second bind fails with EADDRINUSE and the
        // node starts degraded (engine::tests has the end-to-end check).
        assert!(
            instances["main"].share_port(),
            "main must opt in to sharing"
        );
        assert!(
            instances["hotspot"].share_port(),
            "hotspot must opt in to sharing"
        );
        assert!(
            config.node.rendezvous.lan.enabled,
            "hotspot forces LAN mDNS"
        );
    }

    /// An explicit udp_bind port is adopted verbatim by both instances.
    #[test]
    fn hotspot_overlay_respects_explicit_port() {
        let id = generate_identity();
        let json = format!(
            r#"{{ "nsec": "{}", "udp_bind": "0.0.0.0:21299",
                 "hotspot": {{ "addr": "10.20.30.40", "prefix_len": 16 }} }}"#,
            id.nsec
        );
        let config = ShimConfig::from_json(&json)
            .unwrap()
            .to_fips_config()
            .unwrap();
        for (_, cfg) in config.transports.udp.iter() {
            let addr: std::net::SocketAddr = cfg.bind_addr().parse().unwrap();
            assert_eq!(addr.port(), 21299);
        }
    }

    /// Malformed hotspot input errors out instead of silently dropping the
    /// second transport.
    #[test]
    fn hotspot_overlay_rejects_bad_addr() {
        let id = generate_identity();
        let json = format!(
            r#"{{ "nsec": "{}", "hotspot": {{ "addr": "not-an-ip", "prefix_len": 24 }} }}"#,
            id.nsec
        );
        let err = ShimConfig::from_json(&json)
            .unwrap()
            .to_fips_config()
            .unwrap_err();
        assert!(err.contains("hotspot"), "unexpected error: {err}");
    }
}
