//! Fragments of the outer packet on the exit path: IPv4-in-IPv6 that does
//! not fit one mesh packet (RFC 2473 section 7.1, RFC 8200 section 4.5).
//!
//! A mesh packet is 1280 bytes at the most, the least IPv6 allows, and the
//! tunnel's own MTU is 1280 too: an app's IPv4 packet of 1241 to 1280 bytes
//! (QUIC, mostly; TCP is kept below by its MSS) is one IPv6 packet of more
//! than 1280 once it is wrapped. fips does not carry it: it answers with a
//! "packet too big" to the wrapper, which no app sent and none reads. So
//! the outer packet goes as two fragments, and an exit that sends its
//! replies that way (fips-exit does: its kernel fragments and reassembles
//! on its daemon's sockets) has them put together here.
//!
//! What is put together comes from one sender only, the selected exit (the
//! caller checks the source, and fips authenticates it), and is held to
//! bounds all the same: a datagram of [`MAX_PAYLOAD`] bytes at the most, a
//! few at once, each for [`TIMEOUT`] at the most. Fragments that overlap
//! drop their datagram (RFC 5722); an exact duplicate is ignored. Only a
//! Fragment header straight after the IPv6 header is read: nothing that
//! sends this traffic puts another extension header before it.
//!
//! Fragments are cut for a mesh packet of 1280 bytes, the least IPv6 allows,
//! as the exit path's TCP clamp is ([`crate::exit::MSS_IPV4`]). A mesh path
//! narrower than that (fips's IPv6 MTU is less where a link's transport MTU
//! is) loses what does not fit it, a first fragment as much as a TCP
//! segment: fips learns that width, and nothing here can read it.

use std::time::{Duration, Instant};

/// IPv6 next header of a Fragment header.
pub const IPPROTO_FRAGMENT: u8 = 44;
const IPV6_HEADER: usize = 40;
const FRAGMENT_HEADER: usize = 8;
/// The largest IPv6 packet a fragment may be: what fips carries.
pub const MESH_MTU: usize = 1280;
/// The largest datagram put together: what follows the Fragment header,
/// whole. The phone's tunnel takes 1280 bytes, so an inner packet is never
/// more.
pub const MAX_PAYLOAD: usize = 1280;
/// Datagrams being put together at once, and how long one may take. The
/// two fragments of one leave the exit back to back.
const MAX_PENDING: usize = 8;
pub const TIMEOUT: Duration = Duration::from_secs(5);

/// The fragmentable part of one fragment, as read from its headers.
struct Piece<'a> {
    /// Where its data goes in the datagram, in bytes.
    offset: usize,
    more: bool,
    id: u32,
    /// The next header of the datagram (the Fragment header's own).
    next: u8,
    data: &'a [u8],
}

/// The fragment in `packet`, if it is an IPv6 packet whose next header is
/// a Fragment header, well formed: a payload length that fits the packet,
/// a fragment that is not past [`MAX_PAYLOAD`], and data a multiple of 8
/// bytes long unless it is the last.
fn piece(packet: &[u8]) -> Option<Piece<'_>> {
    if packet.len() < IPV6_HEADER + FRAGMENT_HEADER
        || packet[0] >> 4 != 6
        || packet[6] != IPPROTO_FRAGMENT
    {
        return None;
    }
    let payload = usize::from(u16::from_be_bytes([packet[4], packet[5]]));
    let fragment = packet.get(IPV6_HEADER..IPV6_HEADER + payload)?;
    let header = fragment.get(..FRAGMENT_HEADER)?;
    let data = &fragment[FRAGMENT_HEADER..];
    let field = u16::from_be_bytes([header[2], header[3]]);
    let offset = usize::from(field >> 3) * 8;
    let more = field & 1 == 1;
    if (more && (data.is_empty() || data.len() % 8 != 0)) || offset + data.len() > MAX_PAYLOAD {
        return None;
    }
    Some(Piece {
        offset,
        more,
        id: u32::from_be_bytes([header[4], header[5], header[6], header[7]]),
        next: header[0],
        data,
    })
}

