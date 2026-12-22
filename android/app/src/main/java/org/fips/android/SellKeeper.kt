package org.fips.android

import android.content.Context
import android.os.Handler
import android.os.Looper
import org.json.JSONObject
import java.util.concurrent.Executors
import java.util.concurrent.Future
import java.util.concurrent.TimeUnit

/**
 * Run by [FipsVpnService] while the node runs, in a build that sells
 * ([SellStore.built]): every few seconds the session the owner started goes
 * on ([SellStore.keep]), and [show] is told how selling stands (`null`
 * while nothing is sold), for the notification. Asked off the main thread,
 * one question at a time; [show] is called on it.
 */
internal class SellKeeper(private val context: Context, private val show: (JSONObject?) -> Unit) {
    private val handler = Handler(Looper.getMainLooper())
    private val asking = Executors.newSingleThreadExecutor { Thread(it, "fips-sell-keep") }
    @Volatile private var running = false
    /** The halt asked for since it last started, done or under way. */
    private var halting: Future<*>? = null

    private val tick = object : Runnable {
        override fun run() {
            if (!running) return
            asking.execute {
                val status = runCatching { SellStore.keep(context) }.getOrNull()
                handler.post { if (running) show(status) }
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

    /** No more ticks; the session itself is the service's to halt. */
    fun stop() {
        running = false
        handler.removeCallbacks(tick)
        show(null)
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
    }
}
