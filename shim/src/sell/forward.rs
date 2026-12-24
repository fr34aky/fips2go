//! A paid buyer's traffic, out of the phone's uplink
//! (docs/selling-internet.md, *How it is built*).
//!
//! A buyer's tunnel is fips-exit's: its packet inside a mesh packet to the
//! phone, next header 4 (IPv4) or 41 (IPv6), in two fragments where it did
//! not fit one. The bridge takes what comes from a member of a package
//! carried ([`super::claim`]); here it is put together, checked
//! ([`super::reach`]), counted to the package and the session, and ended in
//! a user-space stack (`ipstack`) that dials each connection out of the
//! phone's uplink, as the phone cannot forward IP itself. What the stack
//! writes back is counted, wrapped for its buyer and sent into the mesh. A
//! packet is counted as fips-exit's daemon counts it: the inner packet,
//! whole.
//!
//! Two stacks, as `ipstack` sends segments of its MTU whatever MSS the
//! other side asked for: TCP at 1240 bytes, so that a segment wrapped for
//! its buyer is one mesh packet (the buyers' clients clamp their own MSS so
//! that theirs fit too: fips2go, fips-exit's client; what they clamp is
//! what the stack names, [`TCP_MSS`]); UDP at 1280, a tunnel's, whose
//! datagrams go back in two fragments where they need to, as an exit's do.
//!
//! Its pings go out beside the stacks ([`super::ping`]).
//!
//! A buyer has [`MOST_FLOWS`] connections open at once (*Limits*), its pings
//! to an address among them. Each ends
//! once its buyer is no longer carried: its package used up or over, the
//! session at its end or its cap.

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::os::fd::{AsRawFd, RawFd};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use fips_exit_net::{PROTO_IPV4, PROTO_IPV6};
use ipstack::{IpStack, IpStackConfig, IpStackStream, TcpConfig, TcpOptions};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpSocket, UdpSocket};
use tokio::sync::mpsc;

use super::carrier::Seats;
use super::listen::{Device, Egress};
use super::ping::Pings;
use super::reach::{self, Networks};
use super::share::{self, Meter, Meters, Shares};
use super::{REFRESH, lock, now};
use crate::fragment::{Added, Reassembly};

/// The most connections a buyer has open at once, for the phone's memory
/// and the mobile network's NAT.
pub const MOST_FLOWS: usize = 256;
/// The TCP stack's packets: wrapped, one mesh packet.
const TCP_MTU: u16 = 1240;
/// The largest segment a buyer is to send, named as its connection is
/// accepted: one that fits [`TCP_MTU`] under IPv6's 40-byte header (and
/// IPv4's 20). Where none is named, Linux sends 536 bytes over IPv4 but 1220
/// over IPv6, a packet of 1280 that [`Carry::take`] drops: a TLS handshake
/// ended there.
const TCP_MSS: u16 = TCP_MTU - 40 - 20;
/// The UDP stack's: a tunnel's.
pub(super) const UDP_MTU: u16 = 1280;
const TCP: u8 = 6;
const UDP: u8 = 17;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// A UDP flow with nothing in either way is closed after this.
const UDP_IDLE: Duration = Duration::from_secs(60);
/// What a datagram from the uplink is read into: more than the UDP stack
/// sends back, so that one too big for it is known (and dropped, which the
/// stack would cut short).
const DATAGRAM: usize = 2048;
/// What of a connection is copied at once, each way.
const COPY: usize = 8192;
/// What of an upload the phone's own TCP may have that it did not send yet:
/// more would go out for seconds after the buyer's share fell.
const UNSENT: libc::c_int = 32 * 1024;
/// What the phone takes in of a held buyer's connection before the buyer has
/// it, in bytes: enough for twice what it moved lately, over its round trip
/// or this many seconds; more would come for seconds after the share fell.
/// What is on its way beyond that as it gets smaller is lost and sent again.
const WINDOW_LEAST: usize = 32 * 1024;
const WINDOW_MOST: usize = 4 * 1024 * 1024;
const WINDOW_TIME: f64 = 0.125;
/// And of one no longer held: as much as the kernel lets it, which does not
/// go back to finding that itself.
const WINDOW_OPEN: usize = 8 * 1024 * 1024;
/// How often that is looked at again.
const WINDOW_LOOK: Duration = Duration::from_millis(500);
/// A rate over less than this says little.
const WINDOW_SOON: Duration = Duration::from_millis(50);
/// Packets waiting for a stack.
const QUEUE: usize = 1024;
/// Buyers whose fragments are being put together, before the ones no
/// longer carried are let go.
const PIECES: usize = 64;
pub(super) const HOP_LIMIT: u8 = 64;
/// Where a connection to an address is dialed: to that address, but in a
/// test.
pub type Dial = Arc<dyn Fn(SocketAddr) -> SocketAddr + Send + Sync>;

