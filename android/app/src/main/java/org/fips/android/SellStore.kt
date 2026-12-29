package org.fips.android

import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.os.BatteryManager
import android.os.Build
import android.os.PowerManager
import android.telephony.SubscriptionManager
import android.telephony.TelephonyManager
import android.util.Log
import org.json.JSONArray
import org.json.JSONObject
import java.io.File

/**
 * Selling internet on a local network (`docs/selling-internet.md`; the
 * shim's `sell` feature, a default one): the session the owner
 * started, kept so that it goes on after the app or the node was stopped in
 * it, and the answers [SellActivity] offers again.
 *
 * A session is what `FipsNative.sell("start", …)` was given; it is kept
 * from its start until it is stopped by hand or is over. Started again with
 * the same end, the shim goes on with it (what it carried, its packages).
 */
object SellStore {
    private const val TAG = "SellStore"
    private const val PREFS = "sell"
    /** The session under way: what it was started with. */
    private const val KEY_SESSION = "session"
    /** A session on a local Wi-Fi that is over, while what it was paid by channel is collected ([onUplink]). */
    private const val KEY_ENDED = "ended"
    /** What the Sell screen was last given. */
    private const val KEY_LAST = "last"
    /** The owner confirmed, once, what selling means for them. */
    private const val KEY_CONFIRMED = "confirmed"
    /** Why the shim refused a start because no node runs. */
    private const val NO_NODE = "the node is not running"
    /** Why the shim refused a start while a [move] is under way. */
    private const val MOVING = "what was earned is being moved to the wallet: try again in a moment"
    /** Why it refused one while what buyers paid by channel is collected. */
    private const val COLLECTING = "what buyers paid by channel is being collected: try again in a moment"
    /** How long after a session's end its channels can still be collected. */
    private const val LATE_S = 86_400L
    /** A mint on this phone itself (a test's, over USB), which alone may be asked over plain HTTP. */
    private val HERE = Regex("http://(127\\.0\\.0\\.1|localhost|\\[::1])([:/].*)?")

    /** The shortest session and the longest, as the shim bounds them. */
    const val LEAST_MINUTES = 15
    const val MOST_MINUTES = 24 * 60
    /** A package's shortest term, as fips-exit bounds it. */
    const val LEAST_PACKAGE_MINUTES = 10

    /** Is there selling in this build at all. */
    val built: Boolean by lazy {
        try {
            JSONObject(FipsNative.features()).optBoolean("sell")
        } catch (e: Throwable) {
            false
        }
    }

    private fun prefs(context: Context) = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    /** Where the payment service keeps what it keeps. */
    fun dir(context: Context) = File(context.filesDir, "sell")

    /** A package: its term, its data and its price. */
    data class Pkg(val minutes: Int, val mb: Long, val sat: Long) {
        val valid get() = minutes in LEAST_PACKAGE_MINUTES..MOST_MINUTES && mb in 1..MOST_MB && sat in 1..MOST_SAT
        /** A row of the form with nothing in it: no package. */
        val empty get() = minutes == 0 && mb == 0L && sat == 0L
        /** As fips-exit's `PACKAGES` writes one: `id:size:sat:term`. */
        fun written() = "${mb}mb-${minutes}m:${mb}MB:$sat:${minutes}m"
        fun json(): JSONObject = JSONObject().put("minutes", minutes).put("mb", mb).put("sat", sat)

        companion object {
            const val MOST_MB = 1_000_000L
            const val MOST_SAT = 100_000_000L
            fun of(o: JSONObject) = Pkg(o.optInt("minutes"), o.optLong("mb"), o.optLong("sat"))
        }
    }

    /** What is offered before the owner changes it: three sizes. */
    val DEFAULT_PACKAGES = listOf(Pkg(30, 100, 100), Pkg(60, 250, 250), Pkg(180, 1000, 1000))
    const val DEFAULT_GB = "2"
    /** The battery level selling pauses below, unless charging, until the owner sets another. */
    const val DEFAULT_BATTERY = 30

    /**
     * What the Sell screen was last given, as it was typed (it is checked
     * when a session is started with it): the end's time of day (null: none
     * was chosen), the data, the packages (every row, an empty one too), the
     * mints, the name, the battery level to pause below (null: left empty),
     * whether mobile data may be sold while roaming, whether to sell on the
     * phone's own Wi-Fi without internet ([LocalWifi]) and not on "!FIPS".
     */
    data class Form(
        val hour: Int?,
        val minute: Int?,
        val gb: String,
        val packages: List<Pkg>,
        val mints: List<String>,
        val name: String,
        val battery: Int? = DEFAULT_BATTERY,
        val roaming: Boolean = false,
        val local: Boolean = false,
    )

