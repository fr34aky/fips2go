//! What a buyer's packet may be, and where it may go
//! (docs/selling-internet.md, *What buyers may reach*).
//!
//! A buyer's packet is its own: of the family its tunnel names (next header
//! 4 or 41), whole, from its own inner address, the IPv4 one only where it
//! holds it ([`super::carrier`]), as fips-exit's daemon admits a client's.
//! It goes out only to the public internet: not to what fips-exit-net
//! lists as not public (the exits' own list), not to a network the phone is
//! on nor one of its addresses ([`Networks`]), not to TCP port 25, and only
//! as TCP, UDP or a ping (an echo request, [`super::ping`]), which are what
//! the phone carries. Nor as a fragment, which it does not put together.
//!
//! Through a NAT64 prefix, a mobile network that translates reaches any
//! IPv4 address (RFC 6052). The exits' list holds the well-known ones (in
//! `::/8`); a carrier's own is found as its resolvers synthesize it (RFC
//! 7050, [`super::dns::nat64`]) and refused as they are. And a buyer's
//! IPv6 is carried only while the phone's own would go out from a global
//! address ([`ipv6_way_out`]): the stack answers a connection before it is dialed, so with none it would
//! seem to open and close at once, and a browser would not try IPv4.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, UdpSocket};

use fips_exit_net::{PROTO_IPV4, blocked_v4, blocked_v6};

use super::ping::{self, ICMP, ICMPV6};

const TCP: u8 = 6;
const UDP: u8 = 17;
/// Server-to-server mail: nobody sends it from a phone, every spammer from
/// an exit.
const SMTP: u16 = 25;

/// The networks the phone is on: each address it has, with its prefix;
/// the address its IPv6 goes out to the internet from, where it does; and
/// the uplink's own NAT64 prefixes.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Networks {
    held: Vec<(IpAddr, u8)>,
    way_out: Option<Ipv6Addr>,
    nat64: Vec<(Ipv6Addr, u8)>,
}

/// The widest network a phone is taken to be on: an interface's wider than
/// this (a point-to-point link with no netmask reads as `/0`) is taken as
/// its address alone, and does not stand for the whole internet.
const WIDEST_V4: u8 = 8;
const WIDEST_V6: u8 = 16;

impl Networks {
    pub fn new(held: Vec<(IpAddr, u8)>) -> Networks {
        let held = held
            .into_iter()
            .map(|(address, len)| match address {
                IpAddr::V4(_) if len < WIDEST_V4 => (address, 32),
                IpAddr::V6(_) if len < WIDEST_V6 => (address, 128),
                _ => (address, len),
            })
            .collect();
        Networks { held, way_out: None, nat64: Vec::new() }
    }

    /// These, with IPv6 going out to the internet from `way_out`, or not at
    /// all (as it is unless said).
    pub fn with_way_out(self, way_out: Option<Ipv6Addr>) -> Networks {
        Networks { way_out, ..self }
    }

    /// These, with the uplink's NAT64 prefixes `nat64`.
    pub fn with_nat64(self, nat64: Vec<(Ipv6Addr, u8)>) -> Networks {
        Networks { nat64, ..self }
    }

    /// Whether the interfaces, and where IPv6 goes out, are as `other`'s.
    pub fn same_interfaces(&self, other: &Networks) -> bool {
        self.held == other.held && self.same_way_out(other)
    }

    /// Whether IPv6 goes out from the same network as `other`'s: the same
    /// /64, in which a phone changes its own address from time to time.
    pub fn same_way_out(&self, other: &Networks) -> bool {
        let network = |on: &Networks| on.way_out.map(|from| u128::from(from) >> 64);
        network(self) == network(other)
    }

    /// Whether the phone's uplink has the IPv6 internet.
    pub fn ipv6(&self) -> bool {
        self.way_out.is_some()
    }

