package org.fips.android

/**
 * JNI bridge to the Rust shim (libfips_android.so). Signatures mirror the
 * exports in `shim/src/jni_api.rs` — keep both sides in sync.
 */
object FipsNative {
    init {
        System.loadLibrary("fips_android")
    }

    /**
     * The node identity of the secret key [nsec]. Returns JSON
     * `{nsec, npub, address, inner_ipv4}` or `{"error": "..."}`, an empty key
     * included: it never makes one ([generateIdentity] does).
     */
    external fun deriveIdentity(nsec: String): String

    /** A new node identity: JSON `{nsec, npub, address, inner_ipv4}`. */
    external fun generateIdentity(): String

    /**
     * Start the embedded node. [callback] receives `protectFd(int)` for each
     * UDP listen socket of the node and every socket the shim dials itself. Returns "" on success, an error message otherwise.
     * Blocks until the node is up (worst case ~60s) — call off the main thread.
     */
    external fun start(configJson: String, tunFd: Int, callback: FipsVpnService): String

    /** Stop the node and the fd pump. Idempotent, blocking (graceful drain). */
    external fun stop()

    /**
     * The in-tunnel DNS server address for `VpnService.Builder.addDnsServer`.
     * This is a `fd00::/8` sentinel the pump intercepts — deliberately NOT the
     * node's own tun address (that would be delivered locally by the kernel and
     * never reach the pump).
     */
    external fun dnsServer(): String

    external fun isRunning(): Boolean

    /**
     * Rebuild the node on the given TUN fd after the underlying network
     * changed (Wi-Fi ↔ cellular) or the FIPS Hotspot came/went. Usually the
     * fd from `start`; pass the new fd instead when the tunnel was
     * re-established with different routes. [configJson] is the freshly
     * regenerated shim config for the rebuilt node (empty keeps the previous
     * one). Blocking — call off the main thread. No-op if the engine isn't
     * running.
     */
    external fun onNetworkChanged(tunFd: Int, configJson: String)

    /**
     * Tell the running node the underlying network moved when nothing needs
     * a rebind: wakes its medium-change detector so it re-probes every peer
     * now instead of at its next 5 s poll (the kernel event source it would
     * use is denied to apps). Non-blocking; fine on the main thread. No-op if
     * the engine isn't running.
     */
    external fun networkHint()

    /**
     * Tell the public-names resolver whether a validated Internet network
     * exists. Without one its legacy DNS lookup gets a short wait, so a
     * first offline lookup fails into the mesh path within the budget; the
     * lookup is not skipped, so a network that works but was never
     * validated still verifies online. Sent at start and whenever the
     * answer changes; the shim remembers it across rebinds. No-op if the
     * engine isn't running.
     */
    external fun namesOnline(online: Boolean)

    /**
     * Compact status JSON: `{running, npub, address, status: {...}, relays:
     * [{url, status, connected}]}` — `relays` is the Nostr relay pool with
     * live per-relay state (empty until the node has started it).
     */
    external fun status(): String

    /** Any snapshot-served `show_*` query, e.g. `query("show_peers", "")`. */
    external fun query(command: String, paramsJson: String): String

    /**
     * Manually dial a peer over UDP (Diagnostics "Connect" on an mDNS-seen
     * peer). Returns the node's command response
     * (`{"status":"ok"|"error", ...}`). Blocking — call off the main thread.
     */
    external fun connectPeer(npub: String, address: String): String

    /** Resolve an npub to its `.fips` address. JSON `{npub,address}` or `{error}`. */
    external fun resolveNpub(npub: String): String

    /**
     * `GET http://[<npub's mesh address>]:<port><path>` over the mesh, made
     * inside the shim (this app's own sockets are outside its tunnel).
     * [headersJson] is an object of extra request headers. Returns
     * `{"status": <code>, "body": "<text>"}` or `{"error": "...",
     * "unreachable": <bool>, "restarted": <bool>}` (`restarted`: the engine
     * stopped or was rebuilt under the request). Blocking (up to [timeoutMs]) — call off the
     * main thread. Used by [HostsSync].
     */
    external fun meshHttpGet(
        npub: String, port: Int, path: String, headersJson: String, timeoutMs: Int,
    ): String

