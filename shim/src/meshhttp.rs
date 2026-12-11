//! In-process HTTP to a mesh node: a GET or a POST, one request on a
//! connection of its own. The "Mesh names" sync asks a node running fips-ui
//! this way (its `/api/hosts`, served on the node's fips0 address); a POST
//! is what a paid exit's payment service takes an order by.
//!
//! The app cannot simply open a socket to an `fd00::/8` address: with mesh
//! apps selected, fips2go's own UID is outside its tunnel (see
//! `FipsVpnService.establishTunnel` for why it must stay out), and a VPN
//! network refuses `bindSocket` from a UID it does not cover. So the request
//! never touches the kernel: a small userspace TCP stack (smoltcp) speaks
//! from the node's own address, its packets go through the node's
//! `TunPacketProcessor` exactly like an app's, and the pump's bridge hands
//! the replies back through [`Divert`] instead of writing them to the TUN.
//!
//! The same property fips-ui relies on holds here: FIPS delivers packets for
//! a node's fips0 address only to that node's npub, so the answer is genuine,
//! and the far side sees this node's address, i.e. its npub.

use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasher, Hasher};
use std::net::{Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use fips::{TunPacketAction, TunPacketProcessor};
use smoltcp::iface::{Config, Interface, SocketSet};
use smoltcp::phy::{self, DeviceCapabilities, Medium};
use smoltcp::socket::tcp;
use smoltcp::wire::{HardwareAddress, IpAddress, IpCidr};

/// Tunnel MTU (the smoltcp interface sends nothing bigger).
const MTU: usize = 1280;
/// Largest response body accepted. A fips-ui `/api/hosts` answer carries at
/// most 2000 names three times over (effective, local, synced): well under.
const MAX_BODY: usize = 4 << 20;
/// Largest request body sent. The longest thing a payment service reads is
/// a Cashu token of 24 KiB inside a little JSON.
const MAX_REQUEST_BODY: usize = 64 << 10;
/// Local ports for in-process flows: above Linux's ephemeral range
/// (32768–60999), so a kernel-chosen app port never shares a flow key.
const LOCAL_PORTS: std::ops::RangeInclusive<u16> = 61000..=65535;
/// ICMPv6 "destination unreachable" replies to our SYN before giving up.
/// The first can be a race (the identity registration and the SYN reach the
/// node on different channels), the node's SYN retransmits settle it.
const UNREACHABLE_LIMIT: usize = 3;

/// What the engine lends a request: the node's outbound pipeline and the
/// reply tap. Cloned out of the engine so no lock is held while fetching.
pub struct MeshLink {
    pub our_addr: Ipv6Addr,
    pub processor: TunPacketProcessor,
    pub outbound_tx: tokio::sync::mpsc::Sender<Vec<u8>>,
    pub divert: Arc<Divert>,
    /// The in-process `.fips` responder: asking it for `<npub>.fips` is what
    /// registers the destination's identity with the node.
    pub responder: SocketAddr,
    /// The engine's `running` flag. A rebind replaces the whole engine, and
    /// a request still holding this link would otherwise sit out its full
    /// timeout (the replies now reach the new engine's divert) and report
    /// the node as unreachable.
    pub running: Arc<AtomicBool>,
}

/// (remote address, remote port, local port) of an in-process TCP or UDP
/// flow (the two never share a key: local ports are handed out once).
type FlowKey = ([u8; 16], u16, u16);

/// Mesh→app packets that belong to an in-process flow, taken out of the
/// bridge before the inbound firewall and the TUN.
#[derive(Default)]
pub struct Divert {
    /// Fast path: the bridge skips parsing entirely while no flow is open.
    active: AtomicUsize,
    flows: Mutex<HashMap<FlowKey, Sender<Vec<u8>>>>,
}

impl Divert {
    /// Hand `packet` to its in-process flow; gives it back when it is not
    /// one (the caller then treats it as ordinary app traffic).
    pub fn claim(&self, packet: Vec<u8>) -> Option<Vec<u8>> {
        if self.active.load(Ordering::Relaxed) == 0 {
            return Some(packet);
        }
        let Some(key) = flow_key(&packet) else {
            return Some(packet);
        };
        let flows = self.flows.lock().unwrap();
        match flows.get(&key) {
            Some(tx) => {
                let _ = tx.send(packet);
                None
            }
            None => Some(packet),
        }
    }

    /// Open a flow on a free local port; it closes when the guard drops.
    pub(crate) fn open(self: &Arc<Self>, remote: Ipv6Addr, remote_port: u16) -> Option<FlowGuard> {
        let mut flows = self.flows.lock().unwrap();
        let span = (LOCAL_PORTS.end() - LOCAL_PORTS.start()) as u64 + 1;
        let first = random_u64() % span;
        for i in 0..span {
            let port = LOCAL_PORTS.start() + ((first + i) % span) as u16;
            let key = (remote.octets(), remote_port, port);
            if flows.contains_key(&key) {
                continue;
            }
            let (tx, rx) = std::sync::mpsc::channel();
            flows.insert(key, tx);
            self.active.fetch_add(1, Ordering::Relaxed);
            return Some(FlowGuard {
                divert: self.clone(),
                key,
                rx,
            });
        }
        None
    }
}

pub(crate) struct FlowGuard {
    divert: Arc<Divert>,
    pub(crate) key: FlowKey,
    pub(crate) rx: Receiver<Vec<u8>>,
}

impl FlowGuard {
    /// Hand the flow's packets to another thread (`meshtcp.rs`), keeping the
    /// guard — and with it the flow — where it is. The receiver then ends
    /// when the guard drops.
    pub(crate) fn take_rx(&mut self) -> Receiver<Vec<u8>> {
        std::mem::replace(&mut self.rx, std::sync::mpsc::channel().1)
    }
}

impl Drop for FlowGuard {
    fn drop(&mut self) {
        self.divert.flows.lock().unwrap().remove(&self.key);
        self.divert.active.fetch_sub(1, Ordering::Relaxed);
    }
}

/// The flow a mesh→app packet belongs to: a TCP segment or UDP datagram by
/// its ports (both carry them at the same offsets), an ICMPv6 echo reply by
/// its identifier (allocated from the same port range, remote port 0), or
/// an ICMPv6 destination unreachable by the packet it quotes (which we
/// sent, so the ports are swapped). No extension headers: the far side's
/// stack and the node send none on this path.
///
/// An unreachable counts only from the flow's remote, or from this node
/// itself (fips's own "no route" for a packet it cannot deliver is sent
/// from our address to our address). fips gives every packet from the mesh
/// its sender's address, so no other node can write either; without the
/// check, any node that guessed the ports could end the shim's requests
/// (the exit's DNS, the names sync, a purchase) with one packet.
fn flow_key(p: &[u8]) -> Option<FlowKey> {
    if p.len() < 44 || p[0] >> 4 != 6 {
        return None;
    }
    let addr = |b: &[u8]| -> [u8; 16] { b.try_into().unwrap() };
    let port = |b: &[u8]| u16::from_be_bytes([b[0], b[1]]);
    match p[6] {
        6 | 17 => Some((addr(&p[8..24]), port(&p[40..42]), port(&p[42..44]))),
        // Echo reply: type, code, checksum, identifier, sequence.
        58 if p[40] == 129 && p.len() >= 48 => Some((addr(&p[8..24]), 0, port(&p[44..46]))),
        // Destination unreachable: 8-byte ICMP header, then our packet.
        58 if p[40] == 1 && p.len() >= 48 + 44 && matches!(p[48 + 6], 6 | 17) => {
            let q = &p[48..];
            let (from, to) = (&p[8..24], &p[24..40]);
            let ours = q[8..24] == *to;
            (ours && (from == &q[24..40] || from == to))
                .then(|| (addr(&q[24..40]), port(&q[42..44]), port(&q[40..42])))
        }
        _ => None,
    }
}

pub(crate) fn is_icmp_unreachable(p: &[u8]) -> bool {
    p.len() > 40 && p[6] == 58 && p[40] == 1
}

/// Per-process random bits (std seeds `RandomState` from the OS once and
/// perturbs it per instance) — enough for a port pick and an ISN seed,
/// without `getrandom(2)`, which bionic only has from API 28.
pub(crate) fn random_u64() -> u64 {
    let mut h = std::hash::RandomState::new().build_hasher();
    h.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
    );
    h.finish()
}

