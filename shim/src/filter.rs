//! Stateful inbound firewall for the mesh→app TUN path.
//!
//! Being on the mesh is otherwise equivalent to sharing a LAN with every
//! authorized node: the bridge writes every decrypted inbound packet into
//! the TUN and the kernel delivers by destination port, with no filter. This
//! module closes that: **new** inbound TCP/UDP flows are denied unless their
//! destination port is allowlisted, while
//! - return traffic of outbound-initiated flows always passes (a flow table
//!   keyed on the outbound 4-tuple, refreshed by traffic in both directions),
//! - of ICMPv6, echo requests pass (the kernel answers pings), echo replies
//!   pass for a ping an app sent (recorded by its identifier on the way out),
//!   and errors (destination unreachable, packet too big, time exceeded,
//!   parameter problem) pass when the packet they quote is one this phone
//!   sent on a recorded flow: path MTU discovery and a refused connection's
//!   quick failure depend on them. A reply or an error does not keep a flow
//!   alive. Every other type (neighbour discovery, router advertisements,
//!   redirects, multicast listener queries) means nothing on a
//!   point-to-point tunnel and is dropped.
//!
//! The node's own Destination Unreachable for a first packet it cannot
//! deliver comes through here, and passes because the pump's reader records
//! the flow before it hands the packet to the node
//! (`engine::tests::an_unreachable_exit_blocks_but_the_mesh_still_works`
//! waits for that answer from a started node). What the node's processor
//! refuses at once (`TunPacketAction::Respond`) goes straight back to the
//! TUN and never meets this filter. Of the shim's own flows (`meshhttp`,
//! `meshudp`, `meshtcp`, and its pings), `Divert` claims the replies, echo
//! replies and Destination Unreachables (from the flow's remote or the node
//! itself) before they get here; any other error about one finds no
//! recorded flow and is dropped, where the kernel, which holds no socket for
//! it, used to throw it away.
//!
//! The ICMPv6 rules are those of Myco's fips-host
//! (`fips-host/src/tun/firewall.rs`, MIT), whose firewall began as a port of
//! this one.
//!
//! fips itself needs no inbound TUN ports: the mesh protocol rides the UDP
//! underlay sockets, and the in-process DNS responder binds loopback — so
//! the default allowlist is empty (pure default-deny).
//!
//! Packets whose IPv6 next-header is anything other than TCP/UDP/ICMPv6
//! (extension headers, fragments) are dropped inbound and ignored outbound —
//! app traffic on the mesh never carries them in practice, and parsing
//! header chains would give the filter an attack surface of its own. So a
//! datagram the kernel had to send in fragments (UDP over 1232 bytes)
//! records no flow: neither a reply nor an error about it gets in, and the
//! app waits for its own timeout.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const PROTO_TCP: u8 = 6;
const PROTO_UDP: u8 = 17;
const PROTO_ICMPV6: u8 = 58;

const ICMP_ECHO_REQUEST: u8 = 128;
const ICMP_ECHO_REPLY: u8 = 129;
/// Where an ICMPv6 message's body starts: after the IPv6 header and the
/// 8-byte ICMPv6 header (type, code, checksum, then an echo's identifier and
/// sequence, or an error's MTU, pointer or unused word). An error's body is
/// the packet it is about.
const ICMP_BODY: usize = 48;

/// Idle timeouts after which a tracked flow no longer admits inbound
/// traffic. TCP gets the longer window (idle-but-established connections);
/// UDP "flows" are request/response shaped.
pub(crate) const TCP_IDLE: Duration = Duration::from_secs(600);
pub(crate) const UDP_IDLE: Duration = Duration::from_secs(180);

/// Bound on tracked flows; beyond it, expired entries are purged and — if
/// still full — the oldest entry is evicted. 4096 is far above what a
/// phone's covered apps hold open concurrently.
const MAX_FLOWS: usize = 4096;

