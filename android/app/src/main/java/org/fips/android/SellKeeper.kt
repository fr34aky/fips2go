package org.fips.android

import android.app.AlarmManager
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.net.wifi.WifiManager
import android.os.Handler
import android.os.Looper
import android.os.PowerManager
import android.os.SystemClock
import androidx.core.content.ContextCompat
import org.json.JSONObject
import java.util.concurrent.Executors
import java.util.concurrent.Future
import java.util.concurrent.TimeUnit
import kotlin.concurrent.thread

/**
 * Run by [FipsVpnService] while the node runs, in a build that sells
 * ([SellStore.built]): every few seconds the session the owner started goes
 * on ([SellStore.keep]), and [show] is told how selling stands (`null`
 * while nothing is sold), for the notification. Asked off the main thread,
 * one question at a time; [show] is called on it. While a buyer is active
 * (connections carried, not paused), a wake lock and a Wi-Fi lock (high
 * performance) are held: the phone neither sleeps nor saves power on the
 * Wi-Fi under a buyer's traffic. So they are while a session that ended
 * collects what buyers paid by channel; what it could not collect is tried
 * again here every few minutes, on a phone that sleeps too, and the owner
 * told of it ([tell]).
 */
internal class SellKeeper(private val context: Context, private val show: (JSONObject?) -> Unit) {
    private val handler = Handler(Looper.getMainLooper())
    private val asking = Executors.newSingleThreadExecutor { Thread(it, "fips-sell-keep") }
    @Volatile private var running = false
    /** The halt asked for since it last started, done or under way. */
    private var halting: Future<*>? = null

