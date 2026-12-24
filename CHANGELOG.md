# Changelog

What changed in each release of fips2go. The newest is at the top; what is
on `main` and not released yet is under [Unreleased]. A release moves it
under its version, and that section opens the release's notes
([RELEASING.md](RELEASING.md), step 4).

The entries up to 0.20.0 were written afterwards, from each release's notes
on GitHub, which also say which APK to pick and what was checked.

## [Unreleased]

### Added

- The balloon behind a found exit's (i) shows, under *Self-reported,
  unverified*, how many packages bought there are live, where a paid exit
  says it (fips-exit 0.18.0 and later): *Active packages: at least 25*.
  The exit says the band the count is in, never the count, and nothing under
  5, so that one purchase does not show.
- The in-app wallet pays with no internet (in a build with the `wallet`
  feature; no release has it): where the exit gives change (fips-exit
  after 0.18.0) and Android says the phone has no internet, or the mint
  does not answer, it pays with a token of coins it holds, worth more than
  the price, and gets the rest back as coins of its own, from outputs that
  follow from its words. An answer that never came is found at the mint
  when it is next reached ([docs/wallet.md](docs/wallet.md), *Paying with
  no internet*).
- A payment channel opens with no internet (in a build with `channels`):
  the exit locks it (`fund`), with a token the wallet makes of coins it
  holds, and gives the change, which comes home with what is left of the
  channel ([docs/channels.md](docs/channels.md), *With no internet*).
- Packages sold for hours (fips-exit after 0.18.0, `packages_seconds`; an
  exit on a phone sells them): shown with their term, *3 h*, *1 h 30 min*,
  on the shop's cards, its order and the found exit's line, and bought only
  as shown, as packages in days are.
- Selling internet on a local network, its first parts (in a build with the
  `sell` feature; no release has it, and nothing in the app starts it
  yet): fips-exit's payment service runs in the phone for a session,
  until a time and within so many bytes, on its fips address, port 5170,
  to the peers on the FIPS Hotspot's `!FIPS` alone. It sells only
  packages that end by the session's end and fit in its data, is paid by
  token, forgets its buyers a week after their packages end, and stops at
  the session's end. The buyers who paid are carried out of the phone's
  uplink, their pings too, to the public internet alone and not to TCP
  port 25, counted to their packages, with 256 connections each and
  segments of a size their tunnel carries, over IPv4 and, where the
  uplink has it, IPv6, and have their names resolved on the phone's address. Where the uplink is full,
  each has an equal share of it, however many connections it opens; what
  one does not use, the others may. What it offers is announced on
  `!FIPS` by mDNS, as fips-exit's exits announce themselves there, signed
  with the node's key, and taken away while nothing can be bought (paused,
  no mint reached, no package fitting). A Sell internet screen, from a card
  on Overview, starts a session (until when, the mobile data, three
  packages whose term, data and price can be changed, the mints, the name
  buyers see; the first time, after a confirmation of what selling means
  for the owner), shows how it stands and what the selling wallet holds,
  and stops it, which ends it: one started again with the same end is new.
  What is typed into the form is kept when the screen is left, not only once
  a session is started with it.
  The session goes on after the app or the node was stopped in it, a
  disconnect taking its advert away before the hotspot goes, and the
  notification says how selling stands; a start that fails counts nothing
  as carried ([docs/selling-internet.md](docs/selling-internet.md),
  *Phases*).
- Selling on a local Wi-Fi (in a build with `sell`): the Sell screen asks
  whether to sell on `!FIPS` or on the Wi-Fi the phone is on, while that has
  no internet of its own. The app keeps the phone on it for the session,
  sells on no other, and names it where it says how selling stands
  ([docs/selling-internet.md](docs/selling-internet.md), *Networks*).
- Selling takes payment channels (in a build with `sell`): a buyer whose
  client supports them pays as it goes, while the session has some two and a
  half hours left, once the phone's service has tested the mint. As a
  session ends, what was paid by channel is collected before the phone stops
  serving; what a mint did not answer for is tried again, and the Sell
  screen and a notification say how much it is and until when
  ([docs/selling-internet.md](docs/selling-internet.md), *A session*).
- Paying by channel an exit that serves for a while (in a build with
  `channels`): never more than the exit says it can still carry, and a
  payment it has no room for is not sent again; a package that ends after
  the exit does is not paid into.
- What was earned at a mint paid by channel alone is moved to the app's
  wallet too.
- Selling pauses by itself (in a build with `sell`), says why on the Sell
  screen and in the notification, and goes on once no reason holds: the
  phone off `!FIPS`; no internet, or only mobile data while roaming,
  unless the owner allows it; the battery below the owner's level (30% to
  start with) and not charging; the phone severely hot, until it cools. A
  reason pauses once it has held for 10 seconds. A session that carried
  its mobile data ends, and the form says so. While buyers are carried
  the phone holds a wake lock and a Wi-Fi lock, and the carrier's NAT64
  prefix as Android has it is refused with those the phone's resolvers
  give ([docs/selling-internet.md](docs/selling-internet.md), *Pauses*).