/// True for an IPv6 packet with a Fragment header whose datagram is of
/// next header `next`: one fragment of it, whichever.
pub fn is_fragment_of(packet: &[u8], next: u8) -> bool {
    packet.len() >= IPV6_HEADER + FRAGMENT_HEADER
        && packet[0] >> 4 == 6
        && packet[6] == IPPROTO_FRAGMENT
        && packet[IPV6_HEADER] == next
}

/// `packet`, an IPv6 packet with no extension header, as it goes to the
/// mesh: as it is if it fits [`MESH_MTU`]; else as fragments that each do,
/// numbered `id`, in order. Their data is as long as fits and a multiple of
/// 8 bytes, but for the last.
pub fn split(packet: Vec<u8>, id: u32) -> Vec<Vec<u8>> {
    if packet.len() <= MESH_MTU || packet.len() < IPV6_HEADER {
        return vec![packet];
    }
    let (head, body) = packet.split_at(IPV6_HEADER);
    let step = (MESH_MTU - IPV6_HEADER - FRAGMENT_HEADER) & !7;
    let mut out = Vec::with_capacity(body.len().div_ceil(step));
    for (n, data) in body.chunks(step).enumerate() {
        let offset = n * step;
        let more = offset + data.len() < body.len();
        let mut fragment = Vec::with_capacity(IPV6_HEADER + FRAGMENT_HEADER + data.len());
        fragment.extend_from_slice(&head[..4]);
        fragment.extend_from_slice(&((FRAGMENT_HEADER + data.len()) as u16).to_be_bytes());
        fragment.push(IPPROTO_FRAGMENT);
        fragment.extend_from_slice(&head[7..IPV6_HEADER]);
        let field = ((offset / 8) as u16) << 3 | u16::from(more);
        fragment.extend_from_slice(&[head[6], 0]);
        fragment.extend_from_slice(&field.to_be_bytes());
        fragment.extend_from_slice(&id.to_be_bytes());
        fragment.extend_from_slice(data);
        out.push(fragment);
    }
    out
}

/// One datagram being put together: by its source, destination and number
/// (RFC 8200 section 4.5).
struct Pending {
    source: [u8; 16],
    destination: [u8; 16],
    id: u32,
    next: u8,
    /// The IPv6 header of the first fragment that arrived, for the packet
    /// that is put together.
    header: [u8; IPV6_HEADER],
    data: Vec<u8>,
    /// What has arrived, as byte ranges, in order and apart.
    have: Vec<(usize, usize)>,
    /// The datagram's length, once its last fragment has arrived.
    total: Option<usize>,
    began: Instant,
}

impl Pending {
    /// Take `piece`. `false` where it overlaps what is there, or says
    /// another length than the last fragment did: the datagram is then not
    /// to be put together.
    fn take(&mut self, piece: &Piece) -> bool {
        let (start, end) = (piece.offset, piece.offset + piece.data.len());
        if piece.next != self.next {
            return false;
        }
        // An exact duplicate: the same bytes in the same place, and the same
        // word on whether more follow. Nothing to do.
        let says_last = !piece.more;
        if self.have.contains(&(start, end))
            && self.data[start..end] == *piece.data
            && says_last == (self.total == Some(end))
        {
            return true;
        }
        if self.have.iter().any(|&(a, b)| start < b && a < end) {
            return false;
        }
        match (piece.more, self.total) {
            (false, Some(total)) if total != end => return false,
            (false, _) => self.total = Some(end),
            (true, Some(total)) if end > total => return false,
            _ => {}
        }
        if self
            .have
            .iter()
            .any(|&(_, b)| self.total.is_some_and(|total| b > total))
        {
            return false;
        }
        if self.data.len() < end {
            self.data.resize(end, 0);
        }
        self.data[start..end].copy_from_slice(piece.data);
        let at = self.have.partition_point(|&(a, _)| a < start);
        self.have.insert(at, (start, end));
        true
    }

