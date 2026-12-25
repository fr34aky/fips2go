# Security review context for fips2go

Security review here is done by hand, as part of the PR review in
`PR-REVIEW.md` (there is no automated scanner in CI any more). This file is
the context that review needs: where this codebase's trust boundaries
actually are, so findings can be weighted accordingly, and which deliberate
design choices are not findings.

## What this is

An Android `VpnService` app embedding the FIPS mesh daemon. A Rust shim
(`shim/`) runs the node in-process and owns the TUN file descriptor; the Kotlin
app (`android/`) owns the tunnel, the per-app split tunnel and the UI.
Everything crosses JNI as JSON strings.

## Untrusted input, in rough order of exposure

1. **Packets from the mesh.** Any authorized node on a ~1000-node public mesh
   can send arbitrary IPv6 traffic at this device. `shim/src/filter.rs`
   (stateful inbound firewall), `shim/src/packet.rs` (hand-rolled IPv6/UDP
   parsing and checksums) and `shim/src/pump.rs` (the mesh/clearnet classifier)
   all parse it. Parser bugs here are remotely reachable.
2. **Packets from covered apps** heading out through the TUN, including
   intercepted DNS to the `fd00::53` sentinel (`shim/src/dns.rs`).
3. **DNS responses** from configured upstreams, parsed in `shim/src/dns.rs`.
   (`answer_as_asked` there also parses a reply, but only the in-process
   responder's on `[::1]`, for a name out of the user's own hosts file.)
4. **Release metadata and the downloaded APK**: the publisher's release
   events from public Nostr relays and, while connected, from the relays on
   the mesh in Settings, read and verified in `shim/src/update.rs`; GitHub
   release metadata (the fallback) and the downloaded APK in
   `android/.../Updater.kt`; an APK from a mirror on the mesh (Settings,
   any node the user names), streamed by `meshhttp::download` (bounded
   head, 200 only, no chunked, capped at the signed size) and hashed in
   `update::from_mirror` before it is moved where the updater reads it.
5. **Nostr relay traffic**, handled inside the fips dependency rather than here.
6. **The Mesh names sync answer** (opt-in, off by default): the upstream
   node's `/api/hosts` JSON, fetched over the mesh by the in-process TCP client
   in `shim/src/meshhttp.rs` and parsed in `android/.../HostsSync.kt`. Only the
   npub the user named can answer from its address, so the source is
   authentic — but it is still a remote party writing names into this
   device's `.fips` resolution (a synced name overrides a local one by design,
   as in fips-ui). The HTTP parsing is bounded (4 MiB body, chunked decoding
   checked), entries are validated like hand-typed ones and capped at 2000.
   The reply tap (`Divert`) sits in front of the inbound firewall, but only
   claims packets matching an open in-process flow's exact (remote address,
   remote port, local port), and a Destination Unreachable about one only
   from that remote or from this node itself — it cannot admit anything to
   a covered app, and no third node can end the shim's own requests.
   The same client can send a POST (`meshHttpRequest`), which nothing in
   the app calls yet. What goes into a request is this app's own (the
   method is `GET` or `POST`, a path with a space or a line break is
   refused, a header with a line break is dropped, the framing headers are
   the client's), and the answer is parsed as before.
