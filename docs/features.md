# What fips2go does

Every feature in full. The [README](../README.md) has them in a line each.

| Internet route | Nostr relays |
|---|---|
| ![Choose and find exit nodes](screenshots/exits.png) | ![Add and remove Nostr relays](screenshots/relays.png) |

<sub>On a Pixel 9 Pro joined to the live public mesh. The exits' names and
npubs are placeholders, standing in for the maintainer's own. The app is
dark by default; Settings → Appearance switches to light or to following
the system.</sub>

Beyond running a fips node on the phone, the app is what makes that node
usable on a device you also use for everything else.

- **Per-app split tunnel.** You pick which apps reach the mesh. Those apps get
  the mesh **and** normal internet — clearnet traffic rides a userspace
  forwarder on sockets protected from the tunnel — and every other app on the
  phone is untouched. With nothing selected the tunnel captures only fips2go
  itself, so it does nothing. Change the selection while connected and the
  mesh reconnects for a moment to apply it — no manual reconnect.
- **`.fips` names just resolve.** Covered apps' DNS is intercepted in-process:
  `.fips` names are answered by the built-in resolver, everything else goes to
  your normal upstreams. A `.fips` hostname works in the browser with nothing
  to configure.
- **Public domain names over fips.** A site owner who binds `www.example.org`
  to a mesh node (a `_fips-dns` TXT record plus a signed claim on Nostr —
  [fips-pub-domains](https://github.com/fr34aky/fips-pub-domains)) is reached
  over the mesh by name, in any covered app, with the ordinary Internet
  address as the fallback. The binding is verified before it is used (DNSSEC
  where the zone is signed, two resolvers otherwise) and then pinned; a domain
  already verified, or one whose claim carries a DNSSEC proof, keeps resolving
  with no Internet at all through a relay on the mesh, and nodes you trust
  can vouch for others (Settings → *Public domain names over fips*).
  Everything else resolves exactly as before, and the first lookup of an
  ordinary name does not wait for the decision.
- **Mesh names.** An address book on Overview maps readable names to npubs —
  `home.fips` instead of `npub1k3ae….fips` — for every mesh app, like a hosts
  file (it *is* one: fips's `name npub` format). Names are local to the
  device, and adding or re-pointing one applies to the next lookup; the mesh
  does not reconnect. Optionally they can also be pulled from a node you run
  with [fips-ui](https://github.com/fr34aky/fips-ui) — the same sync its own
  nodes use: hourly and on demand, over the mesh, with that node admitting
  this device by its npub as a viewer.
- **Bluetooth** (Settings, off by default, Android 10+). Links to fips nodes
  in Bluetooth range with no network at all, over fips's BLE transport. Slow:
  enough for messages and names. To spare the battery the phone only looks
  for neighbours while the mesh has no link or the app is open; it can always
  be found.
- **Exit nodes.** The mesh apps' internet traffic can leave through a fips
  node you trust instead of the phone's own connection, like a VPN server
  (Overview → *Internet route*). The exit is a Docker container
  ([`exit-node/`](../exit-node/README.md)) that serves only the npubs on its
  allow-list. It can also be run open, for any fips node
  (internet access only; the operator's choice). Exits can announce
  themselves on Nostr, and the app can search for them (Internet route →
  *Find exit nodes*), on mesh relays even with no internet of its own
  (Settings → Advanced → *Mesh relays for finding exits*; by default the one exits
  publish to), and on every Wi-Fi it is on, the FIPS Hotspot's `!FIPS`
  included: an exit run with fips-exit's `ADVERT_MDNS=on` announces itself
  there, and the search lists it as *Announced on this network*. An exit run by an organization that wants
  to be known shows *Run by* its name and npub, where the exit names the
  organization and the organization's own signed list names the exit
  (fips-exit's *Run by*; the exit container's `ADVERT_OPERATOR`); the app keeps the newest list it has seen of
  each, so a list taken back stays taken back. An exit this phone used
  carries a chip, *Worked for you* or *Avoid*, by what its own sessions
  through it say (fips-exit's reputation, phase 2: the rules and the
  history's form of fips-exit's Linux client); tapping it shows how
  they went, a measure a line, and when the phone first listed the
  exit. Nothing is counted while the phone has no link to the mesh. Those
  that worked
  are listed first, those to avoid last. An (i) after an exit's name opens
  what others can see of it and what it says of itself (fips-exit's
  reputation, phases 3 and 4): its buyers' reports of the last 30 days,
  weighed by the sat that back them, how many say each problem, and who
  signed them by name, those you follow first where your own Nostr npub
  is set in Settings; that it gives no report tokens, or changed its token
  keys this period; how long its key has provably been on Nostr, by a
  Bitcoin block, and in how many 30-day periods since it certified its
  keys; and last, under *Self-reported, unverified*, what it says of itself
  in its advert, its operator's word: its bandwidth (its uplink; the exit
  container's `ADVERT_UPLINK_MBIT`), and from fips-exit its uptime of the
  last 30 days. What others can see is asked once
  the list is shown, of the relays that sent each exit, and the (i) fills in as
  it comes. *Avoid* is an exit that did not
  reach the phone's last three sessions on two days or more, or a paid one
  whose packages it did not serve as paid outweigh, in the sat the phone
  paid for them, those it did. A package is judged once it is over
  (spent, past its date, or another used since): not served as paid
  where, for more than a tenth of its time in use, nothing came back while
  the exit's payment service said the package was live; time it said the
  package was paused (the exit paused) counts as neither, and the session
  writes it apart (`pauses`, `paused_seconds`). The balloon says
  how many of them were served as paid, and of the package in use, what
  share of its time went unserved so far. A
  paid exit (run with [fips-exit](https://github.com/fr34aky/fips-exit))
  sells access in packages: *Buy* shows them as cards with their price,
  and a tap on one asks how it is paid: with a Cashu token pasted from a
  wallet, or a Lightning invoice or a bitcoin address paid from one — the
  app holds no money. The package's
  key, which manages who is in it, is kept in the app. From an exit that
  signs them (fips-exit 0.15.0 and later, selling), a purchase is given
  *report tokens* for its price, blind-signed so that the exit cannot tell
  whose they are when they come back, and kept in the app: what will let
  the phone report a problem with that exit, weighed by what it paid,
  without saying who it is (fips-exit's reputation, phase 3). *Report a
  problem* on the exit's shop says what went wrong (unreachable, not
  served, broken, or its advert wrong) and on which day; the report goes
  to public Nostr relays 2 to 26 hours later, under the purchase's own
  key. Until it goes it can be withdrawn; and where a NIP-55 signer such
  as Amber is installed, the user can put the name of their own Nostr key
  to it, never the phone's fips key. The shop says what the purchase was given;
  the balloon behind an exit's chip, how many of the phone's purchases
  there it gave none for. Their DNS goes to the exit's resolver and nowhere else, and if
  the exit cannot be reached, traffic is blocked rather than sent out through
  the phone. IPv4 only: IPv6 internet traffic is refused at once, so apps
  fall back to IPv4. Mesh traffic never goes through the exit. The same
  exit can also **publish services from its LAN** to those phones — a NAS's
  web page, say, at `http://home.fips:8000` — without opening a port on the
  router, and whether or not the exit is the phone's internet route. Nothing
  else on that LAN is reachable through it, including the router by its own
  public address, which the exit looks up and keeps blocked as it changes.
- **Default-deny inbound firewall.** Any authorized node on the mesh can
  otherwise reach any port your selected apps listen on, as if you had joined
  a shared LAN. Only replies to connections the phone opened (the network's
  error messages about them included), pings, and an explicit port allowlist
  get through; blocked ports show up in the log.
- **Identity sealed by the Android Keystore, with backup and restore.** The
  node's secret key is encrypted with a non-exportable Keystore key. Overview
  can reveal it for backup (clipboard flagged sensitive) and take it back
  afterwards — the only way an identity survives an uninstall, since the
  Keystore key dies with the app. Where the sealed key cannot be read any
  more (the Keystore key is gone, as after a move to a new phone), the app
  makes a new identity and Overview says so; a Keystore that fails for a
  moment changes nothing, and connecting waits for it.
- **FIPS Hotspot.** While connected, the app auto-joins any open Wi-Fi named
  `!FIPS`, anywhere, to reach fips peers on it — your internet stays on your
  normal network. On dual-Wi-Fi phones it joins as a *second*, local-only
  connection without giving up the Wi-Fi you are already on.
- **Three links into the mesh, not one.** Besides the bootstrap server you
  picked, the node peers with two more public servers in other regions
  (Settings → *Fallback bootstrap peers*, on by default), so one server
  going down does not take the mesh with it. Every configured peer is also
  re-found through its Nostr advert if it moves to a new address.
- **Peer discovery via Nostr** (Settings, off by default). The node also links
  to a few nodes that announce themselves on the relays — capped at three, so
  the mesh survives every bootstrap server being down without the phone
  collecting links the way a server would.
- **LAN discovery (mDNS).** Finds fips peers on your Wi-Fi and dials them
  directly, with no relay or mesh hop. The tunnel's own addresses are kept out
  of the adverts, so the mesh ULA is never broadcast on the LAN. It also works
  the other way round: a device **tethered to this phone's own hotspot** that
  runs fips is found and linked over the hotspot LAN, with nothing to set up —
  which is how tethered devices get the mesh. (Android gives an app no way to
  route a tethered client's traffic into the tunnel: the kernel forwards it,
  no app owns it, and tethering never uses a VPN as its upstream.)
- **Survives network changes.** A Wi-Fi↔cellular hand-over keeps the node
  running: sessions, tree position and routes are all kept, and the peers
  whose path moved are re-pinned within about half a second of Android
  reporting the new network (the service pokes fips's medium-change detector
  the moment the callback fires). No restart, no manual reconnect — including
  on IPv4-only CGNAT mobile networks, where extra probe routes keep AAAA
  lookups (and so `.fips` names) resolving. Only two network events still
  restart the node: an underlay whose IPv6 status differs from the last one,
  and a FIPS Hotspot joining or leaving. (Changing the mesh apps or the relay
  list while connected restarts it too, once, because you asked.)
- **Your choice of Nostr relays.** The node publishes its address to, and looks
  peers up on, fips's three default relays out of the box. Add your own or
  remove any of them from Overview; addresses are validated before they are
  saved, because one the relay client rejects would take the whole rendezvous
  down with it.
- **Diagnostics that answer the real questions.** Resolve or ping an npub,
  live peer sessions with byte counts, nearby mDNS sightings, which Nostr
  relays the node is actually connected to, and a log viewer you can expand
  and copy.
- **Private sessions.** Overview → *Private session*: the phone joins the
  mesh with a key made for the occasion, buys at one exit with ecash from the
  app's wallet, and the mesh apps go online through it. The exit sees a new
  buyer each time. Your usual npub is offline meanwhile and comes back when
  the session ends; the session's key is then forgotten. A session cannot be
  ended while it is unknown whether a payment arrived. What it hides from
  whom, and what it does not: [privacy.md](privacy.md#private-sessions).
- **In-app updates.** Asks Nostr relays first for the release events the
  publisher signs (the ones Zapstore lists), which name the APK by its
  SHA-256: a download of that APK is held to it, wherever it comes from.
  Those events carry only the universal APK for now, so for a newer release
  the app takes GitHub's smaller APK for your device's ABI, held to the
  release's `.sha256` there and to the version code the publisher signed,
  and the universal one from the event when GitHub does not answer. GitHub
  Releases alone is asked only when no relay has the events. **Without
  internet** a connected phone still updates: the relays on the mesh in
  Settings are asked for the same signed events, and the APK comes from a
  mirror on the mesh (Settings → Advanced → *Update mirrors on the mesh*, which lists
  the publisher's own by default; or a node running
  `mirror/update-mirror.sh`) by its signed SHA-256 — 62 MB in
  about 35 s on the emulator test. Before the system installer gets it, the app also
  checks that it is fips2go, the version announced, and signed with the
  same key as the app already installed; the installer enforces that key
  too, and refuses while the VPN is up, so a download that is ready while
  connected offers *Disconnect and install*. Identity and settings survive.
- **Zero-config first run.** A fresh install connects without opening
  Settings: a bootstrap peer and working defaults are seeded on first launch.
  (Android's *Always-on VPN* is deliberately not supported: the app declares
  so, and the toggle is greyed out in system settings. Connect from the app.)
- **Battery-aware.** A saver profile relaxes the maintenance tick and halves
  heartbeats, measured at ~40% less idle CPU; the packet pump idles at
  essentially zero wakeups.
- **Dark by default.** The whole app uses a dark Material 3 scheme unless
  Settings → Appearance says light, or to follow the phone.