- What was earned by selling goes to the app's wallet (in a build with
  `sell`): *Move to the wallet*, on the Sell screen, moves what buyers
  paid out of the payment service's own wallet, which has no words to
  restore it by, with a session under way or without. A move cut off
  loses nothing: the next one takes in what was on its way. What the
  wallet has no room for (100,000 sat at the most) stays, and the screen
  says so ([docs/selling-internet.md](docs/selling-internet.md),
  *Phases*).
- The in-app wallet's screen (in a build with the `wallet` feature) has the
  balance on a card with *Top up*, *Receive* and *Send* below it, the mints
  as a table, and the tokens given out folded away where there are more
  than two. It is opened from Overview, no longer from *Internet route*,
  and the wallet holds 100,000 sat at the most (20,000 before).
- The in-app wallet (in a build with the `wallet` feature) no longer counts
  coins as its own that a mint exchanged for a token when the mint's
  answer was lost: the balance was too high then, and a token with such a
  coin in it was refused whole ([docs/wallet.md](docs/wallet.md)). Coins in
  a token that is out stay the token's when the wallet is restored, and
  where its words were used for more than it knows of, it says that it is
  to be restored at that mint. What it makes after it was restored in use is
  found from its words again: the restore before counted on too far.
- A paused exit (fips-exit after 0.18.0, *Pauses*) is shown as paused, with
  nothing to buy; paying a channel as it is used pays nothing ahead while
  it is, and a payment turned away for the pause is kept and sent when it
  goes on. Time the exit said a package was paused counts neither as served
  nor as unserved in its reputation here, and each session writes its
  pauses apart, as fips-exit's client does.
- fips-exit's crates pinned at its 305d946, whose payment service can make
  its wallet's seed on Android, where links are refused, and which picks and
  exchanges the coins of the in-app wallet too.

### Changed

- RELEASING.md names the signing keystore where it is,
  `~/.android-keys/`.
- *Find exit nodes* listens for exits announced on every Wi-Fi the phone
  is on, not only its main one: an exit on the FIPS Hotspot's `!FIPS` is
  found while the phone is on another Wi-Fi too. Two exits of the same
  name, each on a network of its own, are both listed.

### Fixed

- What an app uploads while there is no exit waits for the network: what
  came faster than that was sent was kept in memory, without limit
  (`ipstack` 1.1.1, which also sends the end of a connection again till the
  app has it).

## [0.21.0] - 2026-12-14

The reputation of exits comes to the phone: report tokens at each purchase,
reporting a problem with an exit, putting your name to a report, and seeing
what others reported of an exit, beside its age and its own figures. The
shop and the other pages read at a glance.

### Added