7. **Packets from an exit node** (only while the user has selected one):
   IPv4-in-IPv6 (next header 4) from the exit's fips address, unwrapped in
   `shim/src/exit.rs` and written to the TUN ahead of `filter.rs`. The exit's
   operator controls everything inside: any inner source, port and flag.
   `ExitSwitch` therefore keeps its own flow table (the same bounded,
   idle-expiring `FlowTable` as `filter.rs`, cleared when the exit changes)
   and delivers only replies to flows a covered app opened through that exit:
   TCP/UDP by the reversed 4-tuple, ICMP echo replies by identifier, ICMP
   errors (types 3, 11, 12) only when the header they quote is a packet this
   phone sent on a recorded flow. Later fragments, IHL < 5 and every other
   ICMP type are dropped. Only packets the apps send refresh a flow, and
   not a reset: the exit cannot keep a flow alive by sending on it, nor by
   the resets the phone's TCP answers it with once the socket is gone, so
   a flow lasts at most 600 s (TCP) past the app's last segment. A reset
   does not end the flow either, as the phone sends one while it connects
   too. One way is left: a connection the phone closed first sits in
   TIME_WAIT, where a segment from the exit restarts the wait and draws an
   ACK, so the exit can hold that flow while it keeps sending (closing that
   would mean following TCP's state, which the table does not). There is
   no port allowlist
   and no off switch on this path, and any IPv4-in-IPv6 it does not deliver
   is dropped, whatever `inbound_filter` says. A reply too large for one
   mesh packet comes as two fragments of the outer packet, put together in
   `shim/src/fragment.rs` before any of that is looked at: only fragments
   of IPv4-in-IPv6 from the selected exit's address are kept (any other is
   dropped), with only a Fragment header straight after the IPv6 header,
   1280 bytes put together at the most, eight datagrams at once, five
   seconds each; fragments that overlap drop their datagram (RFC 5722). A
   datagram put together is then held to the flow table like any other
   reply. Also from the exit: the
   answers of its DNS resolver
   (`dns.rs` via `meshudp.rs`), which carry every non-`.fips` name while it
   is selected.
8. **Anyone in Bluetooth range** (only with Settings → Bluetooth on, off by
   default, and only while connected): BLE adverts and L2CAP connections,
   from strangers, with no pairing and no link-layer encryption. The radio
   is the app's (`FipsBle.kt`); what it hears goes through the JNI exports in
   `jni_api.rs` (`bleScan`, `bleInbound`, `bleRecv`: a 6-byte address or the
   call is dropped, lengths clamped, only the bytes read are copied) into
   fips's own BLE transport, which does the pubkey exchange, the handshake
   and the framing. A peer that completes them is a link like any other: its
   traffic for covered apps still meets `filter.rs`. Nothing in the shim or
   the app parses what arrives on a channel. The app holds at most
   `BLE_MAX_CONNECTIONS` links; an accepted socket costs two threads until
   fips drops it.