    /// The phone's, as its interfaces have them now: the Wi-Fi sold on, the
    /// uplink, any other.
    pub fn of_the_phone() -> Networks {
        Networks::new(interfaces()).with_way_out(ipv6_way_out().filter(|&from| public(from.into())))
    }

    /// Whether `address` is in one of them, or in a NAT64 prefix of the
    /// uplink.
    pub fn hold(&self, address: IpAddr) -> bool {
        self.held.iter().any(|&(net, len)| within(address, net, len))
            || self.nat64.iter().any(|&(net, len)| within(address, IpAddr::V6(net), len))
    }
}

/// The address this app's IPv6 goes out to the internet from, as the system
/// routes it now; none, where it has no way there. An address on some
/// interface does not say so: a phone keeps mobile links for calls alone
/// (IMS) next to its internet's, with global IPv6 addresses that no app
/// gets to use. Nothing is sent: a UDP socket's `connect` only looks up the
/// route.
fn ipv6_way_out() -> Option<Ipv6Addr> {
    /// Any address on the public internet would do.
    const SOMEWHERE: Ipv6Addr = Ipv6Addr::new(0x2001, 0x4860, 0x4860, 0, 0, 0, 0, 0x8888);
    let socket = UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((SOMEWHERE, 53)).ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V6(from) => Some(from),
        IpAddr::V4(_) => None,
    }
}

/// The NAT64 prefix an address synthesized for `ipv4only.arpa` says it was
/// made with, and its length: where 192.0.0.170 or .171 sits in it (RFC
/// 6052 section 2.2, after a prefix of 32 to 96 bits and around the
/// u-octet, bits 64 to 71, which is zero; RFC 7050 section 3).
pub fn nat64_prefix(address: [u8; 16]) -> Option<(Ipv6Addr, u8)> {
    const LAYOUTS: [(u8, [usize; 4]); 6] = [
        (96, [12, 13, 14, 15]),
        (64, [9, 10, 11, 12]),
        (56, [7, 9, 10, 11]),
        (48, [6, 7, 9, 10]),
        (40, [5, 6, 7, 9]),
        (32, [4, 5, 6, 7]),
    ];
    LAYOUTS.into_iter().find_map(|(len, at)| {
        let v4 = at.map(|i| address[i]);
        let well_known = v4 == [192, 0, 0, 170] || v4 == [192, 0, 0, 171];
        (well_known && (len == 96 || address[8] == 0))
            .then(|| (Ipv6Addr::from(u128::from_be_bytes(address) & (u128::MAX << (128 - len))), len))
    })
}

/// Whether `inner`, a buyer's own IPv6 packet, begins something: any but a
/// TCP segment other than a connection's first.
pub fn begins(inner: &[u8]) -> bool {
    const SYN: u8 = 0x02;
    const ACK: u8 = 0x10;
    inner[6] != TCP || inner.get(40 + 13).is_none_or(|flags| flags & (SYN | ACK) == SYN)
}

/// Whether `address` is in `net`/`len`.
pub fn within(address: IpAddr, net: IpAddr, len: u8) -> bool {
    match (address, net) {
        (IpAddr::V4(a), IpAddr::V4(n)) => {
            let mask = u32::MAX.checked_shl(32 - u32::from(len.min(32))).unwrap_or(0);
            u32::from(a) & mask == u32::from(n) & mask
        }
        (IpAddr::V6(a), IpAddr::V6(n)) => {
            let mask = u128::MAX.checked_shl(128 - u32::from(len.min(128))).unwrap_or(0);
            u128::from(a) & mask == u128::from(n) & mask
        }
        _ => false,
    }
}