    /**
     * [meshHttpGet] for a `GET` or a `POST` ([method]): [body] is what a POST
     * sends, as JSON unless a `Content-Type` in [headersJson] says otherwise.
     * A `Host` in [headersJson] names the service where it answers to a name
     * only (a paid exit's payment service: `<npub>.fips:<port>`). An error
     * also says `"sent": <bool>`: whether some of the request had gone when
     * it failed, so that the far side may have acted on it. Only with
     * `false` is a POST that is not safe to repeat sent again, whatever
     * `unreachable` says: a request that was taken and not answered in time
     * is both. Blocking (up to [timeoutMs]) — call off the main thread.
     */
    external fun meshHttpRequest(
        method: String, npub: String, port: Int, path: String, headersJson: String, body: String,
        timeoutMs: Int,
    ): String

    /**
     * Something asked of a paid exit's payment service (`shim/src/shop.rs`):
     * [action] with [paramsJson], at the exit [npub] whose service listens on
     * [port], keeping orders and package keys in [dir] (the app's own files).
     * Actions: `terms`; `buy` `{package, method: cashu|bolt11|onchain, token?,
     * add?, sat, bytes, days}` (as shown) or `{..., again: true}` (a token sent again); `order` `{order, waited?}`; `new_key` `{order}`; `package`;
     * `members` `{add?, remove?}`; `join`; `leave`; `key`. Returns the
     * action's JSON, or `{"error": "...", "waiting": <bool>}`. Blocking (each
     * request up to [timeoutMs]) — call off the main thread.
     */
    external fun shop(
        action: String, npub: String, port: Int, paramsJson: String, dir: String, timeoutMs: Int,
    ): String

    /**
     * The exits a private session ([session]) or the lasting identity is not
     * to use now, each with until when (unix seconds), as the file at [path]
     * has it (`shim/src/exitsused.rs`), or before there is one the exits'
     * history at [history]: `{"npub1…": 1800000000}`.
     */
    external fun exitsBarred(path: String, history: String, session: Boolean): String

    /** What this build has: `{"wallet": bool, "channels": bool, "sell": bool}`. In every build. */
    external fun features(): String

    /**
     * Selling internet on a local network (`shim/src/sell`,
     * `docs/selling-internet.md`): [action] with [paramsJson]. Actions:
     * `start` `{dir, until, bytes, price_msat_per_gb, packages, mints,
     * name?}` (the node running; `packages` as fips-exit's `PACKAGES`);
     * `stop`; `status` (`{selling: false}`, or `{selling, until, bytes,
     * used, packages, connections, peers, paused, announced}`); `command`
     * `{line}` (the payment service's: `pause`, `resume`, `packages`, …;
     * `{answer}`). Returns the action's JSON, or `{"error": "..."}`.
     * Exported only by a build with the shim's `sell` feature, which no
     * release has: ask [features] first. Blocking.
     */
    external fun sell(action: String, paramsJson: String): String

    /**
     * The in-app wallet (`shim/src/wallet.rs`, `docs/wallet.md`; through
     * [WalletStore]): [action] with [paramsJson], on the wallet of [words]
     * kept in [dir]. Actions: `new_words`; `check_words` `{words}`; `balance`;
     * `top_up` `{mint, sat}`; `top_up_state` `{mint, quote}`; `forget_top_up`
     * `{mint, quote}`; `send` `{mints,
     * sat, npub?, package?}`; `token` `{id}`; `settled` `{id}`; `take_back`
     * `{id}`; `receive` `{token}`; `restore` `{mint}`. Returns the action's
     * JSON, or `{"error": "..."}`. Exported only by a build with the shim's
     * `wallet` feature (a default one; not in a `--no-default-features`
     * build): ask [features] first. Blocking.
     */
    external fun wallet(action: String, paramsJson: String, dir: String, words: String): String

    /**
     * Reports of exits (`shim/src/report.rs`; fips-exit's docs/reputation.md,
     * phase 3), from the shop's files in [dir]: [action] with [paramsJson].
     * `list` `{npub}`: what is kept to report with at that exit, and the days
     * a report can be of. `make` `{npub, problem, day}`: a report, to go out 2
     * to 26 hours later. `send`: what is due, to the public relays. `next`:
     * nothing more. Each but `list` also says when [ReportJob] is to run
     * (`next`, unix seconds, or null). Returns the action's JSON, or
     * `{"error", "code"}`. Needs no running node. `send` talks to the relays
     * and blocks, some seconds for each report due; call it off the main
     * thread, as the rest too.
     */
    external fun reports(action: String, paramsJson: String, dir: String): String

