# What has been verified, and caveats

What was checked on a device or in tests, measured, and what is known not to work.

- **Exercised on a device** (Pixel 9 Pro, GrapheneOS / Android). Verified:
  connect/disconnect and joining a live ~1300-node mesh; `.fips` resolution
  and upstream DNS; per-app split tunnel (selected apps get mesh **and**
  clearnet, other apps untouched); automatic Wi-Fi↔cellular hand-over in both
  directions — the node stays up and both peers were re-pinned 0.5 s (to
  LTE) and 0.3 s (back to Wi-Fi) after the network callback, with no link
  lost through the liveness window, including on a roaming IPv4-only CGNAT
  5G network, with `.fips` resolution surviving past Chromium's 60 s
  IPv6-probe window; Keystore identity
  + regenerate; the Material 3 UI (Overview / Settings / Diagnostics), npub
  resolve, and the log viewer; the battery profile (relaxed timers). Also
  unit-tested on the host (engine lifecycle, DNS proxy, packet codecs) and
  cross-compiled for arm64.
- **Battery profile measured** (Pixel 9 Pro, 10-min screen-off idle windows,
  per-thread `/proc` deltas): `battery_saver` cuts the shim's idle CPU ~40%
  (5.5 vs 9.2 ms CPU/s) and process wakeups ~19% (19.3 vs 23.9 wake/s) —
  mostly via the relaxed maintenance tick and halved heartbeats (encrypt
  wakeups 0.6 vs 2.0/s). Measured with a 5 s tick, which fips no longer
  allows: since the fips of December 2026 its tick is one second, fixed (a
  link rekey must cut over within one), and the profile relaxes only the
  heartbeats and the dead-link timeout. The pump's former 250 ms stop-flag tick (12 wake/s
  across 3 threads, ~62% of process wakeups) has since been eliminated
  (eventfd in the reader's poll, stop sentinel / channel-close instead of
  recv timeouts): re-measured, the pump now contributes ~0 idle wakeups and
  the process idles at 7.5 wake/s / 3.7 ms CPU per s (was 19.3 / 5.5 before
  the fix, same saver-on conditions). Not yet measured: a full multi-hour
  Doze cycle. The forwarder was validated on a few flows, not under broad
  real-app load.
- mDNS LAN discovery sits behind a Settings toggle, **on by default since
  0.3**, and is live-verified against a fips daemon on the same Wi-Fi: the
  phone discovered the host via `_fips._udp` within ~1.5 min, dialed its LAN
  address directly (no relay/mesh hop), and the advert carried only the
  Wi-Fi address — the tunnel ULA stays off the LAN. The app holds a
  `MulticastLock` while discovery can actually work — the toggle is on and
  the underlay is Wi-Fi, or a FIPS Hotspot is joined (which forces LAN
  discovery on for that link) — and never on cellular: the lock disables the
  chip's hardware multicast filtering, so every LAN multicast frame wakes the
  CPU and chatty LANs cost battery. Discovery over the phone's **own**
  hotspot needs no lock: with the phone as the access point (underlay
  cellular, lock not held) a laptop running fips on the hotspot was
  discovered and the link came up (Pixel, 0.6.0) — so do not widen the lock
  to cover tethering, it would only cost battery. The tunnel's own addresses are excluded
  from the adverts so the mesh ULA is not broadcast on the LAN. mDNS sockets
  cannot be socket-protected (no fd access) — fine for the per-app split
  tunnel, non-functional under "Block connections without VPN". BLE/Ethernet
  transports are not available on Android. ICMP to clearnet is not
  forwarded (TCP/UDP are).
- Exit nodes are verified with a phone using the `exit-node/` container
  through `compose.yaml` (internet traffic and DNS through the exit). The
  container's allow-list is tested end to end on Docker (`exit-node/e2e-test.sh`:
  an allowed client gets internet and DNS but not the exit's private network;
  a node with a working fips session but not on the list gets neither, also
  when forging the client's inner address). Publishing is verified with a
  phone opening a published web service in a browser through an exit, and
  end to end
  (only the allowed client reaches the published service; an unpublished port
  stays closed). The public-address block is tested end to end against a
  fake lookup service: blocked at start, no answer stops the exit, and the
  block follows a change while the exit runs.
