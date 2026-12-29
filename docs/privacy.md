# Privacy: why fips2go is not Tor

fips2go encrypts everything it carries over the mesh and always knows who
it is talking to. It does not hide *that* you talk, or to whom, from the
nodes that carry your traffic. It is not an anonymity network, and it does
not try to be. If you need anonymity, use Tor.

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
them, or which node a peer forwards them to. It also sees:
- the internet traffic of the apps you select, when no exit is selected,
  as it would without fips2go;
- their DNS lookups, and the `_fips-dns` lookups the app makes for
  domains you use, when no exit is selected. These leave the phone as
  plain DNS to Cloudflare (1.1.1.1) and Quad9 (9.9.9.9), which the
  provider can read, even if you set up Private DNS on the phone;
- the app's own connections, exit or not: to the Nostr relays, the
  bootstrap servers, and for update checks and downloads. The app itself
  never goes through its own tunnel.

**Your direct peers** see your IP address, when you are online, your
npub, and the timing and volume of everything you send through them. As
routers they also see both node addresses of each packet they forward.
They cannot read what is in it. Your direct peers are:
- the bootstrap server you picked and, by default, two fallback servers;
- by default, the servers of the two public domains verified most
  recently (Settings → Link directly to the servers of domains you use);
- nodes found on the same Wi-Fi (LAN discovery, on by default) or on a
  `!FIPS` hotspot (on by default), and in Bluetooth range (off by
  default);
- with Discover peers via Nostr on (off by default), nodes that announce
  themselves on the Nostr relays.

**Nodes further along a path** see both node addresses of the packets they
forward, with their timing and size. Some packets, and the lookups that
find a route, also carry your place in the mesh's tree: the addresses of
the nodes you are attached through. Lookups pass nodes that are not on
the path too. None of them see your IP address or what is in the packets.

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

**Cloudflare and Quad9**, the DNS resolvers the app uses, see from your IP
address the names the selected apps look up and the `_fips-dns` records
the app asks for, when no exit is selected. With an exit, the selected
apps' lookups go to the exit, and a name under a domain the phone has
already verified is answered from what it stored.

**The public Nostr relays** fips uses see your IP address and your npub,
since the node asks them for messages addressed to it. The phone
publishes no advert of its own address. But at every connect, and once a
day while connected, it publishes the list of relays it takes messages
on, signed with your key: anyone who reads those relays can see that
your npub runs fips, and when it connected. The relays also see what the
node looks up there: the adverts of your bootstrap servers and of the
servers of the domains you use, and those domains' claims.

**When the app looks for an update,** which it does at every start unless
you turn that off in Settings, it asks Zapstore's relay, nos.lol and
relay.primal.net from your IP address. It asks GitHub too when there is a
new release, or none on those relays. The download comes from GitHub or
Zapstore's server, and as a last resort from an update mirror on the
mesh, which learns that you download it.

**What the app keeps of the exits you use** stays in the app: a history
of the sessions through each (when, which exit, whether it answered and
how fast, how much went each way), the newest fifty of each, none older
than a year, in its private files (`files/exit-history`); and, of each
exit a search found, when it first and last found it, for the newest
thousand (`files/exits/seen`). It is what the list of exits shows, and
is never sent anywhere. While nothing links the phone to the mesh,
nothing is counted against the exit. While an exit is selected, the app
asks the exit's payment service, from your npub, what your package there
is (the exit knows that anyway), once a session and
when the tunnel has carried nothing back for a minute, and each minute
that goes on; the history keeps the name the exit gives the package and
its date, and the list weighs each package by what the shop noted you
paid for it, from its own files (`files/shop`); a question that
got no answer is asked again a minute later, then two, four, up to an
hour, so an exit with no payment service learns little more than that
you use it, which it knows. Then, if the package is live, it sends one
ping through the exit to 1.1.1.1, which the exit and Cloudflare see.

**When you search for exits** (only when you tap Search), the public
relays asked learn that your IP address looks for an exit. That happens
only while the phone has a working internet connection. Once the list is
shown, each relay that answered is asked again for what others can see
of the exits whose adverts it had just sent: their certificates and the
proofs of their stamps, and of the paid ones the reports of the last 30
days and the names put to the reports it gave. A relay learns nothing of
the exits it did not send, and an exit heard only on your Wi-Fi is asked
of no relay. While the phone has a working internet connection, two block
explorers, mempool.space and blockstream.info, are asked for the Bitcoin
blocks that prove an exit's age, those the app has not kept yet
(`files/exits/headers`, each kept once a day old): each learns your IP
address and which blocks, and so roughly whose age you look at. Where you
set your own Nostr npub in Settings and a report shown is signed by name,
your follow list is asked of the public relays alone, which learn that
your IP address asks for it; never of a relay on the mesh, which would
learn which fips node that npub is. The npub stays in the app.

