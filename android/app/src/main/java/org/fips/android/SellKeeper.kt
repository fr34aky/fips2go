package org.fips.android

import android.content.Context
import android.net.wifi.WifiManager
import android.os.Handler
import android.os.Looper
import android.os.PowerManager
import org.json.JSONObject
import java.util.concurrent.Executors
import java.util.concurrent.Future
import java.util.concurrent.TimeUnit

/**
 * Run by [FipsVpnService] while the node runs, in a build that sells
 * ([SellStore.built]): every few seconds the session the owner started goes
 * on ([SellStore.keep]), and [show] is told how selling stands (`null`
 * while nothing is sold), for the notification. Asked off the main thread,
 * one question at a time; [show] is called on it. While a buyer is active
 * (connections carried, not paused), a wake lock and a Wi-Fi lock (high
 * performance) are held: the phone neither sleeps nor saves power on the
 * Wi-Fi under a buyer's traffic.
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
                handler.post {
                    if (running) {
                        show(status)
                        hold(status != null && !status.optBoolean("paused") && status.optInt("connections") > 0)
                    }
                }
            }
            handler.postDelayed(this, TICK_MS)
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
            halting ?: runCatching { asking.submit { SellStore.halt(context) } }.getOrNull().also { halting = it }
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
    }
}