    /// The datagram as one IPv6 packet, if all of it is here.
    fn whole(&self) -> Option<Vec<u8>> {
        let total = self.total?;
        let mut covered = 0;
        for &(a, b) in &self.have {
            if a != covered {
                return None;
            }
            covered = b;
        }
        if covered != total {
            return None;
        }
        let mut packet = Vec::with_capacity(IPV6_HEADER + total);
        packet.extend_from_slice(&self.header[..4]);
        packet.extend_from_slice(&(total as u16).to_be_bytes());
        packet.push(self.next);
        packet.extend_from_slice(&self.header[7..]);
        packet.extend_from_slice(&self.data[..total]);
        Some(packet)
    }
}

/// Datagrams being put together.
#[derive(Default)]
pub struct Reassembly {
    pending: Vec<Pending>,
}

/// What became of a fragment.
#[derive(Debug, PartialEq)]
pub enum Added {
    /// It completed its datagram: here as one IPv6 packet with no Fragment
    /// header.
    Whole(Vec<u8>),
    /// Kept, until the rest of its datagram arrives.
    Waiting,
    /// No good: not a fragment that can be read, or one that disagrees with
    /// what arrived of its datagram before, which is then dropped too.
    Refused,
}

impl Reassembly {
    /// Take the fragment `packet` at `now`.
    pub fn add(&mut self, packet: &[u8], now: Instant) -> Added {
        self.pending
            .retain(|pending| now.saturating_duration_since(pending.began) < TIMEOUT);
        let Some(piece) = piece(packet) else {
            // Of what datagram it was cannot be read safely: none is
            // dropped for it, and it is not kept.
            return Added::Refused;
        };
        let source: [u8; 16] = packet[8..24].try_into().unwrap_or_default();
        let destination: [u8; 16] = packet[24..40].try_into().unwrap_or_default();
        // A datagram in one fragment: nothing to put together.
        if piece.offset == 0 && !piece.more {
            let mut whole = Vec::with_capacity(IPV6_HEADER + piece.data.len());
            whole.extend_from_slice(&packet[..4]);
            whole.extend_from_slice(&(piece.data.len() as u16).to_be_bytes());
            whole.push(piece.next);
            whole.extend_from_slice(&packet[7..IPV6_HEADER]);
            whole.extend_from_slice(piece.data);
            return Added::Whole(whole);
        }
        let at = match self.pending.iter().position(|pending| {
            pending.source == source && pending.destination == destination && pending.id == piece.id
        }) {
            Some(at) => at,
            None => {
                if self.pending.len() >= MAX_PENDING {
                    // The oldest makes room: it is the likeliest to be lost.
                    self.pending.remove(0);
                }
                let Ok(header) = packet[..IPV6_HEADER].try_into() else {
                    return Added::Refused;
                };
                self.pending.push(Pending {
                    source,
                    destination,
                    id: piece.id,
                    next: piece.next,
                    header,
                    data: Vec::new(),
                    have: Vec::new(),
                    total: None,
                    began: now,
                });
                self.pending.len() - 1
            }
        };
        if !self.pending[at].take(&piece) {
            self.pending.remove(at);
            return Added::Refused;
        }
        let Some(whole) = self.pending[at].whole() else {
            return Added::Waiting;
        };
        self.pending.remove(at);
        Added::Whole(whole)
    }

