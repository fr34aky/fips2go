# fips2go exit node

A Docker container that lets **approved** fips2go phones send their mesh apps'
internet traffic out through this machine's connection, like a VPN server.
Phones select it under Overview → *Internet route*. It can also make chosen
services on your LAN, such as a NAS's web page, reachable to those phones over
the mesh, with no port opened on your router ([Publishing
services](#publishing-services)). Nobody else on
the fips mesh can use it — unless you switch on [open mode](#open-mode), which
gives internet access (only that) to any fips node.

## Running it

```sh
mkdir -p data
echo "npub1…  my phone" >> data/allowed_npubs             # from the app's Internet route screen
docker compose up -d --build
docker compose logs | grep "exit node up"                 # shows the exit's npub
```

The kernel usually loads `ip6_tunnel` by itself when the container creates its
first tunnel. If the log says `no ip6_tunnel support`, load it on the host:
`sudo modprobe ip6_tunnel`, and add it to `/etc/modules-load.d/` for reboots.

Give the exit's npub to the phone (Internet route → Add an exit node). To
change who is allowed, edit `data/allowed_npubs` and `docker compose restart`
(it is mounted read-only). The exit's identity (`fips.key`) lives in the named
volume `state`, not in `data/`: with every capability dropped, the container's
root cannot write to a host directory owned by your user. Keep the volume
(`docker compose down` keeps it, `down -v` does not), or the exit gets a new
npub and every phone has to be told. Back it up with
`docker compose cp fips-exit:/data/fips.key .`.

Settings are environment variables in `compose.yaml`: `ALLOWED_NPUBS`,
`FIPS_PEERS` (default: the public bootstrap servers the app uses), `WAN_IFACE`,
`BLOCK_CIDRS` (extra destinations clients may never reach), `DNS_UPSTREAMS`,
`PUBLISH`, `PUBLIC_IP_LOOKUP` / `PUBLIC_IP_INTERVAL`, `OPEN` with its limits
and `ADVERTISE` with its relays (all below).

## Open mode

By default the exit serves only the npubs on its allow-list. With `OPEN: "1"`
it serves **any fips node**: whoever sends it traffic becomes a client, with
nothing to arrange. That is what makes an exit usable by people you have
never met, and it is also the reason to think before switching it on:

- **Strangers' traffic leaves from your address.** What they do with it is
  attributed to your connection. Run an open exit where that is acceptable (a
  hosted server, not your home line), and know your provider's terms.
- An open client gets **internet and DNS, nothing else**. The `PUBLISH`ed
  services stay with the allow-list, private ranges and this network's public
  address stay blocked, and a client can still only send from its own inner
  address.
- TCP port 25 is refused for open clients (`OPEN_BLOCK_TCP_PORTS`, default
  `25`): nobody sends server-to-server mail from a phone, and every spammer
  does from an open exit. List more ports there, or `""` for none.
- At most `OPEN_MAX_CLIENTS` (default 64) open clients at once. One that sends
  nothing for `OPEN_IDLE_SECS` (default 600) is dropped and simply admitted
  again when it next sends. A full exit refuses newcomers until someone goes
  idle; anyone able to make 64 fips identities can fill it, so an open exit
  is a best-effort service.
- There is no per-client bandwidth limit. If you need one, shape the
  container's traffic on the host.
- The allow-list still works alongside: listed npubs are always served, are
  not counted against the limit, and are the only ones that reach `PUBLISH`.
  With `OPEN: "1"` the list may be empty.

How it works: the firewall notes the fips address of a first packet (a tunnel
packet or a DNS query) in a set, a loop in the entrypoint builds that
client's tunnel — the inner address follows from the fips address, so there
is still nothing to negotiate — and only then lets its traffic in. The first
packet or two are lost while that happens (about two seconds); TCP retries.
DNS is answered for the whole mesh in this mode, limited to 20 queries a
second per address.

## Being found

An exit is used by telling people its npub. With `ADVERTISE: "1"` it also
says so on Nostr, so the app can list it (Internet route → *Find exit nodes*):

```yaml
      ADVERTISE: "1"
      ADVERT_RELAYS: "default"
      ADVERT_NAME: "My exit"
      ADVERT_ABOUT: "Zurich, on Init7. Ask me on Nostr to be added."
      ADVERT_COUNTRY: "CH"
```

- The advert is one Nostr event **signed with the exit's own fips key**. A
  fips identity is a Nostr key, so the advert's author is the exit itself:
  what a phone adds from it is the npub it will route to, and nobody else can
  advertise your exit.
- It says whether the exit is `open` ([open mode](#open-mode)) or
  `allow-list`. Advertising an allow-list exit is useful too: people find it,
  and ask you to add the npub the app shows them.
- **`ADVERT_COUNTRY`** (optional) says where the exit's traffic leaves to
  the internet: two capital letters, ISO 3166-1 (`DE`, `IS`, `US`, …).
  Anything else stops the exit at start, like a bad relay. It is your word
  and nothing checks it. The app shows it beside the exit, as yours, and
  can look for exits in one country.
- **`ADVERT_UPLINK_MBIT`** (optional) says how fast the exit's uplink is,
  in Mbit/s, 1 to 100000, as fips-exit's `UPLINK_MBIT` does. Anything else
  stops the exit at start. It is your word too: the app shows it in the
  exit's (i) as its bandwidth, under *Self-reported, unverified*. fips-exit
  also says how much of the last 30 days its exit was up, from its own
  hourly runs; this container does not measure that.
- **Relays**: at least one. `default` is where the app looks unless its
  user changed that: a relay on the mesh
  (`ws://npub1lx2m36mtzpvae7caw6tphqzhuyufg82y63p8lvd8n6nvkdkw0thq08hdpz.fips`)
  and five public ones (`nos.lol`, `relay.snort.social`, `relay.nostr.net`,
  `nostr.bitcoiner.social`, `relay.primal.net`); it changes with releases. Beside it, or instead: `wss://…` for public relays, and
  `ws://<npub>.fips[:port]` for a relay on a fips node — the one kind a phone
  with no internet of its own can still read. Twelve in all. The phone looks
  on the mesh relays set in its Settings (that one by default), and on
  public relays only while it is online.
- Published at start and every `ADVERT_INTERVAL` (default 3600 s), valid for
  three intervals: an exit that is switched off disappears from the lists by
  itself. A relay that is down is logged, not fatal. The relays are asked at
  once, and each has 30 s for all of it, so a slow one delays no other; each
  of a relay's addresses gets 10 s of that at most, so a dead IPv6 one leaves
  its IPv4 one time.
- What it reveals: that this npub runs an exit, its name, note and country
  if you set them, and — to the relays you publish on — the exit's address
  when it connects to them. It does not contain the exit's IP address or
  location unless you write them.
- **Not on the local network.** An exit run with
  [fips-exit](https://github.com/fr34aky/fips-exit) 0.7.0 or later can also
  announce its advert on its LAN by mDNS (`ADVERT_MDNS=on`, through Avahi),
  and the app (0.16.0 on) lists it as *Announced on this network*, with no
  relay at all. This container does not: `advert.py` publishes to Nostr
  only, and the container's own network namespace on a Docker bridge would
  keep multicast off the LAN anyway. For an exit found on its Wi-Fi, run
  fips-exit on the host.
- **`/data/operator.json`** is read no more. Built from `main` for a few
  days in December 2026, never in a release, `advert.py operator` named the
  exit's operator by their own key and signature; it was taken out again,
  as in fips-exit 0.9.0, and [Run by an organization](#run-by-an-organization)
  took its place. Delete the file
  (`docker compose exec fips-exit rm /data/operator.json`); until the date
  you signed for, whoever holds the exit's key could put that signature in
  an advert again.

### Run by an organization

For a company, or another organization, that offers exits and wants its
name on them, as a VPN provider has its name on its servers. A person
running an exit at home does not need it, and should not put their own npub
there: it would tie them, in public and for good, to whatever strangers
send through the exit. An exit without it is listed as before.

```yaml
      ADVERT_OPERATOR: "npub1…"      # the organization's npub
```

- The advert then names the organization (`["operator", <its key, hex>]`),
  as [fips-exit](https://github.com/fr34aky/fips-exit)'s `OPERATOR` does.
  That alone proves nothing: any exit can name any npub. The app (0.20.0
  on) shows the exit as *Run by* the organization only where the
  organization's own list of its exits, signed with its key, names the exit
  too; an exit whose advert names it and whose list does not is shown as
  run by nobody.
- The organization signs that list itself, with its own Nostr signer,
  never on an exit. fips-exit's `fips-exit-pay operator`, on any machine,
  prints the list to be signed (`--exits "npub1…exit1 npub1…exit2"`, a name
  and a note) and publishes the signed one; the format is in fips-exit's
  `docs/reputation.md`. An exit is taken off by signing the list again
  without it. This exit's npub is in the log line `exit node up`
  (`docker compose logs | grep "exit node up"`).
- Each advert run then asks all of `ADVERT_RELAYS` for the organization's
  newest list (a retry, which sends the advert only to the relays that
  missed it, too), checks it as the app does, logs whether it names this exit,
  and sends it, as it was signed, to those of the relays that answered
  without it: the relay on the mesh above all, which the organization may
  not reach and which is all a phone without internet reads. It cannot
  change the list, nor bring an older one back. The log lines about it
  start with `operator`.
- Only an npub is taken: a typo, a key in hex or an `nsec` stops the exit
  at start, like a bad relay.

The event, for anyone writing another client: kind `30078`, tags
`["d","fips-exit"]`, `["v","1"]`, `["access","open"|"allow-list"]`, optional
`["name",…]`, `["about",…]`, `["country",…]` and `["operator",<64 hex>]`, and
a NIP-40 `["expiration",…]`; empty content. A reader ignores tags it does not know,
and drops an advert whose `country` is not one of the codes ISO 3166-1 has
assigned. `advert.py` is the whole implementation, standard library only.
Open and allow-list exits run with
[fips-exit](https://github.com/fr34aky/fips-exit) publish the same event,
with the same tags. A paid one says `["access","paid"]`, with more tags
(price, ways of paying, packages); the app lists it with its price, and
reads every advert with fips-exit's own reader.

## This network's public address

The exit blocks its own network's public IPv4 address, as it blocks private
ranges. From inside, that address is your router: a client connecting to it
would reach the router's admin page and, through NAT loopback, every service
you port-forward — the LAN again, by the front door. A web page opened on a
phone knows the address without guessing (it is where the visit comes from),
so it could send the browser there.

Home addresses change, so the exit looks it up rather than taking it as a
setting: at start, before the firewall loads, and then every
`PUBLIC_IP_INTERVAL` seconds (default 300). It asks the services in
`PUBLIC_IP_LOOKUP` (default `https://api.ipify.org https://ipv4.icanhazip.com
https://v4.ident.me`) all at once and blocks **every** public IPv4 address
any of them reports, so a wrong source can only add a block, never lift one.
A private or CGNAT answer is ignored (behind CGNAT the address is the
carrier's, and the problem does not arise).

- **No answer at start:** the exit does not start. Running without the block
  would be silent.
- **No answer later:** the last block stays (the address most likely did not
  change), and the log says so.
- **A change:** the blocked set is swapped in one atomic step, without
  reloading the firewall; open connections to the new address stop at once.
- `PUBLIC_IP_LOOKUP: "off"` turns it off; then put the address in
  `BLOCK_CIDRS` yourself if it never changes.

Those services learn the exit's address and that it checks every few minutes;
they learn nothing about its clients. Two router settings close the same gap
whatever the address: turn off NAT loopback (often "NAT reflection" or
"hairpin NAT"), and do not serve the admin page on the WAN side.

## Publishing services

`PUBLISH` lets the allowed phones reach chosen services on your LAN, or on this
host, through the exit — whether or not they use it as their internet route:

```yaml
      PUBLISH: "8000=192.168.1.20:8000 8080=172.18.0.1:80"   # MESH_PORT=IPv4:PORT
```

On the phone, add the exit's npub to Mesh names (say as `home`), make the app
that opens the service (a browser, say) a mesh app, and use
`http://home.fips:8000`. Each entry is a TCP relay on the exit's fips address:
the service sees connections coming from the container, so its own login still
applies, and plain HTTP is carried inside fips's encryption over the mesh.

- **TCP only**, and the destination is an IPv4 address, not a name.
- **Services on this host**: use the gateway of the container's network
  (`docker compose exec fips-exit ip route` shows it as `default via …`), and
  the service has to listen there, not only on `127.0.0.1`. A host firewall
  (ufw) may have to let the Docker network in.
- Every allowed npub can reach every published port; nobody else on the mesh
  can reach any. There is no per-phone list.
- A relay, not port forwarding: the phones arrive over IPv6 (their fips
  address), the services speak IPv4, and the kernel's NAT does not translate
  between the two. So lock 4 below is unchanged — a client still cannot send
  a single packet to a private address through its tunnel; it can only open a
  TCP connection to the exit's own address on a published port, which the exit
  relays to the one destination configured for it.
- A bad entry stops the exit at start, like a bad npub. Loopback, `0.0.0.0`,
  CGNAT (`100.64/10`, the clients) and multicast cannot be published, nor port
  53 (the exit's DNS).

## Who can use it

Only npubs in the allow-list. That rests on fips itself: a fips address
(`fd…`) is derived from an npub, a session only completes when the peer proves
the key behind the address it claims (fips `core/src/proto/rekey/proof.rs`),
and the receiving node writes the session's address into every packet as its
source — it is not sent on the wire. A packet arriving on `fips0` from an
address therefore came from the holder of that npub's secret key.

On that, the exit puts several independent locks, so one mistake does not open
it:

The locks below describe the default, allow-list only. [Open mode](#open-mode)
replaces 1 and 3 for internet access (anyone may knock, and a tunnel is built
per admitted client) and leaves the rest standing.

1. **Allow-list, checked strictly.** Every non-comment line must be a valid
   npub (checksum included); one bad line stops the container rather than
   allowing fewer, or other, clients. No allowed npub: the exit does not start.
2. **Mesh-side firewall, default-deny.** On `fips0` only established traffic,
   IPv4-in-IPv6 and DNS *from allowed addresses*, and a few ICMPv6 types get
   in, plus TCP to the `PUBLISH`ed ports. The exit offers nothing else to the
   mesh.
3. **One tunnel per allowed client.** A Linux `ip6tnl` accepts packets only
   from its own remote, so the tunnels are the allow-list a second time. The
   module's catch-all tunnel `ip6tnl0` is kept down.
4. **Forwarding firewall, default-deny.** A tunnel may forward only packets
   from *its own* client's inner address (no client can pose as another), only
   out of the WAN interface, and never to private, loopback, link-local,
   CGNAT (other clients), multicast or documentation ranges, nor to Azure's
   WireServer (168.63.129.16, guarded on the VM only against its own
   users), `BLOCK_CIDRS` or the network's own public address (looked up,
   see above). Into a tunnel only replies. No IPv6 forwarding at all, no
   mesh-to-mesh forwarding, NAT only for clients' addresses.
5. **Tunnels reach nothing on the exit itself**, and DNS listens only on the
   exit's fips address.
6. **Fail closed.** The firewall is loaded before fips starts and before any
   tunnel exists; any setup error, or fips or DNS stopping, stops the
   container — and its network namespace with it.
7. **Least privilege.** All capabilities dropped except the five it needs,
   `no-new-privileges`, its own network namespace (not `network_mode: host`).

`e2e-test.sh` checks this for real, with the exit running under exactly the
privileges in `compose.yaml`: an allowed client and an intruder (a fips node
with a working session to the exit but an npub not on the list) on a private
Docker network, plus a web server standing in for the LAN. It asserts that the
client gets internet and DNS but not the LAN server; that the intruder gets no
internet and no DNS, also when it forges the client's inner address; that a
bad or empty allow-list stops the exit before its firewall is even loaded; and
that the catch-all tunnel is down. A fake lookup service reports the
network's public address: the test asserts the client cannot reach it, that a
lookup with no answer stops the exit, and that when the reported address
changes the block moves to the new one while the exit keeps running. With a `PUBLISH` entry pointing at the
web server, it also asserts that the client reaches it on the exit's fips
address while the intruder does not, that an unpublished port stays closed,
and that a bad `PUBLISH` entry stops the exit like a bad npub.

What the operator of an exit can see: everything its clients send to the
internet, as any VPN server can. What it does not get: anything on the phones'
mesh, which never goes through the exit.

## What the phone sends (the contract)

- The selected apps' internet traffic goes to the exit; mesh traffic
  (`fd00::/8`, `.fips` names) never does.
- Each packet is wrapped in an IPv6 packet, plain IP-in-IPv6 with **no tunnel
  header**: source = the phone's fips address, destination = the exit's, hop
  limit 64, **no extension headers but a Fragment header**. An IPv4 packet is
  **next header 4** (Linux `ip6tnl` mode `ipip6` with `encaplimit none`). One
  of 1241 to 1280 bytes does not fit a 1280-byte mesh packet once wrapped,
  and the phone sends the outer packet as two fragments (RFC 2473 §7.1),
  which the exit's kernel puts together before `ip6tnl` sees it: an exit
  written from this contract must not drop next header 44. Next header 41 is left
  for IPv6; this version of the app sends none and refuses IPv6 internet
  traffic on the phone with ICMPv6 "administratively prohibited", so apps fall
  back to IPv4 at once. Replies come back the same way, and may come as two
  fragments of the outer packet: the phone puts them together.
- The inner IPv4 source is the phone's **inner address**, derived from its
  npub, so nothing is negotiated and two phones never collide in the NAT:

  ```text
  fips address = fd || SHA-256(32-byte x-only pubkey)[0:15]
  inner IPv4   = 100.64.0.0 | ((a[1] << 16 | a[2] << 8 | a[3]) & 0x3fffff)
  ```

  `exitctl.py addrs <npub>…` prints both. The phone's side is
  `shim/src/exit.rs` (`inner_ipv4`); `test_exitctl.py` checks both agree. It
  is also the phone's tunnel address, so the phone rewrites nothing. Two
  allowed npubs with the same inner address (22 bits, so possible but rare) are
  refused at start, with a message naming both.
- `100.64.0.0/10` is not free everywhere: an exit whose own uplink is behind
  carrier-grade NAT (a mobile or satellite connection), or that also runs an
  overlay using the range (Tailscale does), can hold a client's address itself
  and send that client's replies the wrong way. Run the exit elsewhere then.
- **DNS**: while an exit is selected, every non-`.fips` query goes to UDP port
  53 on the exit's fips address, and nowhere else.
- **TCP MSS 1200** for IPv4, on SYNs in both directions, on the phone and in
  the exit's forward chain: planned for a 1280-byte mesh packet, the smallest
  a fips hop carries (1280 − 40 outer IPv6 = 1240 for the inner packet).
- The phone admits only **replies to flows its apps opened** (its own flow
  table: TCP/UDP by ports, ICMP echo by identifier, ICMP errors by the packet
  they quote). The exit cannot open a connection to a phone, whatever its
  firewall says.
- If the exit cannot be reached, the phone **blocks**: nothing goes out through
  its own connection instead.

## Limits

- **Replies over 1240 bytes that are not TCP are lost** on the way to the
  phone. A Linux `ip6tnl` does not fragment the outer packet, so an inner
  packet that does not fit a 1280-byte mesh packet once wrapped is dropped.
  TCP is clamped to fit; QUIC and other UDP at 1241–1280 bytes are not (QUIC
  starts at 1200 bytes, and implementations that probe for a larger size fall
  back). The other way it works: the phone fragments the outer packet, and
  the container's kernel puts it together. `fips-exit`'s daemon fragments the
  outer packet both ways (RFC 2473 §7.1), and the phone puts its replies
  together.
- **A reply the far server fragmented never arrives.** That is the *inner*
  IPv4 packet in pieces, not the outer one. The phone reads the ports of a
  reply to match it to a flow an app opened, and only the first fragment
  carries them, so later fragments are dropped. In practice this is the same
  limit: such a reply was over the path's MTU somewhere, which is more than
  the tunnel carries.
- **A mesh path to the exit narrower than 1280 bytes** (fips's IPv6 MTU is
  less where the link's transport MTU is) loses what does not fit it: a
  fragment of 1280 bytes as much as a TCP segment of the clamped size. The
  phone sizes both for 1280, the least IPv6 allows.

## Files

| File | |
|---|---|
| `compose.yaml` | How to run it: capabilities, sysctls, settings |
| `Dockerfile` | fips daemon built from the fork rev the app pins (`FIPS_REV`; CI keeps it in sync) |
| `entrypoint.sh` | Start-up in fail-closed order, then supervises fips, DNS, the `PUBLISH` relays and the public-address watch |
| `exitctl.py` | Allow-list, `PUBLISH` entries, addresses, public-address lookup, firewall ruleset, fips config — prints, so it is testable |
| `test_exitctl.py` | Unit tests: `python3 -I -m unittest discover -s exit-node` (also run in CI) |
| `e2e-test.sh` | The allowed-client / intruder test on Docker |

## Checking a running exit

```sh
docker compose exec fips-exit nft list table inet fips_exit   # the firewall
docker compose exec fips-exit ip -d link show type ip6tnl     # one fxN per client
docker compose exec fips-exit fipsctl show sessions           # who is connected
docker compose exec fips-exit nft list set inet fips_exit blocked_dyn  # the public address blocked now
docker compose logs | grep -E "publishing|public address"     # published services, address changes
```

## Troubleshooting

- **`WAN interface eth0, does not exist`** (or any value with a stray `,` or
  quote): in `compose.yaml`'s `KEY: value` form everything after the colon is
  the value, a trailing comma included. Lists in `PUBLISH`, `BLOCK_CIDRS` and
  the like are separated by spaces inside one quoted string.
- **`cannot find this network's public IPv4 address`**: no lookup service
  answered at start. Check that the host has internet access; if outbound
  HTTPS to those services is blocked, list your own in `PUBLIC_IP_LOOKUP`, or
  set it to `off` and put the address in `BLOCK_CIDRS`.
- **A published service does not answer:** the log line `publishing … ->
  HOST:PORT` shows where the relay connects; test that from the host
  (`curl HOST:PORT`). A service in another container on this host is reached
  by the host's LAN address or the Docker bridge gateway, not `127.0.0.1`
  (which is the exit container itself).