/// Failure of a request. `unreachable` marks the cases where the node could
/// not be reached at all (no route, nothing listening, timeout) as opposed
/// to one that answered badly — the caller backs off differently.
/// `restarted`: the engine stopped or was rebuilt under the request — says
/// nothing about the far node; worth a prompt retry.
/// `sent`: some of the request had been handed to the connection when it
/// failed, so the far side may have read it and acted on it. `false` means
/// it cannot have: nothing of the request left this node. A POST that is
/// not safe to repeat is repeated only then.
#[derive(Debug)]
pub struct FetchError {
    pub message: String,
    pub unreachable: bool,
    pub restarted: bool,
    pub sent: bool,
}

impl FetchError {
    pub(crate) fn other(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            unreachable: false,
            restarted: false,
            sent: false,
        }
    }
    pub(crate) fn unreachable(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            unreachable: true,
            restarted: false,
            sent: false,
        }
    }
    pub(crate) fn restarted() -> Self {
        Self {
            message: "the node restarted during the request".into(),
            unreachable: false,
            restarted: true,
            sent: false,
        }
    }
    /// The same failure, of a request of which `sent` says whether any of
    /// it had gone.
    fn with_sent(mut self, sent: bool) -> Self {
        self.sent = sent;
        self
    }
}

/// What is asked. Nothing else is spoken here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
}

impl Method {
    /// `GET` or `POST`, as a caller across the JNI names it.
    pub fn named(name: &str) -> Option<Method> {
        match name {
            "GET" => Some(Method::Get),
            "POST" => Some(Method::Post),
            _ => None,
        }
    }

    fn word(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
        }
    }
}

#[derive(Debug)]
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

/// `GET http://[addr]:port<path>` over the mesh with the extra `headers`.
/// Blocking; the caller's thread runs the TCP stack.
pub fn get(
    link: &MeshLink,
    npub: &str,
    addr: Ipv6Addr,
    port: u16,
    path: &str,
    headers: &[(String, String)],
    timeout: Duration,
) -> Result<Response, FetchError> {
    request(
        link,
        Method::Get,
        npub,
        (addr, port),
        path,
        headers,
        &[],
        timeout,
    )
}

/// `method` `http://[addr]:port<path>` over the mesh with the extra
/// `headers`, and `body` if it is a POST. Blocking; the caller's thread runs
/// the TCP stack. See [`build_request`] for what a caller's headers can say.
#[allow(clippy::too_many_arguments)]
pub fn request(
    link: &MeshLink,
    method: Method,
    npub: &str,
    (addr, port): (Ipv6Addr, u16),
    path: &str,
    headers: &[(String, String)],
    body: &[u8],
    timeout: Duration,
) -> Result<Response, FetchError> {
    if body.len() > MAX_REQUEST_BODY {
        return Err(FetchError::other("request body too large"));
    }
    if method == Method::Get && !body.is_empty() {
        return Err(FetchError::other("a GET carries no body"));
    }
    if !sound_path(path) {
        return Err(FetchError::other("bad path"));
    }
    let request = build_request(method, addr, port, path, headers, body);
    let mut reply = Buffered::default();
    let sent = over_mesh(
        link,
        npub,
        (addr, port),
        &request,
        &mut reply,
        Patience::until(Instant::now() + timeout),
    )?;
    parse_response(&reply.0).map_err(|e| FetchError::other(e).with_sent(sent))
}

/// What a download got: the answer's status, and how many bytes of its body
/// went to the writer (none unless the status is 200).
#[derive(Debug)]
pub struct Downloaded {
    pub status: u16,
    pub bytes: u64,
}

/// `GET http://[addr]:port<path>` over the mesh with the extra `headers`,
/// its body written to `out` as it arrives — for a file too large to hold
/// in memory. Only a `200` answer's body is written, and at most `max`
/// bytes of it: one that says or sends more is refused. A chunked answer
/// is refused too; a file server says how long the file is. Blocking; the
/// caller's thread runs the TCP stack, and gives up as `patience` says.
#[allow(clippy::too_many_arguments)]
pub fn download<W: std::io::Write>(
    link: &MeshLink,
    npub: &str,
    (addr, port): (Ipv6Addr, u16),
    path: &str,
    headers: &[(String, String)],
    out: W,
    max: u64,
    patience: Patience,
) -> Result<Downloaded, FetchError> {
    if !sound_path(path) {
        return Err(FetchError::other("bad path"));
    }
    let request = build_request(Method::Get, addr, port, path, headers, &[]);
    let mut reply = Streamed::new(out, max);
    let sent = over_mesh(link, npub, (addr, port), &request, &mut reply, patience)?;
    reply.finish().map_err(|e| e.with_sent(sent))
}

/// When a request gives up: at `cap`, and, with a `stall`, as soon as
/// nothing has arrived for that long — what a long download needs, whose
/// length says nothing of how long it may take.
#[derive(Debug, Clone, Copy)]
pub struct Patience {
    pub cap: Instant,
    pub stall: Option<Duration>,
}

impl Patience {
    pub fn until(cap: Instant) -> Self {
        Self { cap, stall: None }
    }

    /// The deadline, for a request that last heard from the far side at
    /// `last` (its start, before it heard anything).
    fn deadline(&self, last: Instant) -> Instant {
        match self.stall {
            Some(stall) => self.cap.min(last + stall),
            None => self.cap,
        }
    }
}

/// `request` to `[addr]:port` from this node's address, read into `reply`.
/// Whether any of the request had gone, as a failure says too.
fn over_mesh<R: Reply>(
    link: &MeshLink,
    npub: &str,
    (addr, port): (Ipv6Addr, u16),
    request: &[u8],
    reply: &mut R,
    patience: Patience,
) -> Result<bool, FetchError> {
    if addr == link.our_addr {
        return Err(FetchError::other("that is this node's own address"));
    }
    register_identity(link.responder, npub);
    let flow = link
        .divert
        .open(addr, port)
        .ok_or_else(|| FetchError::other("no free local port"))?;
    let local_port = flow.key.2;
    let processor = link.processor.clone();
    let outbound = link.outbound_tx.clone();
    let egress = move |mut packet: Vec<u8>| -> Result<(), FetchError> {
        match processor.process(&mut packet) {
            TunPacketAction::Forward => outbound
                .blocking_send(packet)
                .map_err(|_| FetchError::restarted()),
            TunPacketAction::Hairpin => Err(FetchError::other("that is this node's own address")),
            TunPacketAction::Respond(_) => Err(FetchError::unreachable(format!(
                "the node refused to send to {addr}"
            ))),
            TunPacketAction::Drop => Ok(()),
        }
    };
    exchange_into(
        egress,
        &flow.rx,
        (link.our_addr, local_port),
        (addr, port),
        request,
        patience,
        &link.running,
        reply,
    )
}