    fun last(context: Context): Form? = prefs(context).getString(KEY_LAST, null)?.let { text ->
        runCatching {
            val o = JSONObject(text)
            val packages = o.optJSONArray("packages") ?: JSONArray()
            val mints = o.optJSONArray("mints") ?: JSONArray()
            Form(
                if (o.has("hour")) o.getInt("hour") else null,
                if (o.has("minute")) o.getInt("minute") else null,
                o.optString("gb", DEFAULT_GB),
                (0 until packages.length()).map { Pkg.of(packages.getJSONObject(it)) },
                (0 until mints.length()).map { mints.getString(it) },
                o.optString("name"),
                if (o.has("battery") && o.isNull("battery")) null else o.optInt("battery", DEFAULT_BATTERY),
                o.optBoolean("roaming"),
                o.optBoolean("local"),
            )
        }.getOrNull()
    }

    fun keepLast(context: Context, form: Form) {
        val o = JSONObject()
            .put("hour", form.hour).put("minute", form.minute).put("gb", form.gb)
            .put("packages", JSONArray(form.packages.map { it.json() }))
            .put("mints", JSONArray(form.mints))
            .put("name", form.name)
            .put("battery", form.battery ?: JSONObject.NULL)
            .put("roaming", form.roaming)
            .put("local", form.local)
        prefs(context).edit().putString(KEY_LAST, o.toString()).apply()
    }

    /** Whether [address] can be a mint buyers pay at: one whose money the app's wallet takes too. */
    fun isMint(address: String) = address.startsWith("https://") || HERE.matches(address)

    fun confirmed(context: Context) = prefs(context).getBoolean(KEY_CONFIRMED, false)

    fun confirm(context: Context) = prefs(context).edit().putBoolean(KEY_CONFIRMED, true).apply()

    /**
     * What to sell per GB beyond a package (a top-up): what the dearest
     * package costs per GB, in millisatoshi, so that nothing is cheaper
     * than a package.
     */
    fun pricePerGb(packages: List<Pkg>): Long =
        packages.maxOf { (it.sat * 1_000_000 + it.mb - 1) / it.mb }

    /**
     * What `sell("start")` is given for a session that ends at [until]
     * (unix seconds), as [form] has it, with [bytes] and [packages] read
     * from it. On the phone's own Wi-Fi, that one's name too, where it is
     * known, which is the app's own: it sells on no other then
     * ([LocalWifi.follow]).
     */
    fun params(context: Context, until: Long, bytes: Long, packages: List<Pkg>, form: Form): JSONObject =
        JSONObject()
            .put("dir", dir(context).absolutePath)
            .put("until", until)
            .put("bytes", bytes)
            .put("price_msat_per_gb", pricePerGb(packages))
            .put("packages", packages.joinToString(" ") { it.written() })
            .put("mints", JSONArray(form.mints))
            .put("name", form.name)
            .put("pause_battery", form.battery)
            .put("roaming", form.roaming)
            .put("local", form.local)
            .put("ssid", if (form.local) LocalWifi.seen?.ssid else null)

    private fun sell(action: String, params: JSONObject = JSONObject()): JSONObject =
        try {
            JSONObject(FipsNative.sell(action, params.toString()))
        } catch (e: Throwable) {
            JSONObject().put("error", e.message ?: e.toString())
        }

    /**
     * Start a session with [params] by hand, and keep it: the shim's
     * answer. It is a new session, whatever was written down of one with
     * the same end (one that carried its data, say); kept, it goes on as
     * the same one. A pause a session before it was left in ([halt], and
     * not gone on from) ends where no reason to pause holds (the shim's
     * look around): its packages go on in this one, as far as it lasts.
     * Blocking.
     */
    @Synchronized
    fun start(context: Context, params: JSONObject): JSONObject {
        tell(context)
        val answer = sell("start", JSONObject(params.toString()).put("new", true))
        if (!answer.has("error")) {
            prefs(context).edit().putString(KEY_SESSION, params.toString()).remove(KEY_ENDED).apply()
            onSession?.invoke()
        }
        return answer
    }

