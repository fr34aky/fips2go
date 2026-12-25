# Selling internet on a local network

Built, and in releases from 0.22.0 on (*Phases*). A phone running fips2go sells internet
to the fips peers on the Wi-Fi it is on, when that Wi-Fi has none of its
own. It is a paid exit, like a fips-exit box, but local: it is found by
mDNS only and serves only the peers on that Wi-Fi, for the few hours it
is there.

It depends on fips-exit's design for paying with no internet
(fips-exit, `docs/paying-offline.md`), which says how a buyer who holds
ecash but has no internet pays. This document says what the phone does as
the exit.

## The use case

A few people are on a Wi-Fi with no internet: a `!FIPS` network, a
travel router, a venue's local network. Their phones run fips and find
each other by mDNS. One phone has internet of its own, usually mobile
data. Its owner switches on *Sell internet* for the next few hours; the
others see it in their exit list, buy a package with the ecash they hold,
and route through it.

What it is not:

- **Not a public exit.** It is never announced on Nostr, and it refuses
  anyone not on that Wi-Fi (*Local only*). A phone that moves around makes
  a poor public exit: it would be gone the next day and earn a bad name.
- **Not a long-lived service.** It sells for a session the owner chooses,
  and nothing beyond its end.
- **Not tethering.** A device on this phone's own Android hotspot gets
  internet from the kernel, for free, with no app able to step in. Selling
  is for a Wi-Fi the phone joined, not one it makes.

## A session

Selling is switched on for a session: *Sell internet until 18:00, at most
2 GB of mobile data*. Both are asked each time, with the last answers
offered.

- **It sells only what it can serve.** Every package it offers ends before
  the session does: packages of hours (1 h, 3 h …), with their bytes,
  shorter ones as the end comes near. Packages are of whole days in
  fips-exit's protocol now (`Package.days`, 1 and up), so a term in
  seconds is added to it first (*Phases*, 1): a package with one is read
  by clients that know it, and skipped by older ones.
- **Within the data cap.** Before each sale the phone counts what the
  session used and what every live package may still use; it sells only
  where that, with the new package's bytes, fits in the cap. So the cap is
  never what ends a session with packages still owed.