/// The path is a word of the request line: one with anything in it that
/// would end the word or the line there is refused, not sent.
fn sound_path(path: &str) -> bool {
    path.starts_with('/') && path.bytes().all(|b| b.is_ascii_graphic())
}

/// Ask the local `.fips` responder for `<npub>.fips` and wait for its answer:
/// the responder registers the identity with the node before it replies, and
/// without it the node answers the SYN with "destination unreachable".
/// Best effort — the node may know the identity already.
pub(crate) fn register_identity(responder: SocketAddr, npub: &str) {
    let Ok(socket) = UdpSocket::bind(if responder.is_ipv6() {
        "[::1]:0"
    } else {
        "127.0.0.1:0"
    }) else {
        return;
    };
    let _ = socket.set_read_timeout(Some(Duration::from_secs(3)));
    let id = (random_u64() & 0xffff) as u16;
    if socket
        .send_to(&aaaa_query(id, &format!("{npub}.fips")), responder)
        .is_ok()
    {
        let mut buf = [0u8; 512];
        let _ = socket.recv(&mut buf);
    }
}

/// A minimal DNS query message: one AAAA/IN question, recursion desired.
pub(crate) fn aaaa_query(id: u16, name: &str) -> Vec<u8> {
    let mut q = Vec::with_capacity(name.len() + 18);
    q.extend_from_slice(&id.to_be_bytes());
    q.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in name.split('.').filter(|l| !l.is_empty()) {
        q.push(label.len().min(63) as u8);
        q.extend_from_slice(&label.as_bytes()[..label.len().min(63)]);
    }
    q.extend_from_slice(&[0, 0, 28, 0, 1]);
    q
}

/// The request as it goes out. The host is the address and port asked
/// unless the caller names another with a `Host` header: a service that
/// answers to its name only (a paid exit's, `<npub>.fips:<port>`) is asked
/// by it. JSON is what is accepted unless an `Accept` header says what
/// else. A POST says how long its body is, and that it is JSON unless the
/// caller says what else. What frames the request is not the caller's to
/// set: `Connection`, `Content-Length` and `Transfer-Encoding` are dropped,
/// and so is what would have the far side answer in more than one piece
/// (`Expect`, `Upgrade`, `TE`, `Trailer`): one answer is read here.
fn build_request(
    method: Method,
    addr: Ipv6Addr,
    port: u16,
    path: &str,
    headers: &[(String, String)],
    body: &[u8],
) -> Vec<u8> {
    // Header injection is the caller's own foot to shoot, but a stray
    // newline would silently corrupt the request: such headers are dropped.
    let sound = |(name, value): &&(String, String)| {
        !name.is_empty()
            && name.bytes().all(|b| b.is_ascii_graphic() && b != b':')
            && !value.chars().any(|c| c.is_control() && c != '\t')
    };
    let is = |name: &str, other: &str| name.eq_ignore_ascii_case(other);
    let said = |wanted: &str| {
        headers
            .iter()
            .filter(sound)
            .find(|(name, value)| is(name, wanted) && !value.trim().is_empty())
            .map(|(_, value)| value.trim().to_string())
    };
    let host = said("host").unwrap_or_else(|| format!("[{addr}]:{port}"));
    let accept = said("accept").unwrap_or_else(|| "application/json".into());
    let mut r = format!(
        "{} {path} HTTP/1.1\r\nHost: {host}\r\nAccept: {accept}\r\nConnection: close\r\n",
        method.word()
    );
    if method == Method::Post {
        let kind = said("content-type").unwrap_or_else(|| "application/json".into());
        r.push_str(&format!(
            "Content-Type: {kind}\r\nContent-Length: {}\r\n",
            body.len()
        ));
    }
    const OURS: [&str; 10] = [
        "host",
        "accept",
        "connection",
        "content-length",
        "transfer-encoding",
        "content-type",
        "expect",
        "upgrade",
        "te",
        "trailer",
    ];
    for (name, value) in headers.iter().filter(sound) {
        if OURS.iter().any(|ours| is(name, ours)) {
            continue;
        }
        r.push_str(&format!("{name}: {value}\r\n"));
    }
    r.push_str("\r\n");
    let mut r = r.into_bytes();
    r.extend_from_slice(body);
    r
}

/// smoltcp device: received packets queue in `rx`, transmitted ones go to
/// `egress` at once. The first egress failure is kept and ends the exchange.
/// Shared with `meshudp.rs`.
pub(crate) struct Device<E> {
    pub(crate) rx: VecDeque<Vec<u8>>,
    pub(crate) egress: E,
    pub(crate) failed: Option<FetchError>,
}

pub(crate) struct RxToken(Vec<u8>);
pub(crate) struct TxToken<'a, E>(&'a mut Device<E>);

impl phy::RxToken for RxToken {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.0)
    }
}

impl<E: FnMut(Vec<u8>) -> Result<(), FetchError>> phy::TxToken for TxToken<'_, E> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut packet = vec![0u8; len];
        let result = f(&mut packet);
        if self.0.failed.is_none()
            && let Err(e) = (self.0.egress)(packet)
        {
            self.0.failed = Some(e);
        }
        result
    }
}

impl<E: FnMut(Vec<u8>) -> Result<(), FetchError>> phy::Device for Device<E> {
    type RxToken<'a>
        = RxToken
    where
        Self: 'a;
    type TxToken<'a>
        = TxToken<'a, E>
    where
        Self: 'a;

    fn receive(
        &mut self,
        _: smoltcp::time::Instant,
    ) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        let packet = self.rx.pop_front()?;
        Some((RxToken(packet), TxToken(self)))
    }

    fn transmit(&mut self, _: smoltcp::time::Instant) -> Option<Self::TxToken<'_>> {
        Some(TxToken(self))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ip;
        caps.max_transmission_unit = MTU;
        caps
    }
}

/// What an answer is read into, as it arrives.
trait Reply {
    /// How much of the answer the connection holds before it is taken:
    /// the receive window, and with it how fast a far node can send.
    const WINDOW: usize = 64 * 1024;

    /// More of the answer. True once all of it is here.
    fn take(&mut self, bytes: &[u8]) -> Result<bool, FetchError>;
}

/// The whole answer in memory, up to [`MAX_BODY`] of body.
#[derive(Default)]
struct Buffered(Vec<u8>);

impl Reply for Buffered {
    fn take(&mut self, bytes: &[u8]) -> Result<bool, FetchError> {
        self.0.extend_from_slice(bytes);
        if self.0.len() > MAX_BODY {
            return Err(FetchError::other("response too large"));
        }
        Ok(is_complete(&self.0))
    }
}

/// The longest response head a download reads.
const MAX_HEAD: usize = 16 * 1024;

/// An answer whose body goes to a writer as it arrives ([`download`]).
struct Streamed<W> {
    /// The head, until all of it is here.
    head: Vec<u8>,
    status: Option<u16>,
    /// What `Content-Length` said, if it said.
    length: Option<u64>,
    bytes: u64,
    max: u64,
    out: W,
}