    /// Forget everything being put together: the exit changed.
    pub fn clear(&mut self) {
        self.pending.clear();
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.pending.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FROM: [u8; 16] = [0xfd, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9];
    const TO: [u8; 16] = [0xfd, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];

    /// An IPv6 packet of next header 4 from FROM to TO, carrying `len`
    /// bytes that say where they are.
    fn datagram(len: usize) -> Vec<u8> {
        let mut p = vec![0x60, 0, 0, 0];
        p.extend_from_slice(&(len as u16).to_be_bytes());
        p.extend_from_slice(&[4, 64]);
        p.extend_from_slice(&FROM);
        p.extend_from_slice(&TO);
        p.extend((0..len).map(|i| (i % 251) as u8));
        p
    }

    /// A fragment of `datagram(..)`'s data from `offset`, of `len` bytes.
    fn fragment(whole: &[u8], id: u32, offset: usize, len: usize, more: bool) -> Vec<u8> {
        let data = &whole[IPV6_HEADER + offset..IPV6_HEADER + offset + len];
        let mut p = whole[..IPV6_HEADER].to_vec();
        p[4..6].copy_from_slice(&((FRAGMENT_HEADER + len) as u16).to_be_bytes());
        p[6] = IPPROTO_FRAGMENT;
        p.extend_from_slice(&[4, 0]);
        p.extend_from_slice(&(((offset / 8) as u16) << 3 | u16::from(more)).to_be_bytes());
        p.extend_from_slice(&id.to_be_bytes());
        p.extend_from_slice(data);
        p
    }

    /// Prints, a line each, the fragments [`split`] makes of an
    /// IPv4-in-IPv6 packet of 1320 bytes from `::1` to `::1`, for checking
    /// that Linux puts them together (a socket of protocol 4 on `lo` is then
    /// given the 1280 bytes inside):
    /// `cargo test fragment::tests::print_fragments -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn print_fragments() {
        let mut whole = datagram(1280);
        let local = std::net::Ipv6Addr::LOCALHOST.octets();
        whole[8..24].copy_from_slice(&local);
        whole[24..40].copy_from_slice(&local);
        for f in split(whole, 0x0102_0304) {
            println!(
                "FRAGMENT {}",
                f.iter().map(|b| format!("{b:02x}")).collect::<String>()
            );
        }
    }

    #[test]
    fn a_packet_that_fits_goes_as_it_is_and_one_that_does_not_in_two() {
        let small = datagram(1240);
        assert_eq!(split(small.clone(), 7), vec![small]);
        for len in [1241, 1256, 1280] {
            let whole = datagram(len);
            let fragments = split(whole.clone(), 0xdead_beef);
            assert_eq!(fragments.len(), 2, "{len}");
            assert!(fragments.iter().all(|f| f.len() <= MESH_MTU));
            // The first is as long as a mesh packet allows, in 8-byte steps.
            assert_eq!(fragments[0].len(), IPV6_HEADER + FRAGMENT_HEADER + 1232);
            for (n, f) in fragments.iter().enumerate() {
                assert_eq!(f[6], IPPROTO_FRAGMENT);
                assert_eq!(&f[8..40], &whole[8..40]);
                assert_eq!(
                    usize::from(u16::from_be_bytes([f[4], f[5]])),
                    f.len() - IPV6_HEADER
                );
                let p = piece(f).unwrap();
                assert_eq!(
                    (p.id, p.next, p.more, p.offset),
                    (0xdead_beef, 4, n == 0, n * 1232)
                );
            }
            // And they are put together again into what was split.
            let mut r = Reassembly::default();
            let now = Instant::now();
            assert_eq!(r.add(&fragments[1], now), Added::Waiting);
            assert_eq!(r.add(&fragments[0], now), Added::Whole(whole));
            assert_eq!(r.len(), 0);
        }
    }

    /// The fragments Linux makes of an IPv4-in-IPv6 packet that does not fit
    /// (`fragment_linux.hex`, captured on `lo`): what fips-exit sends. They
    /// are put together into the packet that was sent; and [`split`] makes
    /// fragments of the same sizes and in the same places of it.
    #[test]
    fn what_linux_fragments_is_put_together() {
        let lines: Vec<Vec<u8>> = include_str!("fragment_linux.hex")
            .lines()
            .filter(|line| !line.starts_with('#') && !line.is_empty())
            .map(|line| {
                (0..line.len())
                    .step_by(2)
                    .map(|i| u8::from_str_radix(&line[i..i + 2], 16).unwrap())
                    .collect()
            })
            .collect();
        let [inner, first, second] = &lines[..] else {
            panic!("{} lines", lines.len())
        };
        assert_eq!((inner.len(), first.len(), second.len()), (1280, 1280, 96));
        let mut r = Reassembly::default();
        let now = Instant::now();
        assert_eq!(r.add(first, now), Added::Waiting);
        let Added::Whole(whole) = r.add(second, now) else {
            panic!("not put together")
        };
        assert_eq!((whole[6], &whole[IPV6_HEADER..]), (4, &inner[..]));
        assert_eq!(&whole[8..40], &first[8..40]);
        let ours = split(whole, 1);
        assert_eq!(
            ours.iter().map(Vec::len).collect::<Vec<_>>(),
            [first.len(), second.len()]
        );
        assert_eq!(&ours[0][40..44], &first[40..44], "next header and place");
        assert_eq!(&ours[1][40..44], &second[40..44], "next header and place");
    }

