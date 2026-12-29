package org.fips.android

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.bluetooth.BluetoothAdapter
import android.content.BroadcastReceiver
import android.content.Context
import android.content.IntentFilter
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.net.VpnService
import android.Manifest
import android.content.pm.PackageManager as PM
import android.net.wifi.WifiInfo
import android.net.wifi.WifiManager
import android.net.wifi.WifiNetworkSpecifier
import android.net.wifi.WifiNetworkSuggestion
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.ParcelFileDescriptor
import android.system.Os
import android.util.Log
import java.net.Inet4Address
import java.net.Inet6Address
import java.net.InetSocketAddress
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import kotlin.concurrent.thread
import org.json.JSONObject

/**
 * Owns the VpnService session and hands its TUN fd to the Rust engine.
 *
 * The tunnel captures all traffic of the selected apps: `fd00::/8` goes to
 * the mesh, everything else reaches the shim's userspace forwarder, which
 * sends it back out on protected sockets. The IPv6 default route (`::/0`) is
 * claimed only while the underlying network actually has IPv6 internet:
 * the forwarder's userspace TCP stack SYN-ACKs a captured app's connect
 * before dialing the real destination, so a claimed-but-undeliverable `::/0`
 * would turn every IPv6 connect into a hang (Happy Eyeballs sees a working
 * connection and never falls back to IPv4) instead of a fast v4 fallback.
 */
class FipsVpnService : VpnService() {

    companion object {
        const val ACTION_CONNECT = "org.fips.android.CONNECT"
        const val ACTION_DISCONNECT = "org.fips.android.DISCONNECT"

        /**
         * Something the tunnel or node only reads when it is (re)built changed
         * while connected: the mesh-app selection (`addAllowedApplication` is
         * fixed at `establish()`) or the Nostr relay list (fips fixes its relay
         * pool at node start). Applying either is an ordinary coalesced rebind:
         * [rebindOnce] regenerates the config JSON and replaces the tunnel when
         * the stored selection no longer matches the one it was built with.
         * Send it through [requestRebind], once per visit — not per edit.
         */
        const val ACTION_CONFIG_CHANGED = "org.fips.android.CONFIG_CHANGED"

        /**
         * Take the tunnel that is up down, and with [up] connect again, with
         * the key [SessionStore] has now: a connect that comes while one is
         * taken down is served once that is done. From the app in front, with
         * the VPN allowed already.
         */
        fun reconnect(context: Context, up: Boolean) {
            val service = Intent(context, FipsVpnService::class.java)
            if (tunnelActive) context.startService(Intent(service).setAction(ACTION_DISCONNECT))
            if (up) context.startForegroundService(Intent(service).setAction(ACTION_CONNECT))
        }

        /**
         * Ask a live tunnel to pick up changed settings. A no-op while
         * disconnected — the next connect reads them itself — so callers need
         * not check. Must be called while the app is in the foreground.
         */
        fun requestRebind(context: Context) {
            if (!tunnelActive) return
            runCatching {
                context.startService(
                    Intent(context, FipsVpnService::class.java).setAction(ACTION_CONFIG_CHANGED)
                )
            }
        }
        private const val TAG = "FipsVpnService"
        private const val CHANNEL_ID = "fips_vpn"
        private const val NOTIFICATION_ID = 1
        private const val MESH_MTU = 1280
        // A Wi-Fi ↔ cellular hand-over emits a burst of network callbacks over
        // several seconds; wait this long before rebinding so one node restart
        // serves the whole burst. Only route flips and hotspot transitions
        // rebind any more (see onUnderlyingNetwork), but those ride the same
        // burst.
        private const val REBIND_SETTLE_MS = 1500L
        /** How long onDestroy waits for selling to halt, on the main thread. */
        private const val DESTROY_HALT_WAIT_S = 2L
        // FIPS Hotspot: an open AP other fips nodes run (e.g. an offline mesh
        // island). Auto-joined while the toggle is armed — via suggestion
        // and/or local-only specifier, see startHotspot().
        internal const val HOTSPOT_SSID = "!FIPS"
        /** The SSID as shown: a word joiner after the "!", so no line breaks there. */
        private const val HOTSPOT_SSID_SHOWN = "!\u2060FIPS"
        // After the user dismissed the specifier approval dialog, don't
        // re-file (and re-prompt) on every scan sighting for this long.
        private const val SPECIFIER_BACKOFF_MS = 15 * 60_000L
        // While armed and not joined, actively kick a Wi-Fi scan this often:
        // the system barely scans on its own when connected with the screen
        // off, which would leave "!FIPS" unseen for many minutes. Android
        // allows a foreground app ~4 scans per 2 minutes.
        private const val SCAN_KICK_MS = 60_000L

        /**
         * UI-visible hotspot state: "addr on !FIPS" while joined, null
         * otherwise. Written only by the service.
         */
        @Volatile var hotspotStatus: String? = null
            private set

        /**
         * UI-visible: the service holds (or is bringing up) a tunnel. Unlike
         * `FipsNative.isRunning()` this stays true across a rebind, where the
         * node is torn down and restarted on the same tun fd and the engine
         * reports "not running" for a couple of seconds. Overview's single
         * connect toggle keys off it: during that gap a tap must still mean
         * "disconnect". Written only by the service ([markTunnel]); what the
         * report job asks for follows it ([ReportJob]).
         */
        @Volatile var tunnelActive: Boolean = false
            private set

        /**
         * The tunnel that is up, or coming up, is a private session's
         * ([SessionStore]): set as it connects, and the same until the next
         * connect, whatever the store says meanwhile. What knows this phone by
         * its lasting identity stays off: selling, "!FIPS", Bluetooth, the
         * sync of names.
         */
        @Volatile var privateSession: Boolean = false
            private set

        /**
         * How selling stands, in a line ([SellStore.line]): the
         * notification's text, and Overview's card. Null while nothing is
         * sold.
         */
        @Volatile var sellLine: String? = null
            private set

        /**
         * UI-visible: a Disconnect is still stopping the engine and closing
         * the tunnel ([shutdown] to [finishShutdown]). What the updater waits
         * out before it hands an APK to the installer, since replacing the
         * app with a tunnel open can leak netd's routing rules.
         */
        @Volatile var tearingDown: Boolean = false
            private set

        /**
         * UI-visible: why the last connect did not start, where the
         * Keystore failed to give the identity ([IdentityStore.Unavailable],
         * its message), or null. Overview shows it in place of "tap to
         * connect"; the next connect that has an identity clears it.
         */
        @Volatile var identityError: String? = null
            private set
    }

    private var tunFd: ParcelFileDescriptor? = null

    private var connectivity: ConnectivityManager? = null
    private var networkCallback: ConnectivityManager.NetworkCallback? = null
    @Volatile private var currentUnderlying: Network? = null
    /** The uplink's NAT64 prefix as selling was last given it ("" for none). */
    private var nat64Given: String? = null
    private val rebinding = AtomicBoolean(false)
    /** Set by every rebind request; cleared by the worker as it serves them. */
    private val rebindRequested = AtomicBoolean(false)
    /** The mesh address the current tunnel was established with. */
    @Volatile private var meshAddress: String? = null
    /** The tunnel's IPv4 address: the node's inner address (see [Identity]). */
    @Volatile private var meshInner: String? = null
    /** Whether the current tunnel claims `::/0` (IPv6 clearnet via forwarder). */
    @Volatile private var tunnelHasIpv6Clearnet = false

    /**
     * The mesh-app set the live tunnel was established with; null before the
     * first establish. [rebindOnce] compares it against the stored selection,
     * so ANY rebind picks up a changed selection, whatever triggered it.
     */
    @Volatile private var tunnelMeshApps: Set<String>? = null

    /** Identifies the connect in flight; see [stillWanted]. */
    private val connectAttempt = AtomicInteger(0)

    /** Settings changed during the first connect; rebind once it is up. */
    private val rebindAfterConnect = AtomicBoolean(false)

    /** A shutdown's thread is still stopping the engine; see [shutdown]. */
    private val stopping = AtomicBoolean(false)

    /** onDestroy ran: what a shutdown left posted does nothing. Main thread only. */
    private var destroyed = false

    /** A connect arrived during that; [finishShutdown] serves it. */
    private val connectQueued = AtomicBoolean(false)

    private val mainHandler = Handler(Looper.getMainLooper())
    private val bleLock = Any()

