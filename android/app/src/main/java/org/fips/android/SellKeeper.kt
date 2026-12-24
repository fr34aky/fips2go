package org.fips.android

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.net.wifi.WifiManager
import android.os.Handler
import android.os.Looper
import android.os.PowerManager
import android.os.SystemClock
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
 * again here every few minutes, and the owner told of it ([tell]).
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
                val closing = status == null && runCatching { SellStore.closing(SellStore.status()) }.getOrDefault(false)
                if (status != null) nextCollect = 0L else if (!closing) collect()
                handler.post {
                    if (running) {
                        show(status)
                        hold(closing || status != null && !status.optBoolean("paused") && status.optInt("connections") > 0)
                    }
                }
            }
            handler.postDelayed(this, TICK_MS)
        }
    }

    /** When what buyers paid by channel is next looked for; 0 at once, as after a session. */
    @Volatile private var nextCollect = 0L

    /** While nothing is sold: collect what a session left, on a thread of its own, now and then. */
    private fun collect() {
        val now = SystemClock.elapsedRealtime()
        if (now < nextCollect) return
        nextCollect = now + COLLECT_MS
        thread(name = "fips-sell-collect") {
            val owed = SellStore.owed(context)
            tell(context, if (owed.optLong("sat") > 0) SellStore.collect(context) else owed)
        }
    }

    fun start() {
        if (!SellStore.built || running) return
        running = true
        synchronized(this) { halting = null }
        handler.post(tick)
    }

    /** No more ticks, and the locks let go; the session itself is the service's to halt. */
    fun stop() {
        running = false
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
     * whatever question is under way, never before it; asked once until it
     * starts again, and a second call waits for the halt already asked
     * for. Blocking, for [waitS] seconds at the most: past that it is
     * halted all the same, but not waited for.
     */
    fun halt(waitS: Long = HALT_WAIT_S) {
        if (!SellStore.built) return
        val halt = synchronized(this) {
            halting ?: runCatching {
                asking.submit {
                    SellStore.halt(context)
                    // Not tried again until the node runs: the owner can.
                    tell(context, SellStore.owed(context))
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
        private const val CHANNEL_ID = "fips_selling"
        private const val OWED_ID = 5170

        /**
         * A notification of what buyers paid by channel and is still [owed]
         * after a session, which opens the Sell screen; gone where nothing
         * is. An answer that is an error changes nothing.
         */
        fun tell(context: Context, owed: JSONObject) {
            if (owed.has("error")) return
            val manager = context.getSystemService(NotificationManager::class.java) ?: return
            val line = SellStore.owedLine(context, owed) ?: return manager.cancel(OWED_ID)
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
