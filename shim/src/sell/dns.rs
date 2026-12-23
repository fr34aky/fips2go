//! DNS for the paid buyers on the phone's fips address, UDP port
//! [`DNS_PORT`] (docs/selling-internet.md, *What buyers may reach*), as
//! fips-exit's daemon answers its clients: each query asked of the phone's
//! upstreams over its uplink, the first answer passed on, SERVFAIL where
//! none came. An answer that would not fit one mesh packet is replaced by
//! a truncated one, rather than sent as fragments a client's small stack
//! may not put together. The bridge takes the queries of buyers carried
//! alone ([`super::claim`]); they are not counted, as an exit does not
//! count them.

use std::collections::HashMap;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::net::UdpSocket;
use tokio::sync::mpsc;

use super::lock;

pub const DNS_PORT: u16 = 53;
/// The largest answer sent in one piece: a mesh packet, its headers taken.
const MOST_REPLY: usize = 1232;
/// What an upstream's answer is read into.
const BUFFER: usize = 4096;
/// How long one upstream is waited for.
const TIMEOUT: Duration = Duration::from_secs(3);
/// Queries asked at once; beyond, one is dropped and the buyer's resolver
/// asks again.
const IN_FLIGHT: usize = 64;
/// And of those, the most for one buyer, so that one asking fast has not
/// every place.
const IN_FLIGHT_PER_BUYER: usize = 16;

/// The queries being asked, by buyer.
#[derive(Default)]
struct Asking {
    by: HashMap<[u8; 16], usize>,
    all: usize,
}

/// A query's place, given back as it is answered.
struct Place {
    asking: Arc<Mutex<Asking>>,
    buyer: [u8; 16],
}

impl Place {
    fn take(asking: &Arc<Mutex<Asking>>, buyer: [u8; 16]) -> Option<Place> {
        let mut held = lock(asking);
        let mine = held.by.get(&buyer).copied().unwrap_or(0);
        if held.all >= IN_FLIGHT || mine >= IN_FLIGHT_PER_BUYER {
            return None;
        }
        held.all += 1;
        held.by.insert(buyer, mine + 1);
        Some(Place { asking: asking.clone(), buyer })
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut held = lock(&self.asking);
        held.all = held.all.saturating_sub(1);
        if let Some(mine) = held.by.get_mut(&self.buyer) {
            *mine = mine.saturating_sub(1);
            if *mine == 0 {
                held.by.remove(&self.buyer);
            }
        }
    }
}

/// Answer the queries that arrive on `inbound` (IPv6 UDP packets to
/// `ours`, port [`DNS_PORT`]) till it closes, by `upstreams`, the answers
/// sent into the mesh by `to_mesh`.
pub async fn serve(
    mut inbound: mpsc::Receiver<Vec<u8>>,
    upstreams: Vec<SocketAddr>,
    ours: Ipv6Addr,
    to_mesh: Arc<dyn Fn(Vec<u8>) + Send + Sync>,
) {
    let upstreams = Arc::new(upstreams);
    let asking = Arc::new(Mutex::new(Asking::default()));
    while let Some(packet) = inbound.recv().await {
        let Some(query) = crate::packet::parse_ipv6_udp(&packet) else { continue };
        if query.dst != ours.octets() || query.dst_port != DNS_PORT || query.payload.len() < 12 {
            continue;
        }
        let (buyer, port, question) = (query.src, query.src_port, query.payload.to_vec());
        let Some(place) = Place::take(&asking, buyer) else { continue };
        let (upstreams, to_mesh) = (upstreams.clone(), to_mesh.clone());
        tokio::spawn(async move {
            let _place = place;
            let answer = match ask(&upstreams, &question).await {
                Some(answer) if answer.len() <= MOST_REPLY => Some(answer),
                Some(_) => reply(&question, true, 0),
                None => reply(&question, false, 2),
            };
            if let Some(answer) = answer {
                to_mesh(crate::packet::build_ipv6_udp(ours.octets(), buyer, DNS_PORT, port, &answer));
            }
        });
    }
}