impl<W: std::io::Write> Streamed<W> {
    fn new(out: W, max: u64) -> Self {
        Self {
            head: Vec::new(),
            status: None,
            length: None,
            bytes: 0,
            max,
            out,
        }
    }

    fn body(&mut self, bytes: &[u8]) -> Result<bool, FetchError> {
        if self.status != Some(200) {
            return Ok(true); // nothing of it is wanted
        }
        // Past the length the head said, nothing is the body's.
        let bytes = match self.length {
            Some(length) => &bytes[..length.saturating_sub(self.bytes).min(bytes.len() as u64) as usize],
            None => bytes,
        };
        self.bytes += bytes.len() as u64;
        if self.bytes > self.max {
            return Err(FetchError::other(format!(
                "sent more than {} bytes",
                self.max
            )));
        }
        self.out
            .write_all(bytes)
            .map_err(|e| FetchError::other(format!("could not write the download: {e}")))?;
        Ok(self.length.is_some_and(|length| self.bytes >= length))
    }

    /// The download as it ended: a status, and for a 200 all of the body
    /// the head announced.
    fn finish(mut self) -> Result<Downloaded, FetchError> {
        let status = self.status.ok_or_else(|| {
            FetchError::other("no HTTP response (connection closed before the headers)")
        })?;
        if status == 200 {
            if self.length.is_some_and(|length| self.bytes < length) {
                return Err(FetchError::other("response body cut short"));
            }
            self.out
                .flush()
                .map_err(|e| FetchError::other(format!("could not write the download: {e}")))?;
        }
        Ok(Downloaded {
            status,
            bytes: self.bytes,
        })
    }
}

impl<W: std::io::Write> Reply for Streamed<W> {
    const WINDOW: usize = 256 * 1024;

    fn take(&mut self, bytes: &[u8]) -> Result<bool, FetchError> {
        if self.status.is_some() {
            return self.body(bytes);
        }
        self.head.extend_from_slice(bytes);
        let Some(end) = header_end(&self.head) else {
            if self.head.len() > MAX_HEAD {
                return Err(FetchError::other("response head too long"));
            }
            return Ok(false);
        };
        let head = String::from_utf8_lossy(&self.head[..end]).into_owned();
        let status = status_of(&head).ok_or_else(|| FetchError::other("not an HTTP response"))?;
        if status == 200 {
            if header_value(&head, "transfer-encoding").is_some() {
                return Err(FetchError::other(
                    "the answer is chunked; a file is taken only with its length",
                ));
            }
            self.length = match header_value(&head, "content-length") {
                Some(value) => Some(
                    value
                        .parse::<u64>()
                        .map_err(|_| FetchError::other("bad Content-Length"))?,
                ),
                None => None,
            };
            if let Some(length) = self.length.filter(|length| *length > self.max) {
                return Err(FetchError::other(format!(
                    "would send {length} bytes, more than {}",
                    self.max
                )));
            }
        }
        self.status = Some(status);
        let rest = self.head.split_off(end);
        self.body(&rest)
    }
}

/// The status of a response head.
fn status_of(head: &str) -> Option<u16> {
    head.lines()
        .next()
        .and_then(|l| l.strip_prefix("HTTP/1."))
        .and_then(|l| l.get(2..5))
        .and_then(|s| s.parse::<u16>().ok())
}

/// `request` from `local` to `remote`, the answer read whole into memory:
/// `rx` delivers the far side's packets, `egress` carries ours. A failure
/// says whether any of the request had gone ([`FetchError::sent`]).
#[cfg(test)]
fn exchange<E: FnMut(Vec<u8>) -> Result<(), FetchError>>(
    egress: E,
    rx: &Receiver<Vec<u8>>,
    local: (Ipv6Addr, u16),
    remote: (Ipv6Addr, u16),
    request: &[u8],
    deadline: Instant,
    alive: &AtomicBool,
) -> Result<Response, FetchError> {
    let mut reply = Buffered::default();
    let sent = exchange_into(
        egress,
        rx,
        local,
        remote,
        request,
        Patience::until(deadline),
        alive,
        &mut reply,
    )?;
    parse_response(&reply.0).map_err(|e| FetchError::other(e).with_sent(sent))
}

/// `request` from `local` to `remote`, the answer read into `reply`.
/// Whether any of the request had gone ([`FetchError::sent`]), as a failure
/// says too.
#[allow(clippy::too_many_arguments)]
fn exchange_into<E: FnMut(Vec<u8>) -> Result<(), FetchError>, R: Reply>(
    egress: E,
    rx: &Receiver<Vec<u8>>,
    local: (Ipv6Addr, u16),
    remote: (Ipv6Addr, u16),
    request: &[u8],
    patience: Patience,
    alive: &AtomicBool,
    reply: &mut R,
) -> Result<bool, FetchError> {
    let mut sent = 0;
    exchange_counting(
        egress, rx, local, remote, request, patience, alive, reply, &mut sent,
    )
    .map(|()| sent > 0)
    .map_err(|e| e.with_sent(sent > 0))
}