- **Channels too**, where the buyer's client supports them: the buyer pays
  as it goes and so never loses what it paid for and did not use. A
  channel lives 2 hours at the least (fips-exit's `LEAST_LIFE`), so they are
  offered only while the session has 2 hours and a margin left (about 25
  minutes), for no more than the bytes it can still sell cost, and their
  expiry is accepted only up to the session's end with that margin. The
  phone closes each one when the session ends, while it still has its
  uplink: at its end or its cap, for a minute at the most; stopped by hand,
  half a minute; the node disconnected, 3 seconds. Nobody is carried
  meanwhile, nothing is sold, and no session starts. One it cannot close (the uplink lost at
  the end, the mint away) is tried again after 5 minutes, then less
  often, every 20 at the least, while the node runs (a sleeping phone is
  woken for it, until a day after the channel expired), over the uplink the
  session had where it sold on a local Wi-Fi, by the next session, or from the Sell screen, and a notification
  names the sum and until when. A session at other mints does not collect
  it, and the notification stays up meanwhile: from its expiry on its payer can take it
  back, and then the seller loses that pay, the buyer nothing.
  A mint is tested by fips-exit's service before a channel is taken there,
  which needs 64 sat of it in the selling wallet and 2 to 3 minutes, once
  for each version of the mint (cut off by the session's end, some 16 sat of
  it are locked for up to 10 minutes; *Move to the wallet* brings them back,
  and the next session): a phone that never sold is paid by token
  until then.
- **The mDNS advert expires with the session**, and is withdrawn at once
  when selling pauses or stops.
- **Ending early** (stopped by hand before its end) costs the buyers with
  time left, and their clients count it against the phone as "not served as
  paid". The stop button says how many packages are still live first.

Selling sits beside the phone's own use of fips: the phone's apps keep the
route set in *Internet route*, through an exit or straight out, and the
buyers' traffic always leaves straight out of the phone's uplink, never
through another exit. It runs only while the node runs, under the
foreground service there is already; there is no second service.

## Pauses

Selling pauses by itself, withdraws its advert, and says why, while any of
these holds; it resumes when none does:

| Pause | When |
|---|---|
| Local Wi-Fi left | the phone is no longer on the Wi-Fi it sells on |
| Uplink lost | no network with internet, or only one it may not use (roaming, unless allowed) |
| Low battery | below a level the owner sets (30% to start with), unless charging |
| Heat | Android reports the phone as severely hot (`PowerManager` thermal status), until it cools |
| Data cap | the session's cap is used up (this one ends the session) |

A pause must cost neither the buyers nor the phone. In a package of hours
a few minutes paused are more than the tenth of its time a buyer's client
allows unserved before it judges the package *not served as paid*
(fips-exit, `docs/reputation.md`, *Judged*), while the payment service,
still reachable on the Wi-Fi, says the package is live. So, in a pause:

- the phone's payment service says the package is *paused*, not live, and
  a buyer's client counts paused time neither as served nor as unserved;
- the package's end moves later by the time paused, within the session
  (a pause that runs past the session's end leaves the rest unsold: what
  was paid for it is lost to the buyer, as with any exit that stops);
- pauses are counted in the buyer's history on their own, so a phone that
  pauses often shows it.

This is new in fips-exit's protocol and reputation, and goes into
*Phases*, 1. It is the pause rule short packages need, accepted by the
user on 2026-12-21.

## Networks

The Wi-Fi the phone sells on is never its uplink. Two layouts:

**`!FIPS` as a second Wi-Fi.** What the FIPS Hotspot does now
(`docs/features.md`): on a phone that holds two Wi-Fi networks (Android
12+), `!FIPS` is joined as a second, local-only network with a fips UDP
transport bound to it, and the phone's own network stays the default. The
buyers' traffic leaves on the default network, mobile data or a Wi-Fi with
internet.

**An offline Wi-Fi as the main Wi-Fi.** The owner joins a Wi-Fi with no
internet as usual, and picks *Local Wi-Fi* on the Sell screen. Android then
makes mobile data the default network and may drop that Wi-Fi as useless;
so while the session lasts the app requests it as a network without
internet (`NetworkRequest` with `NET_CAPABILITY_INTERNET` removed), which
keeps it up while the request lives (`LocalWifi`). The node's second UDP
transport is bound to it, the way the `!FIPS` one is, and in its place: the
node has one second Wi-Fi at a time. Either lost for a few seconds, the Wi-Fi
or the uplink, the node starts again only once it is back. A multicast lock keeps mDNS going with
the screen off.

Where the owner told Android to stay on that Wi-Fi without internet, it
stays the default network. So while it is sold on, the app binds itself to
the uplink (`bindProcessToNetwork`), the exit's sockets included, and asks
for mobile data to be kept beside the Wi-Fi: while roaming only where the
session may sell then. Where the binding fails, selling is paused. `!FIPS`
is not joined meanwhile.

A Wi-Fi counts as one without internet once Android has not found the
internet behind it for 10 seconds; one that has it is the uplink, and not
sold on. A session goes on only on the Wi-Fi it began on, where the app may
know its name (Android 12, with the location permission), else on any
without internet the phone joins; the name is taken up as soon as it is
known (not that of a Wi-Fi which only lost its internet), and from then on a Wi-Fi whose name Android does not tell (location
switched off) is not sold on. As a session begins, the node has 30 seconds
to come up on the Wi-Fi before it is paused for not being there. A session for one kind of Wi-Fi serves
nobody on the other (`Start::local`, `sold_on`).

Either way, the uplink is mobile data unless a Wi-Fi with internet is
there. Mobile data is allowed by default, with the session's cap; roaming
is not, unless allowed in settings. When the uplink changes in a session
(mobile data to a Wi-Fi with internet, say), the buyers' connections break
and are made again; selling pauses for that moment.

**Node restarts.** fips2go restarts its node when a FIPS Hotspot joins or
leaves and when the uplink's IPv6 changes (`FipsVpnService`,
`rebindNode`). That takes every buyer's fips session down with it. So the
selling state does not live in the node: the store is a file in the app's
storage, and a restart is a pause, after which buyers' sessions are made
again and their packages go on. Where the node can be kept instead (the
hotspot overlay changed by hand rather than by a restart), that is
preferred, and looked at in phase 3.