- Public domain names are device-verified with a real bound domain: online
  (first-visit discovery and pinning), offline from a pin, offline from the
  claim's DNSSEC proof through a mesh relay, and offline through witnesses'
  attestations (fips-pub-domains' `docs/testing.md`, levels 5, 5b and 5c).
- *Share app* (Diagnostics) was checked on a Pixel 9 Pro (2026-12-05) with
  a release-signed test build: the dialog showed the APK's SHA-256 and the
  release certificate, the share sheet listed the file by its release name,
  and LocalSend sent it over Wi-Fi to a workstation, where it arrived byte
  for byte (25 MB). Quick Share delivered it to a second phone, a managed
  work phone that installs nothing, so the file was not hashed or
  installed there. Not tried: Bluetooth, installing a shared APK on a
  phone without fips2go, a phone where Google's developer verification
  applies.
- Signed per-ABI releases are published on GitHub Releases and on
  [Zapstore](https://zapstore.dev/apps/org.fips.android), and the app can update itself: *Check for updates* (Diagnostics) downloads the ABI-matching
  APK, verifies it against the release's sha256, and hands it to the system
  installer — which only proceeds with the VPN disconnected and enforces the
  release signing key (identity and settings survive; verified live by
  updating v0.1.2 → v0.1.3 from within the app). Only `arm64-v8a` has been
  exercised on real hardware. The check on Nostr (`update.rs`) was verified
  on an x86_64 emulator (Android 14) with release-signed test builds named
  0.15.99 against the live 0.16.0 events: announced on Nostr with only the
  universal APK, the app took GitHub's x86_64 APK of that release and held
  it to the signed version code; with the GitHub step patched out, it
  downloaded the universal APK by the asset's URLs against the signed
  SHA-256; both installed 0.16.0. A debug-signed build found nothing on
  Nostr, fell back to GitHub, and refused the release APK as signed with
  another key. Not tried: Android 8 and 9, where an archive's signers are
  read another way. Updates over the mesh were verified the same way
  (2026-12-05), with a 0.15.99 build that asked no public relay, no GitHub,
  and whose announced URLs could not be reached: connected, it read 0.16.0
  from the default relay on the mesh alone, downloaded the 62 MB universal
  APK from a mirror served on a workstation's fips address three hops away
  in about 35 s, held it to the signed size and hash, and *Disconnect and
  install* stopped the node before handing it to the installer, which
  installed 0.16.0. A second build, asking the public relays and GitHub as
  shipped but with every download URL unreachable, went from GitHub's
  x86_64 APK to the universal one the release signed, fetched that from
  the mirror (about 37 s) and installed it the same way; disconnected, it
  said why the download failed and that connecting reaches the mirror.
  On a phone (2026-12-05, Pixel 9 Pro, connected over Wi-Fi with 3 links)
  with a release-signed test build that took itself for build 42 and
  failed every direct download at once: it read 0.17.0 on Nostr, failed
  GitHub's arm64 APK and the universal one from GitHub and from Zapstore's
  CDN, fetched the universal APK from a Blossom server on a fips node
  (62 MB in 22 s), held it to the signed size and hash, and *Disconnect and
  install* put the VPN down before the installer, which installed 0.17.0
  byte for byte, the identity kept. The first run reused the cached APK of
  the real update instead (same version, same hash) and asked no mirror;
  the cache is cleaned at app start since. Not tried: a mirror that
  stalls, or one behind a Bluetooth link.
- **A backup can stop the VPN.** `allowBackup="false"` keeps the app out of
  Android's cloud backup, but not out of a device-to-device transfer
  (Android 12 on, for an app that targets 31 or later, as this one does),
  nor out of a backup app that presents itself as one. Such a backup
  copies all of the app's files, the wallet's with them (wallet.md), and
  ends, as every full-data backup does, with Android killing the app's
  process, on screen or not, and the VPN with it. Seen on the Pixel 9 Pro
  (GrapheneOS, 2026-12-12) during a backup sweep; reproduced on an API 34
  emulator with the local transport set to device transfer. The app cannot
  prevent the kill: data extraction rules that leave out every file stop
  the copying, not the kill, and in a transfer Android ignores an app's
  own key/value backup agent (both tried). The VPN stays down until it is
  connected again: Android starts the service again only where its last
  start asked for that (a connect does; a change of settings while
  connected does not), and then with nothing to say what to do, and the
  service does not connect then. The selected apps' traffic, an exit's
  with it, goes out over the phone's own connection meanwhile, unnoticed
  with the app off screen: with Always-on VPN declared unsupported (the
  service has no start path without the UI), nothing restarts the VPN or
  blocks that traffic.