**When you buy from a paid exit,** the app first asks the relays a search
asks (the mesh relays, and the public ones while the phone has a working
internet connection) for every exit's certificate of its token keys for
this month, not for that exit's: a relay learns that your npub, or your
IP address, is about to buy from some exit, not from which. Where the
exit signs tokens, the purchase sends it one blinded message for each
token of its price, and the exit signs them without seeing what it signs.
The app keeps them with what it keeps of the exit (`files/shop`), with
the key a report of that purchase would be signed with, a key of its own
and not your npub, for 90 days. Tokens of a paid order that the exit
had not signed yet are asked for again, by that order, each time the
exit's shop opens.

**When you report a problem** (only when you tap *Report a problem* on an
exit's shop), the report says the exit, one of four problems and the day
(UTC), nothing more, and is signed with that purchase's report key, never
your npub. It carries tokens worth the largest power of ten not over the
price (100 of a 350 sat purchase), as other buyers' reports do, and with
it go the exit's certificate of their keys. It goes 2 to 26 hours later,
at a time drawn at random, and then a random wait of up to an hour more,
to the public relays exits publish to: never to a relay on the mesh, which
would know your npub, and never through the exit, as the app's own
connections never go through the VPN. Each report goes on connections of
its own, so no connection carries two report keys; but reports due at
about the same time go out together, and all of them from your IP
address, which the relays learn: a relay can tell that reports from one
address are likely one buyer's. Until a report has gone you can withdraw
it, and nothing of it leaves the phone; once a relay has it, it can only
be replaced.

**When you put your name to a report** (only when you tap *Put your name
to it*, where a NIP-55 signer such as Amber is installed), the signer is
asked for your Nostr public key and then to sign a name to that report:
an event of your key that points to the report, with the report key's
proof that whoever made the report wrote it. It goes to the same relays,
with the report, or by itself where the report went already, and tells
everyone that your key bought from that exit. The signer learns which
report you named. The app never sees your Nostr secret key, and refuses
the phone's own fips key, which the exit knows. The exit knows who bought what: a report narrows it down
to those who bought at least its weight there in that time, which at an
exit with few buyers can be you alone. A later report of the same purchase
replaces the earlier.

**The relays on the mesh** in your Settings are reached from your node, so
they learn your npub, not your IP address. The app lists one by default,
on the publisher's exit node: it learns when you search for exits and
when the app looks for an update while connected. Relays you list for
public names also learn when the phone checks a name without the
internet.

**Everyone on your local network** sees your npub, which the phone
announces there while LAN discovery is on. On a `!FIPS` hotspot it always
announces it, whatever that setting: the phone joins one by itself while
the FIPS Hotspot setting is on, which it is by default. The hotspot's
owner sees your phone join.

**Anyone in Bluetooth range**, while Bluetooth is on, sees that a fips
node is there. Any device that connects to it is sent your npub first.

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

## Private sessions

From 0.23.0. A private session (Overview) is the internet through one exit
under a key made for it, and forgotten when it ends. It keeps the exit from
adding your visits and purchases up to one buyer. It does not make you
anonymous.

- **The exit** sees a buyer it does not know, and still sees which sites the
  apps go to. It is paid exactly, with ecash the app's wallet made in that
  session: no invoice, no change.
- **The two public servers the session joins by** see your phone's IP
  address, as your usual npub's peers do, and can tell that the two are one
  phone's. They do not see which sites you visit.
- **The mint** cannot tell whose coins are redeemed. It could match the time
  it gives your wallet coins with a purchase right after it, so the app has
  coins split beforehand, and asks you to wait ten minutes after the mint
  gave it any.
- **Time.** Your usual npub and a session do not use the same exit within
  six hours of each other: the same apps going on to the same places would
  show it that the two are one. The app keeps those times in
  `files/exits-used.json`, for as long as they count.
- **While it lasts,** Nostr, mDNS, Bluetooth and the hotspot are off, names
  are not synced, the phone sells nothing, and nobody reaches it under its
  usual npub.
- **What gives you away all the same:** a site you log in to, a node or mesh
  address of your own that you open, and anyone who watches both ends and
  compares the times.

The design is in fips-exit's
[docs/private-sessions.md](https://github.com/fr34aky/fips-exit/blob/main/docs/private-sessions.md).