## Local only

Only the peers on that Wi-Fi are served, and that is enforced, not only
announced.

fips does not say which link a packet came over, but it does guarantee
who sent it: a packet reaches the app only from a session whose key is
proven, and fips writes its IPv6 source address itself, from that key
(fips at the revision pinned here: `node/handlers/session.rs`, the
`FSP_PORT_IPV6_SHIM` delivery and `proven_key`; `ipv6tun/lifecycle.rs`,
`deliver`). The sender never sends an address, so it cannot claim
another's, over one hop or several.

So the phone decides by sender. From the node's read handle
(`show_peers`, which Diagnostics reads now), it keeps a set of the peers
allowed, refreshed every tick:

- a direct peer, `connectivity` *Connected*,
- with a live UDP path (`paths[]`: `transport_type` udp, `state` live)
- on the transport bound to the selling Wi-Fi (the path's `transport`, the
  instance name: the `!FIPS` one, or the one bound to the offline main
  Wi-Fi), not the phone's other UDP transport: a venue's Wi-Fi with
  internet and a `!FIPS` router can use the same private range,
- whose remote address is in the selling Wi-Fi's subnet, which the app
  takes from Android (`LinkProperties`), as fips does not give it.

A buyer's packet whose source is not in the set is dropped, paid or not.
A distant node a local peer relays for is refused: its packets carry its
own address. A buyer who walks out of range loses its direct link and is
dropped within a few seconds. What no exit can stop: a local buyer sharing
what it bought with others; its package's limits still hold.

## What buyers may reach

The same as from a fips-exit box, from the same code:

- **Not the non-public internet.** fips-exit's list of what is not the
  public internet (private ranges, carrier-grade NAT, loopback,
  link-local, multicast, documentation and benchmark ranges, the NAT64
  prefixes …), taken from its `fips-exit-net` crate, which fips-exit's
  script, its exit daemon and the Docker exit already hold equal by tests.
  Not a fourth copy. That list has the well-known NAT64 prefixes; a
  carrier's own, through which an IPv6-only mobile network reaches its
  private IPv4 hosts, is found as the phone's resolvers synthesize it for
  `ipv4only.arpa` (RFC 7050), asked again as the networks change, and
  refused the same way. Where the phone's resolvers are not the
  carrier's, the prefix Android has for the network
  (`LinkProperties.getNat64Prefix`) is passed down and refused too.
- **Not the networks the phone is on.** The selling Wi-Fi's subnet (its
  router, other devices on it: they are reached over fips or not at all),
  and the mobile network's own addresses: every address of the phone's
  interfaces with its prefix, read again every 2 seconds, so followed as
  they change.
- **Not the phone.** The buyers' traffic ends in the app's own stack and
  is dialled out from there; a destination that is one of the phone's own
  addresses is refused, so nothing listening on the phone is reached but the DNS below.
  Nothing from the internet reaches a buyer but the answers to what it
  opened.
- **Not TCP port 25**, for every buyer: server-to-server mail, which
  nobody sends from a phone and every spammer sends from an exit. The same
  default as the other exits.
- **Pings** (echo requests), to the same places, as buyers' clients check
  an exit with them. No other ICMP: no error comes back, so there is no
  traceroute through a phone.
- **DNS.** Paid buyers' clients ask their exit's fips address, UDP port
  53, as with any exit (fips-exit, `docs/running-an-exit.md`). The phone
  answers there for paid buyers only, resolving over its uplink. This is
  the one service on the phone a buyer reaches.