/// Whether `inner`, from `buyer` under next header `proto`, is its own:
/// whole, of that family, from its inner address. `v4`: whether it holds
/// its inner IPv4 address.
pub fn its_own(proto: i32, buyer: Ipv6Addr, v4: bool, inner: &[u8]) -> bool {
    if proto == PROTO_IPV4 {
        v4 && inner.len() >= 20
            && inner[0] >> 4 == 4
            && usize::from(u16::from_be_bytes([inner[2], inner[3]])) == inner.len()
            && inner[12..16] == crate::exit::inner_ipv4(&buyer.octets()).octets()
    } else {
        inner.len() >= 40
            && inner[0] >> 4 == 6
            && usize::from(u16::from_be_bytes([inner[4], inner[5]])) + 40 == inner.len()
            && inner[8..24] == buyer.octets()
    }
}

/// Where `inner` (a buyer's own packet) goes, and to which port (none, 0,
/// for a ping), where it is TCP, UDP or a ping, and no fragment.
fn destination(inner: &[u8]) -> Option<(IpAddr, u8, u16)> {
    let (to, protocol, header) = match inner[0] >> 4 {
        4 => {
            let ihl = usize::from(inner[0] & 0x0f) * 4;
            // More fragments, or an offset.
            if ihl < 20 || u16::from_be_bytes([inner[6], inner[7]]) & 0x3fff != 0 {
                return None;
            }
            (IpAddr::V4(Ipv4Addr::from(<[u8; 4]>::try_from(&inner[16..20]).ok()?)), inner[9], ihl)
        }
        _ => (IpAddr::V6(Ipv6Addr::from(<[u8; 16]>::try_from(&inner[24..40]).ok()?)), inner[6], 40),
    };
    if protocol == if inner[0] >> 4 == 4 { ICMP } else { ICMPV6 } {
        return ping::is_request(protocol, inner.get(header..)?).then_some((to, protocol, 0));
    }
    if protocol != TCP && protocol != UDP {
        return None;
    }
    let port = inner.get(header + 2..header + 4)?;
    Some((to, protocol, u16::from_be_bytes([port[0], port[1]])))
}

/// Whether `address` is on the public internet, as the exits have it.
pub fn public(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(v4) => !blocked_v4(v4.octets()),
        IpAddr::V6(v6) => !blocked_v6(&v6.octets()),
    }
}

/// Whether `inner`, a buyer's own packet, may go out from the phone.
pub fn may_go(inner: &[u8], networks: &Networks) -> bool {
    let Some((to, protocol, port)) = destination(inner) else { return false };
    public(to) && !networks.hold(to) && !(protocol == TCP && port == SMTP)
}

/// The addresses of the phone's interfaces, with their prefixes.
fn interfaces() -> Vec<(IpAddr, u8)> {
    let mut held = Vec::new();
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills `list` with a list it allocated, read here
    // only while it lives and given back by freeifaddrs.
    unsafe {
        if libc::getifaddrs(&mut list) != 0 {
            return held;
        }
        let mut at = list;
        while let Some(entry) = at.as_ref() {
            at = entry.ifa_next;
            let (address, mask) = (entry.ifa_addr, entry.ifa_netmask);
            if address.is_null() {
                continue;
            }
            match i32::from((*address).sa_family) {
                libc::AF_INET => {
                    let ip = Ipv4Addr::from(u32::from_be((*address.cast::<libc::sockaddr_in>()).sin_addr.s_addr));
                    let len = mask
                        .as_ref()
                        .map_or(32, |_| u32::from_be((*mask.cast::<libc::sockaddr_in>()).sin_addr.s_addr).count_ones());
                    held.push((IpAddr::V4(ip), len as u8));
                }
                libc::AF_INET6 => {
                    let ip = Ipv6Addr::from((*address.cast::<libc::sockaddr_in6>()).sin6_addr.s6_addr);
                    let len = mask.as_ref().map_or(128, |_| {
                        u128::from_be_bytes((*mask.cast::<libc::sockaddr_in6>()).sin6_addr.s6_addr).count_ones()
                    });
                    held.push((IpAddr::V6(ip), len as u8));
                }
                _ => {}
            }
        }
        libc::freeifaddrs(list);
    }
    held
}

