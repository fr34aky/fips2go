//! Who is served here: the peers on the Wi-Fi the phone sells on, and
//! nobody else (docs/selling-internet.md, *Local only*).
//!
//! fips does not say which link a packet came over, but it writes a
//! packet's source address itself, from the key its session proved. So the
//! phone decides by sender, from the node's own view of its peers
//! (`show_peers`): a direct peer, connected, with a live UDP path on the
//! transport bound to the selling Wi-Fi, whose remote address is in that
//! Wi-Fi's subnet. A distant node a local peer relays for is not one: its
//! packets carry its own address.

use std::collections::HashSet;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};

use serde_json::Value;

/// The Wi-Fi sold on: the node's transport bound to it, by its instance
/// name, and the subnet the phone has there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lan {
    pub transport: String,
    pub addr: IpAddr,
    pub prefix_len: u8,
}

impl Lan {
    /// Whether `ip` is in the subnet: of the same family, and the same in
    /// its first `prefix_len` bits.
    fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, ip) {
            (IpAddr::V4(ours), IpAddr::V4(theirs)) => {
                let bits = u32::from(self.prefix_len.min(32));
                let mask = u32::MAX.checked_shl(32 - bits).unwrap_or(0);
                u32::from(ours) & mask == u32::from(theirs) & mask
            }
            (IpAddr::V6(ours), IpAddr::V6(theirs)) => {
                let bits = u32::from(self.prefix_len.min(128));
                let mask = u128::MAX.checked_shl(128 - bits).unwrap_or(0);
                u128::from(ours) & mask == u128::from(theirs) & mask
            }
            _ => false,
        }
    }
}

/// The peers served, from the node's answer to `show_peers`
/// (`{"data": {"peers": [...]}}`): those with a path as the module says.
/// Nobody, where the answer is not one.
pub fn allowed(show_peers: &Value, lan: &Lan) -> HashSet<Ipv6Addr> {
    let Some(peers) = show_peers.pointer("/data/peers").and_then(Value::as_array) else {
        return HashSet::new();
    };
    peers
        .iter()
        .filter(|peer| peer["connectivity"] == "connected")
        .filter(|peer| {
            peer["paths"].as_array().is_some_and(|paths| paths.iter().any(|path| on_the_lan(path, lan)))
        })
        .filter_map(|peer| peer["ipv6_addr"].as_str()?.parse().ok())
        .collect()
}

/// Whether `path` is a live UDP path on the selling Wi-Fi's transport, to
/// an address in its subnet.
fn on_the_lan(path: &Value, lan: &Lan) -> bool {
    path["transport_type"] == "udp"
        && path["state"] == "live"
        && path["transport"].as_str() == Some(lan.transport.as_str())
        && path["addr"].as_str().and_then(address).is_some_and(|ip| lan.contains(ip))
}

/// The IP address of a path's remote address (`192.168.49.5:2121`,
/// `[fe80::5%3]:2121`).
fn address(text: &str) -> Option<IpAddr> {
    if let Ok(socket) = text.parse::<SocketAddr>() {
        return Some(socket.ip());
    }
    // A scope the parser does not take: the address before it.
    let inner = text.strip_prefix('[')?.split(']').next()?;
    inner.split('%').next()?.parse::<Ipv6Addr>().ok().map(IpAddr::V6)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(transport: &str, kind: &str, state: &str, addr: &str) -> Value {
        serde_json::json!({ "transport": transport, "transport_type": kind, "state": state, "addr": addr })
    }

    fn peer(address: &str, connectivity: &str, paths: Vec<Value>) -> Value {
        serde_json::json!({ "ipv6_addr": address, "connectivity": connectivity, "paths": paths })
    }

    /// A peer is served only with a live UDP path on the selling Wi-Fi's
    /// transport, to an address in its subnet, while it is connected: not
    /// over the other Wi-Fi though its range be the same, not stale, not
    /// over TCP, not from elsewhere.
    #[test]
    fn only_peers_on_the_wifi_sold_on_are_served() {
        let lan = Lan { transport: "hotspot".into(), addr: "192.168.49.1".parse().unwrap(), prefix_len: 24 };
        let here = |address: &str| peer(address, "connected", vec![path("hotspot", "udp", "live", "192.168.49.5:2121")]);
        let answer = serde_json::json!({ "status": "ok", "data": { "peers": [
            here("fd01::1"),
            peer("fd02::2", "connected", vec![path("main", "udp", "live", "192.168.49.6:2121")]),
            peer("fd03::3", "stale", vec![path("hotspot", "udp", "live", "192.168.49.7:2121")]),
            peer("fd04::4", "connected", vec![
                path("hotspot", "udp", "suspect", "192.168.49.8:2121"),
                path("hotspot", "udp", "live", "192.168.49.8:2121"),
            ]),
            peer("fd05::5", "connected", vec![path("hotspot", "tcp", "live", "192.168.49.9:2121")]),
            peer("fd06::6", "connected", vec![path("hotspot", "udp", "live", "192.168.50.9:2121")]),
            peer("fd07::7", "connected", vec![path("hotspot", "udp", "dead", "192.168.49.10:2121")]),
            peer("fd08::8", "connected", vec![]),
            here("not an address"),
            serde_json::json!({ "ipv6_addr": "fd09::9", "connectivity": "connected" }),
        ]}});
        let served = allowed(&answer, &lan);
        let want: HashSet<Ipv6Addr> = ["fd01::1".parse().unwrap(), "fd04::4".parse().unwrap()].into();
        assert_eq!(served, want);
        assert!(allowed(&serde_json::json!({"status": "error"}), &lan).is_empty());
        assert!(allowed(&serde_json::json!({"data": {"peers": "x"}}), &lan).is_empty());
    }

    /// The subnet, by its prefix, in either family; a path's address with
    /// a scope or a port is read.
    #[test]
    fn a_subnet_holds_what_its_prefix_says() {
        let v4 = |prefix_len| Lan { transport: String::new(), addr: "10.1.2.3".parse().unwrap(), prefix_len };
        assert!(v4(24).contains("10.1.2.200".parse().unwrap()));
        assert!(!v4(24).contains("10.1.3.1".parse().unwrap()));
        assert!(v4(16).contains("10.1.3.1".parse().unwrap()));
        assert!(v4(0).contains("8.8.8.8".parse().unwrap()));
        assert!(v4(32).contains("10.1.2.3".parse().unwrap()) && !v4(32).contains("10.1.2.4".parse().unwrap()));
        assert!(v4(40).contains("10.1.2.3".parse().unwrap()), "more than there are bits: all of them");
        assert!(!v4(24).contains("::ffff:10.1.2.3".parse().unwrap()), "another family");
        let v6 = Lan { transport: String::new(), addr: "fe80::1".parse().unwrap(), prefix_len: 64 };
        assert!(v6.contains("fe80::abcd".parse().unwrap()) && !v6.contains("fe81::1".parse().unwrap()));
        assert_eq!(address("192.168.49.5:2121"), Some("192.168.49.5".parse().unwrap()));
        assert_eq!(address("[fe80::5%3]:2121"), Some("fe80::5".parse().unwrap()));
        assert_eq!(address("[fe80::5%wlan1]:2121"), Some("fe80::5".parse().unwrap()));
        assert_eq!(address("ble:aa:bb"), None);
    }
}
