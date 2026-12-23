package org.fips.android

import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.net.wifi.WifiInfo
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.util.Log
import java.net.Inet4Address

/**
 * The phone's own Wi-Fi where that has no internet, to sell on
 * (`docs/selling-internet.md`, *Networks*). Run by [FipsVpnService] while
 * the node runs, in a build that sells. It watches the phone's Wi-Fi
 * networks and tells which is one ([seen]); while a session sells there
 * ([follow]), it is the node's second one ([on]) and is asked for, as
 * Android lets go of a Wi-Fi without internet once mobile data is there;
 * and so is mobile data, which it lets go of where the owner chose to stay
 * on that Wi-Fi all the same.
 * [changed] is called as [on] changes. All of it on the main thread.
 *
 * A Wi-Fi counts once Android has not found the internet behind it for
 * [SETTLE_MS]: every Wi-Fi is without at first. One that has it is the
 * phone's uplink, not a network to sell on.
 */
internal class LocalWifi(
    private val cm: ConnectivityManager,
    /** The FIPS Hotspot's network, which is not one of these. */
    private val hotspot: () -> Network?,
    private val changed: () -> Unit,
) {
    /**
     * A Wi-Fi without internet: the phone's address there, its name where
     * Android tells it, and whether it had internet before ([lost]): one at
     * home whose line is down, say.
     */
    data class On(val network: Network, val addr: String, val prefixLen: Int, val ssid: String?, val lost: Boolean)

    /** What is known of a network: since when it has no internet, null while it has. */
    private class Known {
        var offlineSince: Long? = null
        var lost = false
        /** Taken for the Wi-Fi sold on, come back ([isBack]): it need not settle, for good. */
        var back = false
        /** The FIPS Hotspot's, left or not ([exclude]). */
        var hotspot = false
        var ssid: String? = null
        var link: LinkProperties? = null
    }

    private val handler = Handler(Looper.getMainLooper())
    private val look = Runnable { look() }
    private val known = LinkedHashMap<Network, Known>()
    private var watcher: ConnectivityManager.NetworkCallback? = null
    /** The requests that keep the Wi-Fi and mobile data up; what comes of them the watchers see. */
    private var wifiHolder: ConnectivityManager.NetworkCallback? = null
    private var mobileHolder: ConnectivityManager.NetworkCallback? = null
    private var following = false
    private var wanted: String? = null

    /** The Wi-Fi sold on that the phone was cut off from last, and when. */
    private var left: On? = null
    private var leftAt = 0L

    /** The Wi-Fi a session sells on, while the phone is on it. */
    @Volatile var on: On? = null
        private set

    fun start() {
        if (watcher != null) return
        // Its name, where the app may know it (Android 12, with location).
        val cb = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            object : Watcher(FLAG_INCLUDE_LOCATION_INFO) {}
        } else {
            object : Watcher() {}
        }
        watcher = cb
        try {
            cm.registerNetworkCallback(request(), cb, handler)
        } catch (e: Exception) {
            Log.w(TAG, "local Wi-Fi watcher registration failed", e)
            watcher = null
        }
    }

    fun stop() {
        handler.removeCallbacks(look)
        watcher?.let { cb -> runCatching { cm.unregisterNetworkCallback(cb) } }
        watcher = null
        keepUp(wifi = false, mobile = false)
        known.clear()
        following = false
        left = null
        on = null
        seen = null
    }

    /** Whether a session sells on such a Wi-Fi, and its name ([ssid]) where it was known as it began: only that one then. [mobile]: whether mobile data is kept up for it. */
    fun follow(follow: Boolean, ssid: String?, mobile: Boolean) {
        if (watcher == null) return
        keepUp(follow, follow && mobile)
        if (follow == following && ssid == wanted) return
        following = follow
        wanted = ssid
        look()
    }

    /** Ask for the Wi-Fi and for mobile data, or let go of them: each by itself, so that one never drops with the other. */
    private fun keepUp(wifi: Boolean, mobile: Boolean) {
        wifiHolder = held(wifiHolder, wifi) { request() }
        // Not for one that does not roam: Android refuses to be asked for that.
        mobileHolder = held(mobileHolder, mobile) {
            NetworkRequest.Builder()
                .addTransportType(NetworkCapabilities.TRANSPORT_CELLULAR)
                .addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
                .build()
        }
    }

    private fun held(
        now: ConnectivityManager.NetworkCallback?,
        want: Boolean,
        request: () -> NetworkRequest,
    ): ConnectivityManager.NetworkCallback? {
        if (want == (now != null)) return now
        if (now != null) {
            runCatching { cm.unregisterNetworkCallback(now) }
            return null
        }
        val cb = object : ConnectivityManager.NetworkCallback() {}
        return try {
            cm.requestNetwork(request(), cb, handler)
            cb
        } catch (e: Exception) {
            Log.w(TAG, "a network to sell with could not be asked for", e)
            null
        }
    }

    /**
     * [network] is the FIPS Hotspot's, and none to sell on while the phone
     * leaves it either: before Android 12 its name does not say so.
     */
    fun exclude(network: Network) {
        known[network]?.hotspot = true
    }

    /** Any Wi-Fi, with internet or without. */
    private fun request() = NetworkRequest.Builder()
        .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
        .removeCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
        .build()

    private open inner class Watcher : ConnectivityManager.NetworkCallback {
        constructor() : super()
        @androidx.annotation.RequiresApi(Build.VERSION_CODES.S)
        constructor(flags: Int) : super(flags)

        override fun onCapabilitiesChanged(network: Network, caps: NetworkCapabilities) {
            val it = known.getOrPut(network) { Known() }
            val validated = caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED)
            if (validated) {
                it.lost = true
                it.back = false
            }
            it.offlineSince = if (validated) null else it.offlineSince ?: SystemClock.elapsedRealtime()
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                (caps.transportInfo as? WifiInfo)?.ssid?.removeSurrounding("\"")
                    ?.takeIf { name -> name.isNotEmpty() && name != UNKNOWN }
                    ?.let { name -> it.ssid = name }
            }
            // By name too: joined again while the line is down, it is another network.
            it.ssid?.let { name ->
                if (validated && name !in onlineNames) onlineNames = onlineNames + name
                if (name in onlineNames) it.lost = true
            }
            look()
        }

        override fun onLinkPropertiesChanged(network: Network, lp: LinkProperties) {
            known.getOrPut(network) { Known() }.link = lp
            look()
        }

        override fun onLost(network: Network) {
            known.remove(network)
            look()
        }
    }

    /** Look which Wi-Fi is one now, and again once one that is not yet may be. */
    private fun look() {
        handler.removeCallbacks(look)
        if (watcher == null) return
        val now = SystemClock.elapsedRealtime()
        // First of all: the network it came back as may be known already.
        on?.takeIf { it.network !in known && it.network != left?.network }?.let { gone ->
            left = gone
            leftAt = now
        }
        val offline = known.filter { (network, it) ->
            it.offlineSince != null && !it.hotspot && network != hotspot() && it.ssid != FipsVpnService.HOTSPOT_SSID
        }
        offline.values.forEach { if (!it.back && isBack(it, now)) it.back = true }
        val (settled, fresh) = offline.entries.partition { now - it.value.offlineSince!! >= SETTLE_MS || it.value.back }
        fresh.minOfOrNull { it.value.offlineSince!! + SETTLE_MS - now }?.let { handler.postDelayed(look, it) }
        val found = settled.mapNotNull { (network, it) ->
            val la = it.link?.linkAddresses?.firstOrNull { la -> la.address is Inet4Address } ?: return@mapNotNull null
            On(network, la.address.hostAddress ?: return@mapNotNull null, la.prefixLength, it.ssid, it.lost)
        }
        seen = found.firstOrNull()
        val fits = { it: On -> wanted == null || it.ssid == wanted }
        // One just lost is held a while: back by then, the node starts again
        // once, on the network it came back as, and not once without it too.
        val held = on?.takeIf { it.network == left?.network && now - leftAt < HOLD_MS && fits(it) }
        if (held != null) handler.postDelayed(look, leftAt + HOLD_MS - now)
        // The one sold on while it is there, not another seen before it.
        val next = if (following) found.firstOrNull { it.network == on?.network && fits(it) } ?: found.firstOrNull(fits) ?: held else null
        // Its name alone, told late, changes nothing for the node.
        val same = next?.copy(ssid = null, lost = false) == on?.copy(ssid = null, lost = false)
        on = next
        if (!same) {
            Log.i(TAG, "local Wi-Fi to sell on: ${next?.let { "${it.addr}/${it.prefixLen}" } ?: "none"}")
            changed()
        }
    }

    /**
     * Whether [it] is the Wi-Fi sold on until a moment ago, which the phone
     * dropped and joined again: it need not settle, so that a Wi-Fi gone for
     * a second or two pauses nothing. By its name, or where Android tells
     * none by the phone's address there.
     */
    private fun isBack(it: Known, now: Long): Boolean {
        val gone = left?.takeIf { now - leftAt < BACK_MS } ?: return false
        if (gone.ssid != null || it.ssid != null) return gone.ssid == it.ssid
        return it.link?.linkAddresses?.any { la ->
            la.address.hostAddress == gone.addr && la.prefixLength == gone.prefixLen
        } == true
    }

    companion object {
        private const val TAG = "LocalWifi"
        private const val BACK_MS = 60_000L
        /** Within the 10 s a reason to pause holds before it does (`HELD_FOR`). */
        private const val HOLD_MS = 5_000L
        private const val SETTLE_MS = 10_000L
        /** What Android calls a Wi-Fi whose name it does not tell. */
        private const val UNKNOWN = "<unknown ssid>"

        /** UI-visible: the Wi-Fi without internet the phone is on, sold on or not. */
        @Volatile var seen: On? = null
            private set

        /** The names of the Wi-Fi networks seen with internet since the app started. */
        @Volatile var onlineNames: Set<String> = emptySet()
            private set
    }
}