    /**
     * Can the selected exit be used right now? Two pings to it through the
     * node: a small one, and one that is a full-size mesh packet (1280
     * bytes). Returns `{"exit": npub | null, "reachable": bool, "full_size":
     * bool}` or `{"error": "..."}`. `reachable` without `full_size` means the
     * exit answers but large packets are lost on the way, so names resolve
     * and no page loads. Blocking (up to twice [timeoutMs]) — call off the
     * main thread.
     */
    external fun exitProbe(timeoutMs: Int): String

    /**
     * Look for exits that advertise themselves on Nostr (`exitfind.rs`): the
     * mesh relays from Settings and, while online, the public relays; and
     * for those announced on the networks of [lanInterfacesJson] (a JSON
     * array of the interfaces of every Wi-Fi, or Ethernet, the phone is on,
     * `!FIPS` included; `[]` for none). [country] (`""` for any)
     * lists only exits that say they are there: two capital letters, ISO
     * 3166-1. [keepDir] is where the organizations' lists of their exits are
     * kept between searches (`shim/src/runby.rs`), [shopDir] where the shop
     * keeps what it bought of each exit (each package's history weighs what
     * was paid for it), and [ownExitsJson] the
     * npubs of the user's exit list, a JSON array: the lists of the
     * organizations that run those stay kept. Returns `{"exits": [{npub,
     * name, about, access, country, terms, created_at, expires,
     * announced_here, operator, says, carried_by}], "mesh_relays": n,
     * "public_relays": n, "announced_here": n, "country": <asked for, or
     * null>, "relays_reached": n, "relays_answered": [url]}` or `{"error":
     * "..."}`, which [othersOf] is given. `says` is null or what the exit
     * says of itself: `{uplink_mbit, up_permille, active_packages}`, any null
     * (`active_packages`: a paid exit's band of its live packages, by its lower bound). `operator` is null, or
     * the organization that runs the exit where its advert names it and the
     * organization's newest list names the exit too: `{npub, name, about,
     * list_at, current}`, `current` false where that list is the one kept
     * here, newer than any a relay gave. `access` is `open`,
     * `allow-list` or `paid`; `country` is a code or null; `terms` is null but
     * for a paid exit, `{price_msat_per_gb, methods, port, packages: [{id,
     * bytes, sat, days | seconds}]}`. All of it is the operator's word; `name` and
     * `about` are already reduced to one printable line each. Blocking (up to
     * about [timeoutMs]) — call off the main thread.
     */
    external fun findExits(timeoutMs: Int, country: String, lanInterfacesJson: String, keepDir: String, shopDir: String, ownExitsJson: String): String

    /**
     * What others can see of the exits a search listed (`shim/src/others.rs`),
     * asked once the list is shown: [foundJson] is [findExits]' answer, whose
     * exits each carry `carried_by` (the relays that gave its advert) and
     * whose `relays_answered` are asked again, each of the exits it carried
     * alone, the public ones only while online. The block explorers too, while online, for the blocks that
     * prove an exit's age; those checked are kept in [keepDir]. [npub] is
     * the user's own Nostr npub from Settings (`""`: none): its follow list
     * is asked of the public relays alone, where a report shown is named.
     * Returns `{"exits": [{npub, reports, token_keys, age, age_not_shown}],
     * "follows": "known" | "not_had" | null}` or `{"error": "..."}`, each
     * exit in [foundJson]'s order. `reports` is null but for a paid exit a
     * relay answered for: `{count, sat, by_problem: [{problem, count}],
     * named_reports, named: [{npub, follow}], named_more}`, `problem` one of
     * `unreachable`, `not-served`, `broken`, `advert-wrong`, and `follow`
     * true, false or null (not known). `token_keys` is `given`, `none`,
     * `changed` or null; `age` is null or `{since, first_period, certified,
     * periods}`, `since` in unix seconds; `age_not_shown` says why a block
     * it needs could not be checked. Blocking (up to about [timeoutMs], and
     * a few seconds more for the follow list) — call off the main thread.
     */
    external fun othersOf(foundJson: String, timeoutMs: Int, keepDir: String, npub: String): String

    /**
     * The newest release the publisher announced on Nostr for a phone of
     * [abi] running an app signed with the certificate whose SHA-256 (hex)
     * is [certSha256] (`update.rs`): `{"found": true, "version",
     * "version_code", "notes", "sha256", "size", "urls": [https…],
     * "universal"}`, `{"found": false}` or `{"error": "..."}`. Whether it is
     * newer than this app is the caller's to decide. Asks the public relays,
     * and while the node runs the mesh relays from Settings too, which also
     * answer without internet. Blocking (usually two seconds after the
     * first relay that answered, up to about twice [timeoutMs]) — call off
     * the main thread.
     */
    external fun updateCheck(abi: String, certSha256: String, timeoutMs: Int): String