    #[test]
    fn fragments_are_put_together_in_any_order_and_a_duplicate_changes_nothing() {
        let whole = datagram(1264);
        let parts = [
            fragment(&whole, 1, 0, 512, true),
            fragment(&whole, 1, 512, 512, true),
            fragment(&whole, 1, 1024, 240, false),
        ];
        let now = Instant::now();
        for order in [[0, 1, 2], [2, 1, 0], [1, 2, 0], [2, 0, 1]] {
            let mut r = Reassembly::default();
            for &n in &order[..2] {
                assert_eq!(r.add(&parts[n], now), Added::Waiting);
                assert_eq!(r.add(&parts[n], now), Added::Waiting, "the same again");
            }
            assert_eq!(
                r.add(&parts[order[2]], now),
                Added::Whole(whole.clone()),
                "{order:?}"
            );
            assert_eq!(r.len(), 0);
        }
        // One fragment that is all of it, even with a number that a
        // datagram being put together has (RFC 6946).
        let mut r = Reassembly::default();
        assert_eq!(
            r.add(&fragment(&whole, 2, 0, 512, true), now),
            Added::Waiting
        );
        assert_eq!(
            r.add(&fragment(&whole, 2, 0, 1264, false), now),
            Added::Whole(whole.clone())
        );
        assert_eq!(r.len(), 1, "the other is left as it was");
        // One fragment that is all of it.
        let mut r = Reassembly::default();
        assert_eq!(
            r.add(&fragment(&whole, 2, 0, 1264, false), now),
            Added::Whole(whole)
        );
        assert_eq!(r.len(), 0);
    }

    #[test]
    fn fragments_that_overlap_or_disagree_drop_their_datagram() {
        let whole = datagram(1264);
        let now = Instant::now();
        let first = fragment(&whole, 1, 0, 512, true);
        let last = fragment(&whole, 1, 1024, 240, false);
        let mut changed = first.clone();
        *changed.last_mut().unwrap() ^= 1;
        let cases: [(&str, Vec<Vec<u8>>); 5] = [
            (
                "one that overlaps it",
                vec![fragment(&whole, 1, 256, 512, true)],
            ),
            ("the same place, other bytes", vec![changed]),
            // The same bytes in the same place again, saying it is the
            // last where it said more follow. (One at offset 0 that says so
            // is a datagram of its own, RFC 6946: taken apart from this.)
            (
                "the same, but last",
                vec![
                    fragment(&whole, 1, 512, 512, true),
                    fragment(&whole, 1, 512, 512, false),
                ],
            ),
            // A last fragment, and another last one that ends elsewhere.
            (
                "two ends",
                vec![last.clone(), fragment(&whole, 1, 1024, 232, false)],
            ),
            // A last fragment, and one that goes on past it.
            (
                "past the end",
                vec![
                    fragment(&whole, 1, 768, 256, false),
                    fragment(&whole, 1, 1024, 8, true),
                ],
            ),
        ];
        for (what, later) in cases {
            let mut r = Reassembly::default();
            assert_eq!(r.add(&first, now), Added::Waiting);
            for (n, packet) in later.iter().enumerate() {
                let expected = if n + 1 == later.len() {
                    Added::Refused
                } else {
                    Added::Waiting
                };
                assert_eq!(r.add(packet, now), expected, "{what}");
            }
            assert_eq!(r.len(), 0, "{what}: dropped");
            // What comes of it afterwards is a datagram of its own, which
            // never completes: what arrived before is gone.
            assert_eq!(
                r.add(&fragment(&whole, 1, 512, 512, true), now),
                Added::Waiting,
                "{what}"
            );
            assert_eq!(r.add(&last, now), Added::Waiting, "{what}");
            assert_eq!(r.len(), 1, "{what}");
        }
    }

