//! A paid buyer's pings, out of the phone's uplink
//! (docs/selling-internet.md, *What buyers may reach*).
//!
//! `ipstack` carries TCP and UDP. An echo request goes out by a ping socket
//! (ICMP on a datagram socket), which Android lets every app open: the
//! kernel gives it an identifier of its own and hands back the replies to
//! that alone, so a buyer can neither send other ICMP nor hear another's. It
//! hands them back from any host, though: those not from where the ping went
//! are dropped here.
//! The reply gets the buyer's identifier back, and its checksum with it.
//! ICMP errors do not come back, so there is no traceroute through a phone.

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::os::fd::{FromRawFd, OwnedFd};
use std::sync::Arc;
use std::time::Duration;

use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::forward::{Carry, Flow, HOP_LIMIT, UDP_MTU};

pub const ICMP: u8 = 1;
pub const ICMPV6: u8 = 58;
/// An echo request's type, and its reply's.
const ECHO: (u8, u8) = (8, 0);
const ECHO_V6: (u8, u8) = (128, 129);
/// The ICMP header of an echo: type, code, checksum, identifier, sequence.
const HEADER: usize = 8;
/// A buyer's pings with no reply for this long have ended: its next goes by
/// a new socket, which a phone that lost a network since has on another.
const IDLE: Duration = Duration::from_secs(10);
/// What a reply is read into: more than goes back, so that one too big is
/// known, and dropped.
const REPLY: usize = 2048;
/// Requests waiting for their socket.
const QUEUE: usize = 16;

/// Whether `icmp`, under `protocol`, is an echo request.
pub fn is_request(protocol: u8, icmp: &[u8]) -> bool {
    let kind = if protocol == ICMP { ECHO.0 } else { ECHO_V6.0 };
    icmp.len() >= HEADER && icmp[..2] == [kind, 0]
}

/// Whose pings, to where, with which identifier.
type Key = (IpAddr, IpAddr, [u8; 2]);

/// The buyers' pings under way.
#[derive(Default)]
pub struct Pings(HashMap<Key, mpsc::Sender<Vec<u8>>>);

impl Pings {
    /// Send `inner` on, an echo request that may go out
    /// ([`super::reach::may_go`]): by the socket its earlier ones went by, or
    /// a new one, in a place of its buyer's, where it has one left.
    pub fn send(&mut self, inner: &[u8], carry: &Arc<Carry>) {
        let Some((from, to, icmp)) = parts(inner) else { return };
        let key = (from, to, [icmp[4], icmp[5]]);
        let mut request = icmp.to_vec();
        if let Some(under_way) = self.0.get(&key) {
            match under_way.try_send(request) {
                Err(mpsc::error::TrySendError::Closed(back)) => request = back,
                _ => return,
            }
        }
        let Some(flow) = carry.flow(from) else { return };
        self.0.retain(|_, requests| !requests.is_closed());
        let (requests, queue) = mpsc::channel(QUEUE);
        let _ = requests.try_send(request);
        self.0.insert(key, requests);
        tokio::spawn(async move {
            if let Err(e) = pinged(flow, key, queue).await {
                tracing::debug!("selling: a buyer's ping: {e}");
            }
        });
    }
}

/// How long replies are waited for.
struct Wait {
    till: Instant,
    /// A request was sent since the last reply.
    asked: bool,
}

impl Wait {
    fn new(now: Instant) -> Wait {
        Wait { till: now + IDLE, asked: false }
    }

    /// A request was sent: others after it, unanswered, do not put off the
    /// end.
    fn asked(&mut self, now: Instant) {
        if !self.asked {
            *self = Wait { till: now + IDLE, asked: true };
        }
    }

    fn answered(&mut self, now: Instant) {
        *self = Wait::new(now);
    }
}

/// Send what comes on `requests`, and its replies back, till there are none
/// for a while or the buyer is no longer carried.
async fn pinged(flow: Flow, key: Key, mut requests: mpsc::Receiver<Vec<u8>>) -> io::Result<()> {
    let to = (flow.carry.dial)(SocketAddr::new(key.1, 0));
    let socket = socket(to.is_ipv4())?;
    socket.connect(to).await?;
    let mut reply = vec![0u8; REPLY];
    let mut wait = Wait::new(Instant::now());
    let carried = flow.carried();
    tokio::pin!(carried);
    loop {
        let (read, sender) = tokio::select! {
            request = requests.recv() => match request {
                Some(request) => {
                    socket.send(&request).await?;
                    flow.meters.up.linked(request.len() as i64);
                    wait.asked(Instant::now());
                    continue;
                }
                None => return Ok(()),
            },
            read = socket.recv_from(&mut reply) => read?,
            () = tokio::time::sleep_until(wait.till) => return Ok(()),
            () = &mut carried => return Ok(()),
        };
        if sender.ip() != to.ip() {
            continue;
        }
        if let Some(packet) = answer(key, &reply[..read]) {
            wait.answered(Instant::now());
            flow.meters.down.linked(read as i64);
            // Beyond its share: dropped, as by a full link.
            if !flow.meters.down.datagram(read) {
                continue;
            }
            flow.carry.back(packet);
        }
    }
}