/// What carries the buyers' traffic.
pub struct Carry {
    seats: Arc<Seats>,
    ours: Ipv6Addr,
    /// The networks the phone is on, looked at again as they change.
    networks: Arc<RwLock<Networks>>,
    to_mesh: Arc<dyn Fn(Vec<u8>) + Send + Sync>,
    pub most_flows: usize,
    pub dial: Dial,
    /// How many connections each package has open.
    flows: Mutex<HashMap<String, usize>>,
    /// Each buyer's part of the uplink.
    shares: Shares,
    /// The fragments' ids, for what goes back in two.
    ids: AtomicU32,
}

impl Carry {
    pub fn new(
        seats: Arc<Seats>,
        ours: Ipv6Addr,
        networks: Arc<RwLock<Networks>>,
        to_mesh: Arc<dyn Fn(Vec<u8>) + Send + Sync>,
    ) -> Carry {
        Carry {
            seats,
            ours,
            networks,
            to_mesh,
            most_flows: MOST_FLOWS,
            dial: Arc::new(|to| to),
            flows: Mutex::default(),
            shares: Shares::default(),
            ids: AtomicU32::new(0),
        }
    }

    /// How many connections are open, of all buyers.
    pub fn open(&self) -> usize {
        lock(&self.flows).values().sum()
    }