/// [`exchange_into`], counting in `sent` how much of the request was
/// handed to the connection: from the first byte on, the far side may have
/// it.
#[allow(clippy::too_many_arguments)]
fn exchange_counting<E: FnMut(Vec<u8>) -> Result<(), FetchError>, R: Reply>(
    egress: E,
    rx: &Receiver<Vec<u8>>,
    local: (Ipv6Addr, u16),
    remote: (Ipv6Addr, u16),
    request: &[u8],
    patience: Patience,
    alive: &AtomicBool,
    reply: &mut R,
    sent: &mut usize,
) -> Result<(), FetchError> {
    let start = Instant::now();
    let now = || smoltcp::time::Instant::from_millis(start.elapsed().as_millis() as i64);
    let mut device = Device {
        rx: VecDeque::new(),
        egress,
        failed: None,
    };
    let mut config = Config::new(HardwareAddress::Ip);
    config.random_seed = random_u64();
    let mut iface = Interface::new(config, &mut device, now());
    // The whole mesh prefix on-link: Medium::Ip needs no neighbour discovery.
    iface.update_ip_addrs(|addrs| {
        let _ = addrs.push(IpCidr::new(IpAddress::Ipv6(local.0), 8));
    });
    let socket = tcp::Socket::new(
        tcp::SocketBuffer::new(vec![0; R::WINDOW]),
        tcp::SocketBuffer::new(vec![0; 8 * 1024]),
    );
    let mut sockets = SocketSet::new(Vec::new());
    let handle = sockets.add(socket);
    sockets
        .get_mut::<tcp::Socket>(handle)
        .connect(
            iface.context(),
            (IpAddress::Ipv6(remote.0), remote.1),
            local.1,
        )
        .map_err(|e| FetchError::other(format!("connect: {e}")))?;

    let where_ = format!("[{}]:{}", remote.0, remote.1);
    let mut established = false;
    let mut unreachable = 0;
    let mut complete = false;
    let mut heard = Instant::now();
    let mut buf = vec![0u8; 16 * 1024];

    loop {
        if !alive.load(Ordering::Relaxed) {
            return Err(FetchError::restarted());
        }
        iface.poll(now(), &mut device, &mut sockets);
        if let Some(e) = device.failed.take() {
            return Err(e);
        }
        let socket = sockets.get_mut::<tcp::Socket>(handle);
        if socket.is_active() && socket.state() != tcp::State::SynSent {
            established = true;
        }
        if *sent < request.len() && socket.can_send() {
            *sent += socket.send_slice(&request[*sent..]).unwrap_or(0);
        }
        while !complete && socket.can_recv() {
            let n = socket.recv_slice(&mut buf).unwrap_or(0);
            if n == 0 {
                break;
            }
            heard = Instant::now();
            match reply.take(&buf[..n]) {
                Ok(done) => complete = done,
                Err(e) => {
                    socket.abort();
                    return Err(e);
                }
            }
        }
        // Done: the server closed (Connection: close), or said how long its
        // body is and all of it is here.
        if established && (!socket.may_recv() || complete) {
            socket.close();
            iface.poll(now(), &mut device, &mut sockets); // our FIN, best effort
            return Ok(());
        }
        if !socket.is_open() {
            return Err(if established {
                FetchError::other(format!("{where_} closed the connection early"))
            } else {
                FetchError::unreachable(format!(
                    "{where_} refused the connection (nothing listening on that port?)"
                ))
            });
        }

        let left = patience
            .deadline(heard)
            .saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(FetchError::unreachable(if established {
                format!("{where_} did not finish answering in time")
            } else if unreachable > 0 {
                format!("no route to {where_} over the mesh")
            } else {
                format!("{where_} did not answer (is the node online?)")
            }));
        }
        let wait = iface
            .poll_delay(now(), &sockets)
            .map(|d| Duration::from_micros(d.total_micros()))
            .unwrap_or(Duration::from_millis(100))
            .min(Duration::from_millis(100))
            .min(left);
        let mut handle_packet = |packet: Vec<u8>| {
            if is_icmp_unreachable(&packet) {
                unreachable += 1;
            } else {
                device.rx.push_back(packet);
            }
        };
        match rx.recv_timeout(wait) {
            Ok(packet) => {
                handle_packet(packet);
                while let Ok(packet) = rx.try_recv() {
                    handle_packet(packet);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Err(FetchError::restarted()),
        }
        if unreachable >= UNREACHABLE_LIMIT && !established {
            return Err(FetchError::unreachable(format!(
                "no route to {where_} over the mesh (the node does not know a path to it)"
            )));
        }
    }
}

/// Header block end, if present.
fn header_end(data: &[u8]) -> Option<usize> {
    data.windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| i + 4)
}

