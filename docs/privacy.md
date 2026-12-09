# Privacy: why fips2go is not Tor

fips2go encrypts everything it carries and always knows who it is talking
to. It does not hide *that* you talk, or to whom, from the nodes that carry
your traffic. It is not an anonymity network, and it does not try to be.
If you need anonymity, use Tor.

## Why not

On Tor, your app picks a path of three relays, and each relay knows only
the one before and the one after it. No single relay knows both who you
are and what you reach. Your Tor client has no lasting identity, and the
path changes every few minutes.

fips works the other way round, on purpose:

- **Every packet names both ends.** It carries the address of the node it
  comes from and of the node it goes to, and every node on the way reads
  both to forward it. The address is a hash of the node's key, so anyone
  who knows an npub can tell when it is one of the two.
- **Your identity is lasting and the same everywhere.** Your npub is your
  address. Every link and every session is authenticated with it, so the
  node at the other end always knows it is you. That is what lets you
  reach a node by its key with no certificate authority or DNS to trust.
- **The mesh picks the path,** for speed and to repair itself when a link
  goes, not to hide you. fips's authors considered onion routing and
  rejected it: it needs the whole path known in advance, and it would
  stop the per-hop error messages the mesh repairs its routes with.
- **Timing and volume show.** Nothing pads packets or sends cover traffic.

fips's own design says the same: anonymity is a non-goal, and fips "is
not an anonymity network like Tor" (`docs/design/fips-concepts.md` in the
fips repository).

## Who sees what

**Your network provider** (the Wi-Fi's owner, your mobile carrier) sees
the mesh traffic as encrypted packets between your IP address and your
peers' addresses, with their timing and size. It does not see what is in
them, or which node a peer forwards them to. The apps' internet traffic,
when no exit is selected, it sees as it would without fips2go.

**Your direct peers** see your IP address, when you are online, your
npub, and the timing and volume of everything you send through them. As
routers they also see both node addresses of each packet they forward.
They cannot read what is in it. Your direct peers are:
- the bootstrap server you picked and, by default, two fallback servers;
- by default, the servers of the public domains you use (Settings → Link
  directly to the servers of domains you use);
- nodes found on the same Wi-Fi (LAN discovery, on by default) or on a
  `!FIPS` hotspot (on by default), and in Bluetooth range (off by
  default);
- with Discover peers via Nostr on (off by default), nodes that announce
  themselves on the Nostr relays.

**Nodes further along a path** see both node addresses of the packets they
forward, with their timing and size. They do not see your IP address or
what is in the packets.

**The node you reach** (a server, a friend's phone, an exit) knows your
npub, always. That is mutual authentication.

**An exit node** sees all the internet traffic of the apps you send
through it, and their DNS queries: which sites, when, how much. What an
app encrypts itself, as HTTPS does, stays encrypted. The exit knows your
npub, and a paid exit knows which npub paid. In that sense an exit is
like a VPN provider. A Tor exit does not know who you are.

**Websites** see your phone's own IP address when no exit is selected:
fips2go does not hide you from them at all. With an exit, they see the
exit's address.

**The public Nostr relays** fips uses see your IP address and your npub,
since the node asks them for messages addressed to it. They also see
what it looks up there: the adverts of your bootstrap servers and of the
servers of the domains you use, and those domains' claims. The phone
publishes no advert of its own address. When
you search for exits, the relays asked learn that this address looks for
one (only when you tap Search). When the app checks for updates, the
relays it asks learn that this phone checks.

**The DNS resolvers** the app uses see the names your apps look up when no
exit is selected, and the `_fips-dns` records it asks for the domains you
use. With an exit selected, all of that goes to the exit instead.

**Everyone on your local network** can see that a fips node with your
npub is there, while LAN discovery is on. **Anyone in Bluetooth range**
can see that a fips user is near, while Bluetooth is on. The owner of a
`!FIPS` hotspot sees your phone join it.

**An update mirror** on the mesh learns that you download the update.

## What it does give you

- Everything between two nodes is encrypted end to end, and you know by
  key which node you reached.
- No central server, certificate authority or DNS has to be trusted, or
  even reachable: the mesh works over Wi-Fi, a hotspot or Bluetooth
  without the internet.
- For traffic over the mesh, your network provider sees who your peers
  are, not where the traffic goes behind them.

## If you need anonymity

Use Tor, for example Tor Browser. It works beside fips2go when you do not
select it as a mesh app: it then uses the phone's own connection.
Orbot's VPN mode cannot run at the same time, because Android allows only
one VPN.

A separate key for some uses, such as paying an exit, would keep the far
end from tying that use to your main npub. Your direct peers could still
link the two. It is not planned for now.