    /// The inner packet of `outer`, where it goes on: a buyer's own, of a
    /// package carried, for where buyers may go, and what its stack takes;
    /// IPv6 only while the phone has it ([`super::reach`]), but for the TCP
    /// connections open already, which may go on where the uplink they went
    /// out of is still there, and are ended to the buyer where it is not;
    /// counted.
    fn take<'a>(&self, outer: &'a [u8]) -> Option<&'a [u8]> {
        if outer.len() < 40 || outer[0] >> 4 != 6 {
            return None;
        }
        let proto = i32::from(outer[6]);
        if proto != PROTO_IPV4 && proto != PROTO_IPV6 {
            return None;
        }
        let inner = outer.get(40..40 + usize::from(u16::from_be_bytes([outer[4], outer[5]])))?;
        let buyer = Ipv6Addr::from(<[u8; 16]>::try_from(&outer[8..24]).ok()?);
        let (account, v4) = self.seats.carries(buyer, now())?;
        if !reach::its_own(proto, buyer, v4, inner) {
            return None;
        }
        let fits = if protocol(inner) == TCP { TCP_MTU } else { UDP_MTU };
        let networks = self.networks.read().unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.len() > usize::from(fits)
            || (proto == PROTO_IPV6 && !networks.ipv6() && reach::begins(inner))
            || !reach::may_go(inner, &networks)
        {
            return None;
        }
        // What waits for nothing is dropped beyond the buyer's share, as by a
        // full link, and not counted. A stream's own waits (`copy`).
        if protocol(inner) != TCP
            && self.shares.up(&account).is_some_and(|up| !up.datagram(inner.len()))
        {
            return None;
        }
        self.seats.count(&account, inner.len() as u64, 0);
        Some(inner)
    }

    /// A packet a stack wrote, to its buyer: where the buyer is carried,
    /// counted, wrapped and sent into the mesh.
    pub(super) fn back(&self, inner: Vec<u8>) {
        let (proto, buyer) = match inner.first().map(|byte| byte >> 4) {
            Some(4) if inner.len() >= 20 => {
                let to = Ipv4Addr::new(inner[16], inner[17], inner[18], inner[19]);
                let Some(buyer) = self.seats.holder(to) else { return };
                (PROTO_IPV4, buyer)
            }
            Some(6) if inner.len() >= 40 => {
                let Ok(to) = <[u8; 16]>::try_from(&inner[24..40]) else { return };
                (PROTO_IPV6, Ipv6Addr::from(to))
            }
            _ => return,
        };
        let Some((account, _)) = self.seats.carries(buyer, now()) else { return };
        self.seats.count(&account, 0, inner.len() as u64);
        let packet = wrap(proto, &inner, &self.ours, &buyer);
        let id = self.ids.fetch_add(1, Ordering::Relaxed);
        for piece in crate::fragment::split(packet, id) {
            (self.to_mesh)(piece);
        }
    }

    /// A place for a connection from `from` (a buyer's inner address): its
    /// buyer's, where it is carried and has a place left.
    pub(super) fn flow(self: &Arc<Self>, from: IpAddr) -> Option<Flow> {
        let buyer = match from {
            IpAddr::V4(v4) => self.seats.holder(v4)?,
            IpAddr::V6(v6) => v6,
        };
        let (account, _) = self.seats.carries(buyer, now())?;
        let mut flows = lock(&self.flows);
        let open = flows.entry(account.clone()).or_insert(0);
        if *open >= self.most_flows {
            tracing::debug!(%buyer, "selling: a buyer has as many connections as it may");
            return None;
        }
        *open += 1;
        let meters = self.shares.of(&account);
        Some(Flow { carry: self.clone(), buyer, account, meters })
    }
}

/// The transport protocol of `inner`, an IPv4 or IPv6 packet.
fn protocol(inner: &[u8]) -> u8 {
    if inner[0] >> 4 == 4 { inner[9] } else { inner[6] }
}

/// `inner` in a mesh packet from `ours` to `buyer`, under next header
/// `proto`.
pub(super) fn wrap(proto: i32, inner: &[u8], ours: &Ipv6Addr, buyer: &Ipv6Addr) -> Vec<u8> {
    let mut packet = Vec::with_capacity(40 + inner.len());
    packet.extend_from_slice(&[0x60, 0, 0, 0]);
    packet.extend_from_slice(&(inner.len() as u16).to_be_bytes());
    packet.push(proto as u8);
    packet.push(HOP_LIMIT);
    packet.extend_from_slice(&ours.octets());
    packet.extend_from_slice(&buyer.octets());
    packet.extend_from_slice(inner);
    packet
}

/// One connection's place, given back as it ends.
pub(super) struct Flow {
    pub(super) carry: Arc<Carry>,
    buyer: Ipv6Addr,
    account: String,
    pub(super) meters: Meters,
}

impl Drop for Flow {
    fn drop(&mut self) {
        let mut flows = lock(&self.carry.flows);
        if let Some(open) = flows.get_mut(&self.account) {
            *open = open.saturating_sub(1);
            if *open == 0 {
                flows.remove(&self.account);
            }
        }
    }
}

impl Flow {
    /// Done once its buyer is no longer carried, or in another package,
    /// whose share its connections are part of then.
    pub(super) async fn carried(&self) {
        let mut tick = tokio::time::interval(REFRESH);
        loop {
            tick.tick().await;
            match self.carry.seats.carries(self.buyer, now()) {
                Some((account, _)) if account == self.account => {}
                _ => return,
            }
        }
    }