9. **Exit adverts from Nostr relays** (only when the user presses Search on
   the Internet route screen): events fetched in `shim/src/exitfind.rs` from
   the mesh relays (by default one the app names, which exits publish to)
   and, while online, the public relays exits publish to, or the user's
   own alone if they named any. Anyone can publish
   one. The signature makes the author the exit it names and nothing more;
   name, note, "open", a country and a paid exit's price are the author's
   claims. Events are read as a stream, reduced at once to an advert's own
   tags (the first of each it has once, one more mint and package than the
   reader takes, each tag to its words and each word to 1024 bytes), and no
   more than 2000 are read in one search, so a relay cannot decide how much
   the phone holds. What is kept is read by `fips_exit_proto`, the reader
   fips-exit's publishers are held to (its vectors are in
   `shim/src/exitfind_vectors.json`, and the tests check that what is kept
   is read as the whole event would be): kind, marker, contract version,
   access word and validity window, a country that is one, a paid exit's
   terms all there and in bounds; the two text fields reduced to one line
   with nothing hidden in it (40 / 200 characters). At most 100 are listed,
   after a country asked for is applied to each exit's newest advert. The
   app shows them as plain text, and adding one does not select it. A
   country asked for goes to no relay (none indexes the tag); with one, each
   relay is asked for up to 2000 adverts instead of 400, still at most
   2000 read in all. **The local network** is listened to for three
   seconds of the same search, by mDNS (`mdns-sd`, as fips's own LAN
   discovery), on the one interface the app names: the Wi-Fi's or
   Ethernet's the phone is on (`ExitsActivity.lanInterface()`, from
   `ConnectivityManager`; one with the INTERNET capability first, so not
   the FIPS Hotspot's local-only second connection while there is
   another), so neither the VPN's own TUN nor a mobile link, and nothing
   on mobile data alone; if `mdns-sd` cannot be held to that interface,
   nothing is listened to. Under a Wi-Fi multicast lock held for the
   search alone. Anyone on that network can announce `_fips-exit._udp`.
   From an announcement only its TXT record is read, and from that only
   `v=1` and the pieces `e0`, `e1`, ... of one event (64 pieces and 8 KiB at
   most, 500 announcements); the event then goes through `raw_of` as a
   relay's does (the signature checked, the tags kept as above), and an
   exit it lists is marked *Announced on this network*. That mark proves
   nothing of where the exit is: anyone here can announce a copy of any
   exit's current advert, as anyone can publish one to a relay. fips-exit's
   vector for the announcement is copied to
   `shim/src/exitfind_mdns_vector.json`, and the tests read it.
   **Who runs an exit** (`shim/src/runby.rs`, fips-exit's *Run by*): an
   advert may name an organization's key (its `operator` tag, kept as
   above); the exit is shown as run by it only where that organization's
   own newest list (kind 30078, `d` = `fips-exit-operator-list`) names the
   exit too, so neither can claim the other alone. Each relay is asked, on
   the same connection after its adverts, for the lists of the operators
   its own adverts that hold name: by author (never a question without
   one), 50 to a question, two lists each, at most ten questions and within
   the search's time, so the question tells a relay only what the adverts
   it served say; of the answer only the lists of the authors asked are
   read, and of each the newest kept. The relays are asked all at once,
   but the 2000 events read in one search are still for all of them
   together. A list is read only with its content empty, its signature
   holding, and all of its tags in `fips_exit_proto`'s form (one `d`, at
   most one `name` and one `about`, at most 100 exit keys, nothing else;
   dated at most ten minutes ahead); one that breaks it is passed over, not
   half read. fips-exit's vectors for it are copied to
   `shim/src/exitfind_operator_vectors.json`. The newest list of each
   operator shown is kept in the app's own files (`files/exits/operators`,
   2 MiB read at most, each list read back through the same form; one
   search at a time writes it, through a file of its own, renamed into
   place), so that a relay serving an older list cannot undo a taking off
   the phone has seen, and an exit found with no relay reached (one heard
   on the local network alone, which is shown as run by an organization
   only from a kept list) is still shown as run by it, with the list's
   date. 100 operators are kept, those shown longest ago going first,
   besides those that the newest advert of an exit in the user's own list
   names: what the exit signed decides that, not what a list says, so
   neither a stranger's lists naming the user's exits nor the operator
   taking one off its list can push out the list that protects it. The
   name and note are the organization's word, shown as such with its npub
   in full.