- Report tokens: at an exit that signs them (fips-exit 0.15.0 and later),
  each purchase gets blind *report tokens* for its price, kept on the phone
  for a report later. The shop says what a purchase was given, and the
  balloon behind an exit's chip how many of your purchases there got none
  ([#180](https://github.com/fr34aky/fips2go/pull/180)).
- **Report a problem**, on the shop's new *Reports* card: one of four
  problems, for a day. A report carries tokens of the purchase, is signed
  with that purchase's report key, never with the phone's fips key, and goes
  2 to 26 hours later to the public relays exits publish to, never to a
  relay on the mesh. The card lists what you reported and whether it went;
  one that has not gone yet can be withdrawn
  ([#182](https://github.com/fr34aky/fips2go/pull/182),
  [#183](https://github.com/fr34aky/fips2go/pull/183),
  [#190](https://github.com/fr34aky/fips2go/pull/190)).
- **Put your name to it**: with a NIP-55 signer such as Amber, a report can
  carry the name of your own Nostr key. The app first says what a name
  tells, and never sees the secret key
  ([#183](https://github.com/fr34aky/fips2go/pull/183),
  [#184](https://github.com/fr34aky/fips2go/pull/184)).
- An (i) after a found exit's name: the reports of the last 30 days and the
  sat behind them, who put their names to them, the exit's age as Bitcoin's
  blocks prove it, and what the exit says of itself (bandwidth, uptime)
  under *Self-reported, unverified*. Each relay is asked only about the
  exits whose adverts it gave
  ([#185](https://github.com/fr34aky/fips2go/pull/185),
  [#186](https://github.com/fr34aky/fips2go/pull/186)).
- *Your Nostr npub* in Settings: where a report is named by someone you
  follow, it says so. Your follow list is asked of the public relays only
  ([#185](https://github.com/fr34aky/fips2go/pull/185)).
- The exit container can say its uplink (`ADVERT_UPLINK_MBIT`)
  ([#185](https://github.com/fr34aky/fips2go/pull/185)).

### Changed

- The shop: the exit in a card of its own, each package a card with its
  price, and a tap on one asks how to pay, in a sheet listing only the ways
  the exit takes. The terms are one line
  ([#187](https://github.com/fr34aky/fips2go/pull/187)).
- Less text on every page. Intros open from an (i) in the top bar, card
  explanations from an (i) beside their title. On Internet route, the
  operator warning is one line, *Find exit nodes* sits under the route list,
  adding an exit by npub is folded away, and your npub has a copy icon.
  Settings is about half as long: the mesh relays, your Nostr npub, the
  witnesses and the update mirrors moved into Advanced, which opens by
  itself when one of them shows an error. With DNSSEC off, its warning
  shows under the switch
  ([#188](https://github.com/fr34aky/fips2go/pull/188)).
- A found exit's name has a line of its own, with its chip at the end, so
  it is no longer cut short
  ([#185](https://github.com/fr34aky/fips2go/pull/185)).
- offchain.pub is no longer among the relays exits are searched on and
  reports go to: it refuses adverts from keys outside its web of trust
  ([#185](https://github.com/fr34aky/fips2go/pull/185)).
- fips-exit at 0.17.0
  ([#185](https://github.com/fr34aky/fips2go/pull/185)).
- In builds with payment channels, which no release has, a channel asks
  for report tokens too
  ([#181](https://github.com/fr34aky/fips2go/pull/181)).

## [0.20.0] - 2026-12-12

Pages that stalled through some exits now load, the list of exits remembers
how each one served you, and it shows who runs an exit where both sides say
so.

### Added

- The phone keeps a history of its sessions through each exit, as
  fips-exit's client does on a computer. None of it is published. The list
  of exits shows from it a chip, one that worked or one to avoid, with the
  details in a balloon. A paid exit is judged by package, once the package
  is over: whether it carried what was paid for, weighed in sat.
- **Run by**: the exit search shows who runs an exit, such as *Run by
  "Name"*, only where the organization's signed list names the exit and the
  exit's advert names the organization.
- The exit container can name the organization that runs it and carry its
  list; it gives each relay its own deadline, and blocks Azure's
  WireServer.

### Changed

- fips at current upstream: path MTU discovery, Packet Too Big and IPv6
  fragments, so full-size packets cross routes that cannot carry them whole.
  Before, they were lost and pages stalled.
- The app hands the node its key from the Keystore directly; your npub
  stays the same.
- Battery saver relaxes only the heartbeat and the dead-link timeout, since
  fips now ticks once a second.
- Idle traffic is higher than in 0.19.0: about 1.2 KB/s up and 2.5 KB/s
  down on one phone, against 0.2 and 1.5, from fips's multipath checks and
  its one-second tick.

### Fixed

- A purchase is held to the terms the screen showed. Before, an exit could
  show one price or package and sell another.
- A Keystore error no longer gives the phone a new npub. Only a key gone for
  good does, and the Overview says so.

### Security

- The package key and pasted tokens are kept out of screenshots, recent
  apps, clipboard history and keyboard learning.
- An exit can no longer keep a closed port on the phone open by provoking
  resets.
- Another mesh node can no longer end the app's own mesh requests with a
  forged error.
- An empty DNS query no longer stops DNS while an exit is in use.

## [0.19.0] - 2026-12-09

Twelve languages, Settings that are easier to read, and updates over the
mesh with nothing to set up.

### Added

- Arabic, Chinese (Simplified), French, German, Indonesian, Persian,
  Portuguese (Brazil), Russian, Spanish, Turkish and Ukrainian, beside
  English. The app follows the phone's language, or the one picked in
  **Settings → Appearance → Language**. The translations are machine
  translations, and the app says so. Persian and Arabic are laid out right
  to left. Messages from the node itself stay in English.
- [Why fips2go is not Tor](docs/privacy.md): what fips hides and what it
  does not, and who sees what.

### Changed

- Each explanation in Settings sits behind an (i) and opens in a balloon,
  so a screen shows about twice as many settings. Consequences you should
  see before switching stay as one visible line.
- Every install lists the publisher's mirror on the mesh under *Update
  mirrors on the mesh*. It is asked only when GitHub and Zapstore cannot be
  reached, after your own mirrors.

### Fixed

- The mesh-names sync said "Next sync just now" when the next one was under
  a minute away. It says "in a moment".

### Security

- The inbound firewall lets through only three kinds of ICMPv6 from the
  mesh: echo requests, echo replies to the phone's own pings, and errors
  about connections the phone opened.

## [0.18.0] - 2026-12-05

The first release anyone can rebuild: built in a container where every tool
is pinned, and the published APKs are exactly that build plus the
signature ([`repro/README.md`](repro/README.md)).

### Added

- **Diagnostics → Share app** sends the installed APK through Android's
  share sheet, so a phone without fips2go and without internet can get it.
  A dialog shows its SHA-256 and signing certificate first, to compare on
  the other phone.

### Changed

- A downloaded update is deleted once installed, and anything in the
  cache that will not be installed is deleted at start. One put off with
  *Later* is kept for 30 days.

## [0.17.0] - 2026-12-05

Updates no longer depend on GitHub, and a phone without internet can update
over the mesh.

### Added

- **Settings → Power & updates → Update mirrors on the mesh**: up to 8 fips
  nodes that serve the APK by its SHA-256, as a Blossom server does. One is
  asked only after GitHub and Zapstore's CDN have failed, and only while
  connected. A mirror needs no trust: a file without the signed hash and
  size is thrown away. [`mirror/README.md`](mirror/README.md) says how to
  run one.
- An update found while connected offers *Disconnect and install*.

### Changed

- The update check reads the publisher's signed release on Nostr first,
  from Zapstore's relay, nos.lol and relay.primal.net, and while connected
  from the relays on the mesh in Settings. It installs only the file that
  release names, with its signed SHA-256, size and version code, and only
  if it is signed with the installed app's certificate. GitHub's latest
  release is asked only when no relay knows any release.
- Downloads try the APK for this phone's ABI from GitHub, then the
  universal APK from GitHub and from Zapstore's CDN.
- A directly linked server without a known address is logged once per
  connect instead of every few minutes.

## [0.16.0] - 2026-11-30

### Added

- **Find exit nodes** also listens for three seconds for exits announcing
  themselves on this Wi-Fi ([fips-exit](https://github.com/fr34aky/fips-exit)
  0.7.0, `ADVERT_MDNS=on`), even with no relay to ask. Their adverts are
  checked like those from relays, and they are marked *Announced on this
  network*. Nothing is asked on mobile data. Asking tells that network that
  the phone is looking for an exit.

## [0.15.0] - 2026-11-30

Exit nodes can be found without the internet.

### Added

- **Settings → Connectivity → Mesh relays for finding exits**: Nostr relays
  on fips nodes that *Find exit nodes* asks over the mesh. By default the
  relay fips-exit's exits publish to. It is asked only for a search.
- The exit container takes `ADVERT_RELAYS: "default"`, and retries a relay
  that missed an advert after 1, 2 and 4 minutes.

### Changed

- Online, the search also asks the public relays exits publish to, or only
  your own relays if you set any.
- Typing a mesh relay into the Nostr relays screen points to the new
  setting, and one an older version let in moves there on the first start.

## [0.14.0] - 2026-11-29

Exit nodes can be paid for.

### Added

- Paid exits, run with [fips-exit](https://github.com/fr34aky/fips-exit) in
  its paid mode: **Find exit nodes** shows their price and can search by
  country. **Buy access at the selected exit** shows the exit's packages,
  asked over the mesh, and pays with a Cashu token, a Lightning invoice or
  on the chain, from your own wallet. Before anything is shown as payable,
  the app checks that the terms come from that exit and that the order and
  invoice ask for the price the terms named. There are no refunds.
- Your package: the app keeps its key and shows what is left and until
  when, and can add other devices to it or take them out.
- The Internet route card counts what this phone sent through its exit and
  received from it, and the purchase screen shows that beside what the exit
  says your package used.
- The exit container can say its country (`ADVERT_COUNTRY`).

### Fixed

- Packets of 1241 to 1280 bytes to and from an exit were lost. The phone
  now puts the exit's fragments back together, and fragments its own.

## [0.13.1] - 2026-11-25

### Added

- While the Overview shows and an exit is in use, the Internet route card
  checks the exit every 30 seconds with a small and a full-size ping, and
  says when it does not answer, or answers but loses large packets, so
  pages will not load.

## [0.13.0] - 2026-11-25

Exit nodes can be found, not only typed in.

### Added

- **Internet route → Find exit nodes → Search**: asks Nostr relays for exits
  that advertise themselves and lists each one's name, whether it is open
  or allow-list only, its operator's note and npub. **Add** puts it in your
  list without selecting it. With a mesh relay set, this works without
  internet. The advert is signed by the exit's key; the rest is the
  operator's word. The search runs only when you press the button.
- The exit container (`exit-node/`) can announce itself (`ADVERTISE: "1"`)
  on relays on the internet or the mesh, and serve any fips node
  (`OPEN: "1"`): internet and DNS only, at most 64 clients, outgoing mail
  refused.

## [0.12.0] - 2026-11-25

### Added

- **Settings → Bluetooth** (off by default, Android 10+): while connected,
  the phone links to fips nodes in radio range over fips's BLE transport,
  with no network at all. It is slow, enough for messages, Nostr and names.
  It scans only while the mesh has no link or the app is open. Anyone in
  range who runs fips can tell that the phone does too. It asks for
  *Nearby devices* (location on Android 10 and 11).

## [0.11.1] - 2026-11-24

### Fixed

- Rotating the phone no longer shows every entry under **Internet route** as
  selected. Only the display was wrong.

## [0.11.0] - 2026-11-24

Exit nodes: your mesh apps' internet traffic can leave through a fips node
you choose. Contributed by victor as a pull request on Nostr (#112).

### Added

- **Overview → Internet route**: add exits by npub and select one. With an
  exit selected, the mesh apps' IPv4 internet traffic and their DNS go to
  it over the mesh, and websites see its address. If it cannot be reached,
  internet traffic is blocked, never sent through the phone's own
  connection. The exit cannot open connections to the phone. IPv6 is
  refused, so apps use IPv4 at once. `.fips` names and the mesh stay as
  they are. An exit's operator sees your traffic, as a VPN server does.
- [`exit-node/`](exit-node/): a Docker container for running an exit on
  Linux, for the npubs on its allow-list, which can also publish services
  on your LAN to those phones.

### Changed

- The tunnel's IPv4 address comes from the node's identity, in
  `100.64.0.0/10`, instead of the fixed `10.111.222.1`.

## [0.10.4] - 2026-11-15

### Security

- A mesh relay's local access token is no longer written to the log: it
  shows as `<token>`. It changed at every connect and worked only on the
  phone, so a shared log gave nobody access.

## [0.10.3] - 2026-11-15

### Changed

- A quieter log at the error, warn and info levels: the same message within
  2 seconds shows once, and lines that only repeat a relay's failure or a
  routine event are gone. A phone's log went from 39 lines to 15. Debug and
  trace show everything, as before.

## [0.10.2] - 2026-11-15

### Fixed

- Disconnecting while a mesh app had a TCP connection open left a thread
  stuck until the app closed, and made the disconnect 3 seconds slower.
- A connection that ended abnormally is closed within 3 seconds, so the app
  can open a new one from the same port.

## [0.10.1] - 2026-11-14

Ten fixes from a review of the native code, none of them on the normal
path.

### Fixed

- DNS over TCP is answered, `.fips` names included, and a truncated
  answer is fetched again over TCP.
- One failed write to the tunnel drops that packet instead of stopping all
  traffic to apps until a reconnect.
- A failed start stops the node it started.
- Tunnel changes are applied in order.
- *Worker threads* applies at the next connect, not only after a restart
  of the app.
- An internal error in a native call returns an error instead of ending the
  app.

### Security

- A DNS reply is accepted only from the server the query went to.
- At most 128 DNS queries run at once; more get SERVFAIL.
- A local app without a mesh relay's access token can no longer take up the
  relay's connection slots.
- rustls 0.23.46.

## [0.10.0] - 2026-10-24

The fips address right after connecting, and network switches that keep
the mesh up.

### Added

- **Link directly to the servers of domains you use** (on by default): at
  connect, the node links to the servers of the two domains verified most
  recently, so the first lookup returns the fips address at once instead of
  after 20–30 seconds. That server's operator, and the relays, can see that
  your node talks to it.

### Changed

- Switching between a network with IPv6 and one without, or changing the
  mesh apps, replaces only the tunnel: the node, its links and sessions stay
  up. Before, the mesh restarted for about 6 seconds.
- fips-pub-domains 0.2.10 opens the path to pinned servers right after a
  connect, and asks again in the background when a server did not answer.

### Fixed

- After a network switch, a connection whose server end had died stayed
  open, and apps waited for their own timeout. The app now closes it, and
  apps reconnect within a second.

## [0.9.7] - 2026-10-23

### Fixed

- A public domain used before resolves at once after connecting or
  switching networks (0.34 s instead of 2.5 s on a Pixel 9 Pro): the app
  answers from what it verified earlier and checks the domain's
  announcement in the background (fips-pub-domains 0.2.9).

## [0.9.6] - 2026-10-23

fips at the current upstream line: 535 commits newer, through most of fips
0.6. The screens did not change.

### Changed

- An open mesh connection survives a route change: it looks the
  destination up again instead of dropping traffic for 90 seconds.
- The link's packet size rises from 1280 to 1357 bytes, so UDP packets of
  up to 1280 bytes, such as QUIC's, get across.
- A peer configured by hostname waits at most 250 ms for its lookup and
  keeps its last address.
- Links and sessions renew their keys more reliably.

### Security

- LAN discovery dials only addresses on the network an announcement came
  from, and refuses forged names. The Nostr announcement cache resists
  floods.

## [0.9.5] - 2026-10-07

### Added

- **Settings → Appearance → Theme**: `dark` (now the default), `light` or
  `system`. A change applies when saved.

### Changed

- A name whose answer is already known is answered without asking your DNS
  server in parallel (fips-pub-domains 0.2.6).

## [0.9.4] - 2026-10-06

### Fixed

- Right after connecting, a public domain whose server was not reachable
  yet could keep its ordinary address for the record's whole TTL. The
  ordinary answer now lasts only until the server's next retry, 20 seconds
  after a first failure (fips-pub-domains 0.2.5).

### Security

- rustls 0.23.45 and rustls-webpki 0.103.15.

## [0.9.3] - 2026-10-05

### Changed

- With internet, an ordinary name's answer is handed out as soon as one DNS
  server says the domain has no `_fips-dns` record, not after all have
  answered. A name under a verified domain is never asked of the DNS
  server first.

## [0.9.2] - 2026-10-05

### Changed

- Public domain names: with internet, a domain not verified before is
  first asked for its `_fips-dns` record plainly, and only a record that
  exists is checked with DNSSEC, so ordinary names no longer wait for a
  signed "no record" (fips-pub-domains 0.2.4). The trade-off: on a first
  visit, a forged plain "no record" gives the ordinary answer.

## [0.9.1] - 2026-10-01

Public domain names without internet, and whom to trust.

### Added

- **DNSSEC for public names** (on by default): checks a domain's record and
  accepts the DNSSEC proof in its claim, so a domain never seen verifies
  without internet. Off is for testing witnesses.
- **Forget verified domains**: each domain is verified again at its next
  lookup.
- **Trust my Mesh names as witnesses** (off by default): the nodes in Mesh
  names count as witnesses too, never for their own domain.

### Changed

- Without a validated internet connection, the resolver waits only 500 ms
  for the DNS record before asking the mesh relays, so a first lookup
  offline answers at once.
- An attestation from a key that claims the domain itself no longer counts
  toward the witnesses needed.

## [0.9.0] - 2026-10-01

### Added

- **Public domain names over fips** (on by default): a website such as
  `www.example.org` can point its name at a fips node with a DNS record and
  a signed Nostr claim, and the app resolves it over the mesh, with or
  without internet. Every other name resolves as before. The protocol lives
  in [fips-pub-domains](https://github.com/fr34aky/fips-pub-domains).
- **Mesh relays for public names**: Nostr relays on fips nodes, reached over
  the mesh, so a domain can be found and verified without internet.
- **Witnesses for public names** and **Witnesses that must agree**: nodes
  you trust to have checked a domain online. Their attestations are read
  from the mesh relays only, so your list never reaches a public relay.

### Fixed

- A lookup that ran out of time no longer keeps the public address for the
  record's whole TTL: it is handed out for 5 seconds, then the mesh address
  takes over.

## [0.8.0] - 2026-09-27

### Added

- **Overview → Mesh names → Sync from another node** (off by default): the
  phone fetches the name list of a node running
  [fips-ui](https://github.com/fr34aky/fips-ui) over the mesh, hourly and on
  *Sync now*, while connected. Your own names stay; a synced name wins over
  one of yours with the same name. The names synced last stay while the
  node is unreachable, and turning sync off removes them. The phone must be
  a viewer on that node.

## [0.7.0] - 2026-09-23

Three links into the mesh instead of one, and Nostr discovery to opt into.

### Added

- **Fallback bootstrap peers** (on by default): besides the bootstrap
  server, the node peers with two public servers in other regions, so one
  outage does not take the mesh with it.
- **Discover peers via Nostr** (off by default): links to nodes that
  announce themselves on the relays, at most three. On the public test mesh
  most announcements are stale, so expect fewer.

### Changed

- A configured peer whose address changed is found again through the
  endpoints it announces on Nostr.

## [0.6.1] - 2026-09-23

### Fixed

- Connecting on an IPv6-only mobile network (DNS64/NAT64). The bootstrap
  peer's name gave a synthesized IPv6 address first, which the IPv4 socket
  could not send to, so every handshake failed. fips now takes the answer
  in its socket's family. Not yet tried on such a network.

## [0.6.0] - 2026-09-20

Mesh names: `home.fips` instead of `npub1….fips`.

### Added

- A **Mesh names** card on the Overview: an address book that gives a
  node's npub a name, so every mesh app can open `home.fips`. It has the
  format of fips's `/etc/fips/hosts`. A change applies at the next lookup,
  without a reconnect. Names stay on the phone and are not part of the
  identity backup.
- Diagnostics' resolve field takes a mesh name too.

## [0.5.1] - 2026-09-20

### Fixed

- Connecting with no mesh app selected took about 10 seconds, and the
  first link 15 more: the app's own lookup of the bootstrap server went into
  a tunnel whose resolver was not up yet. That tunnel now claims only
  `fd00::/8`, and the node starts in a fraction of a second.

## [0.5.0] - 2026-09-20

A new interface, settings that apply while connected, and a hotspot fix.

### Added

- A Material 3 design in light and dark, with a real dark mode.
- One connect button that shows its state (*Disconnected*, *Connecting…*,
  *Connected*, *Reconnecting…*), with tiles for mesh size, links and role.
  A tap while connecting cancels.
- **Overview → Manage relays**: add your own Nostr relays or remove any of
  the defaults. An address is checked before it is saved, and the last
  relay cannot be removed. The Overview lists the relays in use, each with
  its state.
- Search and a count in the mesh app picker, selected apps first.
- Copy buttons for the public key and mesh address.

### Changed

- A change of mesh apps or relays while connected applies at once, with one
  short reconnect.
- Settings are grouped into cards, and *Save changes* shows only while
  something is unsaved.
- Always-on VPN is no longer offered: it never worked. Android now greys it
  out; connect from the app instead.

### Fixed

- Joining a `!FIPS` hotspot took the node off the mesh, because the main
  transport could no longer bind its port. Both now share it.
- Disconnect and a quick Connect could end disconnected with a leftover
  tunnel; a settings change and a quick Disconnect could bring the VPN back.
- A second connect during a connect could tear down the connection.
- With every selected app uninstalled, the tunnel captured every app on the
  phone. It now captures only fips2go.
- Restore and Regenerate identity are refused during a reconnect too.

## [0.4.1] - 2026-09-15

### Fixed

- The mesh app picker saves each tap at once. Before, leaving with Back
  dropped the change while the rows still showed it, so an app could look
  selected that the tunnel did not capture
  ([#26](https://github.com/fr34aky/fips2go/issues/26)).

### Added

- The picker says that a change made while connected applies at the next
  connect.
- The apps the tunnel was built with are logged at connect.

## [0.4.0] - 2026-09-10

### Changed

- Moving between Wi-Fi and mobile data no longer restarts the node: it
  stays up, and its peers follow it to the new address in about half a
  second, with sessions and routes kept. A change of IPv6 support, or a
  FIPS Hotspot joining or leaving, still restarts it. fips is at upstream
  v0.5.1 and later.

## [0.3.4] - 2026-08-30

The app is now called fips2go where the name means the app. Nothing else
changed since 0.3.2.

### Changed

- Renamed to fips2go in the launcher, in Android's VPN settings and on
  Zapstore. The Android package stays `org.fips.android`, so this updates in
  place. Names that mean the mesh stay as they were: the header, the "FIPS
  VPN" notification channel, "FIPS mesh connected", "Mesh apps".

## [0.3.3] - 2026-08-30

No change to the app since 0.3.2: this release changed how releases are
built and checked. Updating is harmless but optional.

### Added

- A universal APK with all three ABIs, for a first install when you are
  unsure which one your phone needs. The in-app updater always takes the
  one for your ABI.
- fips2go on [Zapstore](https://zapstore.dev/apps/org.fips.android), with
  the APK's signing certificate linked to the publisher's Nostr key.

### Fixed

- The release script's check that a per-ABI APK holds only its own ABI had
  never failed, even on a wrongly packaged APK. It works now; 0.3.3's APKs
  are the first it checked.

## [0.3.2] - 2026-08-30

### Changed

- The repository moved from `fr34aky/fips-android` to `fr34aky/fips2go`.
  The updater asks the new place directly; 0.3.1 and earlier reach it
  through GitHub's redirect.

### Security

- An update whose release has no `.sha256`, or a malformed one, is refused.
  Before, it was installed unchecked, with only Android's signing-key check.

## [0.3.1] - 2026-08-30

### Fixed

- Connect asks one thing at a time: what needs explaining, then the VPN
  consent, then the tunnel, then notifications. On a fresh install the
  prompts used to come all at once, and the battery screen could swallow the
  VPN consent and leave the phone disconnected without a word.

### Changed

- Battery optimisation is no longer part of connecting. A card on the
  Overview asks for the exemption while the app lacks it; *Not now* hides it
  for a week, since Doze drops the mesh when the screen is off.

## [0.3.0] - 2026-08-30

Connects out of the box, and the node's identity can be backed up.

### Added

- A new install connects without opening Settings: it starts with a public
  bootstrap server (`test-de01`), and LAN discovery, FIPS Hotspot, battery
  saver, the inbound firewall and the update check on. Nostr rendezvous and
  the `.fips` resolver are always on.
- **Overview → Back up** shows the node's nsec with a Copy button, and
  **Restore** takes one back after showing the npub and address it gives.
  Restore and Regenerate identity are refused while connected.
- FIPS Hotspot explains once why it needs the location permission before
  Android asks.

### Changed

- Settings puts everyday options first, each with what it costs you. Custom
  peer, allowed inbound ports, split tunnel, worker threads and log level
  moved into a folded **Advanced** group.
- Diagnostics scrolls, and a long list of nearby peers scrolls inside its
  own card.

### Removed

- The raw `fips.yaml` setting, and the Discovery, Transports and DNS
  sections. A stored `fips.yaml`, custom relays or binds are deleted on the
  first start of this version, and fips's defaults apply. The bootstrap
  peer, the app selection and the switches are kept.

## [0.2.0] - 2026-08-28

### Added

- An inbound firewall, on by default: new connections from the mesh to the
  phone are refused, replies to the phone's own connections and ping get
  through. Ports to open go under **Settings → Inbound firewall → Allowed
  inbound ports**; a blocked port is logged once. The switch turns it off.
- **Expand** in Diagnostics opens the log full screen, live, with Copy.

### Fixed

- The log window no longer collapses when the page fills up.

## [0.1.6] - 2026-08-27

### Added

- The app looks for an update when it starts and offers to install it or
  postpone. *Check for updates on start* in Settings turns that off;
  Diagnostics → *Check for updates* still works.

## [0.1.5] - 2026-08-27

### Changed

- FIPS Hotspot rejoins `!FIPS` after it drops, and joins it anywhere like a
  saved network (Android 12+, as a Wi-Fi suggestion) whenever the phone is
  on no other Wi-Fi. Internet stays on the usual network.
- Beside another Wi-Fi, the hotspot is asked for only when a scan shows it,
  and an approved hotspot rejoins without a prompt.
- FIPS Hotspot now needs the location permission, without which Android
  hides Wi-Fi names. Without it, the app joins once per connect.

## [0.1.4] - 2026-08-27

### Added

- **FIPS Hotspot (`!FIPS`)** in Settings (Android 10+): while connected, the
  app joins a nearby open hotspot named `!FIPS` as a second, local-only
  connection and looks for fips peers there. Internet stays on the usual
  network.
- A **Nearby (mDNS)** card in Diagnostics: every fips peer seen on the LAN,
  when, its state, and a **Connect** button.

## [0.1.3] - 2026-08-14

From this version on, updates install from within the app.

### Added

- Diagnostics → **Check for updates**: downloads the APK for your ABI from
  GitHub, checks its sha256 and hands it to Android's installer. Installing
  needs the VPN disconnected.
- The version, build and ABI at the foot of Diagnostics.
- App icons in the mesh app picker.

### Fixed

- The end of Diagnostics no longer hides behind the bottom navigation.

## [0.1.2] - 2026-08-14

### Added

- A **Bootstrap server** dropdown in Settings with the FIPS project's public
  test servers: picking one fills in the peer's npub and address. `custom`
  keeps manual setup.

## [0.1.1] - 2026-08-14

### Added

- Leaving Settings with unsaved changes asks Save, Discard or Cancel.

### Changed

- Transport and log level are dropdowns.
- A new log level applies at the next connect, without force-stopping the
  app.

## [0.1.0] - 2026-08-14

The first signed release: the [FIPS](https://github.com/jmcorgan/fips) mesh
daemon in an Android VPN app. The apps you select reach the mesh over
`fd00::/8` with `.fips` names, and keep the normal internet.

### Added

- Joining the mesh over Wi-Fi and mobile data, with static peers and Nostr
  discovery; moving between Wi-Fi and mobile data reconnects by itself.
- A per-app split tunnel: only the selected apps use the mesh.
- LAN discovery (mDNS), off by default.
- The node's key made on the phone and sealed by a Keystore key that cannot
  be exported.
- A battery saver that relaxes the node's timers.

[Unreleased]: https://github.com/fr34aky/fips2go/compare/v0.21.0...main
[0.21.0]: https://github.com/fr34aky/fips2go/releases/tag/v0.21.0
[0.20.0]: https://github.com/fr34aky/fips2go/releases/tag/v0.20.0
[0.19.0]: https://github.com/fr34aky/fips2go/releases/tag/v0.19.0
[0.18.0]: https://github.com/fr34aky/fips2go/releases/tag/v0.18.0
[0.17.0]: https://github.com/fr34aky/fips2go/releases/tag/v0.17.0
[0.16.0]: https://github.com/fr34aky/fips2go/releases/tag/v0.16.0
[0.15.0]: https://github.com/fr34aky/fips2go/releases/tag/v0.15.0
[0.14.0]: https://github.com/fr34aky/fips2go/releases/tag/v0.14.0
[0.13.1]: https://github.com/fr34aky/fips2go/releases/tag/v0.13.1
[0.13.0]: https://github.com/fr34aky/fips2go/releases/tag/v0.13.0
[0.12.0]: https://github.com/fr34aky/fips2go/releases/tag/v0.12.0
[0.11.1]: https://github.com/fr34aky/fips2go/releases/tag/v0.11.1
[0.11.0]: https://github.com/fr34aky/fips2go/releases/tag/v0.11.0
[0.10.4]: https://github.com/fr34aky/fips2go/releases/tag/v0.10.4
[0.10.3]: https://github.com/fr34aky/fips2go/releases/tag/v0.10.3
[0.10.2]: https://github.com/fr34aky/fips2go/releases/tag/v0.10.2
[0.10.1]: https://github.com/fr34aky/fips2go/releases/tag/v0.10.1
[0.10.0]: https://github.com/fr34aky/fips2go/releases/tag/v0.10.0
[0.9.7]: https://github.com/fr34aky/fips2go/releases/tag/v0.9.7
[0.9.6]: https://github.com/fr34aky/fips2go/releases/tag/v0.9.6
[0.9.5]: https://github.com/fr34aky/fips2go/releases/tag/v0.9.5
[0.9.4]: https://github.com/fr34aky/fips2go/releases/tag/v0.9.4
[0.9.3]: https://github.com/fr34aky/fips2go/releases/tag/v0.9.3
[0.9.2]: https://github.com/fr34aky/fips2go/releases/tag/v0.9.2
[0.9.1]: https://github.com/fr34aky/fips2go/releases/tag/v0.9.1
[0.9.0]: https://github.com/fr34aky/fips2go/releases/tag/v0.9.0
[0.8.0]: https://github.com/fr34aky/fips2go/releases/tag/v0.8.0
[0.7.0]: https://github.com/fr34aky/fips2go/releases/tag/v0.7.0
[0.6.1]: https://github.com/fr34aky/fips2go/releases/tag/v0.6.1
[0.6.0]: https://github.com/fr34aky/fips2go/releases/tag/v0.6.0
[0.5.1]: https://github.com/fr34aky/fips2go/releases/tag/v0.5.1
[0.5.0]: https://github.com/fr34aky/fips2go/releases/tag/v0.5.0
[0.4.1]: https://github.com/fr34aky/fips2go/releases/tag/v0.4.1
[0.4.0]: https://github.com/fr34aky/fips2go/releases/tag/v0.4.0
[0.3.4]: https://github.com/fr34aky/fips2go/releases/tag/v0.3.4
[0.3.3]: https://github.com/fr34aky/fips2go/releases/tag/v0.3.3
[0.3.2]: https://github.com/fr34aky/fips2go/releases/tag/v0.3.2
[0.3.1]: https://github.com/fr34aky/fips2go/releases/tag/v0.3.1
[0.3.0]: https://github.com/fr34aky/fips2go/releases/tag/v0.3.0
[0.2.0]: https://github.com/fr34aky/fips2go/releases/tag/v0.2.0
[0.1.6]: https://github.com/fr34aky/fips2go/releases/tag/v0.1.6
[0.1.5]: https://github.com/fr34aky/fips2go/releases/tag/v0.1.5
[0.1.4]: https://github.com/fr34aky/fips2go/releases/tag/v0.1.4
[0.1.3]: https://github.com/fr34aky/fips2go/releases/tag/v0.1.3
[0.1.2]: https://github.com/fr34aky/fips2go/releases/tag/v0.1.2
[0.1.1]: https://github.com/fr34aky/fips2go/releases/tag/v0.1.1
[0.1.0]: https://github.com/fr34aky/fips2go/releases/tag/v0.1.0
