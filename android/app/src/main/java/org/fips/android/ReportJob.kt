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
 * VPN, so never through the exit a report is of. The job asks the system
 * for no network all the same: while the VPN is up, the system counts it
 * as the app's network, and it carries none of the app's own connections,
 * so a job that waits for a network would never run while connected (seen
 * on a Pixel, Android 17). A run with no network sends nothing, and the
 * shim sets the job again an hour or two on. A job is lost when the
 * phone restarts, so [planLater] sets it again whenever the app starts
 * ([FipsApplication]). No permission is needed for that.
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
         * Set the job for when [answer] says (`next`, unix seconds), or cancel
         * it when nothing is to go. Unless [replace], a job already set for no
         * later stays as it is, so the app's start or a new report never puts
         * it off.
         */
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
            if (!replace && set in 1..at && scheduler.getPendingJob(JOB) != null) return
            val now = System.currentTimeMillis() / 1000
            val job = JobInfo.Builder(JOB, ComponentName(context, ReportJob::class.java))
                .setMinimumLatency((at - now).coerceAtLeast(0) * 1000)
                // No network asked for: see the class's comment.
                .setRequiredNetworkType(JobInfo.NETWORK_TYPE_NONE)
                .build()
            if (scheduler.schedule(job) == JobScheduler.RESULT_SUCCESS) {
                prefs.edit().putLong(KEY_AT, at).apply()
            } else {
                Log.w(TAG, "the job that sends reports was not set")
            }
        }

        /** [plan] as the shim says, off the main thread: as the app starts. */
        fun planLater(context: Context) {
            val app = context.applicationContext
            thread(name = "fips-reports-plan") { plan(app, call(app, "next")) }
        }
    }
}