    /**
     * Stop the session by hand: it is over, not started again, and what it
     * carried is forgotten, so that one started with the same end is new.
     * Blocking, for half a minute and more where buyers paid by channel
     * and a mint is slow ([closing]): nobody else is kept waiting.
     */
    fun stop(context: Context) {
        // Not in the middle of a [keep], which would start it again.
        synchronized(this) { over(context) }
        sell("stop", JSONObject().put("forget", true).put("dir", dir(context).absolutePath))
        onSession?.invoke()
    }

    /** The session is kept no more: but how it reached its mints is, where it sold on a local Wi-Fi. */
    private fun over(context: Context) {
        val session = session(context)
        prefs(context).edit().remove(KEY_SESSION).apply {
            if (session?.optBoolean("local") == true) putString(KEY_ENDED, session.toString())
        }.apply()
    }

    /**
     * The session whose uplink the app is to be on: the one under way, or
     * one on a local Wi-Fi that is over, until what it was paid by channel
     * is collected ([collected]) and while the phone is on that Wi-Fi still
     * ([on], or [seen] by its name): without, its mints would be asked over
     * that.
     */
    internal fun onUplink(context: Context, on: Boolean, seen: LocalWifi.On?): JSONObject? = session(context)
        ?: ended(context)?.takeIf {
            val ssid = it.optString("ssid")
            on || seen != null && (ssid.isEmpty() || ssid == seen.ssid)
        }

    private fun ended(context: Context): JSONObject? =
        prefs(context).getString(KEY_ENDED, null)?.let { runCatching { JSONObject(it) }.getOrNull() }

    /** What is [owed] still: where that is nothing, or no channel of that session can be collected any more, the uplink is let go. */
    fun collected(context: Context, owed: JSONObject) {
        if (!prefs(context).contains(KEY_ENDED)) return
        val until = ended(context)?.optLong("until") ?: 0
        if (owed.optLong("sat") > 0 && System.currentTimeMillis() / 1000 < until + LATE_S) return
        prefs(context).edit().remove(KEY_ENDED).apply()
        onSession?.invoke()
    }

    /** Set by [FipsVpnService]: called as the owner starts or stops a session, on whichever thread. */
    @Volatile var onSession: (() -> Unit)? = null

    /**
     * The node is going: the session is paused, which holds its buyers'
     * packages, and stopped, and kept to go on with ([keep]); what they
     * paid by channel is collected first, for 3 seconds. Blocking.
     */
    @Synchronized
    fun halt(context: Context) {
        if (!built || session(context) == null) return
        sell("command", JSONObject().put("line", "pause"))
        sell("stop")
    }

    /** The session under way as it stands (`{"selling": false}` where none is). Blocking. */
    fun status(): JSONObject = if (built) sell("status") else JSONObject().put("selling", false)