#[cfg(test)]
mod tests {
    use super::*;
    use fips_exit_net::PROTO_IPV6;

    const BUYER: &str = "fd99::2";

    fn v4(src: [u8; 4], dst: [u8; 4], protocol: u8, port: u16) -> Vec<u8> {
        let mut packet = vec![0x45, 0, 0, 28, 0, 0, 0x40, 0, 64, protocol, 0, 0];
        packet.extend_from_slice(&src);
        packet.extend_from_slice(&dst);
        packet.extend_from_slice(&40000u16.to_be_bytes());
        packet.extend_from_slice(&port.to_be_bytes());
        packet.extend_from_slice(&[0, 8, 0, 0]);
        packet
    }

    fn v6(src: Ipv6Addr, dst: &str, protocol: u8, port: u16) -> Vec<u8> {
        let mut packet = vec![0x60, 0, 0, 0, 0, 8, protocol, 64];
        packet.extend_from_slice(&src.octets());
        packet.extend_from_slice(&dst.parse::<Ipv6Addr>().unwrap().octets());
        packet.extend_from_slice(&40000u16.to_be_bytes());
        packet.extend_from_slice(&port.to_be_bytes());
        packet.extend_from_slice(&[0, 8, 0, 0]);
        packet
    }

    /// A buyer's packet is its own only from its own inner address, of the
    /// family its tunnel names, whole; the IPv4 one only where it holds it.
    #[test]
    fn a_buyer_sends_only_its_own_packets() {
        let buyer: Ipv6Addr = BUYER.parse().unwrap();
        let mine = crate::exit::inner_ipv4(&buyer.octets()).octets();
        let packet = v4(mine, [9, 9, 9, 9], UDP, 53);
        assert!(its_own(PROTO_IPV4, buyer, true, &packet));
        assert!(!its_own(PROTO_IPV4, buyer, false, &packet), "the IPv4 address held by another");
        assert!(!its_own(PROTO_IPV4, buyer, true, &v4([100, 64, 0, 9], [9, 9, 9, 9], UDP, 53)));
        assert!(!its_own(PROTO_IPV6, buyer, true, &packet), "IPv4 under 41");
        let mut short = packet.clone();
        short.pop();
        assert!(!its_own(PROTO_IPV4, buyer, true, &short), "not whole");

        let packet = v6(buyer, "2001:4860::8888", UDP, 53);
        assert!(its_own(PROTO_IPV6, buyer, false, &packet));
        assert!(!its_own(PROTO_IPV6, "fd99::3".parse().unwrap(), false, &packet));
        assert!(!its_own(PROTO_IPV4, buyer, true, &packet), "IPv6 under 4");
    }

