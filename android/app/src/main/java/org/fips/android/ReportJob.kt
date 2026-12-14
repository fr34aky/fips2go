package org.fips.android

import android.app.job.JobInfo
import android.app.job.JobParameters
import android.app.job.JobScheduler
import android.app.job.JobService
import android.content.ComponentName
import android.content.Context
import android.util.Log
import org.json.JSONObject
import kotlin.concurrent.thread

/**
 * Sends the reports that are due to the public relays (fips-exit's
 * docs/reputation.md, *Sending*; `shim/src/report.rs`), from a job of the
 * app's own. It runs once the first report is due, after a wait drawn
 * afresh. It never runs as the app starts or connects: [plan] sets it for
 * when the shim says ([FipsNative.reports] `next`), which is an hour away
 * at the soonest when something is due already.
 *
 * The app's own connections leave by the phone's network, never through the
 * VPN, so never through the exit a report is of: the VPN carries the chosen
 * apps alone, or this one for the mesh's addresses alone
 * ([FipsVpnService]). What the job asks the system for depends on the VPN
 * ([networkNow]). While it is down, a network: a job that waits for one is
 * let onto it even where the system keeps a sleeping app off the network
 * (its standby exceptions). While it is up, none: the system takes the VPN
 * for the app's network although it carries none of the app's connections,
 * so a job that waited for a network would not run until the VPN went down
 * (seen on a Pixel, Android 17); and the VPN's service keeps the app awake
 * with a network. [FipsVpnService] sets the job again as the VPN goes up or
 * down. A run with no network sends nothing, and the shim sets the job
 * again an hour or two on.
 *
 * A job is lost when the phone restarts, so [planLater] sets it again
 * whenever the app starts ([FipsApplication]). No permission is needed for
 * that.
 */
class ReportJob : JobService() {

    override fun onStartJob(params: JobParameters): Boolean {
        val app = applicationContext
        thread(name = "fips-reports") {
            val sent = call(app, "send")
            if (sent.has("error")) {
                Log.w(TAG, "reports not sent: ${sent.optString("error")}")
            } else {
                Log.i(
                    TAG,
                    "reports: ${sent.optInt("sent")} sent, ${sent.optInt("left")} left, " +
                        "${sent.optInt("given_up")} given up",
                )
            }
            plan(app, sent, replace = true)
            jobFinished(params, false)
        }
        return true
    }

    /**
     * Stopped by the system (the network went, say). What a relay took is
     * kept as sent, and the job runs again for the rest.
     */
    override fun onStopJob(params: JobParameters): Boolean = true

    companion object {
        private const val TAG = "fips-reports"
        /** The job's id: the app has no other. */
        private const val JOB = 1517
        private const val PREFS = "reports"
        /** When the job set runs, at the soonest (unix seconds). */
        private const val KEY_AT = "job_at"

        /** [FipsNative.reports] on the shop's files: its answer, or `error`. */
        fun call(context: Context, action: String, params: JSONObject = JSONObject()): JSONObject = try {
            JSONObject(FipsNative.reports(action, params.toString(), ShopActivity.shopDir(context).path))
        } catch (e: Throwable) {
            JSONObject().put("error", e.toString())
        }

        /**
         * Set the job for when [answer] says (`next`, unix seconds), asking
         * for the network [networkNow] says, or cancel it when nothing is to
         * go. Unless [replace], a job already set for no later and asking
         * for that network stays as it is, so the app's start or a new report
         * never puts it off; and one that asks for the other, its time still
         * to come, is set again for no later, so the VPN going up or down
         * never puts it off either. One at a time, so that the last one set
         * asks for what the VPN is now.
         */
        @Synchronized
        fun plan(context: Context, answer: JSONObject, replace: Boolean = false) {
            if (answer.has("error") || !answer.has("next")) return
            val scheduler = context.getSystemService(JobScheduler::class.java) ?: return
            val prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
            if (answer.isNull("next")) {
                scheduler.cancel(JOB)
                prefs.edit().remove(KEY_AT).apply()
                return
            }
            val at = answer.optLong("next")
            val set = prefs.getLong(KEY_AT, 0)
            val network = networkNow()
            val pending = scheduler.getPendingJob(JOB)
            @Suppress("DEPRECATION") // getRequiredNetwork() needs API 28
            val asks = pending?.networkType
            if (!replace && set in 1..at && asks == network) return
            val now = System.currentTimeMillis() / 1000
            val runAt = if (!replace && pending != null && set > now) minOf(set, at) else at
            val job = JobInfo.Builder(JOB, ComponentName(context, ReportJob::class.java))
                .setMinimumLatency((runAt - now).coerceAtLeast(0) * 1000)
                .setRequiredNetworkType(network)
                .build()
            if (scheduler.schedule(job) == JobScheduler.RESULT_SUCCESS) {
                prefs.edit().putLong(KEY_AT, runAt).apply()
            } else {
                Log.w(TAG, "the job that sends reports was not set")
            }
        }

        /**
         * The network the job asks for: none while the VPN is up, or being
         * brought up; any while it is down (the class's comment).
         */
        private fun networkNow(): Int =
            if (FipsVpnService.tunnelActive) JobInfo.NETWORK_TYPE_NONE else JobInfo.NETWORK_TYPE_ANY

        /**
         * [plan] as the shim says, off the main thread: as the app starts, and
         * as the VPN goes up or down.
         */
        fun planLater(context: Context) {
            val app = context.applicationContext
            thread(name = "fips-reports-plan") { plan(app, call(app, "next")) }
        }
    }
}