/// An outbound-initiated flow, from our side's perspective. An IPv4 peer
/// (the exit-node path, [`crate::exit`]) is stored IPv4-mapped.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) struct FlowKey {
    pub proto: u8,
    /// Our port (the packet's source port outbound, destination inbound);
    /// for an ICMP echo, its identifier.
    pub local_port: u16,
    /// The peer's address.
    pub remote_addr: [u8; 16],
    /// The peer's port (0 for an ICMP echo).
    pub remote_port: u16,
}

/// Outbound-initiated flows, bounded ([`MAX_FLOWS`]) and idle-expiring
/// ([`TCP_IDLE`] for TCP, [`UDP_IDLE`] for anything else). Shared by the
/// mesh firewall here and the exit node's reply check.
#[derive(Default)]
pub(crate) struct FlowTable {
    flows: Mutex<HashMap<FlowKey, Instant>>,
}

impl FlowTable {
    /// Record or refresh an outbound flow.
    pub fn note(&self, key: FlowKey) {
        let now = Instant::now();
        let mut flows = self.flows.lock().unwrap();
        if flows.len() >= MAX_FLOWS && !flows.contains_key(&key) {
            flows.retain(|k, seen| now.duration_since(*seen) < idle_limit(k.proto));
            if flows.len() >= MAX_FLOWS {
                // Still full of live flows: evict the stalest one.
                if let Some(oldest) = flows.iter().min_by_key(|(_, t)| **t).map(|(k, _)| *k) {
                    flows.remove(&oldest);
                }
            }
        }
        flows.insert(key, now);
    }

    /// True if `key` is a live flow; inbound traffic keeps it alive.
    pub fn admits(&self, key: &FlowKey) -> bool {
        let now = Instant::now();
        let mut flows = self.flows.lock().unwrap();
        match flows.get_mut(key) {
            Some(seen) if now.duration_since(*seen) < idle_limit(key.proto) => {
                *seen = now;
                true
            }
            Some(_) => {
                flows.remove(key);
                false
            }
            None => false,
        }
    }

    /// True if `key` is a live flow, without refreshing it: for the exit
    /// node's replies, where the sender must not be able to keep a flow
    /// alive, and for an ICMP error or echo reply, which says nothing about
    /// whether the flow is still wanted.
    pub fn contains(&self, key: &FlowKey) -> bool {
        let flows = self.flows.lock().unwrap();
        flows
            .get(key)
            .is_some_and(|seen| seen.elapsed() < idle_limit(key.proto))
    }

    /// Drop `key`: the flow has ended.
    pub fn forget(&self, key: &FlowKey) {
        self.flows.lock().unwrap().remove(key);
    }

    pub fn clear(&self) {
        self.flows.lock().unwrap().clear();
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.flows.lock().unwrap().len()
    }

    /// Age every entry by `by` (tests of the idle limits).
    #[cfg(test)]
    pub fn backdate(&self, by: Duration) {
        for t in self.flows.lock().unwrap().values_mut() {
            *t -= by;
        }
    }
}

/// The parsed transport header of a plain (extension-header-free) IPv6
/// packet.
struct Parsed {
    proto: u8,
    src_addr: [u8; 16],
    src_port: u16,
    dst_port: u16,
}

/// Parse proto + addresses + ports out of an IPv6 packet with the transport
/// header directly after the fixed header. Returns `None` for anything else
/// (non-IPv6, truncated, extension headers). ICMPv6 parses with ports 0.
fn parse(packet: &[u8]) -> Option<Parsed> {
    if packet.len() < 40 || packet[0] >> 4 != 6 {
        return None;
    }
    let proto = packet[6];
    let mut src_addr = [0u8; 16];
    src_addr.copy_from_slice(&packet[8..24]);
    match proto {
        PROTO_ICMPV6 => Some(Parsed {
            proto,
            src_addr,
            src_port: 0,
            dst_port: 0,
        }),
        PROTO_TCP | PROTO_UDP => {
            let l4 = packet.get(40..44)?;
            Some(Parsed {
                proto,
                src_addr,
                src_port: u16::from_be_bytes([l4[0], l4[1]]),
                dst_port: u16::from_be_bytes([l4[2], l4[3]]),
            })
        }
        _ => None,
    }
}

