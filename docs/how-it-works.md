# How fips2go works

The inside of the app: what it depends on, how a packet goes, and where the code is.

Standalone repo — it depends on fips as a pinned **git dependency**
(`fr34aky/fips` @ `android-hooks`: upstream fips plus a few additions it
does not have yet — a public read handle for node status, the outbound
packet processor with its per-destination MSS clamp, the
`show_lan_peers` mDNS-sightings query, keeping
tunnel addresses out of mDNS adverts, dial-scoped UDP instances sharing a
port for the hotspot, the relay pool's connection state, and a ceiling on
peers dialed from Nostr adverts), so it clones and builds without a sibling
fips checkout. Everything else the app needs it takes through upstream's own
embedder seams: the app-owned TUN, the UDP socket handover, the BLE radio
slot, the netmon trigger and the control socket.

- **Identity**: generated in Rust (`generateIdentity`); the nsec is encrypted
  with a non-exportable Android Keystore key (`SecureStore`/`IdentityStore`).
  The node's fips address is the tunnel address.
- **Tunnel**: routes `fd00::/8` plus full clearnet (`0.0.0.0/0`, and `::/0`
  only while the underlay has IPv6 internet; on v4-only underlays two probe
  host-routes — `2000::/128` for netd, `2001:4860:4860::8888/128` for
  Chromium's 60 s-cached reachability probe — keep AAAA queries and thus
  `.fips` names resolving) for the captured apps only, MTU 1280. The TUN fd is dup'd by the shim; a reader
  thread classifies each outbound packet — `fd00::/8` goes through the node's
  own `TunPacketProcessor` (destination filter, per-destination MSS clamp,
  hairpin, ICMPv6; byte-identical to the daemon's system-TUN path; the shim
  bounds the MSS of inbound SYNs as well), everything else to the userspace
  forwarder.
- **DNS**: covered-app DNS is sent to the `fd00::53` sentinel and intercepted
  in the pump. `.fips` names go to the in-process FIPS responder
  (`[::1]:5354`) — a name from the app's hosts file (`hosts_path`) is first
  re-asked as `<npub>.fips`, and the answer re-issued under the name the app
  used; every other name is first offered to the public-names resolver
  (a domain bound to a mesh node answers with that node's `fd…` address,
  verified and pinned — see
  [fips-pub-domains' android.md](https://github.com/fr34aky/fips-pub-domains/blob/main/docs/android.md))
  and otherwise forwarded to upstream resolvers over protected sockets
  (SERVFAIL on total failure). Configurable via `dns_upstreams`.
- **Socket protection**: the shim's hook crosses JNI to
  `VpnService.protect()`. Covered: every socket the shim dials itself
  (forwarder, DNS upstreams) and the node's UDP listen sockets, which is
  also how the FIPS Hotspot socket is moved onto its network. Not covered:
  the node's TCP transport, netmon probe, STUN and hole-punch sockets (a
  hole-punched link runs over one of those), nostr-sdk relay websockets
  (the node's, and the exit search's to public relays), mDNS (the node's
  LAN discovery, and the exit search's, which runs on the Wi-Fi or Ethernet
  interface alone) — benign because the fips app itself is never captured by its
  tunnel with a default route: it is outside it when mesh apps are
  selected, and captured for `fd00::/8` only otherwise.
- **FIPS Hotspot** (Settings toggle, on by default; API 29+, needs the fine
  location permission — Android hides SSIDs and scan results without it):
  while connected, the app auto-joins the open SSID `!FIPS` by two paths — a
  `WifiNetworkSuggestion` (API 31+) that the platform auto-joins and roams
  city-wide whenever the primary Wi-Fi slot is free, and a
  `WifiNetworkSpecifier` local-only secondary connection for the dual-Wi-Fi
  case, filed only once a scan actually shows `!FIPS` in range with the
  strongest beacon's BSSID pinned (approval is stored per BSSID, so a known
  AP rejoins with no prompt). The hotspot is never an underlay candidate: on
  join the node is rebound with a *second* UDP transport bound to the hotspot
  address on the main instance's port, dial-scoped to the link subnet, and
  LAN mDNS is forced on for that link.