10. **A paid exit's payment service** (only from the purchase screen,
   `ShopActivity`): JSON answers over the in-process HTTP client, from the
   exit's fips address at the port its advert names (5170 otherwise),
   asked by its name (`<npub>.fips:<port>`); read in `shim/src/shop.rs`.
   The exit is the untrusted side: it says what an order costs and what is
   to be paid. Before anything is shown to be paid, `shop.rs` checks as
   fips-exit's own command line does: the terms' version, the exit's npub
   in its own terms, the package's price, bytes and days in the terms asked
   for at the purchase against what the screen showed (another is refused
   before a token is sent or an order made; a wallet token sent again is
   the same purchase and is held to none of it, and is never taken back on
   a refusal), the order's price against that (or
   the one written down when it was made), that it waits to be paid
   and is paid the way that was asked, the amount written in a Lightning
   invoice (its human part, which its signature covers; the signature is
   not checked here, the paying wallet checks it), and the form of an
   address. Whom an invoice or an address pays is the exit's word and
   cannot be checked. Operator text is tidied to one line with nothing
   hidden; nothing the exit says names a file (the kept file is named by
   the npub, an order's name goes into a path only as `o` and 16 hex
   digits). A pasted token goes to that exit only, read as the text it is,
   24 KiB at the most. Money is held only by the in-app wallet (12, 13);
   a package's key, which
   manages the package, is kept in the app's private files
   (`files/shop/<npub>.json`) and shown when asked, as fips-exit-pay keeps
   it on a Linux node. The screen and its dialogs that show the key or a
   pasted token are kept out of screenshots and recent apps
   (`FLAG_SECURE`, `Ui.secure`), and the key is copied flagged sensitive.
   From an exit that signs report tokens (fips-exit 0.15.0 and later,
   `shim/src/tokens.rs`), a purchase first asks the relays the exit search
   asks for every exit's certificate of this period (500 at the most,
   8 s), never the exit's alone. Only one counts that is signed by the
   exit's own key (nostr-sdk checks the event), is of this period, is read
   by fips-exit-proto (`Certificate::read`: its key count and size), and
   names the key set the exit's terms name: the payment service never
   gives the keys itself, so an exit cannot give one buyer keys of its
   own. The blinded messages, one for each token of the price shown, are
   kept with their secrets and a report key of the app's own (random, not
   the node's key) in the exit's shop file before the purchase is sent.
   The exit's answer counts only with as many signatures as were asked,
   each unblinded and checked against its key in the certificate kept with
   them; one that fails makes them all none. What is kept is 100 purchases
   at the most, for 90 days, whatever a relay or the exit sends.
   A report (`shim/src/report.rs`, `FipsNative.reports`) is made only from
   *Report a problem*, of the shop's file alone: it asks nothing of the
   exit, and the file is named by the npub as the shop writes it (decoded
   and written again, so nothing else names a file). The day is one the
   list offered, checked again: a day's start, not to come, and late
   enough that the report is still taken when it goes. It is signed with
   the purchase's report key (nostr-sdk), carries fips-exit-proto's tags
   (`Report::tags`), and is kept with a time drawn between 2 and 26 hours
   ahead. A job of the app's own (`ReportJob`, a `JobService` that only the
   system can bind, set for that time and a fresh wait of up to an hour,
   asking the system for a network while the VPN is down and for none while
   it is up, when the system takes the VPN for the app's network though it
   carries none of the app's sockets; no new permission) sends what is due
   to the `wss://` relays of `exitfind::ADVERT_RELAYS` alone, the exit's
   certificate of the tokens first, each purchase's on a client of its own;
   the app's own sockets never enter the VPN. A report one relay took is
   kept as sent; one that expired, or was made while the one before it went
   out, is given up. Nothing the relays answer is kept but whether each
   took it.
   A report or a name not taken by a relay yet can be withdrawn: each goes
   back to the newest one a relay took (`went`, `name_went`), and one a
   relay takes while it is withdrawn (`withdrawn`, `name_withdrawn`, which a
   new report or name clears) is kept as gone. A report given up is marked
   so (`given_up`), and shown as not sent; a name to it goes by itself where
   an earlier report of the purchase went and is still read, and is given up
   with it otherwise. A name to a report (`name`,
   `publish_name`) is the user's own Nostr key's, through a NIP-55 signer
   (`Signer.kt`: `get_public_key`, then `sign_event` to the package that
   answered, no permissions asked ahead): the app makes the event with the
   report key's BIP-340 proof over the signer's key and the exit's
   (`report::Name`), and takes back only an event that holds as a reader
   checks it: its id and signature (nostr-sdk), kind 30078 and empty
   content, the five tags of `Name::read` and nothing else, this exit, the
   proof by a report key of a report kept here over its author, and an
   author that is not the phone's own fips key; 16 KiB at the most. A
   signer that gives the signature alone has it added to the event that was
   sent to it, which is then checked the same way.