    #[test]
    fn what_is_no_fragment_or_too_large_is_not_kept() {
        let whole = datagram(1280);
        let now = Instant::now();
        let mut r = Reassembly::default();
        // Past the largest datagram.
        let mut far = fragment(&whole, 1, 1024, 256, false);
        far[42..44].copy_from_slice(&(((1032 / 8) as u16) << 3).to_be_bytes());
        assert_eq!(r.add(&far, now), Added::Refused);
        // Not a multiple of 8, and not the last.
        assert_eq!(
            r.add(&fragment(&whole, 1, 0, 100, true), now),
            Added::Refused
        );
        // Empty, and not the last.
        assert_eq!(r.add(&fragment(&whole, 1, 0, 0, true), now), Added::Refused);
        // A payload length past the packet; and a packet too short.
        let mut long = fragment(&whole, 1, 0, 512, true);
        long[4..6].copy_from_slice(&2000u16.to_be_bytes());
        assert_eq!(r.add(&long, now), Added::Refused);
        assert_eq!(r.add(&long[..44], now), Added::Refused);
        // Not a fragment at all.
        assert_eq!(r.add(&whole, now), Added::Refused);
        assert_eq!(r.len(), 0);
        assert!(is_fragment_of(&fragment(&whole, 1, 0, 512, true), 4));
        assert!(!is_fragment_of(&fragment(&whole, 1, 0, 512, true), 41));
        assert!(!is_fragment_of(&whole, 4));
    }

    #[test]
    fn a_datagram_waits_so_long_and_so_many_wait_at_once() {
        let whole = datagram(1264);
        let now = Instant::now();
        let mut r = Reassembly::default();
        assert_eq!(
            r.add(&fragment(&whole, 1, 0, 1024, true), now),
            Added::Waiting
        );
        // Its last part arrives too late: it is a datagram of its own then.
        let late = now + TIMEOUT;
        assert_eq!(
            r.add(&fragment(&whole, 1, 1024, 240, false), late),
            Added::Waiting
        );
        assert_eq!(r.len(), 1);
        // Many begun at once: the oldest give way.
        let mut r = Reassembly::default();
        for id in 0..20 {
            assert_eq!(
                r.add(&fragment(&whole, id, 0, 1024, true), now),
                Added::Waiting
            );
        }
        assert_eq!(r.len(), MAX_PENDING);
        assert_eq!(
            r.add(&fragment(&whole, 0, 1024, 240, false), now),
            Added::Waiting,
            "given way"
        );
        assert_eq!(
            r.add(&fragment(&whole, 19, 1024, 240, false), now),
            Added::Whole(whole.clone())
        );
        // To another destination, the same number is another datagram too.
        let mut elsewhere = fragment(&whole, 6, 1024, 240, false);
        elsewhere[24] = 0xfc;
        let mut r = Reassembly::default();
        assert_eq!(
            r.add(&fragment(&whole, 6, 0, 1024, true), now),
            Added::Waiting
        );
        assert_eq!(r.add(&elsewhere, now), Added::Waiting);
        assert_eq!(r.len(), 2);
        // Of another sender, the same number is another datagram.
        let mut other = fragment(&whole, 5, 1024, 240, false);
        other[8] = 0xfc;
        let mut r = Reassembly::default();
        assert_eq!(
            r.add(&fragment(&whole, 5, 0, 1024, true), now),
            Added::Waiting
        );
        assert_eq!(r.add(&other, now), Added::Waiting);
        assert_eq!(r.len(), 2);
        r.clear();
        assert_eq!(r.len(), 0);
    }
}