    /// A buyer's TCP connection to `to`, dialed out and copied both ways.
    async fn tcp(self, mut buyer: ipstack::IpStackTcpStream, to: SocketAddr) {
        let to = (self.carry.dial)(to);
        let Ok(socket) = (if to.is_ipv4() { TcpSocket::new_v4() } else { TcpSocket::new_v6() }) else { return };
        let dialed = tokio::select! {
            dialed = tokio::time::timeout(CONNECT_TIMEOUT, socket.connect(to)) => dialed,
            () = self.carried() => return,
        };
        if let Ok(Ok(mut server)) = dialed {
            let (from_buyer, to_buyer) = tokio::io::split(&mut buyer);
            let at = server.as_raw_fd();
            set(at, libc::IPPROTO_TCP, libc::TCP_NOTSENT_LOWAT, UNSENT);
            let from = server.local_addr().map_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED), |from| from.ip());
            let _connection = self.meters.connection(at, from);
            let mut inbox = Inbox::new(at);
            let (from_server, to_server) = server.split();
            let both = async {
                tokio::try_join!(
                    copy(from_buyer, to_server, &self.meters.up, |read| read as i64),
                    copy(from_server, to_buyer, &self.meters.down, |read| inbox.came(read, &self.meters.down))
                )
            };
            let done = tokio::select! {
                done = both => done.is_ok(),
                () = self.carried() => false,
            };
            if !done && self.carry.seats.carries(self.buyer, now()).is_none() {
                // Nothing of what it sends comes to the stack any more.
                return crate::forward::tell_app_side(&mut buyer).await;
            }
            if done {
                return;
            }
        }
        // It has its place till it is over in the stack too.
        crate::forward::end_app_side(&mut buyer).await;
    }

    /// A buyer's UDP flow, dialed out and copied both ways till it is idle.
    /// A datagram back that does not fit the stack's MTU is dropped, as a
    /// link too narrow for it would: the stack would cut it short.
    async fn udp(self, mut buyer: ipstack::IpStackUdpStream) {
        let headers = if buyer.peer_addr().is_ipv4() { 20 + 8 } else { 40 + 8 };
        let most = usize::from(UDP_MTU) - headers;
        let to = (self.carry.dial)(buyer.peer_addr());
        let any: SocketAddr =
            if to.is_ipv4() { (Ipv4Addr::UNSPECIFIED, 0).into() } else { (Ipv6Addr::UNSPECIFIED, 0).into() };
        let Ok(server) = UdpSocket::bind(any).await else { return };
        if server.connect(to).await.is_err() || server.writable().await.is_err() {
            return;
        }
        let (mut up, mut down) = (vec![0u8; DATAGRAM], vec![0u8; DATAGRAM]);
        let carried = self.carried();
        tokio::pin!(carried);
        loop {
            tokio::select! {
                read = buyer.read(&mut up) => match read {
                    // Ended by the stack, idle.
                    Ok(0) | Err(_) => return,
                    // Within its share, as it came ([`Carry::take`]).
                    Ok(n) => {
                        match server.try_send(&up[..n]) {
                            Ok(_) => self.meters.up.linked(n as i64),
                            // More than the uplink takes: dropped, as it
                            // would pile up here.
                            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                            Err(_) => return,
                        }
                    }
                },
                read = server.recv(&mut down) => match read {
                    Ok(n) => {
                        self.meters.down.linked(n as i64);
                        if n > most || !self.meters.down.datagram(n) {
                            continue;
                        }
                        if buyer.write_all(&down[..n]).await.is_err() {
                            return;
                        }
                    }
                    Err(_) => return,
                },
                () = &mut carried => return,
            }
        }
    }
}

/// Set an option of the socket `at` to `value`. Where that is not possible,
/// it is as it was.
fn set(at: RawFd, level: libc::c_int, option: libc::c_int, value: libc::c_int) {
    let size = std::mem::size_of_val(&value) as libc::socklen_t;
    // SAFETY: `value` is there for the call, of the size it says.
    unsafe { libc::setsockopt(at, level, option, (&value as *const libc::c_int).cast(), size) };
}

