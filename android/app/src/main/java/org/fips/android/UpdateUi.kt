package org.fips.android

import android.content.Context
import android.content.Intent
import android.util.Log
import android.view.View
import androidx.appcompat.app.AppCompatActivity
import androidx.core.content.FileProvider
import com.google.android.material.dialog.MaterialAlertDialogBuilder
import java.io.File
import kotlin.concurrent.thread

/**
 * The user-facing half of the updater, shared by the manual "Check for
 * updates" button (Diagnostics) and the automatic check on app start:
 * offer dialog → verified download → hand-off to the system installer.
 *
 * Downloading is fine while connected (the app itself is not routed through
 * the tunnel), and from a mirror on the mesh it needs the connection, but
 * the install is only launched with the VPN down — replacing the app kills
 * the service mid-tunnel and can leak netd routing state otherwise. So a
 * download that is ready while connected offers to disconnect, waits until
 * the tunnel is closed, and installs then.
 */
object UpdateUi {

    /** Offer [update] with install / postpone choices. */
    fun offer(activity: AppCompatActivity, root: View, update: Updater.Update) {
        MaterialAlertDialogBuilder(activity)
            .setTitle(activity.getString(R.string.update_available_title, update.version))
            .setMessage(
                update.notes.lineSequence().take(12).joinToString("\n").trim() +
                    "\n\n" + Ui.sentences(
                        activity,
                        listOf(
                            checkedAgainst(activity, update),
                            size(activity, update),
                            activity.getString(R.string.update_install_note),
                        ),
                    )
            )
            .setPositiveButton(R.string.update_download_install) { _, _ ->
                downloadAndInstall(activity, root, update)
            }
            .setNegativeButton(R.string.update_later, null)
            .show()
    }

    private fun checkedAgainst(context: Context, update: Updater.Update): String =
        when (update.source) {
            Updater.Source.NOSTR -> context.getString(R.string.update_checked_nostr)
            Updater.Source.GITHUB -> context.getString(R.string.update_checked_github)
        }

    /** The download's size, as a sentence; null where it is not known. */
    private fun size(context: Context, update: Updater.Update): String? {
        val mb = update.size?.let { (it + 500_000) / 1_000_000 } ?: return null
        return if (update.universal) {
            context.getString(R.string.update_size_universal, mb)
        } else {
            context.getString(R.string.update_size, mb)
        }
    }

    fun downloadAndInstall(activity: AppCompatActivity, given: View, update: Updater.Update) {
        // A download from a mirror can take minutes, in which the fragment
        // that asked may be replaced: the activity's container outlives it.
        val root = anchor(activity, given)
        Ui.snack(root, activity.getString(R.string.update_downloading, update.version))
        thread {
            val result = runCatching {
                Updater.fetch(activity.applicationContext, update) { said ->
                    activity.runOnUiThread {
                        if (!activity.isFinishing && !activity.isDestroyed) Ui.snack(root, said, long = true)
                    }
                }
            }
            activity.runOnUiThread {
                if (activity.isFinishing || activity.isDestroyed) return@runOnUiThread
                result.fold(
                    onSuccess = { apk -> launchInstall(activity, update, apk) },
                    onFailure = {
                        Log.i("UpdateUi", "update v${update.version} not offered to the installer: ${it.message}")
                        Ui.snack(root, activity.getString(R.string.update_failed, it.message), long = true)
                    },
                )
            }
        }
    }

    private fun launchInstall(activity: AppCompatActivity, update: Updater.Update, apk: File) {
        if (connected()) {
            MaterialAlertDialogBuilder(activity)
                .setTitle(R.string.update_disconnect_first_title)
                .setMessage(activity.getString(R.string.update_disconnect_first_message, update.version))
                .setPositiveButton(R.string.update_disconnect_install) { _, _ ->
                    disconnectThenInstall(activity, update, apk)
                }
                .setNegativeButton(R.string.update_later, null)
                .show()
            return
        }
        val uri = FileProvider.getUriForFile(
            activity, "org.fips.android.fileprovider", apk
        )
        activity.startActivity(
            Intent(Intent.ACTION_VIEW)
                .setDataAndType(uri, "application/vnd.android.package-archive")
                .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        )
    }

    /** Where messages go: the activity's fragment container, else [given]. */
    private fun anchor(activity: AppCompatActivity, given: View): View =
        activity.findViewById(R.id.fragment_container) ?: given

    /**
     * A tunnel is up, coming up (a Connect tapped that the service has not
     * picked up yet included), or still being torn down.
     */
    private fun connected(): Boolean =
        FipsNative.isRunning() || FipsVpnService.tunnelActive || FipsVpnService.tearingDown ||
            MainActivity.isConnecting()

    /** Longest wait for a Disconnect to close the tunnel (a few seconds on a phone). */
    private const val DISCONNECT_WAIT_MS = 30_000L

    /**
     * Disconnect, wait until the engine is stopped and the tunnel closed,
     * then hand [apk] (already verified) to the installer. A connect made
     * meanwhile cancels the install.
     */
    private fun disconnectThenInstall(activity: AppCompatActivity, update: Updater.Update, apk: File) {
        val root = anchor(activity, activity.window.decorView)
        // Through the activity where it is ours, so Overview stops showing a
        // connect in progress too.
        (activity as? MainActivity)?.disconnect() ?: activity.startService(
            Intent(activity, FipsVpnService::class.java).setAction(FipsVpnService.ACTION_DISCONNECT)
        )
        Ui.snack(root, activity.getString(R.string.update_disconnecting, update.version))
        thread(name = "fips-update-install") {
            val until = System.currentTimeMillis() + DISCONNECT_WAIT_MS
            // The service takes the intent up asynchronously: until it has,
            // tunnelActive is still true and the wait is simply longer.
            while (connected() && System.currentTimeMillis() < until) Thread.sleep(250)
            val down = !connected()
            activity.runOnUiThread {
                if (activity.isFinishing || activity.isDestroyed) return@runOnUiThread
                if (down) {
                    launchInstall(activity, update, apk)
                } else {
                    Ui.snack(
                        root,
                        activity.getString(R.string.update_still_connected, update.version),
                        long = true,
                    )
                }
            }
        }
    }
}