    /// A buyer's packet goes to the public internet alone, by TCP, UDP
    /// (to any port but TCP 25) or a ping, and not to the networks the phone
    /// is on.
    #[test]
    fn a_buyer_reaches_the_public_internet_alone() {
        let buyer: Ipv6Addr = BUYER.parse().unwrap();
        let mine = crate::exit::inner_ipv4(&buyer.octets()).octets();
        let networks = Networks::new(vec![
            ("203.0.114.7".parse().unwrap(), 24),
            ("2a02:1::5".parse().unwrap(), 64),
        ]);
        let goes = |packet: &[u8]| may_go(packet, &networks);
        assert!(goes(&v4(mine, [9, 9, 9, 9], UDP, 53)));
        assert!(goes(&v4(mine, [9, 9, 9, 9], TCP, 443)));
        assert!(goes(&v4(mine, [9, 9, 9, 9], UDP, 25)), "only TCP 25");
        assert!(!goes(&v4(mine, [9, 9, 9, 9], TCP, 25)), "mail between servers");
        for private in [[10, 0, 0, 1], [192, 168, 1, 1], [100, 64, 0, 1], [127, 0, 0, 1], [169, 254, 1, 1], [224, 0, 0, 251]] {
            assert!(!goes(&v4(mine, private, TCP, 443)), "{private:?}");
        }
        assert!(!goes(&v4(mine, [203, 0, 114, 1], TCP, 443)), "a network the phone is on");
        assert!(goes(&v4(mine, [203, 0, 115, 1], TCP, 443)));
        // Of ICMP, a ping: here its type and code are the source port's.
        let icmp = |mut packet: Vec<u8>, header: usize, kind: u8, code: u8| {
            packet[header..header + 2].copy_from_slice(&[kind, code]);
            packet
        };
        assert!(goes(&icmp(v4(mine, [9, 9, 9, 9], 1, 0), 20, 8, 0)));
        assert!(!goes(&icmp(v4(mine, [10, 0, 0, 1], 1, 0), 20, 8, 0)));
        assert!(!goes(&icmp(v4(mine, [203, 0, 114, 1], 1, 0), 20, 8, 0)), "a network the phone is on");
        for (kind, code) in [(0, 0), (3, 1), (5, 0), (8, 1), (13, 0), (128, 0)] {
            assert!(!goes(&icmp(v4(mine, [9, 9, 9, 9], 1, 0), 20, kind, code)), "ICMP {kind}/{code}");
        }
        assert!(!goes(&icmp(v4(mine, [9, 9, 9, 9], 58, 0), 20, 128, 0)), "ICMPv6 over IPv4");
        let mut fragment = v4(mine, [9, 9, 9, 9], UDP, 53);
        fragment[6] = 0x20; // more fragments
        assert!(!goes(&fragment));

        assert!(goes(&v6(buyer, "2001:4860::8888", TCP, 443)));
        assert!(!goes(&v6(buyer, "2001:4860::8888", TCP, 25)));
        for private in ["fd00::1", "fe80::1", "::1", "ff02::fb", "::ffff:10.0.0.1", "2001:db8::1"] {
            assert!(!goes(&v6(buyer, private, TCP, 443)), "{private}");
        }
        assert!(!goes(&v6(buyer, "2a02:1::9", TCP, 443)), "the uplink's own prefix");
        assert!(goes(&v6(buyer, "2a02:2::9", TCP, 443)));
        for nat64 in ["64:ff9b::a00:1", "64:ff9b::909:909", "64:ff9b:1::c0a8:101"] {
            assert!(!goes(&v6(buyer, nat64, TCP, 443)), "{nat64}: any IPv4 address, through the uplink's NAT64");
        }
        assert!(goes(&icmp(v6(buyer, "2001:4860::8888", 58, 0), 40, 128, 0)));
        assert!(!goes(&icmp(v6(buyer, "fe80::1", 58, 0), 40, 128, 0)));
        for (kind, code) in [(129, 0), (1, 0), (133, 0), (135, 0), (128, 1), (8, 0)] {
            assert!(!goes(&icmp(v6(buyer, "2001:4860::8888", 58, 0), 40, kind, code)), "ICMPv6 {kind}/{code}");
        }
        assert!(!goes(&icmp(v6(buyer, "2001:4860::8888", 1, 0), 40, 8, 0)), "ICMP over IPv6");
    }

    /// The phone's interfaces are read with their prefixes: here, loopback.
    #[test]
    fn the_networks_the_phone_is_on_are_read_from_its_interfaces() {
        let networks = Networks::of_the_phone();
        assert!(networks.hold("127.0.0.1".parse().unwrap()), "{networks:?}");
        assert!(networks.hold("127.8.0.1".parse().unwrap()), "loopback is a /8: {networks:?}");
        assert!(within("10.1.2.3".parse().unwrap(), "10.0.0.0".parse().unwrap(), 8));
        assert!(!within("10.1.2.3".parse().unwrap(), "10.0.0.0".parse().unwrap(), 16));
        assert!(within("10.1.2.3".parse().unwrap(), "0.0.0.0".parse().unwrap(), 0));
        assert!(!within("::1".parse().unwrap(), "0.0.0.0".parse().unwrap(), 0), "another family");
        let unmasked = Networks::new(vec![("203.0.114.7".parse().unwrap(), 0), ("2a02:1::5".parse().unwrap(), 0)]);
        assert!(unmasked.hold("203.0.114.7".parse().unwrap()) && unmasked.hold("2a02:1::5".parse().unwrap()));
        assert!(!unmasked.hold("8.8.8.8".parse().unwrap()), "no netmask: the address alone");
        assert!(!unmasked.hold("2001:4860::8888".parse().unwrap()));
    }