    // FIPS Hotspot ("!FIPS") state — see [startHotspot] for the two join
    // paths. A specifier-joined network is local-only (no INTERNET
    // capability) and never enters [availableNetworks]; a suggestion-joined
    // one is a regular Wi-Fi network that claims INTERNET until validation
    // fails, so [preferredUnderlying] excludes [hotspotNetwork] explicitly.
    private var hotspotCallback: ConnectivityManager.NetworkCallback? = null
    @Volatile private var hotspotNetwork: Network? = null
    @Volatile private var hotspotAddr: String? = null
    @Volatile private var hotspotPrefixLen: Int = 0
    /** The phone's own Wi-Fi without internet, in a build that sells ([syncLocalWifi]). */
    @Volatile private var localWifi: LocalWifi? = null

    /** The Wi-Fi the node's second transport is bound to. */
    private data class SecondWifi(val network: Network, val addr: String, val prefixLen: Int, val local: Boolean)

    /** As the node was last (re)started with; [protectFd] finds its socket by the address. */
    @Volatile private var secondWifi: SecondWifi? = null

    /** What it is to be now: the Wi-Fi a session sells on, where that is the phone's own, else "!FIPS". */
    private fun wantedSecondWifi(): SecondWifi? {
        localWifi?.on?.let { return SecondWifi(it.network, it.addr, it.prefixLen, local = true) }
        val network = hotspotNetwork ?: return null
        return SecondWifi(network, hotspotAddr ?: return null, hotspotPrefixLen, local = false)
    }
    /** The Wi-Fi suggestion filed for city-scale auto-join (null = none). */
    private var hotspotSuggestions: List<WifiNetworkSuggestion>? = null
    /** Watches all Wi-Fi networks to spot a suggestion-joined "!FIPS". */
    private var wifiWatcher: ConnectivityManager.NetworkCallback? = null
    /** Re-files the specifier when a scan actually sees "!FIPS". */
    private var scanWatcher: WifiManager.ScanResultsCallback? = null
    /** Until when specifier re-filing is suppressed (user dismissed dialog). */
    @Volatile private var specifierBackoffUntil = 0L
    /** Periodic scan kick while armed & unjoined (null = stopped). */
    private var scanKick: Runnable? = null

    /**
     * Held only while LAN mDNS is enabled AND the underlay is Wi-Fi. The lock
     * disables the Wi-Fi chip's hardware multicast filtering, so every LAN
     * multicast frame (Chromecast, SSDP, …) wakes the CPU — don't pay that
     * when discovery is off or can't work (cellular). Null when mDNS is off.
     */
    private var multicastLock: WifiManager.MulticastLock? = null

    /** Selling, in a build that has it: kept going while the node runs. */
    private val sellKeeper by lazy { SellKeeper(this) { showSelling(it) } }