- **Unpaid peers** on the Wi-Fi reach the phone's payment service over
  the mesh, with its limits on requests, and nothing else: no DNS, no
  internet.

## Limits

- **A fair share.** When the uplink is full, each active buyer gets an
  equal share of it; what one does not use, others may.
- **256 connections** open at once per buyer, for the phone's memory and
  the mobile network's NAT.
- **About 16 buyers** at once. A full phone stops selling, rather than
  sell what it cannot serve.

## What is kept

Per package: bytes used and when, for billing and the figures it shows.
No destinations, no connection log.

A package is bound to its buyer's fips address, as in fips-exit's store
(orders and channels keep it: that is how traffic is matched to what was
paid). So while it is kept, a package's times and bytes can be linked to
a buyer, though never to where it went. The phone keeps that only as long
as it needs: while the package is live, and the 7 days a buyer may ask
for its change again (fips-exit, `docs/paying-offline.md`); then the
address is taken off, and only the sums are left. fips-exit's store has
no such mode now: it is added with the library (*Phases*, 1).

Which is why the first time selling is switched on, the app says, and asks
to confirm:

- the buyers' traffic leaves from the owner's connection, and is
  attributed to it: complaints and requests from authorities reach the
  subscriber;
- many mobile contracts forbid reselling or sharing data.

## What the owner sees