    /// A carrier's NAT64 prefix is read from what its resolvers synthesize
    /// for `ipv4only.arpa`, whatever its length, and refused.
    #[test]
    fn a_carriers_nat64_prefix_is_refused() {
        let prefix = |address: &str| nat64_prefix(address.parse::<Ipv6Addr>().unwrap().octets());
        assert_eq!(prefix("2a00:1:2:3:4:5:c000:aa"), Some(("2a00:1:2:3:4:5::".parse().unwrap(), 96)));
        assert_eq!(prefix("2a00:1:2:3:4:5:c000:ab"), Some(("2a00:1:2:3:4:5::".parse().unwrap(), 96)));
        assert_eq!(prefix("2a00:1:2:3:c0:0:aa00:0"), Some(("2a00:1:2:3::".parse().unwrap(), 64)));
        assert_eq!(prefix("2a00:1:c000:aa:0:0:0:0"), Some(("2a00:1::".parse().unwrap(), 32)));
        assert_eq!(prefix("2a00:1:2:3:c0:0:aa00:1"), Some(("2a00:1:2:3::".parse().unwrap(), 64)), "a suffix");
        assert_eq!(prefix("2a00:1:2:3:4:5:6:7"), None);
        assert_eq!(prefix("2a00:1:c000:aa:100::"), None, "the u-octet not zero");

        let buyer: Ipv6Addr = BUYER.parse().unwrap();
        let networks = Networks::new(vec![("2a02:1::5".parse().unwrap(), 64)])
            .with_nat64(vec![("2a00:1:2:3:4:5::".parse().unwrap(), 96)]);
        assert!(!may_go(&v6(buyer, "2a00:1:2:3:4:5:a00:1", TCP, 443), &networks), "10.0.0.1, translated");
        assert!(may_go(&v6(buyer, "2a00:1:2:3:4:6::1", TCP, 443), &networks));
        let mut moved = networks.clone();
        moved.held.push(("10.1.2.3".parse().unwrap(), 30));
        assert!(!moved.same_interfaces(&networks));
        assert!(networks.clone().with_nat64(Vec::new()).same_interfaces(&networks));
    }

    /// A global IPv6 address alone, as on a mobile link kept for calls, does
    /// not say that the uplink has the IPv6 internet; and where that comes
    /// or goes, the networks are others.
    #[test]
    fn an_address_alone_is_no_ipv6_internet() {
        let held = vec![("10.206.180.129".parse().unwrap(), 32), ("2a02:1::5".parse().unwrap(), 64)];
        let without = Networks::new(held);
        assert!(!without.ipv6());
        let with = without.clone().with_way_out(Some("2a02:1::5".parse().unwrap()));
        assert!(with.ipv6() && !with.same_interfaces(&without));
        let elsewhere = without.clone().with_way_out(Some("2a02:2::5".parse().unwrap()));
        assert!(!with.same_interfaces(&elsewhere), "another uplink, the interfaces the same");
        let renewed = without.clone().with_way_out(Some("2a02:1::77".parse().unwrap()));
        assert!(with.same_way_out(&renewed) && !with.same_way_out(&elsewhere) && !with.same_way_out(&without));
        assert!(with.hold("2a02:1::9".parse().unwrap()), "still one it is on");
    }
}