/// A ping socket, for IPv4 or IPv6.
pub(super) fn socket(v4: bool) -> io::Result<UdpSocket> {
    let (family, protocol) =
        if v4 { (libc::AF_INET, libc::IPPROTO_ICMP) } else { (libc::AF_INET6, libc::IPPROTO_ICMPV6) };
    let kind = libc::SOCK_DGRAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK;
    // SAFETY: no pointer goes in, and what comes out is checked.
    let fd = unsafe { libc::socket(family, kind, protocol) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` was just opened, and nothing else has it.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    // It is sent on and read as a UDP socket is.
    UdpSocket::from_std(fd.into())
}

/// Who sent `inner`, a whole packet with no fragment in it, to where, and
/// the ICMP in it.
fn parts(inner: &[u8]) -> Option<(IpAddr, IpAddr, &[u8])> {
    let (from, to, header) = if inner[0] >> 4 == 4 {
        let at = |i: usize| Some(Ipv4Addr::from(<[u8; 4]>::try_from(inner.get(i..i + 4)?).ok()?));
        (at(12)?.into(), at(16)?.into(), usize::from(inner[0] & 0x0f) * 4)
    } else {
        let at = |i: usize| Some(Ipv6Addr::from(<[u8; 16]>::try_from(inner.get(i..i + 16)?).ok()?));
        (at(8)?.into(), at(24)?.into(), 40)
    };
    Some((from, to, inner.get(header..).filter(|icmp| icmp.len() >= HEADER)?))
}

/// The packet that takes `reply`, as the socket gave it, to the buyer: from
/// where it had sent to, with its own identifier. `None` for what is no echo
/// reply, or too big for a tunnel's packet (a reply is as long as its
/// request, but where its sender will have it otherwise).
fn answer((buyer, from, id): Key, reply: &[u8]) -> Option<Vec<u8>> {
    let kind = if from.is_ipv4() { ECHO.1 } else { ECHO_V6.1 };
    let most = usize::from(UDP_MTU) - if from.is_ipv4() { 20 } else { 40 };
    if !(HEADER..=most).contains(&reply.len()) || reply[..2] != [kind, 0] {
        return None;
    }
    let mut icmp = reply.to_vec();
    icmp[2..4].fill(0);
    icmp[4..6].copy_from_slice(&id);
    let length = icmp.len() as u16;
    let mut packet = match (from, buyer) {
        (IpAddr::V4(from), IpAddr::V4(to)) => {
            let sum = checksum(&[&icmp]);
            icmp[2..4].copy_from_slice(&sum.to_be_bytes());
            let mut header = vec![0x45, 0];
            header.extend_from_slice(&(20 + length).to_be_bytes());
            header.extend_from_slice(&[0, 0, 0x40, 0, HOP_LIMIT, ICMP, 0, 0]);
            header.extend_from_slice(&from.octets());
            header.extend_from_slice(&to.octets());
            let sum = checksum(&[&header]);
            header[10..12].copy_from_slice(&sum.to_be_bytes());
            header
        }
        (IpAddr::V6(from), IpAddr::V6(to)) => {
            let addresses = [from.octets(), to.octets()].concat();
            let sum = checksum(&[&addresses, &[0, 0], &length.to_be_bytes(), &[0, 0, 0, ICMPV6], &icmp]);
            icmp[2..4].copy_from_slice(&sum.to_be_bytes());
            let mut header = vec![0x60, 0, 0, 0];
            header.extend_from_slice(&length.to_be_bytes());
            header.extend_from_slice(&[ICMPV6, HOP_LIMIT]);
            header.extend_from_slice(&addresses);
            header
        }
        _ => return None,
    };
    packet.extend_from_slice(&icmp);
    Some(packet)
}

/// The Internet checksum (RFC 1071) of `parts` one after another, each but
/// the last of an even length.
pub(super) fn checksum(parts: &[&[u8]]) -> u16 {
    let words = parts.iter().flat_map(|part| part.chunks(2));
    let mut sum: u32 = words.map(|word| u32::from(word[0]) << 8 | u32::from(*word.get(1).unwrap_or(&0))).sum();
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reply too big for a tunnel's packet is dropped, not cut short, and
    /// so is what is no echo reply.
    #[test]
    fn a_reply_goes_back_whole_or_not() {
        let (four, six) = (("100.64.0.9", "8.8.8.8"), ("fd99::2", "2001:4860::8888"));
        for ((buyer, from), kind, most) in [(four, 0, 1260), (six, 129, 1240)] {
            let key = (buyer.parse().unwrap(), from.parse().unwrap(), [0, 7]);
            let reply = |kind: u8, length: usize| answer(key, &[&[kind, 0][..], &vec![1; length - 2]].concat());
            assert_eq!(reply(kind, most).unwrap().len(), 1280);
            assert_eq!(reply(kind, most + 1), None);
            assert_eq!(reply(3, 64), None, "an error");
            assert_eq!(reply(kind, HEADER - 1), None);
        }
    }

    /// Pings that are not answered end, however many follow; those that are
    /// go on.
    #[test]
    fn pings_with_no_reply_end() {
        let (start, second) = (Instant::now(), Duration::from_secs(1));
        let mut wait = Wait::new(start);
        for n in 0..9 {
            wait.asked(start + second * n);
        }
        assert_eq!(wait.till, start + IDLE);
        wait.answered(start + second * 9);
        wait.asked(start + second * 18);
        assert_eq!(wait.till, start + second * 18 + IDLE, "one after a while has as long");
    }
}