/// The flow of a ping to `remote`, by its identifier: `packet` (from its
/// IPv6 header) is an ICMPv6 echo of type `kind` with the whole ICMPv6
/// header, or this is `None`.
fn echo_flow(packet: &[u8], kind: u8, remote: [u8; 16]) -> Option<FlowKey> {
    if packet.len() < ICMP_BODY || packet[6] != PROTO_ICMPV6 || packet[40] != kind {
        return None;
    }
    Some(FlowKey {
        proto: PROTO_ICMPV6,
        local_port: u16::from_be_bytes([packet[44], packet[45]]),
        remote_addr: remote,
        remote_port: 0,
    })
}

/// The flow an ICMPv6 error is about: the packet it quotes, which this phone
/// sent, so the quote's source is the local end and must be the address the
/// error is sent to. `None` when the quote is too short to tell, or is of
/// nothing this filter records (TCP, UDP and pings).
fn quoted_flow(packet: &[u8]) -> Option<FlowKey> {
    let quoted = packet.get(ICMP_BODY..)?;
    if quoted.len() < 44 || quoted[0] >> 4 != 6 || quoted[8..24] != packet[24..40] {
        return None;
    }
    let mut remote = [0u8; 16];
    remote.copy_from_slice(&quoted[24..40]);
    match quoted[6] {
        PROTO_TCP | PROTO_UDP => Some(FlowKey {
            proto: quoted[6],
            local_port: u16::from_be_bytes([quoted[40], quoted[41]]),
            remote_addr: remote,
            remote_port: u16::from_be_bytes([quoted[42], quoted[43]]),
        }),
        _ => echo_flow(quoted, ICMP_ECHO_REQUEST, remote),
    }
}

fn idle_limit(proto: u8) -> Duration {
    if proto == PROTO_TCP {
        TCP_IDLE
    } else {
        UDP_IDLE
    }
}

/// See the module docs. One instance per engine start, shared by the pump's
/// reader (outbound flow tracking) and bridge (inbound verdicts) threads.
pub struct InboundFilter {
    allowed_ports: Vec<u16>,
    flows: FlowTable,
}

impl InboundFilter {
    pub fn new(mut allowed_ports: Vec<u16>) -> Self {
        allowed_ports.sort_unstable();
        allowed_ports.dedup();
        Self {
            allowed_ports,
            flows: FlowTable::default(),
        }
    }

    /// Record/refresh the flow of an outbound mesh packet (call for packets
    /// the node's processor forwards into the mesh).
    pub fn note_outbound(&self, packet: &[u8]) {
        let Some(p) = parse(packet) else { return };
        let mut dst_addr = [0u8; 16];
        dst_addr.copy_from_slice(&packet[24..40]);
        let key = if p.proto == PROTO_ICMPV6 {
            // Of ICMPv6, only a ping opens a flow: its replies.
            let Some(key) = echo_flow(packet, ICMP_ECHO_REQUEST, dst_addr) else {
                return;
            };
            key
        } else {
            FlowKey {
                proto: p.proto,
                local_port: p.src_port,
                remote_addr: dst_addr,
                remote_port: p.dst_port,
            }
        };
        self.flows.note(key);
    }

    /// Verdict for a mesh→app packet about to be written to the TUN.
    pub fn allow_inbound(&self, packet: &[u8]) -> bool {
        let Some(p) = parse(packet) else {
            return false; // extension headers / non-IPv6: default-deny
        };
        if p.proto == PROTO_ICMPV6 {
            if packet.len() < ICMP_BODY {
                return false;
            }
            // A reply or an error says nothing about whether the flow is
            // still wanted, so neither refreshes it.
            return match packet[40] {
                ICMP_ECHO_REQUEST => true,
                ICMP_ECHO_REPLY => echo_flow(packet, ICMP_ECHO_REPLY, p.src_addr)
                    .is_some_and(|key| self.flows.contains(&key)),
                1..=4 => quoted_flow(packet).is_some_and(|key| self.flows.contains(&key)),
                _ => false,
            };
        }
        if self.allowed_ports.binary_search(&p.dst_port).is_ok() {
            return true;
        }
        self.flows.admits(&FlowKey {
            proto: p.proto,
            local_port: p.dst_port,
            remote_addr: p.src_addr,
            remote_port: p.src_port,
        })
    }