/// What the phone's own TCP took in of a connection to a server, and did not
/// give out yet.
struct Inbox {
    of: RawFd,
    holds: i64,
    /// What was read of it since then.
    read: usize,
    since: Instant,
    /// Whether how much it may hold was set.
    set: bool,
}

impl Inbox {
    fn new(of: RawFd) -> Inbox {
        Inbox { of, holds: 0, read: 0, since: Instant::now(), set: false }
    }

    /// Have it hold what its connection needs, while its buyer is held.
    fn fit(&mut self, meter: &Meter) {
        let since = self.since.elapsed();
        let held = meter.is_held();
        if since < WINDOW_LOOK && (self.set || !held) {
            return;
        }
        let rate = self.read as f64 / since.max(WINDOW_SOON).as_secs_f64();
        (self.read, self.since) = (0, Instant::now());
        if !held && !self.set {
            return;
        }
        let window = if held {
            let time = round_trip(self.of).max(WINDOW_TIME);
            ((rate * 2.0 * time) as usize).clamp(WINDOW_LEAST, WINDOW_MOST)
        } else {
            WINDOW_OPEN
        };
        self.set = held;
        set(self.of, libc::SOL_SOCKET, libc::SO_RCVBUF, window as libc::c_int);
    }

    /// What of a stream came over the uplink since the last time, `read` of
    /// the inbox being read now.
    fn came(&mut self, read: usize, meter: &Meter) -> i64 {
        self.read += read;
        self.fit(meter);
        let mut holds: libc::c_int = 0;
        // SAFETY: FIONREAD writes an int.
        if unsafe { libc::ioctl(self.of, libc::FIONREAD as _, &mut holds) } != 0 {
            holds = 0;
        }
        let before = std::mem::replace(&mut self.holds, holds.into());
        read as i64 + self.holds - before
    }
}

/// The round trip of the TCP connection `at`, in seconds; 0 where it is not
/// known.
fn round_trip(at: RawFd) -> f64 {
    // `struct tcp_info` up to `tcpi_rtt`, which is in microseconds.
    let mut info = [0u32; 18];
    let mut size = std::mem::size_of_val(&info) as libc::socklen_t;
    // SAFETY: `info` is there for the call, of the size it says.
    let got = unsafe { libc::getsockopt(at, libc::IPPROTO_TCP, libc::TCP_INFO, info.as_mut_ptr().cast(), &mut size) };
    if got == 0 && size as usize == std::mem::size_of_val(&info) { f64::from(info[17]) / 1e6 } else { 0.0 }
}

/// Copy what `from` has to `to`, within what `meter` allows, till it ends;
/// then `to` is told so. `came` is told what was read, and says what went
/// over the uplink.
async fn copy(
    mut from: impl AsyncRead + Unpin,
    mut to: impl AsyncWrite + Unpin,
    meter: &Meter,
    mut came: impl FnMut(usize) -> i64,
) -> io::Result<()> {
    let mut buffer = vec![0u8; COPY];
    loop {
        let read = from.read(&mut buffer).await?;
        if read == 0 {
            return to.shutdown().await;
        }
        meter.linked(came(read));
        meter.stream(read).await;
        to.write_all(&buffer[..read]).await?;
    }
}

/// A stack of `mtu`, on `inbound`, whose packets go back by `carry`.
fn stack(inbound: mpsc::Receiver<Vec<u8>>, mtu: u16, carry: &Arc<Carry>) -> IpStack {
    let back = carry.clone();
    let egress: Egress = Box::new(move |packet| back.back(packet));
    let mut config = IpStackConfig::default();
    config.mtu_unchecked(mtu);
    config.packet_information(false);
    config.udp_timeout(UDP_IDLE);
    let mut tcp = TcpConfig::default();
    tcp.options = Some(vec![TcpOptions::MaximumSegmentSize(TCP_MSS)]);
    config.with_tcp_config(tcp);
    IpStack::new(config, Device::new(inbound, egress))
}

