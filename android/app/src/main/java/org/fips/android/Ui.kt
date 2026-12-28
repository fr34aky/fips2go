package org.fips.android

import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.Context
import android.os.Build
import android.os.PersistableBundle
import android.text.InputType
import android.view.Gravity
import android.view.View
import android.view.Window
import android.view.WindowManager
import android.view.inputmethod.EditorInfo
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.TextView
import com.google.android.material.color.MaterialColors
import com.google.android.material.snackbar.Snackbar

/** Small UI helpers shared by the pages. */
object Ui {

    /**
     * Snackbar anchored above the bottom navigation. A plain Snackbar attaches
     * to the CoordinatorLayout's bottom edge, which is where the navigation
     * bar sits — it covered the tabs for as long as it was showing. A
     * Snackbar cuts its text at two [lines] unless told otherwise.
     */
    fun snack(anchor: View, message: String, long: Boolean = false, lines: Int = 2) {
        val bar = Snackbar.make(
            anchor, message, if (long) Snackbar.LENGTH_LONG else Snackbar.LENGTH_SHORT
        )
        anchor.rootView.findViewById<View>(R.id.bottom_nav)?.let { bar.anchorView = it }
        bar.setTextMaxLines(lines)
        bar.show()
    }

    /**
     * Copy a value (npub, address, logs). Android 13+ shows its own "copied"
     * confirmation, so ours would only stack a second one on top. [secret]
     * for a secret one (a package's key): flagged [sensitive]. The nsec does
     * not come through here — see OverviewFragment.copySecret.
     */
    fun copy(anchor: View, label: String, text: CharSequence, confirmation: String, secret: Boolean = false) {
        val cm = anchor.context.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
        val clip = ClipData.newPlainText(label, text)
        cm.setPrimaryClip(if (secret) sensitive(clip) else clip)
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) snack(anchor, confirmation)
    }

    /**
     * [clip], flagged sensitive: Android 13+ then shows no preview of it and
     * keeps it out of clipboard history. For a secret: the nsec, a wallet's
     * token, a package's key.
     */
    fun sensitive(clip: ClipData): ClipData = clip.apply {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            description.extras = PersistableBundle().apply {
                putBoolean(ClipDescription.EXTRA_IS_SENSITIVE, true)
            }
        }
    }

    /**
     * Keep [window] out of screenshots and the list of recent apps, for a
     * screen or a dialog that shows a secret. A dialog is a window of its
     * own: its activity's flag does not cover it.
     */
    fun secure(window: Window?) {
        window?.setFlags(WindowManager.LayoutParams.FLAG_SECURE, WindowManager.LayoutParams.FLAG_SECURE)
    }

    /**
     * A field where a secret is typed or pasted (a key, a token, the
     * wallet's words): the keyboard is asked to neither suggest from it nor
     * learn it, as a password. `dialog_identity_restore.xml` sets the same.
     */
    fun secretInput(field: EditText) {
        field.inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS or
            InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD or InputType.TYPE_TEXT_FLAG_MULTI_LINE
        field.imeOptions = field.imeOptions or EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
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

    /**
     * The sentences of one message, those that are there, joined as the
     * user's language joins sentences (`ui_sentence_space`: a space in
     * English, nothing in Chinese).
     */
    fun sentences(ctx: Context, parts: List<String?>): String =
        parts.filter { !it.isNullOrEmpty() }.joinToString(ctx.getString(R.string.ui_sentence_space))

    /**
     * A decimal amount for display, as the user's locale writes numbers:
     * the digits a `%d` in the same message gets, without grouping, as `%d`
     * has none.
     */
    fun decimal(ctx: Context, n: java.math.BigDecimal): String =
        java.text.NumberFormat.getInstance(ctx.resources.configuration.locales[0]).apply {
            isGroupingUsed = false
            minimumFractionDigits = 0
            maximumFractionDigits = maxOf(n.scale(), 0)
        }.format(n)

    /**
     * Bytes in the decimal units an exit's price counts in (1 GB = 10^9), cut
     * to a tenth, with the number written as the user's locale writes it and
     * the unit from the resources.
     */
    fun bytes(ctx: Context, n: Long): String {
        val units = listOf(
            1_000_000_000_000L to R.string.ui_bytes_tb, 1_000_000_000L to R.string.ui_bytes_gb,
            1_000_000L to R.string.ui_bytes_mb, 1_000L to R.string.ui_bytes_kb,
        )
        for ((size, unit) in units) {
            if (n >= size) {
                // Exact tenths, cut rather than rounded: nothing left to round.
                val tenths = java.math.BigDecimal.valueOf(n / size * 10 + n % size * 10 / size, 1)
                val number = java.text.NumberFormat.getInstance(ctx.resources.configuration.locales[0]).apply {
                    isGroupingUsed = false
                    minimumFractionDigits = 0
                    maximumFractionDigits = 1
                }.format(tenths)
                return ctx.getString(unit, number)
            }
        }
        return ctx.resources.getQuantityString(R.plurals.ui_bytes, n.toInt(), n)
    }

    /** The time of day at [unix], and the date where that is another day. */
    fun clock(ctx: Context, unix: Long): String {
        val flags = android.text.format.DateUtils.FORMAT_SHOW_TIME or
            (if (android.text.format.DateUtils.isToday(unix * 1000)) 0 else android.text.format.DateUtils.FORMAT_SHOW_DATE)
        return android.text.format.DateUtils.formatDateTime(ctx, unix * 1000, flags)
    }

    /**
     * A package's term as the shim shows it (`shop.rs`, `terms`; `exitfind.rs`):
     * `seconds` where it is sold for hours (an exit on a phone), else `days`;
     * written as fips-exit writes a term (`Term`'s Display): 3 h, 1 h 30 min,
     * 45 min, 90 s.
     */
    fun term(ctx: Context, p: org.json.JSONObject): String {
        if (!p.has("seconds") || p.isNull("seconds")) {
            val days = p.optInt("days")
            return ctx.resources.getQuantityString(R.plurals.shop_days, days, days)
        }
        val seconds = p.optLong("seconds")
        val (h, m, s) = Triple(seconds / 3600, seconds % 3600 / 60, seconds % 60)
        return when {
            h == 0L && m == 0L -> ctx.getString(R.string.ui_term_s, s)
            s != 0L -> ctx.getString(R.string.ui_term_s, seconds)
            h > 0 && m > 0 -> ctx.getString(R.string.ui_term_h_min, h, m)
            h > 0 -> ctx.getString(R.string.ui_term_h, h)
            else -> ctx.getString(R.string.ui_term_min, m)
        }
    }

    // ---- Tables ----------------------------------------------------------

    private fun dp(view: View, n: Int) = (n * view.resources.displayMetrics.density).toInt()

    /** A table: framed, with lines between its rows ([tableRow]). */
    fun table(ctx: Context) = LinearLayout(ctx).apply {
        orientation = LinearLayout.VERTICAL
        setBackgroundResource(R.drawable.bg_table)
        clipToOutline = true
        dividerDrawable = ctx.getDrawable(R.drawable.table_line)
        showDividers = LinearLayout.SHOW_DIVIDER_MIDDLE
    }

    /** [cells] side by side, each as wide as its share of [weights] (else all the same), with lines between. */
    fun tableRow(ctx: Context, cells: List<View>, weights: List<Float> = cells.map { 1f }) = LinearLayout(ctx).apply {
        orientation = LinearLayout.HORIZONTAL
        dividerDrawable = ctx.getDrawable(R.drawable.table_line)
        showDividers = LinearLayout.SHOW_DIVIDER_MIDDLE
        cells.zip(weights).forEach { (cell, weight) ->
            addView(cell, LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.MATCH_PARENT, weight))
        }
    }

    /** By the screen's direction, not the text's: numbers have none, and addresses their own. */
    private fun side(view: TextView, start: Boolean) {
        view.gravity = Gravity.CENTER_VERTICAL
        view.textAlignment = if (start) View.TEXT_ALIGNMENT_VIEW_START else View.TEXT_ALIGNMENT_VIEW_END
    }

    /** The name of a column, for a table's first row; [start] as for its [cell]s. */
    fun columnName(ctx: Context, name: Int, start: Boolean = false) = cell(TextView(ctx), 40, start).apply {
        setText(name)
        setTextAppearance(com.google.android.material.R.style.TextAppearance_Material3_LabelLarge)
        setBackgroundColor(MaterialColors.getColor(this, com.google.android.material.R.attr.colorSurfaceContainerHigh))
        side(this, start) // the appearance has a side of its own
    }

    /**
     * [view] as a cell of a table: names and numbers end at the same edge, or
     * with [start] they start at the same one.
     */
    fun <T : TextView> cell(view: T, height: Int, start: Boolean = false): T = view.apply {
        side(this, start)
        minHeight = dp(this, height)
        setPadding(dp(this, 12), dp(this, 4), dp(this, 12), dp(this, 4))
    }
}