    /// `(proto, dst_port, src)` of a denied packet, for the drop log. The
    /// port is there only for a TCP or UDP packet the filter could read:
    /// the one a setting could allow.
    pub fn describe(packet: &[u8]) -> (u8, Option<u16>, std::net::Ipv6Addr) {
        match parse(packet) {
            Some(p) => (
                p.proto,
                (p.proto != PROTO_ICMPV6).then_some(p.dst_port),
                std::net::Ipv6Addr::from(p.src_addr),
            ),
            None => (
                packet.get(6).copied().unwrap_or(0),
                None,
                std::net::Ipv6Addr::UNSPECIFIED,
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(last: u8) -> [u8; 16] {
        let mut a = [0u8; 16];
        a[0] = 0xfd;
        a[15] = last;
        a
    }

    /// Minimal IPv6 packet: fixed header + 4 bytes of ports (enough for the
    /// filter's parser; real payloads don't change verdicts).
    fn pkt(proto: u8, src: [u8; 16], sport: u16, dst: [u8; 16], dport: u16) -> Vec<u8> {
        let mut p = vec![0u8; 44];
        p[0] = 6 << 4;
        p[6] = proto;
        p[8..24].copy_from_slice(&src);
        p[24..40].copy_from_slice(&dst);
        p[40..42].copy_from_slice(&sport.to_be_bytes());
        p[42..44].copy_from_slice(&dport.to_be_bytes());
        p
    }

    /// An ICMPv6 message of `kind` with the whole 8-byte ICMPv6 header;
    /// `ident` is an echo's identifier.
    fn icmp(src: [u8; 16], dst: [u8; 16], kind: u8, ident: u16) -> Vec<u8> {
        let mut p = pkt(PROTO_ICMPV6, src, 0, dst, 0);
        p.resize(ICMP_BODY, 0);
        p[40] = kind;
        p[44..46].copy_from_slice(&ident.to_be_bytes());
        p
    }

    /// An ICMPv6 error of `kind` from `from` to `to`, quoting `invoking`.
    fn icmp_error(from: [u8; 16], to: [u8; 16], kind: u8, invoking: &[u8]) -> Vec<u8> {
        let mut p = icmp(from, to, kind, 0);
        p.extend_from_slice(invoking);
        p
    }

    const US: u8 = 1;
    const PEER: u8 = 2;
    const OTHER: u8 = 3;

    #[test]
    fn default_deny_new_inbound() {
        let f = InboundFilter::new(vec![]);
        assert!(!f.allow_inbound(&pkt(PROTO_TCP, addr(PEER), 40000, addr(US), 8080)));
        assert!(!f.allow_inbound(&pkt(PROTO_UDP, addr(PEER), 40000, addr(US), 5000)));
    }

    #[test]
    fn allowlisted_port_admits_both_protocols() {
        let f = InboundFilter::new(vec![8080]);
        assert!(f.allow_inbound(&pkt(PROTO_TCP, addr(PEER), 40000, addr(US), 8080)));
        assert!(f.allow_inbound(&pkt(PROTO_UDP, addr(PEER), 40000, addr(US), 8080)));
        assert!(!f.allow_inbound(&pkt(PROTO_TCP, addr(PEER), 40000, addr(US), 8081)));
    }

    #[test]
    fn echo_requests_pass_and_echo_replies_only_answer_our_pings() {
        let f = InboundFilter::new(vec![]);
        assert!(f.allow_inbound(&icmp(addr(PEER), addr(US), ICMP_ECHO_REQUEST, 7)));
        assert!(!f.allow_inbound(&icmp(addr(PEER), addr(US), ICMP_ECHO_REPLY, 7)));
        f.note_outbound(&icmp(addr(US), addr(PEER), ICMP_ECHO_REQUEST, 7));
        assert!(f.allow_inbound(&icmp(addr(PEER), addr(US), ICMP_ECHO_REPLY, 7)));
        // Another identifier, or another peer.
        assert!(!f.allow_inbound(&icmp(addr(PEER), addr(US), ICMP_ECHO_REPLY, 8)));
        assert!(!f.allow_inbound(&icmp(addr(OTHER), addr(US), ICMP_ECHO_REPLY, 7)));
        // The kernel answering a ping opens no flow.
        f.note_outbound(&icmp(addr(US), addr(OTHER), ICMP_ECHO_REPLY, 9));
        assert!(!f.allow_inbound(&icmp(addr(OTHER), addr(US), ICMP_ECHO_REPLY, 9)));
        assert_eq!(f.flows.len(), 1);
    }

    #[test]
    fn icmp_errors_pass_only_about_a_recorded_flow() {
        let f = InboundFilter::new(vec![]);
        let sent = pkt(PROTO_TCP, addr(US), 40000, addr(PEER), 80);
        // Packet too big (2) from a node on the path; unreachable (1) from
        // the peer, or from the node for a first SYN it cannot deliver.
        let too_big = icmp_error(addr(OTHER), addr(US), 2, &sent);
        let unreachable = icmp_error(addr(PEER), addr(US), 1, &sent);
        assert!(!f.allow_inbound(&too_big), "no such flow yet");
        f.note_outbound(&sent);
        assert!(f.allow_inbound(&too_big));
        assert!(f.allow_inbound(&unreachable));
        // Time exceeded (3), parameter problem (4).
        assert!(f.allow_inbound(&icmp_error(addr(OTHER), addr(US), 3, &sent)));
        assert!(f.allow_inbound(&icmp_error(addr(PEER), addr(US), 4, &sent)));
        // Quoting a flow the phone never opened.
        let other_flow = pkt(PROTO_TCP, addr(US), 40001, addr(PEER), 80);
        assert!(!f.allow_inbound(&icmp_error(addr(PEER), addr(US), 1, &other_flow)));
        // Quoting a recorded flow, but sent to an address that is not its source.
        assert!(!f.allow_inbound(&icmp_error(addr(PEER), addr(9), 1, &sent)));
        // Too short to carry a quote, or a quote cut before its ports.
        assert!(!f.allow_inbound(&icmp(addr(PEER), addr(US), 1, 0)));
        assert!(!f.allow_inbound(&icmp_error(addr(PEER), addr(US), 1, &sent[..43])));
        // About a ping the phone sent.
        let ping = icmp(addr(US), addr(PEER), ICMP_ECHO_REQUEST, 9);
        assert!(!f.allow_inbound(&icmp_error(addr(OTHER), addr(US), 3, &ping)));
        f.note_outbound(&ping);
        assert!(f.allow_inbound(&icmp_error(addr(OTHER), addr(US), 3, &ping)));
    }

    #[test]
    fn icmp_errors_and_echo_replies_do_not_keep_a_flow_alive() {
        let f = InboundFilter::new(vec![]);
        let sent = pkt(PROTO_UDP, addr(US), 40000, addr(PEER), 53);
        f.note_outbound(&sent);
        f.note_outbound(&icmp(addr(US), addr(PEER), ICMP_ECHO_REQUEST, 7));
        f.flows.backdate(UDP_IDLE - Duration::from_secs(1));
        assert!(f.allow_inbound(&icmp_error(addr(PEER), addr(US), 1, &sent)));
        assert!(f.allow_inbound(&icmp(addr(PEER), addr(US), ICMP_ECHO_REPLY, 7)));
        // Had either refreshed its flow, both would still be live.
        f.flows.backdate(Duration::from_secs(2));
        assert!(!f.allow_inbound(&pkt(PROTO_UDP, addr(PEER), 53, addr(US), 40000)));
        assert!(!f.allow_inbound(&icmp(addr(PEER), addr(US), ICMP_ECHO_REPLY, 7)));
    }

    /// The drop log names a port only where a setting could allow one.
    #[test]
    fn a_denied_packet_has_a_port_only_when_tcp_or_udp_could_be_read() {
        let tcp = pkt(PROTO_TCP, addr(PEER), 40000, addr(US), 8080);
        assert_eq!(InboundFilter::describe(&tcp).1, Some(8080));
        assert_eq!(
            InboundFilter::describe(&pkt(PROTO_UDP, addr(PEER), 1, addr(US), 53)).1,
            Some(53)
        );
        assert_eq!(
            InboundFilter::describe(&tcp[..42]),
            (PROTO_TCP, None, std::net::Ipv6Addr::UNSPECIFIED)
        );
        assert_eq!(
            InboundFilter::describe(&icmp(addr(PEER), addr(US), 135, 0)).1,
            None
        );
        assert_eq!(
            InboundFilter::describe(&pkt(44, addr(PEER), 1, addr(US), 80)).1,
            None
        );
    }

    #[test]
    fn other_icmpv6_is_dropped() {
        let f = InboundFilter::new(vec![0]);
        // Multicast listener query, router solicitation and advertisement,
        // neighbour solicitation and advertisement, redirect, MLDv2 report,
        // and a type with no meaning yet.
        for kind in [130, 133, 134, 135, 136, 137, 143, 200] {
            assert!(
                !f.allow_inbound(&icmp(addr(PEER), addr(US), kind, 0)),
                "type {kind}"
            );
        }
        // An echo request cut short of its ICMPv6 header.
        let short = icmp(addr(PEER), addr(US), ICMP_ECHO_REQUEST, 0);
        assert!(!f.allow_inbound(&short[..44]));
        // ...which opens no flow on the way out either.
        f.note_outbound(&icmp(addr(US), addr(PEER), ICMP_ECHO_REQUEST, 0)[..44]);
        assert_eq!(f.flows.len(), 0);
    }

    #[test]
    fn outbound_flow_admits_return_traffic_only_from_that_peer() {
        let f = InboundFilter::new(vec![]);
        f.note_outbound(&pkt(PROTO_TCP, addr(US), 40000, addr(PEER), 80));
        // Exact reverse tuple: allowed.
        assert!(f.allow_inbound(&pkt(PROTO_TCP, addr(PEER), 80, addr(US), 40000)));
        // Same ports from a different peer: denied.
        assert!(!f.allow_inbound(&pkt(PROTO_TCP, addr(3), 80, addr(US), 40000)));
        // Different source port from the right peer: denied.
        assert!(!f.allow_inbound(&pkt(PROTO_TCP, addr(PEER), 81, addr(US), 40000)));
        // Wrong protocol: denied.
        assert!(!f.allow_inbound(&pkt(PROTO_UDP, addr(PEER), 80, addr(US), 40000)));
    }

    #[test]
    fn extension_headers_denied() {
        let f = InboundFilter::new(vec![0]); // even a 0 allowlist entry is moot
        let frag = pkt(44, addr(PEER), 0, addr(US), 0); // fragment header
        assert!(!f.allow_inbound(&frag));
        let v4 = vec![0x45u8; 44];
        assert!(!f.allow_inbound(&v4));
    }

    #[test]
    fn flow_expires_after_idle() {
        let f = InboundFilter::new(vec![]);
        f.note_outbound(&pkt(PROTO_UDP, addr(US), 40000, addr(PEER), 53));
        // Backdate the entry past the UDP idle limit.
        f.flows.backdate(UDP_IDLE + Duration::from_secs(1));
        assert!(!f.allow_inbound(&pkt(PROTO_UDP, addr(PEER), 53, addr(US), 40000)));
    }

    #[test]
    fn flow_table_bounded() {
        let f = InboundFilter::new(vec![]);
        for i in 0..(MAX_FLOWS + 100) {
            let port = 1024 + (i % 60000) as u16;
            let peer = addr((i % 250) as u8);
            f.note_outbound(&pkt(PROTO_UDP, addr(US), port, peer, 9999));
        }
        assert!(f.flows.len() <= MAX_FLOWS);
    }
}