/// Each connection `stack` accepts, on a task of its own, in its buyer's
/// place; dropped where it has none.
async fn accept(mut stack: IpStack, carry: Arc<Carry>) {
    loop {
        match stack.accept().await {
            // `local_addr` is who sent it; `peer_addr`, where it goes.
            Ok(IpStackStream::Tcp(tcp)) => {
                let Some(flow) = carry.flow(tcp.local_addr().ip()) else { continue };
                let to = tcp.peer_addr();
                tokio::spawn(flow.tcp(tcp, to));
            }
            Ok(IpStackStream::Udp(udp)) => {
                let Some(flow) = carry.flow(udp.local_addr().ip()) else { continue };
                tokio::spawn(flow.udp(udp));
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
}

/// Carry the buyers' packets that arrive on `inbound` (mesh packets as the
/// bridge took them), till it closes. On a multi-threaded runtime, as
/// [`super::listen::serve`].
pub async fn serve(mut inbound: mpsc::Receiver<Vec<u8>>, carry: Arc<Carry>) {
    let (to_tcp, tcp) = mpsc::channel(QUEUE);
    let (to_udp, udp) = mpsc::channel(QUEUE);
    tokio::spawn(accept(stack(tcp, TCP_MTU, &carry), carry.clone()));
    tokio::spawn(accept(stack(udp, UDP_MTU, &carry), carry.clone()));
    let mut pieces: HashMap<Ipv6Addr, Reassembly> = HashMap::new();
    let mut pings = Pings::default();
    tokio::spawn(share::share(Arc::downgrade(&carry), |carry| &carry.shares));
    while let Some(packet) = inbound.recv().await {
        let packet = if packet.len() > 40 && packet[6] == crate::fragment::IPPROTO_FRAGMENT {
            let Ok(from) = <[u8; 16]>::try_from(&packet[8..24]) else { continue };
            let from = Ipv6Addr::from(from);
            if pieces.len() >= PIECES && !pieces.contains_key(&from) {
                pieces.retain(|buyer, _| carry.seats.carries(*buyer, now()).is_some());
            }
            match pieces.entry(from).or_default().add(&packet, Instant::now()) {
                Added::Whole(whole) => whole,
                Added::Waiting | Added::Refused => continue,
            }
        } else {
            packet
        };
        let Some(inner) = carry.take(&packet) else { continue };
        let to = match protocol(inner) {
            TCP => &to_tcp,
            UDP => &to_udp,
            _ => {
                pings.send(inner, &carry);
                continue;
            }
        };
        let _ = to.try_send(inner.to_vec());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sell::carrier::Session;

    /// A buyer's IPv6 is carried only while the phone has the IPv6
    /// internet; its IPv4 either way.
    #[test]
    fn a_buyers_ipv6_is_carried_only_where_the_phone_has_it() {
        let (ours, buyer): (Ipv6Addr, Ipv6Addr) = ("fd14::1".parse().unwrap(), "fd99::2".parse().unwrap());
        let seats = Arc::new(Seats::new(Session { until: now() + 3600, cap: 1 << 40, used: 0 }));
        let members = [buyer];
        let account = fips_exit_payd::carrier::Account {
            name: "p1",
            granted: 1 << 40,
            used_in: 0,
            used_out: 0,
            members: &members,
            until: now() + 3600,
        };
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        runtime.block_on(fips_exit_payd::carrier::Carrier::put(&*seats, account)).unwrap();
        let only_v4 = Networks::new(vec![("10.1.2.3".parse().unwrap(), 30), ("2a02:1::5".parse().unwrap(), 64)]);
        let networks = Arc::new(RwLock::new(only_v4));
        let carry = Carry::new(seats, ours, networks.clone(), Arc::new(|_| {}));

        let mut inner6 = vec![0x60, 0, 0, 0, 0, 8, UDP, 64];
        inner6.extend_from_slice(&buyer.octets());
        inner6.extend_from_slice(&"2001:4860::8888".parse::<Ipv6Addr>().unwrap().octets());
        inner6.extend_from_slice(&[0x9c, 0x40, 0, 53, 0, 8, 0, 0]);
        let mine = crate::exit::inner_ipv4(&buyer.octets()).octets();
        let mut inner4 = vec![0x45, 0, 0, 28, 0, 0, 0x40, 0, 64, UDP, 0, 0];
        inner4.extend_from_slice(&mine);
        inner4.extend_from_slice(&[8, 8, 8, 8, 0x9c, 0x40, 0, 53, 0, 8, 0, 0]);
        let (six, four) = (wrap(PROTO_IPV6, &inner6, &buyer, &ours), wrap(PROTO_IPV4, &inner4, &buyer, &ours));
        assert_eq!(carry.take(&six), None, "no IPv6 uplink");
        assert_eq!(carry.take(&four), Some(&inner4[..]));
        // A TCP connection is not opened, but one that is open goes on.
        let tcp = |flags: u8| {
            let mut inner = inner6[..40].to_vec();
            (inner[5], inner[6]) = (20, TCP);
            inner.extend_from_slice(&[0x9c, 0x40, 1, 187, 0, 0, 0, 1, 0, 0, 0, 1, 0x50, flags, 1, 0, 0, 0, 0, 0]);
            wrap(PROTO_IPV6, &inner, &buyer, &ours)
        };
        assert_eq!(carry.take(&tcp(0x02)), None, "SYN");
        assert!(carry.take(&tcp(0x10)).is_some(), "ACK");
        assert!(carry.take(&tcp(0x11)).is_some(), "FIN");
        *networks.write().unwrap() = Networks::new(vec![("2a02:1::5".parse().unwrap(), 64)]).with_way_out(Some("2a02:1::5".parse().unwrap()));
        assert_eq!(carry.take(&six), Some(&inner6[..]));
    }
    /// A datagram beyond its buyer's share is dropped, and not counted; and a
    /// buyer's connections end where it is in another package.
    #[tokio::test]
    async fn a_buyer_pays_for_what_goes_out_and_has_one_share() {
        use fips_exit_payd::carrier::{Account, Carrier};
        let (ours, buyer): (Ipv6Addr, Ipv6Addr) = ("fd14::1".parse().unwrap(), "fd99::2".parse().unwrap());
        let seats = Arc::new(Seats::new(Session { until: now() + 3600, cap: 1 << 40, used: 0 }));
        let members = [buyer];
        let package = |name| Account {
            name,
            granted: 1 << 40,
            used_in: 0,
            used_out: 0,
            members: &members,
            until: now() + 3600,
        };
        Carrier::put(&*seats, package("p1")).await.unwrap();
        let carry = Arc::new(Carry::new(seats.clone(), ours, Arc::default(), Arc::new(|_| {})));
        let mine = crate::exit::inner_ipv4(&buyer.octets());
        let mut inner = vec![0x45, 0, 0, 28, 0, 0, 0x40, 0, 64, UDP, 0, 0];
        inner.extend_from_slice(&mine.octets());
        inner.extend_from_slice(&[8, 8, 8, 8, 0x9c, 0x40, 0, 53, 0, 8, 0, 0]);
        let packet = wrap(PROTO_IPV4, &inner, &buyer, &ours);
        let flow = carry.flow(mine.into()).unwrap();
        flow.meters.up.hold(Some(1.0));
        let went = (0..2000).filter(|_| carry.take(&packet).is_some()).count();
        assert!((1..2000).contains(&went), "{went}");
        assert_eq!(seats.session().used, (went * inner.len()) as u64);

        assert!(tokio::time::timeout(Duration::from_millis(50), flow.carried()).await.is_err());
        Carrier::drop(&*seats, "p1").await.unwrap();
        Carrier::put(&*seats, package("p2")).await.unwrap();
        tokio::time::timeout(REFRESH * 2, flow.carried()).await.expect("its connections end");
    }
}
