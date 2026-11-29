package org.fips.android

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.os.Build
import android.view.View
import com.google.android.material.snackbar.Snackbar

/** Small UI helpers shared by the pages. */
object Ui {

    /**
     * Snackbar anchored above the bottom navigation. A plain Snackbar attaches
     * to the CoordinatorLayout's bottom edge, which is where the navigation
     * bar sits — it covered the tabs for as long as it was showing.
     */
    fun snack(anchor: View, message: String, long: Boolean = false) {
        val bar = Snackbar.make(
            anchor, message, if (long) Snackbar.LENGTH_LONG else Snackbar.LENGTH_SHORT
        )
        anchor.rootView.findViewById<View>(R.id.bottom_nav)?.let { bar.anchorView = it }
        bar.show()
    }

    /**
     * Copy a NON-secret value (npub, address, logs). Android 13+ shows its own
     * "copied" confirmation, so ours would only stack a second one on top.
     * The nsec does not come through here — see OverviewFragment.copySecret.
     */
    fun copy(anchor: View, label: String, text: CharSequence, confirmation: String) {
        val cm = anchor.context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
        cm.setPrimaryClip(ClipData.newPlainText(label, text))
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) snack(anchor, confirmation)
    }

    /**
     * A moment, in Unix seconds, for a "since": its time of day if it is
     * today, else its date as well (a count can run for days).
     */
    fun since(unix: Long): String {
        val then = java.util.Calendar.getInstance().apply { timeInMillis = unix * 1000 }
        val now = java.util.Calendar.getInstance()
        val today = then.get(java.util.Calendar.YEAR) == now.get(java.util.Calendar.YEAR) &&
            then.get(java.util.Calendar.DAY_OF_YEAR) == now.get(java.util.Calendar.DAY_OF_YEAR)
        val format = if (today) {
            java.text.DateFormat.getTimeInstance(java.text.DateFormat.SHORT)
        } else {
            java.text.DateFormat.getDateTimeInstance(java.text.DateFormat.SHORT, java.text.DateFormat.SHORT)
        }
        return format.format(java.util.Date(unix * 1000))
    }

    /** Bytes in the decimal units an exit's price counts in (1 GB = 10^9). */
    fun bytes(n: Long): String {
        val units = listOf(1_000_000_000_000L to "TB", 1_000_000_000L to "GB", 1_000_000L to "MB", 1_000L to "kB")
        for ((size, unit) in units) {
            if (n >= size) {
                val whole = n / size
                val tenth = n % size * 10 / size
                return if (tenth == 0L) "$whole $unit" else "$whole.$tenth $unit"
            }
        }
        return "$n bytes"
    }
}