/// The uplink's own NAT64 prefixes, as its resolvers synthesize them (RFC
/// 7050): from the AAAA records they answer for `ipv4only.arpa`, which has
/// IPv4 addresses alone; empty where they synthesize none. `None` where no
/// resolver gave an answer that says so.
pub(super) async fn nat64(upstreams: &[SocketAddr]) -> Option<Vec<(Ipv6Addr, u8)>> {
    let mut query = vec![0x64, 0x64, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0];
    for label in ["ipv4only", "arpa"] {
        query.push(label.len() as u8);
        query.extend_from_slice(label.as_bytes());
    }
    query.extend_from_slice(&[0, 0, 28, 0, 1]);
    let mut found = Vec::new();
    let mut answer = None;
    for upstream in upstreams {
        // An error, or a part of an answer, says nothing of a prefix.
        let whole = |answer: &Vec<u8>| answer[2] & 0x02 == 0 && matches!(answer[3] & 0x0f, 0 | 3);
        answer = ask(std::slice::from_ref(upstream), &query).await.filter(whole);
        if answer.is_some() {
            break;
        }
    }
    for address in aaaa(&answer?) {
        if let Some(prefix) = super::reach::nat64_prefix(address)
            && !found.contains(&prefix)
        {
            found.push(prefix);
        }
    }
    Some(found)
}

/// The addresses of the AAAA records answered in `answer`.
fn aaaa(answer: &[u8]) -> Vec<[u8; 16]> {
    let mut found = Vec::new();
    let Some(mut at) = question_end(answer) else { return found };
    for _ in 0..u16::from_be_bytes([answer[6], answer[7]]) {
        // The record's name: labels, ended by the root or a pointer.
        loop {
            match answer.get(at) {
                Some(0) => {
                    at += 1;
                    break;
                }
                Some(length) if length & 0xc0 == 0xc0 => {
                    at += 2;
                    break;
                }
                Some(&length) if length <= 63 => at += 1 + usize::from(length),
                _ => return found,
            }
        }
        let Some(fixed) = answer.get(at..at + 10) else { return found };
        let length = usize::from(u16::from_be_bytes([fixed[8], fixed[9]]));
        let Some(data) = answer.get(at + 10..at + 10 + length) else { return found };
        if u16::from_be_bytes([fixed[0], fixed[1]]) == 28
            && let Ok(address) = <[u8; 16]>::try_from(data)
        {
            found.push(address);
        }
        at += 10 + length;
    }
    found
}

/// The first answer to `query` from `upstreams`, asked in turn.
async fn ask(upstreams: &[SocketAddr], query: &[u8]) -> Option<Vec<u8>> {
    let mut buf = vec![0u8; BUFFER];
    for &upstream in upstreams {
        let any: SocketAddr =
            if upstream.is_ipv4() { (Ipv4Addr::UNSPECIFIED, 0).into() } else { (Ipv6Addr::UNSPECIFIED, 0).into() };
        let Ok(socket) = UdpSocket::bind(any).await else { continue };
        // Connected: the kernel drops datagrams from anyone else.
        if socket.connect(upstream).await.is_err() || socket.send(query).await.is_err() {
            continue;
        }
        let answered = tokio::time::timeout(TIMEOUT, async {
            loop {
                match socket.recv(&mut buf).await {
                    // The same id, and a response.
                    Ok(n) if n >= 12 && buf[..2] == query[..2] && buf[2] & 0x80 != 0 => return Some(n),
                    Ok(_) => continue,
                    Err(_) => return None,
                }
            }
        })
        .await;
        if let Ok(Some(n)) = answered {
            return Some(buf[..n].to_vec());
        }
    }
    None
}

/// Where the question of `query` ends: its one question, after the header.
fn question_end(query: &[u8]) -> Option<usize> {
    if query.len() < 12 || u16::from_be_bytes([query[4], query[5]]) != 1 {
        return None;
    }
    let mut at = 12;
    loop {
        let length = usize::from(*query.get(at)?);
        match length {
            0 => break,
            1..=63 => at += 1 + length,
            _ => return None,
        }
    }
    // The root label, the type and the class.
    let end = at + 1 + 4;
    (end <= query.len()).then_some(end)
}