- **Exit nodes**: with an exit selected, each IPv4 internet packet from a
  covered app is wrapped in an IPv6 packet (next header 4, IPv4-in-IPv6) from
  the node's fips address to the exit's and sent over the mesh; replies are
  unwrapped before the TUN (`shim/src/exit.rs`) — only replies to flows an
  app opened, so the exit cannot open connections to the phone. The inner
  address is derived from the node's address (`100.64.0.0/10`), so the exit
  computes it from the npub with nothing negotiated; it is also the tunnel's
  IPv4 address, so nothing is rewritten. TCP MSS is clamped to 1200 both ways
  (a 1280-byte mesh packet once wrapped). On the exit, a Linux `ip6tnl` per
  allowed npub and a NAT take it from there. Non-`.fips` DNS goes to port 53
  on the exit's fips address only; public domain names over fips keep
  resolving from their pins, but new ones are not looked up (the lookup's TXT
  queries would leave through the phone's upstreams); and `::/0` is always
  claimed so IPv6 internet traffic is refused inside the tunnel rather than
  leaking around the exit. Switching exits while connected keeps the node
  running.
- **Finding exits** (`shim/src/exitfind.rs`, only on *Search* under *Find
  exit nodes*): the mesh relays from Settings, each through a loopback
  listener of its own over the node's link; the public relays exits
  publish to (or the user's own relays alone, if they named any) only
  while Android reports a validated Internet; and the local network for three
  seconds by mDNS (`_fips-exit._udp`, whose TXT record carries a
  fips-exit's signed advert in pieces). That last listens on the
  interfaces of every Wi-Fi and Ethernet `ConnectivityManager` names (the
  phone's own Wi-Fi, the FIPS Hotspot's local-only `!FIPS` connection
  beside it, a Wi-Fi with no internet) and on those alone, with an mDNS
  daemon for each (a daemon keeps one record of a name, and two networks
  can each have an exit of the same name), under a Wi-Fi multicast lock
  held for the search alone, and not at all on mobile data; a network
  mDNS cannot be held to is not listened to. An announcement heard on two
  networks is read once, by its event's id; only signed adverts count
  toward the most read (500), so what anyone announces unsigned hides
  nothing. Every advert, heard on a relay or on the network, counts
  only if its author, the exit, signed it; one heard on the network is
  marked *Announced on this network*, which proves nothing of where the
  exit is.
- **Status**: `FipsNative.status()`/`query()` are served lock-free from the
  node's `ControlReadHandle` snapshots — same data as `fipsctl show_*`.
  Diagnostics' manual connect is the one thing sent over the node's control
  socket (a file in the app's private directory).

## Layout

| Path | What |
|---|---|
| `shim/` | Rust cdylib `libfips_android.so`: engine (node lifecycle), TUN fd pump, DNS proxy, clearnet forwarder, the public-names resolver and its mesh transports (`names.rs`, `meshudp.rs`, `meshtcp.rs`, on the `pubdom-*` crates), JNI surface (`org.fips.android.FipsNative`). |
| `android/` | The Kotlin app (Material 3, bottom-nav): Overview / Settings / Diagnostics, `FipsVpnService` (per-app split tunnel, protect callback, foreground service). |
| `smoke/` | Two-node host smoke test of the embedding seam. |
| `exit-node/` | The exit-node server: a Docker container (fips daemon, one `ip6tnl` per allowed phone, NAT, DNS, default-deny nftables), its config generator `exitctl.py` with unit tests, and an end-to-end allow-list test. |
| `android-env.sh` | Cross-build env: NDK r27c paths + the `LIBCLANG_PATH` fix for host builds. |
| `build-native.sh` | Builds the shim for every supported ABI and copies the `.so`s into `android/app/src/main/jniLibs/<abi>/`. |

## Supported platforms

| ABI | Rust target | Devices |
|---|---|---|
| `arm64-v8a` | `aarch64-linux-android` | Every 64-bit ARM phone/tablet (~2016+); the primary, on-device-verified target. |
| `armeabi-v7a` | `armv7-linux-androideabi` | Old 32-bit phones. Compiles and packages; not exercised on real 32-bit hardware. |
| `x86_64` | `x86_64-linux-android` | Android emulator, Chromebooks. Emulator-verified: connect, VPN establish, and a live mesh link + npub resolve against a host-side fips daemon reached via `10.0.2.2`. |

The debug APK packages all three. Releases ship **one APK per ABI**, plus a
universal APK containing all three for anyone who would rather not work out
which one they need (see [Release build](building.md#release-build)). min SDK 26
(Android 8.0).