    private val wake = context.getSystemService(PowerManager::class.java)
        ?.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "fips:selling")
        ?.apply { setReferenceCounted(false) }
    // High performance, not low latency: that one holds only while the
    // screen is on and the app in front, and a phone selling lies dark.
    // Android 14 and later take this one as low latency all the same
    // (seen on Android 17: `dumpsys wifi`, type 4), so there it does little
    // with the screen off; apps are offered nothing stronger.
    @Suppress("DEPRECATION")
    private val wifiLock = context.applicationContext.getSystemService(WifiManager::class.java)
        ?.createWifiLock(WifiManager.WIFI_MODE_FULL_HIGH_PERF, "fips:selling")
        ?.apply { setReferenceCounted(false) }

    private val tick = object : Runnable {
        override fun run() {
            if (!running) return
            asking.execute {
                val status = runCatching { SellStore.keep(context) }.getOrNull()
                val closing = status == null && runCatching {
                    SellStore.ending(context)
                }.getOrDefault(false)
                if (status != null) {
                    // It collects by itself what one before it left, but not
                    // at a mint that is not its own: told still.
                    tell(context, status.optJSONObject("left") ?: JSONObject(), over = false)
                    nextCollect = 0L
                    wait = COLLECT_MS
                } else if (!closing) {
                    collect()
                }
                sold = status != null
                // To be closed now, or soon on a phone that may sleep then.
                val closes = status?.takeIf { !it.isNull("closes") }?.optLong("closes")
                val due = isDue(closes)
                handler.post {
                    if (running) {
                        show(status)
                        hold(closing || due || status != null && !status.optBoolean("paused") && status.optInt("connections") > 0)
                    }
                }
            }
            handler.postDelayed(this, TICK_MS)
        }
    }

    /** Whether something was sold at the last look. */
    @Volatile private var sold = false

    /** The [wakeFor] asked for last. */
    @Volatile private var wokenFor: Long? = null

    /** The channel that is due ([isDue]), by when it was to be closed; since when; and how long until the phone is next woken for it. */
    private var dueOf: Long? = null
    private var dueSince = 0L
    private var dueWait = COLLECT_MS

    /**
     * Whether the phone is kept awake for the channel that was to be closed at
     * [closes]: for two minutes. A mint that is away then is asked again as
     * the phone is woken, less and less often; and before [closes] it is woken
     * for that.
     */
    private fun isDue(closes: Long?): Boolean {
        val now = System.currentTimeMillis()
        if (closes == null || closes * 1000 > now) {
            dueOf = null
            wakeFor(closes)
            return false
        }
        val at = SystemClock.elapsedRealtime()
        if (dueOf != closes) {
            dueOf = closes
            dueSince = at
            dueWait = COLLECT_MS
        }
        if (at - dueSince < DUE_MS) return true
        val next = wokenFor
        if (next == null || next * 1000 <= now) {
            wakeFor((now + dueWait) / 1000)
            dueWait = minOf(dueWait * 2, COLLECT_MOST_MS)
        }
        return false
    }

    /** Wake the phone at [unix] seconds, when a channel paid into is to be closed: nothing of the session runs while it sleeps. */
    private fun wakeFor(unix: Long?) {
        if (unix == wokenFor || !running) return
        wokenFor = unix
        val alarms = context.getSystemService(AlarmManager::class.java) ?: return
        if (unix == null) alarms.cancel(alarmIntent())
        else alarms.setAndAllowWhileIdle(AlarmManager.RTC_WAKEUP, unix * 1000, alarmIntent())
    }

    /** Held while a try to collect is under way, apart from [wake], which a tick lets go. */
    private val trying = context.getSystemService(PowerManager::class.java)
        ?.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "fips:collecting")
        ?.apply { setReferenceCounted(false) }

    /** The alarm of the next try: ticks do not come while the phone sleeps. */
    private val alarm = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            if (!running) return
            runCatching { trying?.acquire(TRY_MS) }
            handler.removeCallbacks(tick)
            handler.post(tick)
        }
    }

    private fun alarmIntent() = PendingIntent.getBroadcast(
        context, OWED_ID, Intent(COLLECT).setPackage(context.packageName),
        PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
    )

    /** When what buyers paid by channel is next looked for; 0 at once, as after a session. */
    @Volatile private var nextCollect = 0L
    /** How long after a try the next one is: twice as long each time, up to [COLLECT_MOST_MS]. */
    @Volatile private var wait = COLLECT_MS

    /** While nothing is sold: collect what a session left, on a thread of its own, now and then. */
    private fun collect() {
        val now = SystemClock.elapsedRealtime()
        if (now < nextCollect) return
        nextCollect = now + wait
        wait = minOf(wait * 2, COLLECT_MOST_MS)
        thread(name = "fips-sell-collect") {
            runCatching { trying?.acquire(TRY_MS) }
            try {
                val owed = SellStore.owed(context)
                // Without internet there is nobody to ask.
                val asks = owed.optLong("sat") > 0 && SellStore.uplink(context) != "none"
                val left = if (asks) SellStore.collect(context) else owed
                // A session begun meanwhile collects it by itself.
                if (!sold) tell(context, left)
                // Woken for it only while its buyers may take it back, and a
                // day more: a mint that never comes again wakes no phone.
                // (Where the try itself failed, it is what was owed before.)
                val still = if (left.has("error")) owed else left
                val hurry = !still.isNull("until") && System.currentTimeMillis() / 1000 < still.optLong("until") + HURRY_S
                if (running && !sold && hurry && still.optLong("sat") > 0) {
                    context.getSystemService(AlarmManager::class.java)
                        ?.setAndAllowWhileIdle(AlarmManager.ELAPSED_REALTIME_WAKEUP, nextCollect, alarmIntent())
                }
            } finally {
                runCatching { if (trying?.isHeld == true) trying.release() }
            }
        }
    }

    fun start() {
        if (!SellStore.built || running) return
        running = true
        synchronized(this) { halting = null }
        ContextCompat.registerReceiver(context, alarm, IntentFilter(COLLECT), ContextCompat.RECEIVER_NOT_EXPORTED)
        handler.post(tick)
    }

    /** No more ticks, and the locks let go; the session itself is the service's to halt. */
    fun stop() {
        if (running) {
            runCatching { context.unregisterReceiver(alarm) }
            context.getSystemService(AlarmManager::class.java)?.cancel(alarmIntent())
        }
        running = false
        wokenFor = null
        handler.removeCallbacks(tick)
        show(null)
        hold(false)
    }

    /**
     * The locks held while a buyer is [active], let go when not. The wake
     * lock for [LOCK_MS] at a time, renewed every tick: never held past a
     * keeper that stopped asking.
     */
    private fun hold(active: Boolean) {
        runCatching {
            if (active) {
                wake?.acquire(LOCK_MS)
                if (wifiLock?.isHeld == false) wifiLock.acquire()
            } else {
                if (wake?.isHeld == true) wake.release()
                if (wifiLock?.isHeld == true) wifiLock.release()
            }
        }
    }

    /**
     * The node is going: the session is halted ([SellStore.halt]), after
     * whatever question is under way, never before it, or one that is over
     * waited for while it collects what it was paid; asked once until it
     * starts again, and a second call waits for the halt already asked
     * for. Blocking, for [waitS] seconds at the most: past that it is
     * halted all the same, but not waited for.
     */
    fun halt(waitS: Long = HALT_WAIT_S) {
        if (!SellStore.built) return
        val halt = synchronized(this) {
            halting ?: runCatching {
                asking.submit {
                    runCatching { trying?.acquire(LOCK_MS) }
                    try {
                        SellStore.halt(context)
                        while (!running && SellStore.ending(context)) Thread.sleep(200)
                        // Not tried again until the node runs: the owner can.
                        if (!running) tell(context, SellStore.owed(context))
                    } finally {
                        runCatching { if (trying?.isHeld == true) trying.release() }
                    }
                }
            }.getOrNull().also { halting = it }
        } ?: return // closed
        runCatching { halt.get(waitS, TimeUnit.SECONDS) }
    }

    /** For good: the service is going. */
    fun close() {
        stop()
        asking.shutdown()
    }

    companion object {
        private const val TICK_MS = 5_000L
        private const val HALT_WAIT_S = 10L
        private const val LOCK_MS = 60_000L
        private const val COLLECT_MS = 5 * 60_000L
        private const val COLLECT_MOST_MS = 20 * 60_000L
        private const val DUE_MS = 2 * 60_000L
        private const val HURRY_S = 86_400L
        private const val CHANNEL_ID = "fips_selling"
        private const val OWED_ID = 5170
        private const val COLLECT = "org.fips.android.COLLECT"
        /** One try takes half a minute and a little at the most. */
        private const val TRY_MS = 60_000L

        /** What the owner was last told is owed: not told again every few minutes. */
        private var told: String? = null

        /** Whether a notification an earlier run of the app left was looked for. */
        private var looked = false

        /** Nothing is to be told any more: the notification goes. */
        @Synchronized
        private fun forget(context: Context) {
            if (told == null && looked) return
            told = null
            looked = true
            context.getSystemService(NotificationManager::class.java)?.cancel(OWED_ID)
        }

        /**
         * A notification of what buyers paid by channel and is still [owed]
         * after a session, which opens the Sell screen; gone where nothing
         * is. Once for each sum: dismissed, it stays so. An answer that is an
         * error changes nothing. [over]: no session is under way, and what
         * is told is all there is ([SellStore.collected]).
         */
        @Synchronized
        fun tell(context: Context, owed: JSONObject, over: Boolean = true) {
            if (owed.has("error")) return
            val manager = context.getSystemService(NotificationManager::class.java) ?: return
            val line = SellStore.owedLine(context, owed)
            if (over) SellStore.collected(context, owed)
            if (line == null) return forget(context)
            if (line == told) return
            told = line
            manager.createNotificationChannel(
                NotificationChannel(CHANNEL_ID, context.getString(R.string.sell_title), NotificationManager.IMPORTANCE_DEFAULT)
            )
            val open = PendingIntent.getActivity(context, OWED_ID, SellActivity.intent(context), PendingIntent.FLAG_IMMUTABLE)
            manager.notify(
                OWED_ID,
                Notification.Builder(context, CHANNEL_ID)
                    .setContentTitle(context.getString(R.string.sell_title))
                    .setContentText(line)
                    .setStyle(Notification.BigTextStyle().bigText(line))
                    .setSmallIcon(android.R.drawable.ic_lock_lock)
                    .setContentIntent(open)
                    .setOnlyAlertOnce(true)
                    .setAutoCancel(true)
                    .build(),
            )
        }
    }
}