    /**
     * The file of [size] bytes whose SHA-256 (hex) is [sha256] from [mirror]
     * (`http://<npub>.fips[:port][/path]`, `update.rs`) over the mesh, into
     * [dest]: written beside it first and moved there only once it is that
     * long with that hash. `{"ok": true}` or `{"error": "...",
     * "unreachable": <bool>, "restarted": <bool>}`. Needs the running node.
     * Blocking for as long as the file takes — given up after [stallMs] with
     * nothing arriving, or past a cap that grows with [size] (4 KiB/s at the
     * slowest, `update::mirror_cap`) — call off the main thread.
     */
    external fun updateFromMirror(
        mirror: String, sha256: String, size: Long, dest: String, stallMs: Int,
    ): String

    /** The most recent node log lines (newline-joined). */
    external fun recentLogs(maxLines: Int): String

    // ---- Bluetooth: the app's radio (shim/src/ble.rs) ----------------------
    //
    // fips links to nodes in radio range over BLE, but cannot open a radio on
    // Android: scanning, advertising and the L2CAP sockets are Java APIs. So
    // the app runs the radio and fips commands it through [BleRadio], while
    // the app reports what happens with the functions below.
    //
    // Channel and dial ids are opaque: pass back exactly what was given. An
    // id from before a node restart or a radio replacement reads as closed.

    /**
     * What fips asks of the radio. Every method is called from the node's
     * own thread and must return at once: start the work on another thread
     * and report the outcome with the matching `ble…` function.
     */
    interface BleRadio {
        /** Open the L2CAP listener; return its PSM, or 0 if it failed. */
        fun bleListen(): Int

        /**
         * Dial [addr] (6 bytes) on [psm]. Answer with [bleConnectResult],
         * passing [connectId] back.
         */
        fun bleConnect(connectId: Long, addr: ByteArray, psm: Int)

        /** Advertise the FIPS service with [psm] in its service data. */
        fun bleStartAdvertising(psm: Int)
        fun bleStopAdvertising()

        /**
         * Scanning is wanted. When the chip actually scans is the radio's
         * decision; an advert it does not report is a link fips never makes.
         */
        fun bleStartScanning()
        fun bleStopScanning()

        /** fips dropped the channel: close its socket. */
        fun bleCloseChannel(chId: Long)
    }

    /**
     * The radio is up; fips may command it. Call again with a new object to
     * replace it. Allowed before the node starts and kept across restarts.
     */
    external fun bleInstall(radio: BleRadio)

    /** The radio is gone (Bluetooth off, a permission withdrawn, setting off). */
    external fun bleClear()

    /**
     * A peer connected to our listener. Returns the channel id, or 0: close
     * the socket.
     */
    external fun bleInbound(addr: ByteArray, sendMtu: Int, recvMtu: Int): Long

    /**
     * The outcome of a [BleRadio.bleConnect]. Returns the channel id when
     * [ok], or 0 (it failed, or fips stopped waiting): close the socket.
     */
    external fun bleConnectResult(
        connectId: Long, ok: Boolean, addr: ByteArray, sendMtu: Int, recvMtu: Int,
    ): Long

    /**
     * One FIPS advert seen. [psm] is 0 when it carried none; [rssi] is
     * `Int.MIN_VALUE` when unknown.
     */
    external fun bleScan(addr: ByteArray, psm: Int, rssi: Int)

    /**
     * The first [len] bytes of [data], read from channel [chId]. False: the
     * channel is gone — stop reading and close the socket. Blocks while fips
     * is behind, so call it from the channel's own reader thread.
     */
    external fun bleRecv(chId: Long, data: ByteArray, len: Int): Boolean

    /**
     * The next packet to write to channel [chId], or null: nothing within
     * [timeoutMs], or the channel is gone ([bleChannelOpen] tells which).
     * Blocks up to the timeout — call it from the channel's writer thread.
     */
    external fun bleNextSend(chId: Long, timeoutMs: Int): ByteArray?

    /** Whether fips still holds channel [chId]. */
    external fun bleChannelOpen(chId: Long): Boolean

    /** The socket of channel [chId] closed (the peer left, or an error). */
    external fun bleChannelClosed(chId: Long)
}