- **The notification** (the foreground service's, there anyway): selling,
  the buyers, data used, earned; or why it is paused. Problems (the cap
  near, the uplink lost, a channel to close) are notified; a buyer coming
  is not.
- **A Sell internet screen**: the session and its switches; the buyers,
  each with its package and what is left; data against the cap; battery and
  heat; what was earned and the wallet it went to.
- **A card on Overview**, with the state at a glance.
- Later, perhaps: a Quick Settings tile to pause and resume.

## How it is built

The phone becomes the server side of what it is the client side of now.
In its Rust shim, behind a cargo feature first, as channels were:

- **The payment service.** fips-exit's payment service (`fips-exit-payd`)
  is a daemon with a SQLite store. Its parts the phone needs (terms, orders,
  channels, the change swap of `paying-offline.md`, the store) become a
  library the shim links, in fips-exit, with the daemon on top of it.
- **The forwarding.** A buyer's tunnel carries IPv4 and IPv6 inside fips
  (fips-exit-net: a buyer's inner IPv4 is in `100.64.0.0/10`). A packet from
  a paid buyer is taken off the mesh, checked against *Local only* and
  *What buyers may reach*, and ended in a user-space TCP/IP stack that
  dials the destination out of the uplink, as the phone cannot forward IP
  itself without root. The shim does this already for the phone's own
  apps (`forward.rs`, with `ipstack`): that is the base, fed from the
  buyers' tunnels instead of the phone's TUN. (smoltcp in the shim is
  IPv6 only and for its own mesh connections.) Counting bytes against
  packages and the fair share happen there.
- **DNS** for paid buyers on the phone's fips address (*What buyers may
  reach*).
- **Wallet.** What is earned goes into the app's wallet (`docs/wallet.md`),
  when the owner moves it there, and is sent on from there.
- **Android.** The Sell screen, the network requests and bindings, the
  pauses, the locks: a wake lock and a Wi-Fi lock (high performance), held
  only while a buyer is active.

## Phases

1. **fips-exit**: the change swap (`paying-offline.md`, its phase 1); the
   payment service as a library, with addresses taken off old packages; in
   the protocol, package terms in seconds and the *paused* state, with
   buyers' clients and their reputation counting pauses apart.
2. **fips2go as a buyer** with no internet: paying with change
   (`paying-offline.md`, its phase 2); the exit search browsing every
   Wi-Fi the phone is on, the `!FIPS` one included (it listened on one
   before, so a seller on `!FIPS` went unheard by a buyer whose main Wi-Fi
   is another one; `ExitsActivity.lanInterfaces` now names them all).
3. **fips2go selling**, the `sell` feature: `!FIPS` as a second Wi-Fi,
   packages only, everything above but the offline main Wi-Fi. In parts:
   1. *The payment service* (`shim/src/sell`, the `sell` feature, done):
      fips-exit's, linked without BIP-353 names and with `FORGET_BUYERS`
      on, started and stopped for a session (`FipsNative.sell`). Its
      carrier is the phone's (`sell/carrier.rs`), which says what the
      session has room for (fips-exit's `Carrier::room`): only packages
      that end by the session's end and fit in its data are sold, a token
      pays, and a pause gives back no time past the end. It answers on
      the phone's fips address, port 5170, by a user-space stack the
      bridge hands the buyers' packets to, and only to the peers with a
      live UDP path on the `!FIPS` transport in its subnet (`sell/local.rs`).
      What the session carried is kept in its directory, written ahead of
      what it carried, so a restart of the app goes on with it and never
      counts less; nobody is carried past its cap; and a session ends by
      itself at its end.
   2. *The forwarding* (`sell/forward.rs`, `sell/reach.rs`, `sell/dns.rs`,
      done). The bridge takes a carried buyer's tunnel packets (next header
      4 or 41, or their fragments, put together); each is checked against
      *What buyers may reach* (the buyer's own, to the public internet as
      fips-exit-net lists it, not to a network the phone is on, not TCP
      25; TCP, UDP or a ping), counted to its package and the session as
      fips-exit counts it (the inner packet), and ended in a user-space
      stack that dials it out of the uplink. Two stacks, as `ipstack`
      sends segments of its MTU whatever MSS was asked: TCP at 1240 bytes,
      so that a segment back is one mesh packet, with the largest segment
      it takes named to the buyer (1180 bytes; where none is, Linux sends
      1220 over IPv6, which do not fit), and UDP at 1280, whose
      answers go back in two fragments where they need to (a datagram too
      big for that is dropped, which the stack would cut short). A
      buyer's IPv6 only while the phone's own would go out from a global
      IPv6 address, as the system routes it (an address on some interface
      is not enough: a phone has mobile links for calls alone): the
      stack answers a connection before it dials it, so without every
      IPv6 connection would open and close at once, and a browser would
      not fall back to IPv4. 256 connections a buyer; each ends once its
      buyer is no longer carried. Pings (`sell/ping.rs`) go out by ping
      sockets, which Android lets every app open, one for each address and
      identifier, which is one of the 256 till there was no reply for 10
      seconds.
      DNS for carried buyers on the phone's address, UDP port 53, as
      fips-exit's: the phone's resolvers asked, an answer of more than
      1232 bytes truncated, 64 queries at once and 16 a buyer, not counted.
      The fair share came with part 4.
   3. *The advert and Android*, in two:
      1. *The advert* (`sell/advert.rs`, done): what the session offers
         now, announced on `!FIPS` by mDNS as fips-exit's exits announce
         themselves (`_fips-exit._udp`, its advert in the TXT record, in
         pieces), signed with the node's key, on that Wi-Fi's interface
         alone. Its packages are those that fit what is left of the
         session, paid by token, and it expires at the session's end. It
         is taken away while nothing can be bought (paused, no mint
         reached, no package fitting) and when the session ends, and
         follows the hotspot's address when the node is started again.
      2. *The Sell screen* (`SellActivity`, `SellStore`, `SellKeeper`,
         done), from a card on Overview in a build that sells: the
         session's form (until when, the mobile data, three packages of
         30 minutes and 100 MB, an hour and 250 MB, 3 hours and 1 GB, each
         with its term, data and price to change, the mints, the name
         buyers see), the first-time confirmation, and while selling how
         it stands (until when or paused, the data used, the packages
         live, the buyers' connections, the peers on `!FIPS`, whether it
         is announced, what the selling wallet holds) and its stop, which
         says first how many packages are live; a session stopped by hand
         is over, and one started with the same end is new. Each answer is
         offered again the next time. Beyond a
         package, a GB costs what the dearest package costs per GB. The
         foreground service keeps the session going while the node runs:
         one the app or the node was stopped in is started again with the
         same end, and goes on where it was; a disconnect pauses it, so
         that its buyers' packages are held. The notification and
         Overview's card say how selling stands.
      3. *The pauses* (`sell/pauses.rs`, done): every few seconds the
         app tells the shim how the phone is (its networks with the
         internet, and whether only roaming ones; the battery and whether
         it charges; Android's thermal status), and the session's look
         around knows whether the phone is on `!FIPS`. Selling pauses once
         a reason has held for 10 seconds, so that the node rebinding
         pauses nothing, says why on the Sell screen and in the
         notification, and resumes as soon as none holds; heat holds from
         severe until the phone is below moderate. The battery level (30%
         to start with) and whether mobile data may be sold while roaming
         are on the form. A pause the app makes (the node going) is left
         to the app. The cap used up ends the session, which is not
         started again, and the form says so; a session started by hand
         is always new. While buyers' connections
         are carried, a wake lock and a Wi-Fi lock (high performance) are
         held; the uplink's NAT64 prefix as Android has it is passed down
         and refused with those the resolvers give.
      4. *The earnings* (built): what buyers paid is held by the payment
         service's own wallet in the app's storage (`files/sell`), whose
         seed nobody was shown, so it is lost with the app's data until it
         is moved. *Move to the wallet*, on the Sell screen, moves it into
         the app's wallet (`docs/wallet.md`), as *Wallet* above says,
         whether a session is under way or not
         (`shim/src/sell/earnings.rs`). By hand, not by itself: a move
         costs what the mint takes for it. It goes as tokens the payment
         service hands out, each written down before it is made: a move cut
         off anywhere loses nothing, and the next one takes in what was on
         its way, or asks the mint first what became of a token it was
         making. Proofs the mint calls spent are struck off by the payment
         service before anything is moved (a mint that does not say which
         are is left for later), and what is exchanged for a token is never
         counted beside what came for it: one spent proof in a token, and it
         is refused whole. Mints are
         those the app's wallet takes money of (over https), each written
         one way. A session does not start while a move is under way. What
         the app's wallet has no room for (100,000 sat at the most) stays,
         and the screen says so. While a session is under way only its own
         mints are asked; what was earned at others is moved without one.
   4. Tried on phones, and the fair share (`sell/share.rs`, done). The
      phone's TCP stack shares a full uplink by connection, so a buyer
      with more of them would get more. Nothing says when the uplink is
      full or how much it carries, and on a mobile network that changes,
      so it is found out by giving, each way by itself, twice a second
      while two buyers or more have connections. Nobody is held at first.
      Now and then the one that moves the most is held a little below that
      (by 15 % of all that is moved), for 4 seconds at the most: after a
      second, then 2, up to 20. Where the others move more then, the uplink
      is full, and all are held to one
      level: what it carries, less what those below the level move and a
      little more, in equal parts. Every few seconds more is given, and
      more again as long as all together move more. Where nobody comes up
      to the level, nobody is held. The level is 64 KB a second at the
      least, so that a call is left alone; an uplink too slow for that is
      not shared equally. TCP waits for its share; UDP and pings go before
      it, up to three quarters of it while TCP waits, and beyond that they
      are dropped, as by a full link, and not counted. Measured with Linux's TCP on an
      emulated link of 20 Mbit/s, a buyer with eight connections against
      one with one, from the 5th second to the 16th: 17 and 2 Mbit/s
      before, both ways; 10 and 9 after, down and up. It takes 4 to 6
      seconds till they are equal, also for one that comes later. Beside a
      buyer that wants 1 Mbit/s the other has 17 to 18. An uplink that
      gets much slower just before it is shared is shared some 10 seconds
      later.

      On mobile data a buyer's upload was not shared at all (tried on a
      phone, 2026-12-24): a slow uplink keeps a second and more of what is
      sent in a buffer, and nobody moves more within a try. But there the
      round trips say it, which the phone's TCP measures: where the uploads
      of two buyers or more all take 0.25 seconds longer than they need,
      the uplink is full, and shared at once. Less is given till the buffer
      is empty, and more again then. Where they do not get less late by
      that within 10 seconds, it is not the uplink's doing (busy servers, a
      full downlink), and for two minutes that says nothing. Where they are
      late still after 30, all are let go for 4 seconds, to see whether it
      is. What a connection needs is taken as it begins, as TCP forgets it
      after some minutes. Uploads over UDP (QUIC) are not measured so. Downloads are
      shared by trying alone: they wait in a buffer that is not the
      phone's, and are late by the server's pauses too. Emulated, 2.4
      Mbit/s up with 1.5 seconds of buffer, eight connections against one:
      2.1 and 0.3 Mbit/s before, 1.3 and 1.0 after, from the 6th second or
      so. On a slow download it takes 10 to 20 seconds, and at times
      longer. Two buyers beside an upload of the phone's own apps, or on a
      path that itself got slower, are shared for some 10 seconds every two
      minutes only. Tried on mobile data again (2026-12-24, some 1.2
      Mbit/s and jumpy): two buyers' uploads were equal in the end
      (0.57 and 0.57 Mbit/s, 2.28 and 0.07 before), after 0 to 45
      seconds; downloads 1.12 and 1.02 at best, though in one run the
      second buyer got nothing for 40 seconds, why is not known.
