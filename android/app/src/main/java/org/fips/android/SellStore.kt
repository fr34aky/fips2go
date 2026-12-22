package org.fips.android

import android.content.Context
import android.util.Log
import org.json.JSONArray
import org.json.JSONObject
import java.io.File

/**
 * Selling internet on a local network (`docs/selling-internet.md`; the
 * shim's `sell` feature, which no release has): the session the owner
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
    /** What the Sell screen was last given. */
    private const val KEY_LAST = "last"
    /** The owner confirmed, once, what selling means for them. */
    private const val KEY_CONFIRMED = "confirmed"
    /** Why the shim refused a start because no node runs. */
    private const val NO_NODE = "the node is not running"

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

    /** What the Sell screen was last given: the end's time of day, the data, the packages, the mints, the name. */
    data class Form(
        val hour: Int,
        val minute: Int,
        val gb: String,
        val packages: List<Pkg>,
        val mints: List<String>,
        val name: String,
    )

    fun last(context: Context): Form? = prefs(context).getString(KEY_LAST, null)?.let { text ->
        runCatching {
            val o = JSONObject(text)
            val packages = o.optJSONArray("packages") ?: JSONArray()
            val mints = o.optJSONArray("mints") ?: JSONArray()
            Form(
                o.optInt("hour"), o.optInt("minute"), o.optString("gb", DEFAULT_GB),
                (0 until packages.length()).map { Pkg.of(packages.getJSONObject(it)) },
                (0 until mints.length()).map { mints.getString(it) },
                o.optString("name"),
            )
        }.getOrNull()
    }

    fun keepLast(context: Context, form: Form) {
        val o = JSONObject()
            .put("hour", form.hour).put("minute", form.minute).put("gb", form.gb)
            .put("packages", JSONArray(form.packages.map { it.json() }))
            .put("mints", JSONArray(form.mints))
            .put("name", form.name)
        prefs(context).edit().putString(KEY_LAST, o.toString()).apply()
    }

    fun confirmed(context: Context) = prefs(context).getBoolean(KEY_CONFIRMED, false)

    fun confirm(context: Context) = prefs(context).edit().putBoolean(KEY_CONFIRMED, true).apply()

    /**
     * What to sell per GB beyond a package (a top-up): what the dearest
     * package costs per GB, in millisatoshi, so that nothing is cheaper
     * than a package.
     */
    fun pricePerGb(packages: List<Pkg>): Long =
        packages.maxOf { (it.sat * 1_000_000 + it.mb - 1) / it.mb }

    /** What `sell("start")` is given for a session that ends at [until] (unix seconds). */
    fun params(context: Context, until: Long, bytes: Long, packages: List<Pkg>, mints: List<String>, name: String): JSONObject =
        JSONObject()
            .put("dir", dir(context).absolutePath)
            .put("until", until)
            .put("bytes", bytes)
            .put("price_msat_per_gb", pricePerGb(packages))
            .put("packages", packages.joinToString(" ") { it.written() })
            .put("mints", JSONArray(mints))
            .put("name", name)

    private fun sell(action: String, params: JSONObject = JSONObject()): JSONObject =
        try {
            JSONObject(FipsNative.sell(action, params.toString()))
        } catch (e: Throwable) {
            JSONObject().put("error", e.message ?: e.toString())
        }

    /**
     * Start a session with [params] and keep it: the shim's answer. A pause
     * a session before it was left in ([halt], and not gone on from) ends:
     * its packages go on in this one, as far as it lasts. Blocking.
     */
    @Synchronized
    fun start(context: Context, params: JSONObject): JSONObject {
        val answer = sell("start", params)
        if (!answer.has("error")) {
            prefs(context).edit().putString(KEY_SESSION, params.toString()).apply()
            if (status().optBoolean("paused")) sell("command", JSONObject().put("line", "resume"))
        }
        return answer
    }

    /**
     * Stop the session by hand: it is over, not started again, and what it
     * carried is forgotten, so that one started with the same end is new.
     * Blocking.
     */
    @Synchronized
    fun stop(context: Context) {
        prefs(context).edit().remove(KEY_SESSION).apply()
        sell("stop", JSONObject().put("forget", true).put("dir", dir(context).absolutePath))
    }

    /**
     * The node is going: the session is paused, which holds its buyers'
     * packages, and stopped, and kept to go on with ([keep]). Blocking.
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
     * How selling stands, in a line (the notification's, Overview's):
     * until when, or paused, and the data used of the session's.
     */
    fun line(context: Context, status: JSONObject): String {
        val used = Ui.bytes(context, status.optLong("used"))
        val cap = Ui.bytes(context, status.optLong("bytes"))
        return if (status.optBoolean("paused")) {
            context.getString(R.string.sell_line_paused, used, cap)
        } else {
            context.getString(R.string.sell_line, time(context, status.optLong("until")), used, cap)
        }
    }

    /** A unix time as the phone shows a time of day. */
    fun time(context: Context, unix: Long): String =
        android.text.format.DateFormat.getTimeFormat(context).format(java.util.Date(unix * 1000))

    /**
     * What the selling wallet holds, in sat, as the payment service's
     * `wallet` command says it (a line `mint <name> <state> <holds> …` for
     * each mint): null where it cannot say. Only while selling. Blocking.
     */
    fun earned(): Long? {
        val answer = sell("command", JSONObject().put("line", "wallet")).optString("answer")
        if (!answer.lines().any { it.startsWith("ok") }) return null
        return answer.lines().filter { it.startsWith("mint ") }
            .sumOf { it.split(' ').getOrNull(3)?.toLongOrNull() ?: 0 }
    }

    /** How many packages the session holds now. */
    fun live(status: JSONObject): Int = status.optJSONArray("packages")?.length() ?: 0

    /** The session kept, if one is: what it was started with. */
    fun session(context: Context): JSONObject? =
        prefs(context).getString(KEY_SESSION, null)?.let { runCatching { JSONObject(it) }.getOrNull() }

    /**
     * While the node runs: the session kept goes on, started again where
     * the app or the node was stopped in it, and goes on from the pause
     * [halt] left it in; one that is over is let go. The status, where a
     * session is under way. Blocking; one at a time with [start], [stop]
     * and [halt], so that a session stopped by hand is never started again.
     */
    @Synchronized
    fun keep(context: Context): JSONObject? {
        if (!built) return null
        val kept = session(context)
        var status = status()
        val now = System.currentTimeMillis() / 1000
        if (kept != null && kept.optLong("until") <= now) {
            prefs(context).edit().remove(KEY_SESSION).apply()
        } else if (kept != null && !status.optBoolean("selling")) {
            val answer = sell("start", kept)
            val error = answer.optString("error")
            when {
                error.isEmpty() -> {
                    Log.i(TAG, "the session kept goes on")
                    sell("command", JSONObject().put("line", "resume"))
                }
                error == NO_NODE -> {}
                else -> {
                    // Not to be tried every few seconds for ever: what was
                    // kept cannot start again.
                    Log.w(TAG, "the session kept cannot go on: $error")
                    prefs(context).edit().remove(KEY_SESSION).apply()
                }
            }
            status = status()
        }
        return status.takeIf { it.optBoolean("selling") }
    }
}