11. **The exit's terms, asked by the exit history** (only while an exit
   is selected, and the history is kept): `shim/src/history.rs` asks
   `GET /v1/terms` of the selected exit over the in-process HTTP client,
   from this node's fips address, by its name (`<npub>.fips:5170`), once
   each session is reached and once in each time the tunnel has carried
   nothing back for a minute, again each minute it goes on; one question
   at a time, within ten seconds, and again a minute after one that got no
   answer, then two, four, up to an hour. Of the answer it reads only
   `you.package`'s `standing`, `ipv4`, `id` (only where it is `p` and 16
   lowercase hex digits) and `until` (only a whole number), as JSON, a
   `200` only; what it says becomes words in the history (`paid`,
   `unserved`, `package`, `until`, `over`, and the seconds it counts
   unserved), in the session it was asked in only (noted under the
   history's lock, as a change of exit is). A package named after another
   ends the session there. It is the exit's word about itself: it can
   always say a package is not live and keep the word off its record, or
   make up names to split its packages, and saying it is live while not
   carrying counts only against it; leaving the name out does not take it
   out of the judgement (fips-exit's `payd/proto/src/history.rs`). Before `unserved`, the shim sends one packet of its own
   making through the exit switch: an ICMP echo request from the inner
   IPv4 address to 1.1.1.1, wrapped and handed to the node as the pump
   hands any; what comes back is let in or dropped as any reply from the
   exit, and only counted. The history file (`files/exit-history`) is
   the app's own, written whole and renamed into place; a line that does
   not read is passed over, a file that cannot be read is left alone, and
   nothing in it names a file. The exit list reads it, and a file `seen`
   in the kept directory (npub and two numbers a line, the newest 1000),
   and the sat paid into each package as the shop keeps them in its file
   of each exit (`bought`, the newest 100; `files/shop/<npub>.json`, the
   npub read as one first, so it names no other file).
12. **Mints, from the in-app wallet** (only once the user made a wallet,
   Overview → *Wallet*): a mint the user names for a top-up or a restore,
   or one a pasted token names, answers over HTTPS (Mozilla's roots,
   compiled in), each
   request given up after 25 s, read by the wallet library (cdk, at the
   version fips-exit's payment service pins) in `shim/src/wallet.rs`. A
   mint is trusted with what it holds, as by any Cashu wallet; beyond that
   the wallet checks: a top-up's invoice is for exactly the sum asked; the
   cap (`CAP_SAT`, 100,000 sat, open invoices counted) before a top-up or
   a token is taken in; change and restored coins are made the wallet's
   only with the mint's DLEQ proofs (NUT-12), against keys of their id
   (NUT-02). A pasted token is read as the text it is, 24 KiB at the most,
   and its mint is kept among the wallet's only once a token of it was
   taken. What moves money is written down before it is done: a token
   (`wallet-out.json`), an exchange of coins (fips-exit's `payd/coins`),
   the change to come (`wallet-change.json`); what was cut off is settled
   by what the mint says (NUT-07, NUT-09), never by guessing. Keys an exit
   passes on for change (`GET /v1/mints/keys`) are taken only if they are
   of their id, unit and fee, and are not the mint's own till the mint
   lists them. The words are handed in with each call and written nowhere
   by the shim (*Identity handling* below).
13. **A paid exit, paid by channel or with change** (from the purchase
   screen, with a wallet): `shim/src/channel.rs` and the wallet's send with
   no internet. The terms and the price are checked as in 10. A channel's
   logic, its record and its journal are fips-exit's payer (`fips-exit-pay`,
   pinned by rev), the draft revision the exit takes checked before
   anything is locked. A balance is signed only up to what the user paid
   by hand, or, paying as it is used, at the exit's own price and once
   what was bought is checked to be what the price says; at an exit that
   serves for a while (a phone), never past the room it says it has. A
   channel the exit locks (`fund`) and the change of a token are counted
   by the same rules at both ends (`fips_exit_proto::change`), and what is
   locked and the change are checked by the mint's DLEQ proofs. A token
   worth more than 10 times the price is not made. What the exit could do
   with a token it was handed is what any exit can: keep it and not serve.
14. **Peers on the Wi-Fi a phone sells on** (only in a session the owner
   started on *Sell internet*, until its end): any fips peer on `!FIPS`,
   or on the Wi-Fi without internet sold on, can send the phone packets.
   Who is served is decided by sender, from the node's own view of its
   peers (`shim/src/sell/local.rs`: a direct peer, with a live UDP path on
   the transport bound to that Wi-Fi, from its subnet); fips writes the
   source address itself, from the key its session proved. All of them
   reach the payment service on port 5170 (`sell/listen.rs`, ended in a
   user-space stack, `ipstack`): fips-exit's own code
   (`fips_exit_payd`, pinned by rev), with its limits on requests, under
   a carrier's room (`sell/carrier.rs`: nothing sold past the session's
   end or its data, 64 accounts at the most). Paid buyers also reach DNS
   on port 53 (`sell/dns.rs`: 64 queries in flight, 16 a buyer, a reply of
   more than 1232 bytes truncated) and the internet through the phone
   (`sell/forward.rs`, `sell/reach.rs`, `sell/ping.rs`): a packet of the
   buyer's own inner address and family, whole, TCP, UDP or an echo
   request only, no fragments; not to what fips-exit-net lists as not
   public, nor to the networks the phone is on or its own addresses, nor
   TCP port 25; 256 flows a buyer; each byte counted to its package. The
   advert (`sell/advert.rs`) goes out by mDNS on that Wi-Fi alone, signed
   with the node's key. What buyers paid is held by the payment service's
   own wallet (`files/sell`) and moved to the app's by tokens written down
   first (`sell/earnings.rs`).

## Things that would be serious in this codebase

- **Inbound firewall bypass.** `filter.rs` default-denies new inbound flows and
  permits only replies to outbound-initiated flows, an explicit port
  allowlist, and of ICMPv6 echo requests, echo replies to a ping an app sent
  and errors quoting a packet this phone sent on a recorded flow. Any path
  that lets an unsolicited packet reach a covered app re-exposes every
  listening port on the phone to the whole mesh.
- **Flow-table abuse.** The 4-tuple table is bounded and idle-expiring; look
  for unbounded growth, or a remote party being able to forge a state entry.
  The same applies to the exit's table in `exit.rs`: only outbound packets
  from covered apps may add to it.
- **Exit-node leaks.** With an exit selected, nothing a covered app sends may
  leave through the phone's own connection: IPv4 goes to the exit or nowhere,
  IPv6 internet traffic is refused, every non-`.fips` DNS query goes to the
  exit's resolver only (no upstream fallback, no TCP retry upstream), and the
  public-names resolver is offline and asked about pinned domains only, so it
  sends no TXT query and asks no relay. A path that sends a packet or a name
  around the exit is a finding.
- **Stale Bluetooth channels.** A node restart or a radio restart builds a
  new fips bridge that numbers channels from 1 again, while the app may still
  hold sockets from the one before. Every id that crosses to Kotlin carries
  the bridge's generation (`ble::tag`); anything that lets an old id reach
  the new bridge would splice one peer's bytes into another peer's channel.
- **Packet parsing.** Out-of-bounds reads, integer overflow in length or offset
  arithmetic, extension-header/fragment handling, and checksum logic. Note the
  design intent that non-TCP/UDP/ICMPv6 next-headers are dropped *unparsed*.
- **Identity handling.** The node secret (nsec) is sealed by a non-exportable
  Android Keystore key (`SecureStore.kt`, `IdentityStore.kt`). Flag anything
  that writes it in plaintext, logs it, puts it in an Intent, or widens where
  it can be read. The backup/restore feature in `OverviewFragment.kt`
  deliberately reveals it on screen and to the clipboard — that is intended,
  but check the clipboard is flagged sensitive. Only `generateIdentity`
  makes a key: `deriveIdentity` refuses an empty one (it once made one then,
  minting a new identity while claiming to restore one). The identity is
  what exits, allow-lists and other people's names know the phone by, so
  `IdentityStore` replaces it by itself only where its sealed copy cannot be
  opened any more (`SecureStore.lost`: the tag fails, the key is invalidated
  or, on Android 13+, corrupted, or the blob is malformed), keeps the old
  copy aside and has Overview say so. A Keystore error that may pass changes
  nothing; `UnrecoverableKeyException` is one, since the Keystore wraps any
  failure to load the key in it. A running node's identity is never changed
  under it. A broken key is deleted and made anew before anything is sealed
  again; the wallet's words, sealed by the same key, are unreadable by then
  already, and `WalletStore` asks for them and keeps their old copy aside.
- **Selling leaks.** A peer off the Wi-Fi sold on, or one that has not
  paid, carried; a buyer reaching the phone itself (but its DNS and the
  payment service), the subnet of the Wi-Fi sold on, the mobile network's
  addresses, or anything fips-exit-net lists as not public; a buyer's
  traffic not counted to its package, or carried past the session's end or
  its data; the advert on the uplink or on Nostr; selling going on after
  the owner stopped it.
- **The wallet's money.** The words written in plaintext, logged, or put
  in an Intent; a token or an exchange made before it is written down;
  coins counted twice, or spent ones counted as the wallet's; the cap
  passed; change or restored coins taken without the mint's proof; a
  channel signed past what was paid, or past an exit's room.
- **Tunnel leaks.** The node's underlay must never route into its own
  tunnel. What guarantees that is that the app's own UID is never captured
  with a default route: outside the tunnel when mesh apps are selected,
  captured for `fd00::/8` only otherwise (`FipsVpnService.establishTunnel`,
  and the app picker never offering this app). A change that captures the
  app with `0.0.0.0/0` or `::/0` is a real finding. `VpnService.protect()`
  is not the guard: it is applied to the shim's own sockets and the node's
  UDP listen sockets only (see the deliberate choices below).
- **The control socket.** The node listens on `files/control.sock` and takes
  mutating commands (`connect`, `disconnect`) as well as queries. Only the
  app's private directory keeps other UIDs out. Flag anything that moves it
  to a shared location, widens the directory's permissions, or lets text
  from outside the app choose the command sent (the shim sends only
  `connect`, with an npub and address from the node's own mDNS sightings).
- **Updater integrity.** `Updater.kt` must verify the downloaded APK against
  its checksum — the SHA-256 the publisher signed in the Nostr asset event,
  or the release `.sha256` on the GitHub fallback — and then the archive
  itself (this package, the version code announced, newer than the running
  app, signed with the running app's key) before handing it to the package
  installer, and must not fall back to installing an unverified file.
  `update.rs` must read only events by `update::PUBLISHER`, verify each
  signature itself rather than trust the relay pool, and never offer an
  asset whose `apk_certificate_hash` is not the running app's certificate.
  A mirror's file is moved to the path the updater reads only once it has
  the signed size and SHA-256 (`update::from_mirror`); mirrors are asked
  only for the hash and size the publisher signed (the Nostr path; a
  GitHub release gives no size, so its APK is never asked of a mirror),
  never for one a mirror could choose. An installer is started
  only with the tunnel down (`UpdateUi`, `FipsVpnService.tearingDown`).
- **JNI boundary.** `shim/src/jni_api.rs` must not let a panic unwind across
  the boundary, and must handle malformed JSON and non-UTF-8 strings.

## Deliberate design choices — not findings

- Most of the node's sockets are not passed to `VpnService.protect()`: its
  TCP transport, netmon probe, STUN and hole-punch sockets, nostr-sdk's relay
  websockets and mDNS. The app builds against upstream fips's embedder seams,
  which hand over the UDP listen sockets only, and protection changes nothing
  for a UID that is never captured with a default route. One known edge: with
  no mesh app selected the app is captured for `fd00::/8`, so a fips peer at
  a ULA LAN address (`fd…`) is inside the tunnel's route. Over TCP it would
  not connect. Over UDP the listen socket is protected only once the node's
  `start` has returned, where the fork's hook ran at bind, so a handshake to
  such a peer sent from inside `start` is lost and the link comes up on fips's
  retry.
- The node's control socket is on, in the app's private directory. It is the
  interface upstream fips offers for sending a running node a command; the
  app uses it for Diagnostics' manual connect and for nothing else (status
  is read in process). Binding it, fips sets the process umask to 007 for
  the length of the `bind` call, at every node start: a file another thread
  creates in that instant gets group bits the app's own 077 would not give
  it. The app's files are in its private directory and its group is its
  own, so nothing is exposed.
- The FIPS Hotspot socket is moved onto the hotspot network once the node's
  `start` has returned, not at bind. A peer the node dials from inside
  `start` through that socket (a static peer address inside the hotspot's
  subnet; hotspot peers are normally found by mDNS, later) has its first
  handshake leave on the default network, and links on fips's retry.
- The inbound firewall's default allowlist is empty and fips needs no inbound
  TUN ports; that is intentional, not a misconfiguration.
- `enable_nostr` and the in-app `.fips` resolver are hardcoded on.
- The nsec is shown in cleartext by the Back up dialog by design. That
  dialog and the Restore one are kept out of screenshots and recent apps
  (`FLAG_SECURE` on the dialog's own window: an activity's flag does not
  cover its dialogs), as are the wallet's words and tokens. The key there
  is not selectable: its Copy button flags the clip sensitive, a selection
  would not. Fields where a key, a token or the words are typed or pasted
  ask the keyboard not to learn them (`Ui.secretInput`).
- Mesh names (`files/hosts`) are stored in plaintext in the app's private
  dir: they hold npubs — public keys — and labels, and the shim has to read
  the file. Only `.fips` queries from covered apps consult it; nothing
  arriving from the mesh can probe the name space.
- `android-env.sh` pins `LIBCLANG_PATH` to override a bad machine-wide value;
  that is a build-environment workaround, not a hardcoded secret.
- Release signing happens on a workstation, never in CI. There is deliberately
  no signing key in GitHub secrets.
- An exit node can read, tamper with and inject into the flows a covered app
  opens through it, as any VPN server can (the app's own TLS is what protects
  their content). What it cannot do is open a flow to the phone. Choosing an
  exit is the user's statement of trust in its operator; the Internet route
  screen says so.
- An unreachable exit blocks internet traffic rather than falling back to the
  phone's connection. That is the point of selecting one.
- With Bluetooth on, the phone links to any fips node in range
  (`auto_connect`), as LAN discovery does on a Wi-Fi. That is the feature.
  It also means anyone in range who runs fips can tell that this phone does,
  and learn its npub by connecting, so a known npub can be noticed at a
  place. Android rotates the Bluetooth address; the npub does not rotate.
  The setting is off by default and its summary says so.
- The Bluetooth channels are "insecure" L2CAP (no pairing, no BLE
  encryption) on purpose: strangers must be able to link, and fips encrypts
  and authenticates above it.
- A search for exit adverts asks the public relays while online, which
  tells them this address is looking for an exit, and asks on the local
  network (mDNS), which tells that network the same. It runs only when the
  user presses Search, and the screen says so.
- A phone that sells is its buyers' exit: their traffic leaves from the
  owner's connection and is attributed to it, as with any exit. The first
  start says so, and that many contracts forbid it, and asks to confirm.
  A buyer may share what it bought with others behind it; its package's
  limits still hold.
- The payment service's own wallet, on a phone that sells, has a seed
  nobody is shown: what buyers paid is lost with the app's data until it
  is moved to the app's wallet, which is by hand, since each move costs
  the mint's fee. A session's data and its end are the owner's to choose.
- The advert of a phone that sells tells everyone on that Wi-Fi the
  phone's npub, and that it sells; it is put on that Wi-Fi alone, never on
  Nostr, and only while something can be bought.
- The in-app wallet trusts Mozilla's compiled-in roots, not Android's, as
  the wallet library's TLS does; a mint sees the phone's address, as with
  any wallet app. The wallet is a hot wallet, kept safe by being small.
- A mint over plain `http://` is taken only on the phone itself
  (`127.0.0.1`, `localhost`, `[::1]`; `wallet::mint_of`), in release builds
  too: the checks on a phone use a test mint there, behind `adb reverse`.
  Another app on the phone serving one is a mint the user chose, or whose
  token they pasted, and can do no more than any untrusted mint over
  HTTPS: its coins are worth what it is worth.
- An advert saying "open" is not verified. Selecting an exit that will not
  serve this phone blocks its mesh apps' internet (as any unreachable exit
  does) until the user switches back; nothing is leaked.