    private fun updateMulticastLock(network: Network?) {
        val lock = multicastLock ?: return
        val onWifi = network != null && connectivity?.getNetworkCapabilities(network)
            ?.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) == true
        // mDNS runs when the user enabled it (and the underlay is Wi-Fi) OR
        // while the node has a second Wi-Fi, a FIPS Hotspot or the one sold
        // on (the shim forces LAN discovery on for it — that's its point).
        val want = (onWifi && ConfigStore.lanMdns(this)) ||
            hotspotNetwork != null || localWifi?.on != null
        if (want && !lock.isHeld) {
            lock.acquire()
            Log.i(TAG, "multicast lock acquired (mDNS active)")
        } else if (!want && lock.isHeld) {
            lock.release()
            Log.i(TAG, "multicast lock released (mDNS idle)")
        }
    }

    private fun releaseMulticastLock() {
        multicastLock?.takeIf { it.isHeld }?.release()
        multicastLock = null
    }

    private fun prefs() = getSharedPreferences("fips", Context.MODE_PRIVATE)

    /**
     * Called from Rust (JNI) for each UDP listen socket of the node and every
     * socket the shim dials itself (forwarder, DNS upstreams).
     */
    fun protectFd(fd: Int): Boolean {
        val ok = protect(fd)
        // The shim's second transport binds our address on the "!FIPS" link
        // (or on the Wi-Fi without internet that is sold on); Android routes wildcard/protected sockets via the default
        // network only, so that socket must be explicitly moved onto the
        // local-only hotspot network or its packets egress the wrong
        // interface. Identify it by its bound source address.
        val second = secondWifi
        if (ok && second != null) {
            val (network, want) = second
            try {
                ParcelFileDescriptor.fromFd(fd).use { dup ->
                    val local = Os.getsockname(dup.fileDescriptor) as? InetSocketAddress
                    if (local?.address?.hostAddress == want) {
                        network.bindSocket(dup.fileDescriptor)
                        Log.i(TAG, "hotspot socket bound to $network ($want)")
                    }
                }
            } catch (e: Exception) {
                Log.w(TAG, "hotspot bindSocket failed", e)
            }
        }
        return ok
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        // The service can start without the UI ever running (always-on VPN),
        // so seed the first-run defaults here too — notably the bootstrap
        // peer, which has no in-code fallback the way the toggles do.
        ConfigStore.applyDefaults(this)
        when (intent?.action) {
            ACTION_DISCONNECT -> {
                shutdown()
                return START_NOT_STICKY
            }
            ACTION_CONFIG_CHANGED -> {
                when {
                    // Nothing to apply it to: the next connect reads the
                    // settings itself. Do not linger as a started service.
                    !tunnelActive -> stopSelf()
                    // The first connect is still establishing. Its config JSON
                    // was built before this change, so it cannot be skipped —
                    // but a rebind now would race that connect. It is served
                    // once the engine is up (see connect()).
                    tunFd == null || !FipsNative.isRunning() -> {
                        Log.i(TAG, "settings changed while connecting; rebind deferred")
                        rebindAfterConnect.set(true)
                    }
                    else -> {
                        Log.i(TAG, "settings changed while connected; rebinding node")
                        rebindNode()
                    }
                }
                return START_NOT_STICKY
            }
            ACTION_CONNECT -> {
                val id = identity() ?: return notConnecting()
                val address = id.address
                // One tunnel per service. The UI tries not to send this twice,
                // but it cannot be the guard: a second CONNECT landing while
                // isRunning() is still false (starting, or mid-rebind) used to
                // establish a second tunnel, get "already running" back from
                // the shim, and take the error path into shutdown() — killing
                // the live connection.
                if (tunnelActive) {
                    Log.w(TAG, "connect ignored: tunnel already active")
                    // Still owed: this start came in via startForegroundService.
                    startForegroundWithNotification(address)
                    return START_STICKY
                }
                // Disconnect-then-connect. Stopping the engine takes seconds on
                // a phone (~5 s on a Pixel 9 Pro), Overview offers "tap to
                // connect" the moment Disconnect is tapped, and a connect that
                // ran alongside the tail of that shutdown lost: the shutdown
                // thread closed the NEW tunnel's fd (tunFd had been reassigned;
                // the old one leaked as an inert tun0) and then stopSelf() took
                // the new connection down with the service. So it waits its
                // turn — see finishShutdown().
                if (stopping.get()) {
                    Log.i(TAG, "connect queued: the previous shutdown is still stopping the engine")
                    markTunnel(true)
                    connectQueued.set(true)
                    startForegroundWithNotification(address)
                    return START_STICKY
                }
                beginConnect(id)
                return START_STICKY
            }
        }
        return START_NOT_STICKY
    }

    /**
     * The nsec and the tunnel addresses it derives: the mesh address, and the
     * IPv4 address — the node's inner address in 100.64.0.0/10, which an exit
     * node expects as the source of this phone's IPv4 traffic (the shim's
     * exit.rs; replies and ICMP errors then reach the app's socket with no
     * address rewriting). Without an exit the forwarder re-sources flows to
     * the real egress address anyway.
     */
    private class Identity(val nsec: String, val address: String, val innerIpv4: String, val session: Boolean)

    /**
     * The [Identity], or null on an identity error (logged). Re-read from the
     * Keystore on every use: the secret must not linger in a field, and never
     * rides in an Intent. A Keystore that fails just now fails the connect
     * ([identityError]); it never makes a new identity.
     */
    private fun identity(): Identity? {
        val session = SessionStore.active(this)
        val nsec = try {
            if (session) {
                SessionStore.nsec(this)
                    ?: throw IdentityStore.Unavailable(IllegalStateException("the private session's key could not be read"))
            } else {
                IdentityStore.getOrCreate(this)
            }
        } catch (e: IdentityStore.Unavailable) {
            Log.e(TAG, "identity could not be read just now; not connecting", e)
            identityError = e.message
            return null
        }
        identityError = null
        val identity = JSONObject(FipsNative.deriveIdentity(nsec))
        if (identity.has("error")) {
            Log.e(TAG, "identity error: ${identity.getString("error")}")
            return null
        }
        return Identity(nsec, identity.getString("address"), identity.getString("inner_ipv4"), session)
    }

    /**
     * ACTION_CONNECT with no identity to connect with. It came in through
     * startForegroundService, and Android ends an app whose service does not
     * call startForeground after that, so it is called, and undone at once
     * unless a tunnel is up or still being taken down (that one keeps its
     * notification, and its shutdown stops the service).
     */
    private fun notConnecting(): Int {
        startForegroundWithNotification(meshAddress ?: "")
        if (tunnelActive || stopping.get()) return START_STICKY
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelf()
        return START_NOT_STICKY
    }

    /**
     * [tunnelActive] made [active]; where that changes it, the report job is
     * set again for the VPN as it is now ([ReportJob], which asks for a
     * network only while the VPN is down).
     */
    private fun markTunnel(active: Boolean) {
        if (tunnelActive == active) return
        tunnelActive = active
        ReportJob.planLater(applicationContext)
    }

    private fun beginConnect(id: Identity) {
        privateSession = id.session
        if (!id.session) SessionStore.dropShop(this)
        val config = ConfigStore.buildConfigJson(this, id.nsec, session = id.session)
        markTunnel(true)
        rebindAfterConnect.set(false)
        val attempt = connectAttempt.incrementAndGet()
        startForegroundWithNotification(id.address)
        val (address, inner) = id.address to id.innerIpv4
        thread(name = "fips-connect") { connect(config, address, inner, attempt) }
    }

    /**
     * True while [attempt] is still the connect the user wants. shutdown()
     * bumps the counter, so a Disconnect tapped while this thread is inside
     * establish() or FipsNative.start() — "tap to cancel" on Overview — is
     * seen here. Without the checks below the thread carried on after
     * shutdown() had already run: a tunnel and node left up in a stopped
     * service, with no notification and nothing holding the fd to close it.
     */
    private fun stillWanted(attempt: Int) = tunnelActive && connectAttempt.get() == attempt

    private fun connect(config: String, address: String, inner: String, attempt: Int) {
        if (FipsNative.isRunning()) {
            Log.w(TAG, "already running")
            return
        }
        connectivity = getSystemService(ConnectivityManager::class.java)
        meshAddress = address
        meshInner = inner
        if (!privateSession && (ConfigStore.lanMdns(this) ||
            ConfigStore.hotspotEnabled(this) || SellStore.built)
        ) {
            val wifi = applicationContext.getSystemService(WifiManager::class.java)
            multicastLock = wifi?.createMulticastLock("fips-mdns")
                ?.apply { setReferenceCounted(false) }
            updateMulticastLock(connectivity?.activeNetwork)
        }
        // Initial guess from the current default network; the first network
        // callback corrects the routes if this was wrong (or changes later).
        val wantIpv6 = wantIpv6Route(connectivity?.activeNetwork)

        val pfd = establishTunnel(address, inner, wantIpv6)
        if (pfd == null) {
            Log.e(TAG, "VPN not prepared or establish() returned null")
            shutdown()
            return
        }
        if (!stillWanted(attempt)) {
            Log.i(TAG, "connect cancelled while establishing; closing the tunnel")
            pfd.close()
            return
        }
        // Never drop a tunnel fd on the floor: an unclosed one keeps its tun
        // interface alive for as long as the process lives.
        tunFd?.let { if (it !== pfd) it.close() }
        tunFd = pfd
        tunnelHasIpv6Clearnet = wantIpv6

        val error = FipsNative.start(config, pfd.fd, this)
        if (error.isNotEmpty()) {
            Log.e(TAG, "engine start failed: $error")
            shutdown()
        } else if (!stillWanted(attempt)) {
            // shutdown()'s FipsNative.stop() ran before this start and found
            // nothing to stop; finish its job.
            Log.i(TAG, "connect cancelled while the engine started; stopping it")
            FipsNative.stop()
            if (tunFd === pfd) tunFd = null
            pfd.close()
        } else {
            Log.i(TAG, "fips engine running, address $address, ipv6Clearnet=$wantIpv6")
            // The resolver starts assuming the Internet is there; give it
            // the real answer (the OS default network's, until the callback
            // has reported).
            pushNamesOnline(force = true)
            registerNetworkMonitoring()
            // "!FIPS" is not even asked for where a kept session sells on
            // the phone's own Wi-Fi.
            soldOnLocal = SellStore.built && SellStore.session(this)?.optBoolean("local") == true
            if (!privateSession) {
                startHotspot()
                startLocalWifi()
                startBle()
                HostsSync.onConnected(this)
                sellKeeper.start()
            }
            if (rebindAfterConnect.getAndSet(false)) rebindNode()
        }
    }

    // ---- Bluetooth (FipsBle.kt) ---------------------------------------------

    private var ble: FipsBle? = null
    private var bleStateReceiver: BroadcastReceiver? = null

    /**
     * Bring the Bluetooth radio up if the setting is on, and follow the
     * adapter being switched off and on. The node's Bluetooth transport runs
     * either way (the shim's `ble` knob); the radio is what comes and goes,
     * and neither a late start nor a restart of it restarts the node.
     */
    private fun startBle() {
        if (!ConfigStore.bleEnabled(this) || !FipsBle.supported(this)) return
        synchronized(bleLock) {
            if (bleStateReceiver == null) {
                val receiver = object : BroadcastReceiver() {
                    override fun onReceive(context: Context, intent: Intent) = syncBle()
                }
                registerReceiver(receiver, IntentFilter(BluetoothAdapter.ACTION_STATE_CHANGED))
                bleStateReceiver = receiver
            }
        }
        syncBle()
    }

    /** Install or remove the radio to match what is wanted and possible now. */
    private fun syncBle() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return
        synchronized(bleLock) {
            val want = tunnelActive && !privateSession && ConfigStore.bleEnabled(this) && FipsBle.usable(this)
            val have = ble
            if (want && have == null) {
                Log.i(TAG, "Bluetooth radio up")
                ble = FipsBle(this).also { FipsNative.bleInstall(it) }
            } else if (!want && have != null) {
                Log.i(TAG, "Bluetooth radio down")
                FipsNative.bleClear()
                have.shutdown()
                ble = null
            }
        }
    }

    private fun stopBle() {
        synchronized(bleLock) {
            bleStateReceiver?.let { runCatching { unregisterReceiver(it) } }
            bleStateReceiver = null
            ble?.let {
                FipsNative.bleClear()
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) it.shutdown()
            }
            ble = null
        }
    }

    private fun hasFineLocation(): Boolean =
        checkSelfPermission(Manifest.permission.ACCESS_FINE_LOCATION) == PM.PERMISSION_GRANTED

    /**
     * Arm the FIPS Hotspot machinery (SSID "!FIPS", open network). Two
     * complementary join paths feed the same [updateHotspot]/[clearHotspot]
     * overlay, each transition riding the coalesced rebind path so the node
     * gains/loses its hotspot-bound transport:
     *
     * - **Suggestion** (API 31+, fine location): `WifiNetworkSuggestion` lets
     *   the platform auto-join ANY "!FIPS" AP anywhere — silently, in the
     *   background, re-joining after loss and roaming like a saved network —
     *   whenever the primary Wi-Fi slot is free (it never steals a working
     *   Wi-Fi, and an internet-less "!FIPS" never becomes the default
     *   network, so internet stays on cellular). The [wifiWatcher] spots the
     *   join by SSID (needs fine location to read it).
     * - **Specifier** (API 29+): a local-only secondary connection that works
     *   IN ADDITION to a connected Wi-Fi on dual-STA devices. Its system
     *   dialog blocks the app while "searching", so it is only filed when a
     *   scan actually shows "!FIPS" in range ([scanWatcher]) — and a session
     *   is one-shot: after a loss [clearHotspot] tears it down and the scan
     *   watcher re-files on the next beacon sighting. Approval is remembered
     *   per AP (SSID+BSSID), so known APs re-join silently; a NEW AP shows
     *   the one-time dialog. Without fine location, scans are unreadable and
     *   this degrades to filing once at connect (dialog lingers if out of
     *   range — the Settings subtitle asks for the permission instead).
     */
    private fun startHotspot() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return
        if (!ConfigStore.hotspotEnabled(this)) return
        addHotspotSuggestion()
        registerWifiWatcher()
        if (!hasFineLocation()) {
            // Both join paths need it: the suggestion above already bailed,
            // and scans are unreadable. Filing the specifier blind would pop
            // the system Wi-Fi picker on every connect and leave it spinning
            // for an SSID we cannot confirm is in range — worse than doing
            // nothing. Settings explains how to grant it.
            Log.i(TAG, "hotspot armed but fine location missing; auto-join disabled")
            return
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            registerScanWatcher()
            startScanKick()
            maybeFileSpecifier() // covers "!FIPS already in the last scan"
        } else {
            fileSpecifierRequest() // legacy path: no scans to gate on
        }
    }

    /** Suggest "!FIPS" to the platform for background auto-join (API 31+). */
    private fun addHotspotSuggestion() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S || !hasFineLocation() || soldOnLocal) return
        val wifi = applicationContext.getSystemService(WifiManager::class.java) ?: return
        val suggestions = listOf(
            WifiNetworkSuggestion.Builder().setSsid(HOTSPOT_SSID).build()
        )
        val status = try {
            wifi.addNetworkSuggestions(suggestions)
        } catch (e: Exception) {
            Log.w(TAG, "addNetworkSuggestions failed", e)
            return
        }
        when (status) {
            WifiManager.STATUS_NETWORK_SUGGESTIONS_SUCCESS,
            WifiManager.STATUS_NETWORK_SUGGESTIONS_ERROR_ADD_DUPLICATE -> {
                hotspotSuggestions = suggestions
                Log.i(TAG, "FIPS hotspot suggestion active (auto-join)")
            }
            else -> Log.w(TAG, "hotspot suggestion rejected, status=$status")
        }
    }

    private fun removeHotspotSuggestion() {
        val suggestions = hotspotSuggestions ?: return
        hotspotSuggestions = null
        val wifi = applicationContext.getSystemService(WifiManager::class.java) ?: return
        try {
            wifi.removeNetworkSuggestions(suggestions)
        } catch (e: Exception) {
            Log.w(TAG, "removeNetworkSuggestions failed", e)
        }
    }

    /**
     * Watch all Wi-Fi networks for a suggestion-joined "!FIPS" (identified by
     * SSID via `WifiInfo`, which needs `FLAG_INCLUDE_LOCATION_INFO` + fine
     * location + the service's `location` foreground type).
     */
    private fun registerWifiWatcher() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S || !hasFineLocation()) return
        val cm = connectivity ?: return
        val cb = object : ConnectivityManager.NetworkCallback(
            FLAG_INCLUDE_LOCATION_INFO
        ) {
            override fun onCapabilitiesChanged(network: Network, caps: NetworkCapabilities) {
                val ssid = (caps.transportInfo as? WifiInfo)?.ssid?.removeSurrounding("\"")
                if (ssid == HOTSPOT_SSID) {
                    updateHotspot(network, cm.getLinkProperties(network))
                }
            }
            override fun onLinkPropertiesChanged(network: Network, lp: LinkProperties) {
                if (network == hotspotNetwork) updateHotspot(network, lp)
            }
            override fun onLost(network: Network) {
                if (network == hotspotNetwork) clearHotspot("lost")
            }
        }
        wifiWatcher = cb
        val req = NetworkRequest.Builder()
            .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
            .build()
        try {
            cm.registerNetworkCallback(req, cb, Handler(Looper.getMainLooper()))
        } catch (e: Exception) {
            Log.w(TAG, "wifi watcher registration failed", e)
            wifiWatcher = null
        }
    }

    /**
     * Keep scans coming while armed and not joined. `startScan()` is
     * deprecated-but-functional and throttled by the platform; failures are
     * fine — the watcher also rides every scan any other requester triggers.
     * Stops itself once joined; [clearHotspot] restarts it.
     */
    private fun startScanKick() {
        if (scanKick != null || soldOnLocal) return
        val handler = Handler(Looper.getMainLooper())
        val task = object : Runnable {
            override fun run() {
                if (scanKick !== this) return
                if (hotspotNetwork != null || !FipsNative.isRunning()) {
                    scanKick = null
                    return
                }
                try {
                    @Suppress("DEPRECATION")
                    applicationContext.getSystemService(WifiManager::class.java)?.startScan()
                } catch (e: Exception) {
                    Log.w(TAG, "scan kick failed", e)
                }
                handler.postDelayed(this, SCAN_KICK_MS)
            }
        }
        scanKick = task
        handler.post(task)
    }

    private fun stopScanKick() {
        scanKick = null
    }

    /** Piggy-back on every completed system scan to gate specifier filing. */
    private fun registerScanWatcher() {
        val wifi = applicationContext.getSystemService(WifiManager::class.java) ?: return
        val cb = object : WifiManager.ScanResultsCallback() {
            override fun onScanResultsAvailable() {
                maybeFileSpecifier()
            }
        }
        scanWatcher = cb
        try {
            wifi.registerScanResultsCallback(mainExecutor, cb)
        } catch (e: Exception) {
            Log.w(TAG, "scan watcher registration failed", e)
            scanWatcher = null
        }
    }

    /**
     * File the specifier request iff it would actually connect right away:
     * "!FIPS" visible in the latest scan, nothing joined yet, no request in
     * flight, not inside the post-dismissal backoff — and only while another
     * Wi-Fi is the underlay (the dual-STA case; on cellular the suggestion
     * path owns the free Wi-Fi slot and joins without any dialog).
     */
    private fun maybeFileSpecifier() {
        if (hotspotCallback != null || hotspotNetwork != null || soldOnLocal) return
        if (System.currentTimeMillis() < specifierBackoffUntil) return
        if (!ConfigStore.hotspotEnabled(this)) return
        val underlayWifi = currentUnderlying?.let { net ->
            connectivity?.getNetworkCapabilities(net)
                ?.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) == true
        } ?: false
        if (!underlayWifi) return
        val wifi = applicationContext.getSystemService(WifiManager::class.java) ?: return
        val best = try {
            wifi.scanResults.filter { it.SSID == HOTSPOT_SSID }.maxByOrNull { it.level }
        } catch (e: SecurityException) {
            null
        }
        if (best != null) {
            Log.i(TAG, "\"$HOTSPOT_SSID\" seen in scan (${best.BSSID}); filing specifier request")
            fileSpecifierRequest(best.BSSID)
        }
    }

    /**
     * The raw local-only specifier request (see [startHotspot] for policy).
     *
     * When the target AP's BSSID is known (from the gating scan result), it
     * is pinned into the specifier: the platform's silent-reconnect bypass
     * for previously approved APs only fires reliably for single-access-
     * point requests — an SSID-only request re-prompts even for an approved
     * BSSID (observed on Android 17: "No approved access point found"). A
     * pinned request means: known AP → silent join; new AP → one dialog,
     * remembered per BSSID. Re-filing after a loss re-picks the strongest
     * beacon, which stands in for roaming between "!FIPS" APs.
     */
    private fun fileSpecifierRequest(bssid: String? = null) {
        if (hotspotCallback != null || soldOnLocal || !ConfigStore.hotspotEnabled(this)) return
        val cm = connectivity ?: return
        val specifier = WifiNetworkSpecifier.Builder().setSsid(HOTSPOT_SSID).apply {
            bssid?.let {
                try {
                    setBssid(android.net.MacAddress.fromString(it))
                } catch (e: IllegalArgumentException) {
                    Log.w(TAG, "bad BSSID $it; filing SSID-only", e)
                }
            }
        }.build()
        val request = NetworkRequest.Builder()
            .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
            .removeCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
            .setNetworkSpecifier(specifier)
            .build()
        val cb = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) {
                // LinkProperties may lag onAvailable; onLinkPropertiesChanged
                // fills in the DHCP address when it does.
                updateHotspot(network, cm.getLinkProperties(network))
            }
            override fun onLinkPropertiesChanged(network: Network, lp: LinkProperties) {
                updateHotspot(network, lp)
            }
            override fun onLost(network: Network) {
                clearHotspot("lost")
            }
            override fun onUnavailable() {
                // The user dismissed the approval dialog or the OS gave up.
                // Back off so the scan watcher doesn't re-prompt on every
                // scan while the (declined) SSID stays in range.
                specifierBackoffUntil = System.currentTimeMillis() + SPECIFIER_BACKOFF_MS
                clearHotspot("unavailable")
                teardownSpecifierRequest()
            }
        }
        hotspotCallback = cb
        try {
            cm.requestNetwork(request, cb, Handler(Looper.getMainLooper()))
            Log.i(TAG, "FIPS hotspot specifier request filed (SSID $HOTSPOT_SSID)")
        } catch (e: Exception) {
            Log.w(TAG, "hotspot requestNetwork failed", e)
            hotspotCallback = null
        }
    }

    /** Watch for a Wi-Fi without internet to sell on, in a build that sells. */
    private fun startLocalWifi() {
        val cm = connectivity ?: return
        if (!SellStore.built) return
        mainHandler.post {
            if (!tunnelActive || localWifi != null) return@post
            localWifi = LocalWifi(cm, { hotspotNetwork }) {
                // It is the uplink no more, or may be it again.
                updateUnderlying()
                updateMulticastLock(currentUnderlying)
                rebindNode()
            }.also { it.start() }
            // At once, not at the next tick: the node is to be on the Wi-Fi.
            SellStore.onSession = { mainHandler.post { if (localWifi != null) syncLocalWifi() } }
            syncLocalWifi()
        }
    }

    /** Whether the session under way sells on such a Wi-Fi, told to its watcher: asked every few seconds ([showSelling]). */
    private fun syncLocalWifi() {
        if (localWifi == null) return // not connected, or no more
        // One that is over holds the phone to no Wi-Fi: gone from it, "!FIPS"
        // is joined again.
        val session = SellStore.onUplink(this, localWifi?.on != null, LocalWifi.seen)
        val local = session?.optBoolean("local") == true
        if (local != soldOnLocal) {
            soldOnLocal = local
            if (local) {
                // The node has one second Wi-Fi, and what keeps the Wi-Fi sold
                // on may be answered by "!FIPS" where the phone is on both; nor
                // is the phone to change to "!FIPS" as that Wi-Fi drops.
                Log.i(TAG, "\"$HOTSPOT_SSID\" is not joined while a local Wi-Fi is sold on")
                removeHotspotSuggestion()
                stopScanKick()
                hotspotNetwork?.let { localWifi?.exclude(it) }
                clearHotspot("makes room for the Wi-Fi sold on")
                teardownSpecifierRequest()
            } else {
                joinHotspot()
            }
        }
        if (local) typeAsLocation()
        val mobile = session?.optBoolean("roaming") == true || !SellStore.mobileRoams(this)
        localWifi?.follow(local, session?.optString("ssid")?.ifEmpty { null }, mobile)
        bindToUplink()
    }

    /** Whether the session last seen sells on the phone's own Wi-Fi: "!FIPS" is not asked for then. */
    @Volatile private var soldOnLocal = false

    /** Ask for "!FIPS" again after such a session, as [startHotspot] does; its watchers run on. */
    private fun joinHotspot() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.Q) return
        if (!ConfigStore.hotspotEnabled(this) || !hasFineLocation()) return
        // Missing where location was granted, or "!FIPS" switched on, since.
        if (wifiWatcher == null) registerWifiWatcher()
        addHotspotSuggestion()
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            if (scanWatcher == null) registerScanWatcher()
            startScanKick()
            maybeFileSpecifier()
        } else {
            fileSpecifierRequest()
        }
    }

    /** The network this process is bound to ([bindToUplink]); null: the system's default. */
    @Volatile private var boundTo: Network? = null

    /**
     * The uplink the node's sockets are to be on, in its config. Not cleared
     * as that is lost for a moment: the node starts again once another is
     * there, not without any too.
     */
    @Volatile private var nodeUplink: Network? = null

    /** What the app was bound to as the node last started again: its sockets are there. */
    @Volatile private var nodeMadeOn: Network? = null
    /** Counted up to start it again though [nodeUplink] is the same: made while the app was bound to nothing. */
    @Volatile private var nodeTurn = 0
    /** The config the node was last given ([rebindOnce]). */
    private var nodeConfig: String? = null

    /**
     * While the phone's own Wi-Fi is sold on, the app's sockets are made on
     * the uplink: Android keeps a Wi-Fi without internet as the default
     * network where the owner chose to stay on it, and what the node, its
     * forwarder and the buyers' connections dial would go out there. Which
     * network is the default an app under its own tunnel is not told, so
     * this does not ask. (The node's second transport is moved to the Wi-Fi
     * by [protectFd] all the same.) A socket stays on the network it was
     * made on: the node starts again with another ([rebindOnce] puts it
     * into the config), so a network whose check fails for a moment is
     * kept while it is there and no other has passed. Never bound to a
     * network that roams, unless the session may: selling is paused then.
     */
    private fun bindToUplink() {
        val cm = connectivity ?: return
        val uplink = if (localWifi?.on != null) {
            val roaming = SellStore.onUplink(this, true, null)?.optBoolean("roaming") == true
            val usable = candidateNetworks().filter { (_, caps) ->
                caps != null && (roaming || !SellStore.roams(this, caps))
            }
            preferredUnderlying(usable.filter { (_, caps) ->
                caps?.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED) == true
            }) ?: boundTo?.takeIf { bound -> usable.any { it.first == bound } }
        } else {
            null
        }
        val settled = if (uplink != null) nodeMadeOn == uplink else localWifi?.on != null || nodeUplink == null
        if (uplink == boundTo && !SellStore.unbound && settled) return
        val bound = cm.bindProcessToNetwork(uplink)
        if (!bound) {
            Log.w(TAG, "the app's sockets could not be bound to $uplink")
            // Bound to one that is gone, nothing would get out.
            cm.bindProcessToNetwork(null)
        }
        // Where buyers' connections would leave is not known then: paused.
        SellStore.unbound = !bound && uplink != null
        val now = uplink.takeIf { bound }
        if (now != boundTo) Log.i(TAG, "the app's sockets go out on ${now ?: "the default network"}")
        boundTo = now
        val node = now ?: nodeUplink.takeIf { localWifi?.on != null }
        if (node == nodeUplink && (now == null || nodeMadeOn == now)) return
        if (node == nodeUplink) nodeTurn++
        nodeUplink = node
        nodeMadeOn = now // as it will be; [rebindOnce] says what it was
        rebindNode()
    }

    private fun updateHotspot(network: Network, lp: LinkProperties?) {
        val la = lp?.linkAddresses?.firstOrNull { it.address is Inet4Address } ?: return
        val addr = la.address.hostAddress ?: return
        if (hotspotNetwork == network && hotspotAddr == addr &&
            hotspotPrefixLen == la.prefixLength
        ) return
        hotspotNetwork = network
        hotspotAddr = addr
        hotspotPrefixLen = la.prefixLength
        hotspotStatus = getString(R.string.service_hotspot_joined, addr, HOTSPOT_SSID_SHOWN)
        Log.i(TAG, "FIPS hotspot joined: $addr/${la.prefixLength}; rebinding node")
        stopScanKick()
        updateMulticastLock(currentUnderlying)
        rebindNode()
    }

    private fun clearHotspot(why: String) {
        if (hotspotNetwork == null) return
        hotspotNetwork = null
        hotspotAddr = null
        hotspotPrefixLen = 0
        hotspotStatus = null
        Log.i(TAG, "FIPS hotspot $why; rebinding node")
        updateMulticastLock(currentUnderlying)
        rebindNode()
        // A specifier session is one-shot: the platform never retries it, and
        // re-filing while the SSID is out of range pops the system picker
        // dialog over the app ("searching…") — so tear the dead request down
        // and let the scan watcher file a fresh one the next time a "!FIPS"
        // beacon is actually visible (kicking scans, since the system barely
        // scans on its own while connected). The suggestion path needs
        // nothing: the platform auto-rejoins suggestions on its own.
        teardownSpecifierRequest()
        if (hasFineLocation() && Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            startScanKick()
        }
    }

    /** Unregister the specifier request/callback (not the suggestion). */
    private fun teardownSpecifierRequest() {
        hotspotCallback?.let { cb ->
            try {
                connectivity?.unregisterNetworkCallback(cb)
            } catch (e: Exception) {
                Log.w(TAG, "hotspot specifier unregister failed", e)
            }
        }
        hotspotCallback = null
    }

    /** Full hotspot teardown: specifier, watchers, suggestion, state. */
    private fun stopHotspot() {
        SellStore.onSession = null
        localWifi?.stop()
        localWifi = null
        secondWifi = null
        soldOnLocal = false
        SellStore.unbound = false
        nodeUplink = null
        nodeMadeOn = null
        nodeConfig = null
        if (boundTo != null) {
            connectivity?.bindProcessToNetwork(null)
            boundTo = null
        }
        teardownSpecifierRequest()
        wifiWatcher?.let { cb ->
            try {
                connectivity?.unregisterNetworkCallback(cb)
            } catch (e: Exception) {
                Log.w(TAG, "wifi watcher unregister failed", e)
            }
        }
        wifiWatcher = null
        scanWatcher?.let { cb ->
            try {
                applicationContext.getSystemService(WifiManager::class.java)
                    ?.unregisterScanResultsCallback(cb)
            } catch (e: Exception) {
                Log.w(TAG, "scan watcher unregister failed", e)
            }
        }
        scanWatcher = null
        // Withdraw the suggestion so the phone doesn't keep auto-joining an
        // internet-less network while the mesh isn't even running.
        removeHotspotSuggestion()
        stopScanKick()
        hotspotNetwork = null
        hotspotAddr = null
        hotspotPrefixLen = 0
        hotspotStatus = null
    }

    /** The stored mesh-app selection, as an immutable copy (never this app). */
    private fun currentMeshApps(): Set<String> = AppPickerActivity.storedMeshApps(this)

    /** Build and establish the TUN. `ipv6Clearnet` decides whether `::/0` is claimed. */
    private fun establishTunnel(
        address: String,
        inner: String,
        ipv6Clearnet: Boolean,
    ): ParcelFileDescriptor? {
        val meshApps = currentMeshApps()
        // Logged so a "my app is not captured" report can be settled from
        // logcat alone: this is the set the tunnel is built from, whatever
        // the picker or the Overview card shows (issue #26).
        if (meshApps.isEmpty()) {
            Log.i(TAG, "mesh apps: none selected; capturing only $packageName")
        } else {
            Log.i(TAG, "mesh apps: ${meshApps.sorted()}")
        }
        return try {
            val builder = Builder()
                .setSession("fips2go")
                .setMtu(MESH_MTU)
                .addAddress(address, 128)          // mesh IPv6 address
                .addAddress(inner, 32)             // IPv4 source: the inner address
                .addRoute("fd00::", 8)             // the mesh

            // Per-app split tunnel: only the chosen apps are captured; every
            // other app keeps the normal network untouched.
            var allowed = 0
            for (pkg in meshApps) {
                // Never this app: captured with the default route, the
                // node's own underlay sockets (most of which are not
                // protect()ed) would enter its tunnel. `storedMeshApps`
                // already leaves it out; this is where it must hold.
                if (pkg == packageName) continue
                try {
                    builder.addAllowedApplication(pkg)
                    allowed++
                } catch (e: PackageManager.NameNotFoundException) {
                    Log.w(TAG, "mesh app not installed, skipping: $pkg")
                }
            }
            // A builder with NO allowed application is a whole-device VPN.
            // That used to be reachable: select one app, uninstall it, connect
            // — the only entry was skipped above and every app on the phone
            // was captured. Count what was actually added, not what is stored.
            val selfOnly = allowed == 0
            if (selfOnly) {
                builder.addAllowedApplication(packageName)
                // So that this app, alone in its tunnel, may bind itself to
                // the uplink ([bindToUplink]).
                builder.allowBypass()
            }

            if (selfOnly) {
                // Nothing but fips2go is captured, so claim nothing but the
                // mesh prefix: no default route and no DNS server. This case
                // was meant to be a no-op and was not. With the default route
                // and the sentinel DNS claimed, the app's OWN lookups and relay
                // sockets went into the tunnel — and during node start nothing
                // serves it yet (the pump, its DNS proxy and the forwarder only
                // come up once start returns). Node start dials the bootstrap
                // peer by hostname, so it sat in the resolver's ~10 s timeout,
                // the first handshake failed, and the retry took ~15 s more:
                // up to 25 s to a first link on a fresh install, which is
                // exactly when nobody has picked an app yet. Selecting an app
                // rebuilds the tunnel (tunnelMeshApps differs) with the routes
                // below.
                Log.i(TAG, "no mesh apps: tunnel carries the mesh prefix only")
            } else {
                // Capture everything for the selected apps: fd00::/8 goes to
                // the mesh, the rest reaches the userspace forwarder which
                // sends it out on protected sockets.
                builder.addRoute("0.0.0.0", 0)
                // DNS server = the fd00::/8 sentinel the pump intercepts (NOT
                // our own tun /128, which the kernel would deliver locally).
                builder.addDnsServer(FipsNative.dnsServer())
                // `::/0` only when the underlay can deliver it (see class doc),
                // or always with an exit node selected ([wantIpv6Route]).
                if (ipv6Clearnet) {
                    builder.addRoute("::", 0)
                } else {
                    // Keep the resolver asking AAAA: netd emulates AI_ADDRCONFIG
                    // with a UDP connect() probe to 2000:: and skips AAAA queries
                    // entirely when it fails — which kills `.fips` (AAAA-only
                    // names). A /128 to the probe address flips that check while
                    // claiming no real destination, so apps' global-IPv6 connects
                    // still fail fast and fall back to IPv4.
                    builder.addRoute("2000::", 128)
                    // Chromium (WebView, so most browsers) runs its OWN AAAA
                    // gate above netd: a UDP connect() probe to Google DNS,
                    // cached 60 s. Without this route, `.fips` browsing dies
                    // exactly one minute after landing on a v4-only underlay.
                    // connect() alone sends no packets; an app genuinely
                    // dialing this address gets captured and dropped, which
                    // IPv6-capable apps treat as any unreachable v6 route.
                    builder.addRoute("2001:4860:4860::8888", 128)
                }
            }
            // Recorded only for a tunnel that actually came up, so a failed
            // establish leaves the comparison pointing at the live one.
            builder.establish()?.also { tunnelMeshApps = meshApps }
        } catch (e: Exception) {
            Log.e(TAG, "establish failed", e)
            null
        }
    }

    /**
     * Whether the tunnel claims `::/0`. On the phone's own connection that
     * follows the underlay ([hasIpv6Internet], see the class doc). With an exit
     * node selected it is always claimed: the shim answers IPv6 internet
     * traffic with an immediate ICMPv6 "administratively prohibited" (only
     * IPv4 goes through an exit), so apps fall back to IPv4 at once — and no
     * IPv6 destination can leave around the exit through the phone.
     */
    private fun wantIpv6Route(network: Network?): Boolean =
        // A private session: nor around a session that has no exit.
        privateSession || ConfigStore.selectedExit(this) != null || hasIpv6Internet(network)

    /**
     * True when `network` has usable IPv6 internet: an IPv6 default route and
     * a global unicast address. Wi-Fi with SLAAC addresses but no default
     * route (expired RA) is common — addresses alone are not enough.
     */
    private fun hasIpv6Internet(network: Network?): Boolean {
        if (network == null) return false
        val lp = connectivity?.getLinkProperties(network) ?: return false
        val hasDefaultRoute = lp.routes.any { r ->
            r.destination.prefixLength == 0 && r.destination.address is Inet6Address
        }
        if (!hasDefaultRoute) return false
        return lp.linkAddresses.any { la ->
            val a = la.address
            a is Inet6Address && !a.isLinkLocalAddress && !a.isLoopbackAddress &&
                (a.address[0].toInt() and 0xfe) != 0xfc // exclude ULA (fc00::/7)
        }
    }

    private val availableNetworks = LinkedHashSet<Network>()

    /** The last Internet flag told to the public-names resolver, if any. */
    @Volatile private var namesOnline: Boolean? = null

    /**
     * The candidate networks with their capabilities, one binder call each:
     * both the egress choice and the Internet flag are read off this.
     */
    private fun candidateNetworks(): List<Pair<Network, NetworkCapabilities?>> {
        val cm = connectivity ?: return emptyList()
        val snapshot = synchronized(availableNetworks) { availableNetworks.toList() }
        // Never egress internet via "!FIPS", nor the Wi-Fi sold on.
        return snapshot.filter { it != hotspotNetwork && it != localWifi?.on?.network }
            .map { it to cm.getNetworkCapabilities(it) }
    }

    /**
     * Whether any candidate network is validated: Android's captive-portal
     * check passed, so legacy DNS and public relays are reachable. A network
     * that merely has the INTERNET capability may be a Wi-Fi whose router
     * blocks us (seen on the test phone: the resolver then waited out every
     * TXT timeout). Before the callback has delivered anything — right after
     * connect — the OS's default network answers instead. Only the resolver
     * gets this; the node's own routing is untouched.
     */
    private fun internetValidated(candidates: List<Pair<Network, NetworkCapabilities?>>): Boolean {
        if (synchronized(availableNetworks) { availableNetworks.isEmpty() }) {
            val cm = connectivity ?: return false
            return cm.activeNetwork?.let { cm.getNetworkCapabilities(it) }
                ?.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED) == true
        }
        return candidates.any {
            it.second?.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED) == true
        }
    }

    /** Tell the resolver when the Internet flag changed (or on `force`). */
    private fun pushNamesOnline(
        candidates: List<Pair<Network, NetworkCapabilities?>> = candidateNetworks(),
        force: Boolean = false,
    ) {
        val now = internetValidated(candidates)
        if (force || namesOnline != now) {
            namesOnline = now
            Log.i(TAG, "public names: internet ${if (now) "validated" else "not validated"}")
            FipsNative.namesOnline(now)
        }
    }

    /**
     * Watch the underlying (non-VPN) internet networks. On a switch
     * (Wi-Fi ↔ cellular) the node's UDP socket keeps a stale binding and the
     * mesh black-holes, so we update the tunnel's underlying network and ask
     * the engine to rebuild on the same fd (fresh, re-protected socket).
     *
     * `registerSystemDefaultNetworkCallback` would name the exact default, but
     * it's a `@SystemApi` gated on `NETWORK_SETTINGS`. Instead we track all
     * non-VPN internet networks (the request excludes VPN by default) and pick
     * a preferred one (Wi-Fi > Ethernet > cellular) — the same approach other
     * VPN apps use.
     */
    private fun registerNetworkMonitoring() {
        val cm = getSystemService(ConnectivityManager::class.java) ?: return
        connectivity = cm
        val cb = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) {
                synchronized(availableNetworks) { availableNetworks.add(network) }
                updateUnderlying()
            }
            override fun onLost(network: Network) {
                synchronized(availableNetworks) { availableNetworks.remove(network) }
                updateUnderlying()
            }
            override fun onLinkPropertiesChanged(network: Network, lp: LinkProperties) {
                // IPv6 can appear (late RA after Wi-Fi connect) or vanish on
                // the same network — re-evaluate the `::/0` decision.
                updateUnderlying()
            }
            override fun onCapabilitiesChanged(network: Network, caps: NetworkCapabilities) {
                // Validation (NET_CAPABILITY_VALIDATED) arrives here — the
                // moment the system actually moves its default network during
                // a hand-over. Cheap when nothing relevant changed:
                // onUnderlyingNetwork only rebinds on an IPv6-route flip.
                updateUnderlying()
            }
        }
        networkCallback = cb
        val req = NetworkRequest.Builder()
            .addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
            .build()
        try {
            cm.registerNetworkCallback(req, cb, Handler(Looper.getMainLooper()))
        } catch (e: Exception) {
            Log.w(TAG, "registerNetworkCallback failed", e)
        }
    }

    /**
     * The non-VPN network we should egress on. Validated networks beat
     * unvalidated ones (a dying Wi-Fi keeps its transport for 10–30 s after it
     * stops passing traffic, while the OS default has already moved to the
     * validated cellular network — follow the OS), then Wi-Fi > Ethernet >
     * cellular.
     */
    private fun preferredUnderlying(
        candidates: List<Pair<Network, NetworkCapabilities?>> = candidateNetworks(),
    ): Network? {
        return candidates.maxByOrNull { (_, caps) ->
            caps ?: return@maxByOrNull 0
            val transport = when {
                caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) -> 3
                caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET) -> 2
                caps.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) -> 1
                else -> 0
            }
            val validated =
                caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED)
            if (validated) transport + 4 else transport
        }?.first
    }

    private fun updateUnderlying() {
        // One pass over the candidates serves both: validation flips
        // without the preferred network changing (a Wi-Fi losing its
        // Internet keeps its transport), so the flag comes first.
        val candidates = candidateNetworks()
        pushNamesOnline(candidates)
        val network = preferredUnderlying(candidates)
        if (network != null) {
            giveNat64(network)
            onUnderlyingNetwork(network)
        }
        // With none too: the app is not to stay bound to one that is gone.
        bindToUplink()
    }

    /**
     * Selling, where the build has it, refuses the uplink's NAT64 prefix
     * (a carrier's private IPv4 hosts behind it) as Android has it too,
     * not only as the phone's resolvers synthesize it: given again as it
     * changes.
     */
    private fun giveNat64(network: Network) {
        if (!SellStore.built || Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return
        val prefix = connectivity?.getLinkProperties(network)?.nat64Prefix?.toString().orEmpty()
        if (prefix == nat64Given) return
        nat64Given = prefix
        Log.i(TAG, "selling: the uplink's NAT64 prefix ${prefix.ifEmpty { "none" }}")
        SellStore.nat64(listOfNotNull(prefix.ifEmpty { null }))
    }

    private fun onUnderlyingNetwork(network: Network) {
        val previous = currentUnderlying
        // Point the tunnel's accounting/routing at the new underlying network
        // (skip the binder call on the frequent no-change capability ticks).
        if (previous != network) {
            try {
                setUnderlyingNetworks(arrayOf(network))
            } catch (e: Exception) {
                Log.w(TAG, "setUnderlyingNetworks failed", e)
            }
        }
        currentUnderlying = network
        updateMulticastLock(network)
        val wantIpv6 = wantIpv6Route(network)
        // The node itself is NOT restarted for a plain underlying-network
        // change any more. Its underlay sockets are protected wildcard
        // sockets, which the kernel routes per packet over whatever the
        // system default network is now, and fips's medium-change detector
        // (node.netmon.*, on by default since the v0.5.1+ pin) notices the
        // moved source address and heartbeats the affected peers at once so
        // the far side re-pins — sessions, tree position and routes survive
        // the hand-over. The restart that used to live here (~1–2 s of mesh
        // outage plus a full re-handshake, see PHASE3-NOTES.md) papered over
        // a peer-side bug that fips fixed in the same series: a peer kept
        // sending through a connect()-ed socket pinned to our old address.
        // Peers on older fips builds still show that black hole until their
        // link-dead timeout; the fix for them is upgrading, not restarting
        // here. FipsNative.networkHint() below wakes the detector at once,
        // since its kernel event source is refused inside the app sandbox. What still needs a rebind: the `::/0` route decision flipping
        // (the tunnel must be re-established on a new fd) and the FIPS
        // Hotspot joining or leaving (a transport is added or removed —
        // onHotspotJoined/onHotspotLost call rebindNode themselves).
        when {
            previous == null -> {
                Log.i(TAG, "baseline underlying network: $network, ipv6=$wantIpv6")
                // The tunnel was established from `activeNetwork` before the
                // callback baseline; fix the routes if that guess was wrong.
                if (wantIpv6 != tunnelHasIpv6Clearnet) rebindNode()
            }
            wantIpv6 != tunnelHasIpv6Clearnet -> {
                Log.i(
                    TAG,
                    "underlying network $previous -> $network flipped ipv6 to $wantIpv6; rebinding node"
                )
                rebindNode()
            }
            previous != network -> {
                Log.i(
                    TAG,
                    "underlying network changed $previous -> $network (ipv6=$wantIpv6); node keeps running, netmon re-pins peers"
                )
                // The detector's kernel event source is denied to apps, so
                // without this it would notice at its next 5 s poll; we know
                // the moment, so say so. A hand-over burst yields several
                // pokes; they coalesce on the node side.
                FipsNative.networkHint()
            }
            else -> {} // capability/link tick on the same network, same routes
        }
    }

    /**
     * Request a rebind: needed when the tunnel must be re-established on a
     * new fd (the `::/0` route decision flipped; the node keeps running and
     * the shim moves its pump onto the new tunnel) or the transport set
     * changed (FIPS Hotspot joined/left; the node restarts) — never for a
     * plain underlying-network switch, which the node absorbs on its own
     * (see onUnderlyingNetwork). A rebind takes seconds while a hand-over emits
     * callbacks for many more, so requests are queued on [rebindRequested]
     * and served by a single worker that re-checks after every pass — the
     * last callback in a burst always results in a rebind against final
     * network state (the old drop-when-busy guard lost it, leaving the node
     * bound to a dead network until a manual reconnect).
     */
    private fun rebindNode() {
        rebindRequested.set(true)
        if (!rebinding.compareAndSet(false, true)) {
            Log.i(TAG, "rebind in flight; request queued")
            return
        }
        thread(name = "fips-rebind") {
            try {
                while (true) {
                    if (rebindRequested.get()) {
                        // Let the callback burst settle; everything that
                        // arrived up to here is covered by this pass.
                        Thread.sleep(REBIND_SETTLE_MS)
                        rebindRequested.set(false)
                        rebindOnce()
                        continue
                    }
                    rebinding.set(false)
                    // Close the race with a request that arrived after the
                    // check above but before we released the worker slot.
                    if (rebindRequested.get() && rebinding.compareAndSet(false, true)) continue
                    return@thread
                }
            } catch (t: Throwable) {
                Log.e(TAG, "rebind worker died", t)
                rebinding.set(false)
            }
        }
    }

    /**
     * One rebind pass. When the IPv6-clearnet decision no longer matches the
     * tunnel's routes, or the mesh-app selection no longer matches its allowed
     * apps, establish a replacement tunnel first (Android tears the old session
     * down when the new one comes up) and move the engine onto the fresh fd.
     */
    private fun rebindOnce() {
        // A pass can be queued (REBIND_SETTLE_MS) or running when the user
        // disconnects. shutdown() leaves tunFd set until its thread has
        // stopped the engine, so without this a late pass could establish a
        // replacement tunnel — the VPN coming back after Disconnect.
        if (!tunnelActive) return
        // The setting or its permissions may have changed since connect.
        syncBle()
        // Regenerate the config so the rebuilt node reflects current
        // per-network state (the FIPS Hotspot transport overlay). The nsec
        // is re-decrypted from the Keystore — it must not linger in a field —
        // and never made anew here: the node runs on the one it started
        // with, so a Keystore that fails now keeps the previous config.
        val config = try {
            // A session ended or begun meanwhile is for the next connect.
            if (SessionStore.active(this) != privateSession) throw IllegalStateException("another session's key")
            val nsec = (if (privateSession) SessionStore.nsec(this) else IdentityStore.current(this))
                ?: throw IllegalStateException("the identity could not be read")
            val second = wantedSecondWifi()
            ConfigStore.buildConfigJson(this, nsec, second?.addr, second?.prefixLen ?: 0, second?.local == true, second?.network?.networkHandle, nodeUplink?.let { "${it.networkHandle}/$nodeTurn" }, privateSession)
                .also { secondWifi = second }
        } catch (e: Exception) {
            Log.e(TAG, "config rebuild failed; rebinding with previous config", e)
            ""
        }
        if (config.isNotEmpty() && config != nodeConfig) {
            nodeConfig = config
            nodeMadeOn = boundTo
        }
        val wantIpv6 = wantIpv6Route(currentUnderlying)
        // A replacement tunnel is needed when its routes are wrong (IPv6
        // decision flipped) or its allowed-app list is (selection changed).
        // Only ever REPLACE a tunnel: while the first connect is still
        // establishing (tunFd null) it reads the current selection itself.
        val appsChanged = tunFd != null && currentMeshApps() != tunnelMeshApps
        if (wantIpv6 != tunnelHasIpv6Clearnet || appsChanged) {
            val address = meshAddress ?: return
            val inner = meshInner ?: return
            Log.i(TAG, "re-establishing tunnel, ipv6Clearnet=$wantIpv6 appsChanged=$appsChanged")
            val fresh = establishTunnel(address, inner, wantIpv6)
            if (fresh == null) {
                Log.e(TAG, "re-establish failed; keeping old tunnel")
                return
            }
            if (!tunnelActive) {
                // Disconnected while establish() ran: do not adopt it.
                fresh.close()
                return
            }
            val old = tunFd
            tunFd = fresh
            tunnelHasIpv6Clearnet = wantIpv6
            FipsNative.onNetworkChanged(fresh.fd, config)
            old?.close()
        } else {
            val fd = tunFd?.fd ?: return
            FipsNative.onNetworkChanged(fd, config)
        }
    }

    private fun unregisterNetworkMonitoring() {
        networkCallback?.let { cb ->
            try {
                connectivity?.unregisterNetworkCallback(cb)
            } catch (e: Exception) {
                Log.w(TAG, "unregisterNetworkCallback failed", e)
            }
        }
        networkCallback = null
        currentUnderlying = null
        synchronized(availableNetworks) { availableNetworks.clear() }
    }

    private fun shutdown() {
        markTunnel(false)
        connectQueued.set(false) // a Disconnect outranks a connect still waiting
        connectAttempt.incrementAndGet() // cancels a connect still in flight
        rebindAfterConnect.set(false)
        // One teardown at a time; a second request is served by the first.
        if (!stopping.compareAndSet(false, true)) return
        tearingDown = true
        HostsSync.onDisconnected()
        sellKeeper.stop()
        if (SellStore.built && (SellStore.session(this) != null || SellStore.ending(this))) {
            // Selling first, while the hotspot it is announced on is still
            // up: its pause takes the advert away with a goodbye there.
            // Nothing is rebuilt meanwhile: tunnelActive is off. Or one that
            // is over still collects what it was paid, over the uplink.
            thread(name = "fips-disconnect") {
                sellKeeper.halt()
                mainHandler.post { tearDown() }
            }
        } else {
            tearDown()
        }
    }

    /**
     * The rest of [shutdown], on the main thread: the networks, then the
     * engine and the tunnel. Nothing, where the service was destroyed in
     * the meantime: onDestroy took all of it down.
     */
    private fun tearDown() {
        if (destroyed) return
        stopHotspot()
        stopBle()
        unregisterNetworkMonitoring()
        releaseMulticastLock()
        // Take THIS session's fd now. The thread below runs for seconds, and
        // reading the field at the end is how it came to close a newer
        // tunnel's fd instead of its own.
        val fd = tunFd
        tunFd = null
        thread(name = "fips-disconnect") {
            FipsNative.stop()
            fd?.close()
            mainHandler.post { finishShutdown() }
        }
    }

    /**
     * Main thread, once the engine is down and the tunnel closed: either stop
     * the service, or — if a connect arrived meanwhile — serve it now, on the
     * same service instance, with nothing of the old session left to race it.
     */
    private fun finishShutdown() {
        // Destroyed meanwhile: no connect is served on a service that is gone.
        if (destroyed) return
        stopping.set(false)
        tearingDown = false
        if (connectQueued.getAndSet(false)) {
            val id = identity()
            if (id != null) {
                Log.i(TAG, "shutdown complete; serving the queued connect")
                beginConnect(id)
                return
            }
            markTunnel(false)
        }
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelf()
    }

    override fun onDestroy() {
        destroyed = true
        markTunnel(false)
        HostsSync.onDisconnected()
        sellKeeper.stop()
        // Before the hotspot goes, as in shutdown(); halted already where a
        // disconnect came first, and on the main thread, so not waited for
        // long.
        sellKeeper.halt(DESTROY_HALT_WAIT_S)
        stopHotspot()
        stopBle()
        unregisterNetworkMonitoring()
        releaseMulticastLock()
        sellKeeper.close()
        FipsNative.stop()
        tunFd?.close()
        tunFd = null
        tearingDown = false
        super.onDestroy()
    }

    override fun onRevoke() {
        // Another VPN took over or the user disabled us from settings. It
        // may be told on another thread; all of this is the main one's.
        mainHandler.post {
            if (destroyed) return@post
            shutdown()
            super.onRevoke()
        }
    }

    /** The foreground notification: its text is how selling stands, or this phone's mesh address. */
    private fun notification(address: String): Notification {
        val contentIntent = PendingIntent.getActivity(
            this, 0,
            Intent(this, MainActivity::class.java),
            PendingIntent.FLAG_IMMUTABLE
        )
        return Notification.Builder(this, CHANNEL_ID)
            .setContentTitle(getString(R.string.service_notification_title))
            .setContentText(sellLine ?: address)
            .setSmallIcon(android.R.drawable.ic_lock_lock)
            .setContentIntent(contentIntent)
            .setOngoing(true)
            .build()
    }

    /** Selling's state ([SellKeeper]), into the notification where it changed it. */
    private fun showSelling(status: JSONObject?) {
        syncLocalWifi()
        val line = status?.let { SellStore.line(this, it) }
        if (line == sellLine) return
        sellLine = line
        if (!tunnelActive) return
        getSystemService(NotificationManager::class.java)
            .notify(NOTIFICATION_ID, notification(meshAddress.orEmpty()))
    }

    /** Whether this service runs as one that may know the location, and so a Wi-Fi's name, with the app closed. */
    @Volatile private var typedAsLocation = false
    private var typingFailed = false

    /**
     * Where location was granted only after the phone connected, become such
     * a service now: without, the Wi-Fi sold on comes back with no name and
     * is not known again. Android allows it while the app is in front, so
     * this is tried until it does.
     */
    private fun typeAsLocation() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.UPSIDE_DOWN_CAKE) return
        if (typedAsLocation || !tunnelActive || !hasFineLocation()) return
        try {
            startForegroundWithNotification(meshAddress.orEmpty())
        } catch (e: Exception) {
            if (!typingFailed) Log.w(TAG, "the service may not know the location yet", e)
            typingFailed = true
        }
    }

    private fun startForegroundWithNotification(address: String) {
        val manager = getSystemService(NotificationManager::class.java)
        manager.createNotificationChannel(
            NotificationChannel(CHANNEL_ID, getString(R.string.service_channel_name), NotificationManager.IMPORTANCE_LOW)
        )
        val notification = notification(address)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            // The `location` type lets the hotspot Wi-Fi watcher read SSIDs
            // (location-gated) while we run as a service; only legal to
            // declare at startForeground when the permission is granted.
            var types = ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE
            if (hasFineLocation()) {
                types = types or ServiceInfo.FOREGROUND_SERVICE_TYPE_LOCATION
            }
            startForeground(NOTIFICATION_ID, notification, types)
            typedAsLocation = types and ServiceInfo.FOREGROUND_SERVICE_TYPE_LOCATION != 0
        } else {
            startForeground(NOTIFICATION_ID, notification)
        }
    }
}