fn header_value<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().skip(1).find_map(|line| {
        let (k, v) = line.split_once(':')?;
        k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

/// A `Content-Length` response whose body has fully arrived.
fn is_complete(data: &[u8]) -> bool {
    let Some(end) = header_end(data) else {
        return false;
    };
    let head = String::from_utf8_lossy(&data[..end]);
    header_value(&head, "content-length")
        .and_then(|v| v.parse::<usize>().ok())
        .is_some_and(|len| data.len() >= end + len)
}

fn parse_response(data: &[u8]) -> Result<Response, String> {
    let end = header_end(data).ok_or("no HTTP response (connection closed before the headers)")?;
    let head = String::from_utf8_lossy(&data[..end]);
    let status = status_of(&head).ok_or("not an HTTP response")?;
    let raw = &data[end..];
    let chunked = header_value(&head, "transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));
    let body = if chunked {
        dechunk(raw)?
    } else if let Some(len) = header_value(&head, "content-length").and_then(|v| v.parse().ok()) {
        raw.get(..len).ok_or("response body cut short")?.to_vec()
    } else {
        raw.to_vec()
    };
    Ok(Response { status, body })
}

fn dechunk(mut raw: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let line_end = raw
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or("chunked body cut short")?;
        let size_str = String::from_utf8_lossy(&raw[..line_end]);
        let size_str = size_str.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_str, 16).map_err(|_| "bad chunk size")?;
        raw = &raw[line_end + 2..];
        if size == 0 {
            return Ok(out);
        }
        out.extend_from_slice(raw.get(..size).ok_or("chunked body cut short")?);
        raw = raw.get(size + 2..).ok_or("chunked body cut short")?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_content_length_and_chunked() {
        let r = parse_response(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhelloEXTRA").unwrap();
        assert_eq!((r.status, &r.body[..]), (200, &b"hello"[..]));
        let r = parse_response(
            b"HTTP/1.1 403 Forbidden\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2;x=y\r\nde\r\n0\r\n\r\n",
        )
        .unwrap();
        assert_eq!((r.status, &r.body[..]), (403, &b"abcde"[..]));
        assert!(parse_response(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nshort").is_err());
        assert!(is_complete(
            b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok"
        ));
        assert!(!is_complete(
            b"HTTP/1.1 200 OK\r\ncontent-length: 3\r\n\r\nok"
        ));
    }

    #[test]
    fn request_drops_headers_with_newlines() {
        let addr: Ipv6Addr = "fd01::1".parse().unwrap();
        let headers = vec![
            (
                "x-fips-ui-sync".to_string(),
                "version=1;interval=5".to_string(),
            ),
            ("x-evil".to_string(), "a\r\nHost: b".to_string()),
        ];
        let r = String::from_utf8(build_request(
            Method::Get,
            addr,
            8321,
            "/api/hosts",
            &headers,
            &[],
        ))
        .unwrap();
        assert!(r.starts_with("GET /api/hosts HTTP/1.1\r\nHost: [fd01::1]:8321\r\n"));
        assert!(r.contains("x-fips-ui-sync: version=1;interval=5\r\n"));
        assert!(!r.contains("x-evil"));
        assert!(r.ends_with("\r\n\r\n"));
        // A GET says nothing of a body it does not have.
        assert!(!r.to_ascii_lowercase().contains("content-"));
    }

    #[test]
    fn a_post_says_its_length_and_is_asked_of_the_host_the_caller_names() {
        let addr: Ipv6Addr = "fd01::1".parse().unwrap();
        let header = |name: &str, value: &str| (name.to_string(), value.to_string());
        let body = br#"{"package":"1gb","method":"bolt11"}"#;
        // As a paid exit's payment service is asked: by its name, which is
        // the only one it answers to.
        let named = vec![header("Host", "npub1exit.fips:5170")];
        let r = build_request(Method::Post, addr, 5170, "/v1/orders", &named, body);
        let r = String::from_utf8(r).unwrap();
        let (head, sent) = r.split_once("\r\n\r\n").unwrap();
        let head = format!("{head}\r\n");
        assert!(
            head.starts_with("POST /v1/orders HTTP/1.1\r\nHost: npub1exit.fips:5170\r\n"),
            "{head}"
        );
        assert_eq!(head.matches("Host:").count(), 1, "{head}");
        assert!(
            head.contains("\r\nContent-Type: application/json\r\n"),
            "{head}"
        );
        assert!(
            head.contains(&format!("\r\nContent-Length: {}\r\n", body.len())),
            "{head}"
        );
        assert_eq!(sent.as_bytes(), body);

        // What frames the request is not the caller's to say; another kind
        // of body is; and a host that is no line of its own is not taken.
        let odd = vec![
            header("content-length", "3"),
            header("Transfer-Encoding", "chunked"),
            header("connection", "keep-alive"),
            header("Content-Type", "text/plain"),
            header("host", "evil\r\nX-Injected: 1"),
            header("X-Kept", "yes"),
            header("bad name", "x"),
            header("Content-Length\t", "9"),
            header("X-Bell", "a\u{7}b"),
            header("Expect", "100-continue"),
            header("Upgrade", "h2c"),
            header("", "x"),
        ];
        let r = String::from_utf8(build_request(
            Method::Post,
            addr,
            5170,
            "/v1/orders",
            &odd,
            b"abc",
        ))
        .unwrap();
        let head = format!(
            "{}\r\n",
            r.split_once("\r\n\r\n").unwrap().0.to_ascii_lowercase()
        );
        assert!(head.contains("\r\nhost: [fd01::1]:5170\r\n"), "{head}");
        assert_eq!(head.matches("content-length:").count(), 1, "{head}");
        assert!(
            head.contains("\r\ncontent-length: 3\r\n")
                && head.contains("\r\ncontent-type: text/plain\r\n")
        );
        assert_eq!(head.matches("connection:").count(), 1, "{head}");
        assert!(
            head.contains("\r\nconnection: close\r\n") && !head.contains("chunked"),
            "{head}"
        );
        assert!(
            head.contains("\r\nx-kept: yes")
                && !head.contains("x-injected")
                && !head.contains("bad name")
        );
        assert!(
            !head.contains("x-bell") && !head.contains("expect") && !head.contains("upgrade"),
            "{head}"
        );
        // A POST of nothing says that it is of nothing.
        let r = String::from_utf8(build_request(
            Method::Post,
            addr,
            5170,
            "/v1/leave",
            &[],
            b"",
        ))
        .unwrap();
        assert!(
            r.contains("\r\nContent-Length: 0\r\n") && r.ends_with("\r\n\r\n"),
            "{r}"
        );
        assert_eq!(
            (Method::named("GET"), Method::named("POST")),
            (Some(Method::Get), Some(Method::Post))
        );
        assert_eq!(
            (Method::named("get"), Method::named("DELETE")),
            (None, None)
        );
        // A path is one word of the request line.
        assert!(sound_path("/v1/orders/o0123?wait=1"));
        for odd in [
            "",
            "v1/orders",
            "/v1/a b",
            "/v1/a\tb",
            "/v1/x HTTP/1.1\r\nHost: other",
            "/v1/\u{e9}",
        ] {
            assert!(!sound_path(odd), "{odd:?}");
        }
    }

    #[test]
    fn divert_claims_only_its_flow() {
        let divert = Arc::new(Divert::default());
        let remote: Ipv6Addr = "fd01::2".parse().unwrap();
        let tcp = |src: Ipv6Addr, sport: u16, dport: u16| {
            let mut p = vec![0u8; 60];
            p[0] = 0x60;
            p[6] = 6;
            p[8..24].copy_from_slice(&src.octets());
            p[40..42].copy_from_slice(&sport.to_be_bytes());
            p[42..44].copy_from_slice(&dport.to_be_bytes());
            p
        };
        // Nothing open: everything passes through untouched.
        assert!(divert.claim(tcp(remote, 8321, 61000)).is_some());
        let flow = divert.open(remote, 8321).unwrap();
        let port = flow.key.2;
        assert!(LOCAL_PORTS.contains(&port));
        assert!(divert.claim(tcp(remote, 8321, port)).is_none());
        assert!(flow.rx.try_recv().is_ok());
        assert!(divert.claim(tcp(remote, 8322, port)).is_some());
        assert!(
            divert
                .claim(tcp("fd01::3".parse().unwrap(), 8321, port))
                .is_some()
        );

        // An echo reply is claimed by its identifier.
        let echo_flow = divert.open(remote, 0).unwrap();
        let mut reply = vec![0u8; 48];
        reply[0] = 0x60;
        reply[6] = 58;
        reply[8..24].copy_from_slice(&remote.octets());
        reply[40] = 129;
        reply[44..46].copy_from_slice(&echo_flow.key.2.to_be_bytes());
        assert!(divert.claim(reply.clone()).is_none());
        assert!(echo_flow.rx.try_recv().is_ok());
        reply[44..46].copy_from_slice(&[0, 1]);
        assert!(
            divert.claim(reply).is_some(),
            "another identifier passes through"
        );
        drop(echo_flow);

        // An ICMPv6 unreachable quoting our SYN reaches the flow too, from
        // the remote or from this node itself, and from no other node.
        let me: Ipv6Addr = "fd01::9".parse().unwrap();
        let unreachable = |from: Ipv6Addr, to: Ipv6Addr| {
            let mut icmp = vec![0u8; 48];
            icmp[0] = 0x60;
            icmp[6] = 58;
            icmp[8..24].copy_from_slice(&from.octets());
            icmp[24..40].copy_from_slice(&to.octets());
            icmp[40] = 1;
            let mut quoted = tcp(me, port, 8321);
            quoted[24..40].copy_from_slice(&remote.octets());
            icmp.extend_from_slice(&quoted);
            icmp
        };
        for from in [remote, me] {
            assert!(divert.claim(unreachable(from, me)).is_none(), "{from}");
            assert!(is_icmp_unreachable(&flow.rx.try_recv().unwrap()));
        }
        let stranger: Ipv6Addr = "fd01::3".parse().unwrap();
        assert!(
            divert.claim(unreachable(stranger, me)).is_some(),
            "another node cannot end the flow"
        );
        // Nor one about a packet some other address sent.
        assert!(divert.claim(unreachable(remote, stranger)).is_some());
        assert!(divert.claim(unreachable(stranger, stranger)).is_some());
        assert!(flow.rx.try_recv().is_err());

        drop(flow);
        assert!(divert.claim(tcp(remote, 8321, port)).is_some());
    }

    /// The whole client loop against a smoltcp server on the far end of two
    /// channels: handshake, request, a chunked answer, close.
    #[test]
    fn exchange_against_a_userspace_server() {
        let client_addr: Ipv6Addr = "fd00::1".parse().unwrap();
        let server_addr: Ipv6Addr = "fd00::2".parse().unwrap();
        let (to_server, server_rx) = std::sync::mpsc::channel::<Vec<u8>>();
        let (to_client, client_rx) = std::sync::mpsc::channel::<Vec<u8>>();

        let server = std::thread::spawn(move || {
            let start = Instant::now();
            let now = || smoltcp::time::Instant::from_millis(start.elapsed().as_millis() as i64);
            let mut device = Device {
                rx: VecDeque::new(),
                egress: move |p: Vec<u8>| {
                    let _ = to_client.send(p);
                    Ok(())
                },
                failed: None,
            };
            let mut iface = Interface::new(Config::new(HardwareAddress::Ip), &mut device, now());
            iface.update_ip_addrs(|a| {
                let _ = a.push(IpCidr::new(IpAddress::Ipv6(server_addr), 8));
            });
            let mut sockets = SocketSet::new(Vec::new());
            let mut sock = tcp::Socket::new(
                tcp::SocketBuffer::new(vec![0; 8192]),
                tcp::SocketBuffer::new(vec![0; 8192]),
            );
            sock.listen(8321).unwrap();
            let h = sockets.add(sock);
            let mut request = Vec::new();
            let mut answered = false;
            while start.elapsed() < Duration::from_secs(10) {
                while let Ok(p) = server_rx.try_recv() {
                    device.rx.push_back(p);
                }
                iface.poll(now(), &mut device, &mut sockets);
                let s = sockets.get_mut::<tcp::Socket>(h);
                let mut b = [0u8; 1024];
                while let Ok(n @ 1..) = s.recv_slice(&mut b) {
                    request.extend_from_slice(&b[..n]);
                }
                if !answered && header_end(&request).is_some() && s.can_send() {
                    s.send_slice(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n{\"a\"\r\n3\r\n:1}\r\n0\r\n\r\n")
                        .unwrap();
                    s.close();
                    answered = true;
                }
                if answered && !s.is_open() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            String::from_utf8(request).unwrap()
        });

        let request = build_request(Method::Get, server_addr, 8321, "/api/hosts", &[], &[]);
        let response = exchange(
            move |p| {
                let _ = to_server.send(p);
                Ok(())
            },
            &client_rx,
            (client_addr, 61234),
            (server_addr, 8321),
            &request,
            Instant::now() + Duration::from_secs(10),
            &AtomicBool::new(true),
        )
        .unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"{\"a\":1}");
        assert!(
            server
                .join()
                .unwrap()
                .starts_with("GET /api/hosts HTTP/1.1\r\n")
        );
    }

    /// A server on the far end of two channels that reads one request, as
    /// long as it says it is, and then does what `answer` says with it:
    /// `Some` is sent back, `None` closes without a word. What it read.
    fn far_server(
        server_addr: Ipv6Addr,
        server_rx: Receiver<Vec<u8>>,
        to_client: Sender<Vec<u8>>,
        answer: impl Fn(&[u8]) -> Option<Vec<u8>> + Send + 'static,
    ) -> std::thread::JoinHandle<Vec<u8>> {
        std::thread::spawn(move || {
            let start = Instant::now();
            let now = || smoltcp::time::Instant::from_millis(start.elapsed().as_millis() as i64);
            let mut device = Device {
                rx: VecDeque::new(),
                egress: move |p: Vec<u8>| {
                    let _ = to_client.send(p);
                    Ok(())
                },
                failed: None,
            };
            let mut iface = Interface::new(Config::new(HardwareAddress::Ip), &mut device, now());
            iface.update_ip_addrs(|a| {
                let _ = a.push(IpCidr::new(IpAddress::Ipv6(server_addr), 8));
            });
            let mut sockets = SocketSet::new(Vec::new());
            let mut sock = tcp::Socket::new(
                tcp::SocketBuffer::new(vec![0; 8192]),
                tcp::SocketBuffer::new(vec![0; 8192]),
            );
            sock.listen(5170).unwrap();
            let h = sockets.add(sock);
            let mut request = Vec::new();
            let mut reply: Option<Vec<u8>> = None;
            let (mut answered, mut replied) = (false, 0);
            while start.elapsed() < Duration::from_secs(10) {
                while let Ok(p) = server_rx.try_recv() {
                    device.rx.push_back(p);
                }
                iface.poll(now(), &mut device, &mut sockets);
                let s = sockets.get_mut::<tcp::Socket>(h);
                let mut b = [0u8; 1024];
                while let Ok(n @ 1..) = s.recv_slice(&mut b) {
                    request.extend_from_slice(&b[..n]);
                }
                let whole = header_end(&request).is_some_and(|end| {
                    let head = String::from_utf8_lossy(&request[..end]);
                    let length =
                        header_value(&head, "content-length").and_then(|v| v.parse::<usize>().ok());
                    request.len() >= end + length.unwrap_or(0)
                });
                if !answered && whole {
                    reply = answer(&request);
                    answered = true;
                    if reply.is_none() {
                        s.close();
                    }
                }
                if let Some(reply) = &reply
                    && replied < reply.len()
                    && s.can_send()
                {
                    replied += s.send_slice(&reply[replied..]).unwrap_or(0);
                    if replied == reply.len() {
                        s.close();
                    }
                }
                if answered && !s.is_open() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            request
        })
    }

    /// A POST whose body is longer than the connection's send buffer goes
    /// out whole, and its answer comes back.
    #[test]
    fn a_post_longer_than_the_send_buffer_arrives_whole() {
        let client_addr: Ipv6Addr = "fd00::1".parse().unwrap();
        let server_addr: Ipv6Addr = "fd00::2".parse().unwrap();
        let (to_server, server_rx) = std::sync::mpsc::channel::<Vec<u8>>();
        let (to_client, client_rx) = std::sync::mpsc::channel::<Vec<u8>>();
        let server = far_server(server_addr, server_rx, to_client, |request| {
            let body = &request[header_end(request).unwrap()..];
            let said = format!("{{\"read\":{}}}", body.len());
            Some(
                format!(
                    "HTTP/1.1 201 Created\r\nContent-Length: {}\r\n\r\n{said}",
                    said.len()
                )
                .into_bytes(),
            )
        });
        // A token as long as a payment service reads one, in a little JSON.
        let body = format!("{{\"token\":\"cashuB{}\"}}", "x".repeat(24 * 1024));
        let host = vec![("Host".to_string(), "npub1exit.fips:5170".to_string())];
        let request = build_request(
            Method::Post,
            server_addr,
            5170,
            "/v1/orders",
            &host,
            body.as_bytes(),
        );
        let response = exchange(
            move |p| {
                let _ = to_server.send(p);
                Ok(())
            },
            &client_rx,
            (client_addr, 61234),
            (server_addr, 5170),
            &request,
            Instant::now() + Duration::from_secs(10),
            &AtomicBool::new(true),
        )
        .unwrap();
        assert_eq!(response.status, 201);
        assert_eq!(
            response.body,
            format!("{{\"read\":{}}}", body.len()).as_bytes()
        );
        let read = server.join().unwrap();
        assert!(read.starts_with(b"POST /v1/orders HTTP/1.1\r\nHost: npub1exit.fips:5170\r\n"));
        assert!(read.ends_with(body.as_bytes()));
    }

    /// A request that was read and never answered may have been acted on:
    /// the failure says that some of it had gone. One that nobody took says
    /// that none had.
    #[test]
    fn a_failure_says_whether_any_of_the_request_had_gone() {
        let client_addr: Ipv6Addr = "fd00::1".parse().unwrap();
        let server_addr: Ipv6Addr = "fd00::2".parse().unwrap();
        let (to_server, server_rx) = std::sync::mpsc::channel::<Vec<u8>>();
        let (to_client, client_rx) = std::sync::mpsc::channel::<Vec<u8>>();
        let server = far_server(server_addr, server_rx, to_client, |_| None);
        let request = build_request(Method::Post, server_addr, 5170, "/v1/orders", &[], b"{}");
        let err = exchange(
            move |p| {
                let _ = to_server.send(p);
                Ok(())
            },
            &client_rx,
            (client_addr, 61234),
            (server_addr, 5170),
            &request,
            Instant::now() + Duration::from_secs(10),
            &AtomicBool::new(true),
        )
        .unwrap_err();
        assert!(err.sent && !err.restarted, "{err:?}");
        assert!(server.join().unwrap().ends_with(b"\r\n\r\n{}"));

        // Nobody there: nothing of the request left this node.
        let (_tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        let err = exchange(
            |_| Ok(()),
            &rx,
            (client_addr, 61000),
            (server_addr, 5170),
            &request,
            Instant::now() + Duration::from_millis(300),
            &AtomicBool::new(true),
        )
        .unwrap_err();
        assert!(err.unreachable && !err.sent, "{err:?}");
        // And the engine stopping before the connection was made.
        let err = exchange(
            |_| Ok(()),
            &rx,
            (client_addr, 61000),
            (server_addr, 5170),
            &request,
            Instant::now() + Duration::from_secs(5),
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert!(err.restarted && !err.sent, "{err:?}");
    }

    /// Nothing answers: the client gives up at the deadline and calls it
    /// unreachable (the sync then backs off), not a bad answer.
    #[test]
    fn silence_is_unreachable() {
        let (_tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        let err = exchange(
            |_| Ok(()),
            &rx,
            ("fd00::1".parse().unwrap(), 61000),
            ("fd00::2".parse().unwrap(), 8321),
            b"GET / HTTP/1.1\r\n\r\n",
            Instant::now() + Duration::from_millis(300),
            &AtomicBool::new(true),
        )
        .unwrap_err();
        assert!(err.unreachable, "{err:?}");
    }

    /// The engine stopped under the request (a rebind): given up at once
    /// and reported as a restart, never as the far node being unreachable.
    #[test]
    fn engine_stop_is_a_restart_not_unreachable() {
        let (_tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        let alive = Arc::new(AtomicBool::new(true));
        let flag = alive.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            flag.store(false, Ordering::Relaxed);
        });
        let started = Instant::now();
        let err = exchange(
            |_| Ok(()),
            &rx,
            ("fd00::1".parse().unwrap(), 61000),
            ("fd00::2".parse().unwrap(), 8321),
            b"GET / HTTP/1.1\r\n\r\n",
            Instant::now() + Duration::from_secs(10),
            &alive,
        )
        .unwrap_err();
        assert!(err.restarted && !err.unreachable, "{err:?}");
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    /// A download's body goes to its writer piece by piece, its head may
    /// come in any number of pieces, and it is whole once it is as long as
    /// the head said.
    #[test]
    fn a_streamed_answer_is_read_in_pieces() {
        let answer = b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nServer: x\r\n\r\n0123456789";
        for split in [1, 7, 30, 47, 52, answer.len() - 1] {
            let mut reply = Streamed::new(Vec::new(), 10);
            assert!(!reply.take(&answer[..split]).unwrap(), "split at {split}");
            assert!(reply.take(&answer[split..]).unwrap(), "split at {split}");
            let out = reply.out.clone();
            let got = reply.finish().unwrap();
            assert_eq!((got.status, got.bytes), (200, 10));
            assert_eq!(out, b"0123456789");
        }
    }

    /// Anything but a 200 is the end of it: nothing is written.
    #[test]
    fn a_streamed_answer_other_than_200_writes_nothing() {
        let mut reply = Streamed::new(Vec::new(), 10);
        assert!(reply
            .take(b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\n\r\nnot here.")
            .unwrap());
        assert!(reply.out.is_empty());
        let got = reply.finish().unwrap();
        assert_eq!((got.status, got.bytes), (404, 0));
    }

    /// More than the caller takes, said or sent, a chunked answer, one cut
    /// short and none at all are each refused.
    #[test]
    fn a_streamed_answer_is_refused_where_it_does_not_hold() {
        let refused = |answer: &[u8], max: u64| {
            let mut reply = Streamed::new(Vec::new(), max);
            match reply.take(answer) {
                Err(e) => e.message,
                Ok(_) => reply.finish().unwrap_err().message,
            }
        };
        assert!(refused(b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\n\r\n", 10).contains("more than 10"));
        assert!(refused(b"HTTP/1.1 200 OK\r\n\r\n0123456789A", 10).contains("more than 10"));
        assert!(refused(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1\r\nx\r\n0\r\n\r\n",
            10
        )
        .contains("chunked"));
        assert!(refused(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\n01234", 10).contains("cut short"));
        assert!(refused(b"HTTP/1.1 200 OK\r\nContent-Length: x\r\n\r\n", 10).contains("Content-Length"));
        assert!(refused(b"", 10).contains("no HTTP response"));
        // More than the head said: the rest is not the body's.
        let mut reply = Streamed::new(Vec::new(), 20);
        assert!(reply.take(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nabcdef").unwrap());
        assert_eq!(reply.out, b"abc");
        assert_eq!(reply.finish().unwrap().bytes, 3);
        assert!(refused(b"SSH-2.0-OpenSSH\r\n\r\n", 10).contains("not an HTTP"));
        // No length said: the body ends with the connection, as long as it is.
        let mut reply = Streamed::new(Vec::new(), 10);
        assert!(!reply.take(b"HTTP/1.1 200 OK\r\n\r\n01234").unwrap());
        assert_eq!(reply.finish().unwrap().bytes, 5);
    }

    /// A file longer than the receive window, over the whole client loop.
    #[test]
    fn a_download_longer_than_the_window_arrives_whole() {
        let client_addr: Ipv6Addr = "fd00::1".parse().unwrap();
        let server_addr: Ipv6Addr = "fd00::2".parse().unwrap();
        let (to_server, server_rx) = std::sync::mpsc::channel::<Vec<u8>>();
        let (to_client, client_rx) = std::sync::mpsc::channel::<Vec<u8>>();
        let file: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        let served = file.clone();
        let server = far_server(server_addr, server_rx, to_client, move |_| {
            let mut answer =
                format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", served.len()).into_bytes();
            answer.extend_from_slice(&served);
            Some(answer)
        });
        let request = build_request(
            Method::Get,
            server_addr,
            5170,
            "/abc",
            &[("Accept".into(), "application/octet-stream".into())],
            &[],
        );
        let mut reply = Streamed::new(Vec::new(), file.len() as u64);
        let sent = exchange_into(
            move |p| {
                let _ = to_server.send(p);
                Ok(())
            },
            &client_rx,
            (client_addr, 61234),
            (server_addr, 5170),
            &request,
            Patience {
                cap: Instant::now() + Duration::from_secs(10),
                stall: Some(Duration::from_secs(5)),
            },
            &AtomicBool::new(true),
            &mut reply,
        )
        .unwrap();
        assert!(sent);
        let out = std::mem::take(&mut reply.out);
        assert_eq!(reply.finish().unwrap().bytes, file.len() as u64);
        assert!(out == file);
        let asked = String::from_utf8(server.join().unwrap()).unwrap();
        assert!(asked.starts_with("GET /abc HTTP/1.1\r\n"), "{asked}");
        assert!(asked.contains("\r\nAccept: application/octet-stream\r\n"), "{asked}");
        assert!(!asked.contains("application/json"), "{asked}");
    }

    /// A download that stops arriving gives up when it stalls, long before
    /// its cap.
    #[test]
    fn a_stalled_download_gives_up_before_its_cap() {
        let (_tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        let started = Instant::now();
        let err = exchange_into(
            |_| Ok(()),
            &rx,
            ("fd00::1".parse().unwrap(), 61000),
            ("fd00::2".parse().unwrap(), 8321),
            b"GET / HTTP/1.1\r\n\r\n",
            Patience {
                cap: Instant::now() + Duration::from_secs(30),
                stall: Some(Duration::from_millis(300)),
            },
            &AtomicBool::new(true),
            &mut Streamed::new(Vec::new(), 10),
        )
        .unwrap_err();
        assert!(err.unreachable, "{err:?}");
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