    /**
     * Tell the shim how the phone is, for its pauses (`docs/selling-internet.md`,
     * *Pauses*): its networks with the internet, its battery and whether
     * it is plugged in (as the system's battery broadcast says them), how
     * hot it is. The Wi-Fi sold on it knows itself.
     */
    private fun tell(context: Context) {
        // The sticky broadcast, read: no receiver is registered.
        val battery = context.registerReceiver(null, IntentFilter(Intent.ACTION_BATTERY_CHANGED))
        val level = battery?.getIntExtra(BatteryManager.EXTRA_LEVEL, -1) ?: -1
        val scale = battery?.getIntExtra(BatteryManager.EXTRA_SCALE, -1) ?: -1
        val percent = if (level >= 0 && scale > 0) (level * 100 / scale).takeIf { it in 0..100 } else null
        val thermal = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            context.getSystemService(PowerManager::class.java)?.currentThermalStatus ?: 0
        } else {
            0
        }
        val phone = JSONObject()
            .put("uplink", uplink(context))
            .put("charging", (battery?.getIntExtra(BatteryManager.EXTRA_PLUGGED, 0) ?: 0) != 0)
            .put("thermal", thermal.coerceIn(0, 6))
        if (percent != null) phone.put("battery", percent)
        sell("phone", phone)
    }

    /**
     * The phone's networks with the internet (validated, not a VPN): `yes`
     * where one is not roaming, `roaming` where only mobile networks
     * roaming are, `none` where none is. Before Android 9, which names no
     * network roaming, a mobile network is taken to roam where the phone's
     * mobile service does.
     */
    fun uplink(context: Context): String {
        if (unbound) return "none"
        val cm = context.getSystemService(ConnectivityManager::class.java) ?: return "yes"
        var roaming = false
        @Suppress("DEPRECATION") // the one way to see every network, not only the default
        for (network in cm.allNetworks) {
            val caps = cm.getNetworkCapabilities(network) ?: continue
            if (!caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET) ||
                !caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED) ||
                !caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
            ) continue
            if (!roams(context, caps)) return "yes"
            roaming = true
        }
        return if (roaming) "roaming" else "none"
    }

    /** Whether the network with [caps] roams, as [uplink] says. */
    fun roams(context: Context, caps: NetworkCapabilities): Boolean =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            !caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_ROAMING)
        } else {
            caps.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) && mobileRoams(context)
        }

    /** Whether the SIM used for mobile data roams, though no mobile network is up. */
    fun mobileRoams(context: Context): Boolean =
        context.getSystemService(TelephonyManager::class.java)
            ?.createForSubscriptionId(SubscriptionManager.getDefaultDataSubscriptionId())
            ?.isNetworkRoaming == true

    /** Set by [FipsVpnService]: the app's sockets could not be put on the uplink, beside the Wi-Fi sold on. */
    @Volatile var unbound = false

    /** The uplink's NAT64 prefixes as Android has them (`64:ff9b::/96`), for the shim to refuse too. */
    fun nat64(prefixes: List<String>) {
        if (built) sell("nat64", JSONObject().put("prefixes", JSONArray(prefixes)))
    }

    /** Why selling is paused, in words (`low battery, too hot`): null where the shim names no reason. */
    fun why(context: Context, status: JSONObject): String? {
        val reasons = status.optJSONArray("paused_for") ?: return null
        val battery = session(context)?.optInt("pause_battery", DEFAULT_BATTERY) ?: DEFAULT_BATTERY
        val words = (0 until reasons.length()).mapNotNull {
            when (reasons.optString(it)) {
                "wifi" -> context.getString(R.string.sell_why_wifi, wifi(context))
                "uplink" -> context.getString(R.string.sell_why_uplink)
                "roaming" -> context.getString(R.string.sell_why_roaming)
                "battery" -> context.getString(R.string.sell_why_battery, battery)
                "heat" -> context.getString(R.string.sell_why_heat)
                else -> null
            }
        }
        return words.takeIf { it.isNotEmpty() }?.joinToString(", ")
    }

    /**
     * How selling stands, in a line (the notification's, Overview's):
     * until when, or paused and why, and the data used of the session's.
     */
    fun line(context: Context, status: JSONObject): String {
        val used = Ui.bytes(context, status.optLong("used"))
        val cap = Ui.bytes(context, status.optLong("bytes"))
        val why = why(context, status)
        return when {
            !status.optBoolean("paused") ->
                context.getString(R.string.sell_line, time(context, status.optLong("until")), used, cap)
            why != null -> context.getString(R.string.sell_line_paused_why, why, used, cap)
            else -> context.getString(R.string.sell_line_paused, used, cap)
        }
    }

    /** A unix time as the phone shows a time of day. */
    fun time(context: Context, unix: Long): String =
        android.text.format.DateFormat.getTimeFormat(context).format(java.util.Date(unix * 1000))

    /**
     * What buyers paid and the selling wallet holds, with a session or
     * without: `{"held": sat}`, or `{"moving": true}` while a [move] or a
     * start has the wallet. No mint is asked. Blocking.
     */
    fun earnings(context: Context): JSONObject = sell("earnings", JSONObject().put("dir", dir(context).path))

    /**
     * Move what the selling wallet holds into the app's wallet ([words]), as
     * far as that has room: `{"moved": sat, "left": sat, "full": …, "why":
     * […]}`. A move cut off is finished by the next. Blocking, for a minute
     * and more where a mint is slow; a session can be stopped meanwhile.
     */
    fun move(context: Context, words: String): JSONObject = sell(
        "collect",
        JSONObject().put("dir", dir(context).path)
            .put("wallet_dir", WalletStore.dir(context).path)
            .put("words", words),
    ).also { SessionStore.noteFresh(context) } // new coins, or some of them, also where it failed after

    /** Whether the session that ended is collecting what buyers paid by channel: none is started meanwhile. */
    fun closing(status: JSONObject): Boolean = status.optBoolean("closing")

    /** [closing], or about to: its time came, and the shim ends it within a look or two. Blocking, for a moment. */
    fun ending(context: Context): Boolean =
        status().let { closing(it) || it.optBoolean("selling") && session(context) == null }

    /**
     * What buyers paid by channel and is not in the selling wallet yet:
     * `{"sat": …, "until": …}`, with when the first of it can go back to
     * its buyer (null: never, the mint gave it to this phone). Blocking,
     * for a moment.
     */
    fun owed(context: Context): JSONObject = sell("owed", JSONObject().put("dir", dir(context).path))

    /** Collect that, without a session, for half a minute at the most: what is still [owed]. Blocking. */
    fun collect(context: Context): JSONObject = sell("close", JSONObject().put("dir", dir(context).path))

    /** What is still [owed] after a session, in words; null where nothing is. */
    fun owedLine(context: Context, owed: JSONObject?): String? {
        val sat = owed?.optLong("sat") ?: 0
        if (owed == null || sat <= 0) return null
        if (owed.isNull("until")) return context.getString(R.string.sell_owed_safe, sat)
        val until = android.text.format.DateUtils.formatDateTime(
            context, owed.optLong("until") * 1000,
            android.text.format.DateUtils.FORMAT_SHOW_DATE or android.text.format.DateUtils.FORMAT_SHOW_TIME or
                android.text.format.DateUtils.FORMAT_ABBREV_ALL,
        )
        return context.getString(R.string.sell_owed_left, sat, until)
    }

    /** Whether the last session ended because it carried its data: until one starts, or selling is stopped. */
    fun endedAtCap(status: JSONObject): Boolean = status.optString("ended") == "cap"

    /** The FIPS Hotspot's Wi-Fi, as the app writes its name (not translated). */
    const val HOTSPOT = "!\u2060FIPS"

    /** What the session under way sells on, in words: "!FIPS", or the local Wi-Fi, by its name where that is known. */
    fun wifi(context: Context): String {
        val session = session(context)
        if (session?.optBoolean("local") != true) return HOTSPOT
        return localWifi(context, session.optString("ssid").ifEmpty { null })
    }

    /** A local Wi-Fi in words, with its name ([ssid]) where that is known. */
    fun localWifi(context: Context, ssid: String?): String {
        val local = context.getString(R.string.sell_local)
        return if (ssid == null) local else "$local ($ssid)"
    }

    /** How many packages the session holds now. */
    fun live(status: JSONObject): Int = status.optInt("packages")

    /** The session kept, if one is: what it was started with. */
    fun session(context: Context): JSONObject? =
        prefs(context).getString(KEY_SESSION, null)?.let { runCatching { JSONObject(it) }.getOrNull() }

    /**
     * While the node runs: the shim is told how the phone is, for its
     * pauses; the session kept goes on, started again where the app or the
     * node was stopped in it, and goes on from the pause [halt] left it in
     * where no reason to pause holds; one that is over, or that carried its
     * data, is let go. The status, where a session is under way. Blocking;
     * one at a time with [start], [stop] and [halt], so that a session
     * stopped by hand is never started again.
     */
    @Synchronized
    fun keep(context: Context): JSONObject? {
        if (!built) return null
        tell(context)
        val kept = session(context)
        // A name taken up so, of a Wi-Fi that has internet after all (slow to
        // come up, or behind a login): let go again.
        if (kept != null && kept.optBoolean("found") && kept.optString("ssid") in LocalWifi.onlineNames) {
            kept.remove("ssid")
            kept.remove("found")
            prefs(context).edit().putString(KEY_SESSION, kept.toString()).apply()
        }
        // Begun before its Wi-Fi was known by name: that one from now on; but
        // not one that only lost its internet, as at home for a minute.
        val ssid = LocalWifi.seen?.takeIf { !it.lost }?.ssid
        if (kept != null && kept.optBoolean("local") && !kept.has("ssid") && ssid != null) {
            prefs(context).edit().putString(KEY_SESSION, kept.put("ssid", ssid).put("found", true).toString()).apply()
        }
        var status = status()
        val now = System.currentTimeMillis() / 1000
        if (kept != null && kept.optLong("until") <= now) {
            // The shim ends it by itself, in a moment.
            over(context)
            return null
        } else if (kept != null && !status.optBoolean("selling")) {
            val answer = sell("start", kept)
            val error = answer.optString("error")
            when {
                error.isEmpty() -> Log.i(TAG, "the session kept goes on")
                // For now: the session is kept, and tried again.
                error == NO_NODE || error == MOVING || error == COLLECTING -> {}
                else -> {
                    // Not to be tried every few seconds for ever: what was
                    // kept cannot start again.
                    Log.w(TAG, "the session kept cannot go on: $error")
                    over(context)
                }
            }
            status = status()
        }
        return status.takeIf { it.optBoolean("selling") }
    }
}
