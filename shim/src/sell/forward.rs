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
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use fips_exit_net::{PROTO_IPV4, PROTO_IPV6};
use ipstack::{IpStack, IpStackConfig, IpStackStream, TcpConfig, TcpOptions};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpSocket, UdpSocket};
use tokio::sync::mpsc;

use super::carrier::Seats;
use super::listen::{Device, Egress};
use super::ping::Pings;
use super::reach::{self, Networks};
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
/// Packets waiting for a stack.
const QUEUE: usize = 1024;
/// Buyers whose fragments are being put together, before the ones no
/// longer carried are let go.
const PIECES: usize = 64;
pub(super) const HOP_LIMIT: u8 = 64;
/// How long the buyer's side gets to take the FIN that ends its connection.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);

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
            ids: AtomicU32::new(0),
        }
    }

    /// How many connections are open, of all buyers.
    pub fn open(&self) -> usize {
        lock(&self.flows).values().sum()
    }

    /// The inner packet of `outer`, where it goes on: a buyer's own, of a
    /// package carried, for where buyers may go, and what its stack takes;
    /// IPv6 only while the phone has it ([`super::reach`]); counted.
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
            || (proto == PROTO_IPV6 && !networks.ipv6())
            || !reach::may_go(inner, &networks)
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
        Some(Flow { carry: self.clone(), buyer, account })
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
    /// Done once its buyer is no longer carried.
    pub(super) async fn carried(&self) {
        let mut tick = tokio::time::interval(REFRESH);
        loop {
            tick.tick().await;
            if self.carry.seats.carries(self.buyer, now()).is_none() {
                return;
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
            tokio::select! {
                _ = tokio::io::copy_bidirectional(&mut buyer, &mut server) => {}
                () = self.carried() => {}
            }
        }
        // A FIN, so that the buyer's side knows (forward.rs,
        // `close_app_side`): tried while something is still in flight.
        for _ in 0..3 {
            if tokio::time::timeout(CLOSE_TIMEOUT, buyer.shutdown()).await.is_ok() {
                break;
            }
        }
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
        if server.connect(to).await.is_err() {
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
                    Ok(n) => if server.send(&up[..n]).await.is_err() { return },
                },
                read = server.recv(&mut down) => match read {
                    Ok(n) if n > most => continue,
                    Ok(n) => if buyer.write_all(&down[..n]).await.is_err() { return },
                    Err(_) => return,
                },
                () = &mut carried => return,
            }
        }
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

    /// A buyer's IPv6 is carried only while the phone has a global IPv6
    /// address; its IPv4 either way.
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
        let only_v4 = Networks::new(vec![("10.1.2.3".parse().unwrap(), 30), ("fe80::1".parse().unwrap(), 64)]);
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
        *networks.write().unwrap() = Networks::new(vec![("2a02:1::5".parse().unwrap(), 64)]);
        assert_eq!(carry.take(&six), Some(&inner6[..]));
    }
}