/// An answer to `query` with its question alone: truncated, or of `rcode`
/// (fips-exit's `dns_reply`).
fn reply(query: &[u8], truncated: bool, rcode: u8) -> Option<Vec<u8>> {
    let end = question_end(query)?;
    let mut reply = query[..end].to_vec();
    // QR, the query's opcode and RD, and TC when asked for.
    reply[2] = 0x80 | (query[2] & 0x79) | if truncated { 0x02 } else { 0 };
    // RA, and the code.
    reply[3] = 0x80 | (rcode & 0x0f);
    // One question; no answer, authority or additional records.
    reply[6..12].fill(0);
    Some(reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A query for `name`, type A, id 0xbeef.
    fn query(name: &str) -> Vec<u8> {
        let mut query = vec![0xbe, 0xef, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0];
        for label in name.split('.') {
            query.push(label.len() as u8);
            query.extend_from_slice(label.as_bytes());
        }
        query.extend_from_slice(&[0, 0, 1, 0, 1]);
        query
    }

    /// An answer is the question alone, flagged as asked; nothing for what
    /// is no query of one question.
    #[test]
    fn a_reply_keeps_the_question_alone() {
        let mut asked = query("example.org");
        asked[11] = 1; // an EDNS record, which a reply leaves out
        asked.extend_from_slice(&[0, 0, 41, 4, 0xd0, 0, 0, 0, 0, 0, 0]);
        let truncated = reply(&asked, true, 0).unwrap();
        assert_eq!(truncated.len(), query("example.org").len());
        assert_eq!(&truncated[..2], &[0xbe, 0xef]);
        assert_eq!(truncated[2], 0x80 | 0x01 | 0x02, "QR, RD, TC");
        assert_eq!(truncated[3], 0x80, "RA, no error");
        assert_eq!(&truncated[6..12], &[0; 6]);
        assert_eq!(reply(&asked, false, 2).unwrap()[3], 0x82, "SERVFAIL");
        assert_eq!(reply(&asked[..20], false, 2), None, "cut short");
        let mut two = query("example.org");
        two[5] = 2;
        assert_eq!(reply(&two, false, 2), None, "two questions");
    }

    /// The AAAA records of an answer are read, by name or pointer, and
    /// nothing past its end.
    #[test]
    fn the_addresses_of_an_answer_are_read() {
        let mut answer = query("ipv4only.arpa");
        answer[2] |= 0x80;
        answer[7] = 3;
        // Asked for AAAA, where the helper asks for A.
        let question = answer.len();
        answer.truncate(question - 4);
        answer.extend_from_slice(&[0, 28, 0, 1]);
        // A pointer to the question's name; then the name in full; then an A.
        answer.extend_from_slice(&[0xc0, 12, 0, 28, 0, 1, 0, 0, 0, 60, 0, 16]);
        answer.extend_from_slice(&[0x2a, 0, 0, 1, 0, 2, 0, 3, 0, 4, 0, 5, 0xc0, 0, 0, 0xaa]);
        answer.extend_from_slice(&[8, b'i', b'p', b'v', b'4', b'o', b'n', b'l', b'y', 4, b'a', b'r', b'p', b'a', 0]);
        answer.extend_from_slice(&[0, 28, 0, 1, 0, 0, 0, 60, 0, 16]);
        answer.extend_from_slice(&[0x2a, 0, 0, 1, 0, 2, 0, 3, 0, 4, 0, 5, 0xc0, 0, 0, 0xab]);
        answer.extend_from_slice(&[0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 192, 0, 0, 170]);
        let found = aaaa(&answer);
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(found[0][15], 0xaa);
        assert_eq!(found[1][15], 0xab);
        assert_eq!(super::super::reach::nat64_prefix(found[0]).map(|prefix| prefix.1), Some(96));
        assert_eq!(aaaa(&answer[..answer.len() - 16]).len(), 2, "the A record gone: what came whole");
        assert_eq!(aaaa(&answer[..answer.len() - 20]).len(), 1, "a record cut short is not read");
        answer[7] = 9;
        assert_eq!(aaaa(&answer).len(), 2, "more records said than came");
    }

    /// A buyer has 16 queries asked at once, and all of them 64.
    #[test]
    fn queries_have_places() {
        let asking = Arc::new(Mutex::new(Asking::default()));
        let mut held: Vec<Place> = (0..IN_FLIGHT_PER_BUYER).map(|_| Place::take(&asking, [1; 16]).unwrap()).collect();
        assert!(Place::take(&asking, [1; 16]).is_none(), "one buyer's");
        held.pop();
        held.push(Place::take(&asking, [1; 16]).expect("given back"));
        for buyer in 2..=4u8 {
            held.extend((0..IN_FLIGHT_PER_BUYER).map(|_| Place::take(&asking, [buyer; 16]).unwrap()));
        }
        assert!(Place::take(&asking, [5; 16]).is_none(), "all of them");
        held.clear();
        let left = lock(&asking);
        assert_eq!((left.all, left.by.len()), (0, 0));
    }
}