4. The offline Wi-Fi as the main one (built, and tried on a phone with a
   hotspot that had no internet, 2026-12-24); then channels (built, and
   tried on a phone: taken, paid, collected at a stop by hand, at the
   session's end and at a disconnect, tried again where the mint was away,
   and in deep idle, 2026-12-24 and 25); then the release, 0.22.0, with
   the wallet and channels. With the first, the Sell screen and the pauses
   name the Wi-Fi sold on as `!FIPS` or the local Wi-Fi picked, not `!FIPS`
   alone (the user, 2026-12-22).

None of fips2go's changes was in a release build before phase 3 was tried
on phones; phases 2 to 4 are in 0.22.0 together.

## Open questions

- **The forwarder's cost.** Whether `forward.rs`'s stack carries 16
  buyers' traffic well, and what that costs the phone in CPU and battery,
  is to be measured on a phone in phase 3.
- **Two phones selling on one Wi-Fi.** Both are listed and buyers choose;
  whether anything more is wanted.
- **Multicast on the second Wi-Fi.** The exit search's multicast lock may
  reach only the main Wi-Fi on some phones (AOSP turns filtering off on the
  primary connection), so a buyer's search might not hear an exit on
  `!FIPS` while it is the second Wi-Fi. The node's own mDNS on that link
  depends on the same. To be tried on a dual-Wi-Fi phone with `!FIPS` in
  range; mdns-sd asks by multicast only, so unicast answers (the QU bit)
  would need another way of asking.

## Decided with the user, 2026-12-21

- The use case: paid internet on a local Wi-Fi with no internet, found by
  mDNS only, never announced on Nostr.
- Short packages ending before a "serving until" time; channels where the
  buyer supports them.
- Local only, enforced, by sender as above.
- Pauses for low battery, leaving the Wi-Fi, losing the uplink, and heat.
- Blocked: fips-exit's list, the phone's networks, the phone, TCP 25.
  Unpaid peers reach only the payment service.
- In a pause, packages are *paused*, not live: their end moves later by the
  time paused, within the session, and buyers' clients count pauses apart
  from unserved time.
- Equal share of the uplink, 256 connections a buyer, about 16 buyers.
- Byte counts only (the address kept only while needed, as above), and
  the owner's responsibility confirmed once.
- `!FIPS` as a second Wi-Fi and any offline Wi-Fi as the main one; mobile
  data allowed with a cap per session, not when roaming unless allowed.
  This replaces an earlier "Wi-Fi only, mobile data opt-in".

## Decided with the user, 2026-12-22

- Package sizes for a phone: three packages offered at first, 30 minutes
  and 100 MB, an hour and 250 MB, 3 hours and 1 GB, each with its term,
  data and price for the owner to change on the Sell screen.
