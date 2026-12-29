package org.fips.android

import android.annotation.SuppressLint
import android.app.TimePickerDialog
import android.content.Context
import android.content.Intent
import android.graphics.Rect
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.text.InputType
import android.view.MotionEvent
import android.view.View
import android.widget.CheckBox
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.RadioButton
import android.widget.RadioGroup
import android.widget.TextView
import androidx.appcompat.app.AppCompatActivity
import androidx.core.widget.NestedScrollView
import com.google.android.material.appbar.MaterialToolbar
import com.google.android.material.button.MaterialButton
import com.google.android.material.dialog.MaterialAlertDialogBuilder
import org.json.JSONObject
import java.util.Calendar
import kotlin.concurrent.thread

/**
 * Selling internet on a local network (`docs/selling-internet.md`): only in
 * a build with the shim's `sell` feature ([SellStore.built]), from
 * Overview's card. Not selling, a form for the session: on which Wi-Fi
 * ("!FIPS" or the phone's own without internet), until when, how
 * much mobile data, the packages, the mints, the name buyers see, when it
 * pauses (the battery level, roaming); the first start asks the owner to
 * confirm what selling means for them. Selling, how it stands (paused, and
 * why), and its stop. The session goes on without this screen:
 * [FipsVpnService] keeps it ([SellKeeper]). Either way, what buyers paid
 * and the selling wallet holds, and its move to the app's wallet; and what
 * they paid by channel and is still to be collected.
 */
class SellActivity : AppCompatActivity() {

    private val handler = Handler(Looper.getMainLooper())
    private val poll = Runnable { refresh() }
    private var resumed = false
    @Volatile private var busy = false
    /** What the body shows: the session (true), the form (false), nothing yet (null). */
    private var showing: Boolean? = null
    /** What the selling wallet holds, in sat, as last heard; null where that is not known. */
    private var held: Long? = null
    /** Why [held] could not be read just now; null where it could. */
    private var unread: String? = null
    /** Whether [held] is to be asked again: always while selling, else after what may change it, until it is told. */
    @Volatile private var askHeld = true
    /** What buyers paid by channel and is not in it yet ([SellStore.owed]), told with [held]. */
    private var owed: JSONObject? = null
    /** Whether a move brings back more than [held]: what the test of a mint, cut off, had locked. */
    private var locked = false
    /** Of [owed], what the session under way does not collect. */
    private var left: JSONObject? = null
    /** Whether that is being collected from here. */
    private var collecting = false
    /** Whether a move to the app's wallet was begun here and is under way. */
    private var moving = false
    /** Where each button on the screen is, by its label ([guard]). */
    private val places = mutableMapOf<String, Place>()
    /** The buttons made, until they are off the screen. */
    private val buttons = mutableListOf<MaterialButton>()
    /** The earnings' place in the body. */
    private var earnings: LinearLayout? = null

    // The form's answers, while it is shown.
    private var hour = 0
    private var minute = 0
    /** Whether that end was chosen, here or before, and is not the one suggested. */
    private var chosen = false
    private var untilButton: MaterialButton? = null
    private var gbField: EditText? = null
    private val packageFields = mutableListOf<List<EditText>>()
    private var mintsField: EditText? = null
    private var nameField: EditText? = null
    private var batteryField: EditText? = null
    private var roamingBox: CheckBox? = null
    private var localChoice: RadioButton? = null
    /** What the form was filled with, or was last kept as: what differs from it was typed since. */
    private var filled: SellStore.Form? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_sell)
        findViewById<MaterialToolbar>(R.id.toolbar).setNavigationOnClickListener { finish() }
        body().viewTreeObserver.addOnGlobalLayoutListener { place() }
        scroll().setOnScrollChangeListener { view: NestedScrollView, _: Int, y: Int, _: Int, before: Int ->
            // Scrolled by hand, the places go along; by a layout, on a body
            // that is shorter now, the buttons come under the finger anew.
            if (!view.isInLayout) places.values.forEach { it.at.offset(0, before - y) }
        }
    }

    override fun onResume() {
        super.onResume()
        resumed = true
        askHeld = true
        refresh()
    }

    override fun onPause() {
        super.onPause()
        keepForm()
        resumed = false
        handler.removeCallbacks(poll)
    }

    /** Ask how selling stands, off the main thread, and show it; again in a while. */
    private fun refresh() {
        handler.removeCallbacks(poll)
        thread(name = "fips-sell") {
            val status = SellStore.status()
            val selling = status.optBoolean("selling")
            // Collected meanwhile, by [SellKeeper]: what is held is another sum.
            val before = owed?.optLong("sat") ?: 0
            if (!selling && before > 0 && SellStore.owed(this).optLong("sat", before) != before) askHeld = true
            val answer = if (selling || askHeld) SellStore.earnings(this) else null
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                if (answer != null && !answer.optBoolean("moving")) {
                    // Not read, what was last told stays, and it is asked again.
                    unread = answer.optString("error").ifEmpty { null }
                    if (answer.has("held")) {
                        held = answer.optLong("held")
                        owed = answer.optJSONObject("owed")
                        locked = answer.optBoolean("locked")
                    }
                    askHeld = selling || unread != null
                }
                render(status)
                if (resumed) handler.postDelayed(poll, POLL_MS)
            }
        }
    }

    private fun render(status: JSONObject) {
        val selling = status.optBoolean("selling")
        if (selling) {
            keepForm()
            showing = true
            left = status.optJSONObject("left")
            showSession(status)
        } else if (SellStore.closing(status)) {
            showing = null
            askHeld = true
            body().apply {
                removeAllViews()
                addView(text(getString(R.string.sell_closing)))
            }
            earnings = null
        } else if (showing != false) {
            // The form is built once: a poll must not undo what is typed.
            showing = false
            showForm(SellStore.endedAtCap(status))
        }
        showNote()
        showEarnings()
    }

    /** At the top, why nobody can buy: no node, or not on the Wi-Fi sold on, or chosen in the form. */
    private fun showNote() {
        val running = FipsVpnService.tunnelActive || runCatching { FipsNative.isRunning() }.getOrDefault(false)
        val local = if (showing == true) SellStore.session(this)?.optBoolean("local") == true else localChoice?.isChecked == true
        note(
            when {
                !running -> getString(R.string.sell_not_running)
                local -> if (LocalWifi.seen == null) getString(R.string.sell_no_local) else null
                FipsVpnService.hotspotStatus == null -> getString(R.string.sell_no_hotspot, HOTSPOT)
                else -> null
            }
        )
        localChoice?.text = getString(R.string.sell_on_local, SellStore.localWifi(this, LocalWifi.seen?.ssid))
    }

    private fun note(text: String?) {
        findViewById<TextView>(R.id.sell_status).apply {
            this.text = text.orEmpty()
            visibility = if (text.isNullOrEmpty()) View.GONE else View.VISIBLE
        }
    }

    private fun scroll() = (body().parent as View).parent as NestedScrollView

    private fun body() = findViewById<LinearLayout>(R.id.sell_body)

    // ---- Selling ---------------------------------------------------------------------

    private fun showSession(status: JSONObject) {
        val body = body()
        body.removeAllViews()
        val paused = status.optBoolean("paused")
        body.addView(header(
            if (paused) getString(R.string.sell_state_paused)
            else getString(R.string.sell_state_selling, SellStore.time(this, status.optLong("until")))
        ))
        if (paused) SellStore.why(this, status)?.let { body.addView(text(getString(R.string.sell_paused_for, it))) }
        body.addView(text(getString(
            R.string.sell_data_used,
            Ui.bytes(this, status.optLong("used")), Ui.bytes(this, status.optLong("bytes")),
        )))
        val live = SellStore.live(status)
        body.addView(text(getString(
            R.string.sell_counts, live, status.optInt("connections"), status.optInt("peers"), SellStore.wifi(this),
        )))
        if (!paused) {
            body.addView(text(
                if (status.optBoolean("announced")) getString(R.string.sell_announced, SellStore.wifi(this))
                else getString(R.string.sell_not_announced)
            ))
        }
        earningsIn(body)
        body.addView(row(button(getString(R.string.sell_stop)) { askStop(live) }))
    }

    private fun askStop(live: Int) {
        if (live == 0) return stop()
        MaterialAlertDialogBuilder(this)
            .setMessage(getString(R.string.sell_stop_live, live))
            .setPositiveButton(R.string.sell_stop) { _, _ -> stop() }
            .setNegativeButton(android.R.string.cancel, null)
            .show()
    }

    private fun stop() {
        busy = true
        thread(name = "fips-sell") {
            SellStore.stop(this)
            SellKeeper.tell(applicationContext, SellStore.owed(this))
            askHeld = true
            runOnUiThread {
                busy = false
                refresh()
            }
        }
    }

    // ---- What was earned -------------------------------------------------------------

    private fun earningsIn(body: LinearLayout) {
        earnings = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }.also { body.addView(it, wide()) }
    }

    /** What the selling wallet holds, and its move; nothing where it holds nothing and nothing is sold. */
    private fun showEarnings() {
        val box = earnings ?: return
        box.removeAllViews()
        unread?.let { box.addView(text(getString(R.string.sell_earned_unread, it))) }
        showOwed(box)
        val sat = held ?: return
        if (sat > 0 || locked || showing == true) box.addView(text(getString(R.string.sell_earned, sat)))
        if (!WalletStore.built) return
        when {
            moving -> box.addView(text(getString(R.string.sell_moving)))
            sat > 0 || locked -> box.addView(row(button(getString(R.string.sell_move)) { move() }))
        }
    }

    /** What buyers paid by channel and is not in the selling wallet yet: while selling, it comes by itself. */
    private fun showOwed(box: LinearLayout) {
        val line = SellStore.owedLine(this, owed) ?: return
        if (showing == true) {
            // What an earlier session is owed at a mint that is not this one's
            // does not come by itself.
            val rest = (owed?.optLong("sat") ?: 0) - (left?.optLong("sat") ?: 0)
            if (rest > 0) box.addView(text(getString(R.string.sell_owed, rest)))
            SellStore.owedLine(this, left)?.let { box.addView(text(it)) }
            return
        }
        box.addView(text(line))
        if (collecting) box.addView(text(getString(R.string.sell_closing)))
        else box.addView(row(button(getString(R.string.sell_collect)) { collect() }))
    }

    private fun collect() {
        if (collecting) return
        collecting = true
        showEarnings()
        thread(name = "fips-sell-collect") {
            val left = SellStore.collect(this)
            SellKeeper.tell(applicationContext, left)
            runOnUiThread {
                collecting = false
                askHeld = true
                if (isFinishing || isDestroyed) return@runOnUiThread
                if (left.has("error") || left.optLong("sat") > 0) {
                    Ui.snack(body(), getString(R.string.sell_collect_failed), long = true, lines = 4)
                }
                refresh()
            }
        }
    }

    private fun move() {
        if (moving) return
        moving = true
        showEarnings()
        thread(name = "fips-sell-move") {
            val state = WalletStore.state(this)
            val answer = (state as? WalletStore.State.Ready)?.let { SellStore.move(this, it.words) }
            runOnUiThread {
                moving = false
                askHeld = true
                if (isFinishing || isDestroyed) return@runOnUiThread
                when {
                    answer != null -> Ui.snack(body(), moved(answer), long = true, lines = 4)
                    state is WalletStore.State.Failed ->
                        Ui.snack(body(), getString(R.string.sell_move_failed, state.why), long = true, lines = 4)
                    else -> askWallet()
                }
                refresh()
            }
        }
    }

    /** What a move came to, in words. */
    private fun moved(answer: JSONObject): String {
        val error = answer.optString("error").ifEmpty { answer.optJSONArray("why")?.optString(0).orEmpty() }
        val sat = answer.optLong("moved")
        val left = answer.optLong("left")
        val lines = mutableListOf<String>()
        if (sat > 0) lines.add(getString(R.string.sell_moved, sat))
        // Not known, where the session ended meanwhile: the reason is told.
        if (answer.optBoolean("full") && !answer.isNull("left")) lines.add(getString(R.string.sell_move_full, left))
        if (error.isNotEmpty()) lines.add(getString(R.string.sell_move_failed, error))
        if (lines.isEmpty() && left > 0) lines.add(getString(R.string.sell_move_little))
        return lines.joinToString("\n").ifEmpty { getString(R.string.sell_moved, 0L) }
    }

    /** There is no wallet to move it to: its screen makes one, or takes the words of one. */
    private fun askWallet() {
        MaterialAlertDialogBuilder(this)
            .setMessage(R.string.sell_move_no_wallet)
            .setPositiveButton(R.string.sell_move_open_wallet) { _, _ -> startActivity(WalletActivity.intent(this)) }
            .setNegativeButton(android.R.string.cancel, null)
            .show()
    }

    // ---- The form --------------------------------------------------------------------

    /** The form, with a word that the last session ended as it carried its data ([endedAtCap]). */
    private fun showForm(endedAtCap: Boolean) {
        val body = body()
        body.removeAllViews()
        packageFields.clear()
        if (endedAtCap) body.addView(text(getString(R.string.sell_ended_cap)))
        earningsIn(body)
        val last = SellStore.last(this)
        chosen = last?.hour != null && last.minute != null
        if (last?.hour != null && last.minute != null) {
            hour = last.hour
            minute = last.minute
        } else {
            // Three hours from now, on the half hour.
            val then = Calendar.getInstance().apply { add(Calendar.MINUTE, 180 + 29) }
            hour = then.get(Calendar.HOUR_OF_DAY)
            minute = if (then.get(Calendar.MINUTE) >= 30) 30 else 0
        }
        body.addView(text(getString(R.string.sell_intro)))

        body.addView(header(getString(R.string.sell_on_label)))
        val onHotspot = RadioButton(this).apply { text = getString(R.string.sell_on_hotspot, HOTSPOT) }
        val onLocal = RadioButton(this).also { localChoice = it }
        val on = RadioGroup(this)
        // With ids of their own, by which the group knows them.
        listOf(onHotspot, onLocal).forEach {
            it.id = View.generateViewId()
            on.addView(it)
        }
        on.check(if (last?.local == true) onLocal.id else onHotspot.id)
        on.setOnCheckedChangeListener { _, _ -> showNote() }
        body.addView(on, wide())

        body.addView(header(getString(R.string.sell_until_label)))
        untilButton = button("") { askUntil() }.also { body.addView(row(it)) }
        showUntil()

        body.addView(header(getString(R.string.sell_data_label)))
        gbField = field(InputType.TYPE_CLASS_NUMBER or InputType.TYPE_NUMBER_FLAG_DECIMAL)
            .apply { setText(last?.gb ?: SellStore.DEFAULT_GB) }
            .also { body.addView(it, wide()) }

        body.addView(header(getString(R.string.sell_packages_label)))
        val packages = last?.packages ?: SellStore.DEFAULT_PACKAGES
        val table = Ui.table(this)
        table.addView(Ui.tableRow(this, listOf(R.string.sell_package_minutes, R.string.sell_package_mb, R.string.sell_package_sat).map { Ui.columnName(this, it) }))
        body.addView(table, wide().apply { topMargin = dp(4) })
        for (i in 0 until PACKAGES_SHOWN) {
            val p = packages.getOrNull(i)
            val fields = listOf(
                field(InputType.TYPE_CLASS_NUMBER, getString(R.string.sell_package_minutes)).apply { setText(shown(p?.minutes?.toLong())) },
                field(InputType.TYPE_CLASS_NUMBER, getString(R.string.sell_package_mb)).apply { setText(shown(p?.mb)) },
                field(InputType.TYPE_CLASS_NUMBER, getString(R.string.sell_package_sat)).apply { setText(shown(p?.sat)) },
            )
            packageFields.add(fields)
            fields.forEach { Ui.cell(it, 48).setBackgroundResource(R.drawable.bg_table_cell) }
            table.addView(Ui.tableRow(this, fields))
        }

        body.addView(header(getString(R.string.sell_mints_label)))
        mintsField = field(InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI or InputType.TYPE_TEXT_FLAG_MULTI_LINE)
            .apply { setText(last?.mints?.joinToString("\n").orEmpty()) }
            .also { body.addView(it, wide()) }
        if (last?.mints.isNullOrEmpty()) offerWalletMints()

        body.addView(header(getString(R.string.sell_name_label)))
        nameField = field(InputType.TYPE_CLASS_TEXT).apply { setText(last?.name.orEmpty()) }
            .also { body.addView(it, wide()) }

        body.addView(header(getString(R.string.sell_battery_label)))
        batteryField = field(InputType.TYPE_CLASS_NUMBER)
            .apply { setText((if (last == null) SellStore.DEFAULT_BATTERY else last.battery)?.toString().orEmpty()) }
            .also { body.addView(it, wide()) }
        roamingBox = CheckBox(this).apply {
            text = getString(R.string.sell_roaming)
            isChecked = last?.roaming == true
        }.also { body.addView(it, wide()) }

        body.addView(row(button(getString(R.string.sell_start)) { start() }))
        filled = typed()
    }

    /** The form as it stands, right or wrong: what is no number is shown empty again. */
    private fun typed() = SellStore.Form(
        hour.takeIf { chosen }, minute.takeIf { chosen },
        textOf(gbField),
        packageFields.map { fields -> fields.map { textOf(it) } }.map {
            SellStore.Pkg(it[0].toIntOrNull() ?: 0, it[1].toLongOrNull() ?: 0, it[2].toLongOrNull() ?: 0)
        },
        textOf(mintsField).split(Regex("\\s+")).filter { it.isNotEmpty() }.distinct(),
        textOf(nameField),
        textOf(batteryField).toIntOrNull(),
        roamingBox?.isChecked == true,
        localChoice?.isChecked == true,
    )

    /** A package's number as its field shows it: one not given (0) is empty. */
    private fun shown(n: Long?) = n?.takeIf { it != 0L }?.toString().orEmpty()

    private fun textOf(field: EditText?) = field?.text?.toString()?.trim().orEmpty()

    /**
     * Keep what was typed into the form, where it is shown: it goes with the
     * screen otherwise. An end only suggested is not kept: the next time it
     * is three hours from then.
     */
    private fun keepForm() {
        if (showing != false) return
        val form = typed()
        if (form == filled) return
        SellStore.keepLast(this, form)
        filled = form
    }

    /** The mints this phone's wallet holds coins at, where it has one: offered first. */
    private fun offerWalletMints() {
        if (!WalletStore.built || WalletStore.state(this) !is WalletStore.State.Ready) return
        thread(name = "fips-sell") {
            val held = WalletStore.call(this, "balance").optJSONArray("mints")
            val mints = (0 until (held?.length() ?: 0)).mapNotNull { held?.optJSONObject(it)?.optString("mint")?.ifEmpty { null } }
            runOnUiThread {
                val field = mintsField ?: return@runOnUiThread
                if (field.text.isNullOrBlank() && mints.isNotEmpty()) {
                    // Offered, not typed.
                    keepForm()
                    field.setText(mints.joinToString("\n"))
                    filled = typed()
                }
            }
        }
    }

    private fun askUntil() {
        TimePickerDialog(this, { _, h, m ->
            hour = h
            minute = m
            chosen = true
            showUntil()
        }, hour, minute, android.text.format.DateFormat.is24HourFormat(this)).show()
    }

    private fun showUntil() {
        untilButton?.text = SellStore.time(this, until())
    }

    /** The session's end: the time of day asked, next. */
    private fun until(): Long {
        val now = Calendar.getInstance()
        val at = (now.clone() as Calendar).apply {
            set(Calendar.HOUR_OF_DAY, hour)
            set(Calendar.MINUTE, minute)
            set(Calendar.SECOND, 0)
            set(Calendar.MILLISECOND, 0)
            if (!after(now)) add(Calendar.DAY_OF_MONTH, 1)
        }
        return at.timeInMillis / 1000
    }

    private fun start() {
        val anchor = body()
        val until = until()
        val minutes = (until - System.currentTimeMillis() / 1000) / 60
        if (minutes < SellStore.LEAST_MINUTES || minutes > SellStore.MOST_MINUTES) {
            return Ui.snack(anchor, getString(R.string.sell_wrong_until))
        }
        val typed = typed()
        val gbText = typed.gb.replace(',', '.')
        val bytes = gbText.toBigDecimalOrNull()?.movePointRight(9)?.toLong() ?: 0
        if (bytes <= 0) return Ui.snack(anchor, getString(R.string.sell_wrong_data))
        val packages = typed.packages.filter { !it.empty }
        if (packages.isEmpty() || packages.any { !it.valid }) {
            return Ui.snack(anchor, getString(R.string.sell_wrong_packages, SellStore.LEAST_PACKAGE_MINUTES))
        }
        if (typed.mints.isEmpty() || typed.mints.any { !SellStore.isMint(it) }) {
            return Ui.snack(anchor, getString(R.string.sell_wrong_mints))
        }
        if (typed.battery == null || typed.battery !in 0..100) return Ui.snack(anchor, getString(R.string.sell_wrong_battery))
        val form = typed.copy(hour = hour, minute = minute, gb = gbText)
        SellStore.keepLast(this, form)
        chosen = true
        filled = typed()
        val params = SellStore.params(this, until, bytes, packages, form)
        if (SellStore.confirmed(this)) begin(params) else askConfirm(params)
    }

    /** The first time: what selling means for the owner, to confirm. */
    private fun askConfirm(params: JSONObject) {
        MaterialAlertDialogBuilder(this)
            .setTitle(R.string.sell_confirm_title)
            .setMessage(R.string.sell_confirm_text)
            .setPositiveButton(R.string.sell_confirm_ok) { _, _ ->
                SellStore.confirm(this)
                begin(params)
            }
            .setNegativeButton(android.R.string.cancel, null)
            .show()
    }

    private fun begin(params: JSONObject) {
        if (busy) return
        if (SessionStore.active(this)) return Ui.snack(body(), getString(R.string.sell_in_session), long = true)
        busy = true
        thread(name = "fips-sell") {
            val answer = SellStore.start(this, params)
            runOnUiThread {
                busy = false
                if (isFinishing || isDestroyed) return@runOnUiThread
                val error = answer.optString("error")
                if (error.isNotEmpty()) Ui.snack(body(), getString(R.string.sell_failed, error), long = true)
                refresh()
            }
        }
    }

    // ---- Views -----------------------------------------------------------------------

    private fun text(s: String) = TextView(this).apply {
        text = s
        setTextAppearance(com.google.android.material.R.style.TextAppearance_Material3_BodyMedium)
        setPadding(0, dp(4), 0, dp(4))
    }

    private fun header(s: String) = TextView(this).apply {
        text = s
        setTextAppearance(com.google.android.material.R.style.TextAppearance_Material3_TitleSmall)
        setPadding(0, dp(20), 0, dp(4))
    }

    private fun button(label: String, onClick: (View) -> Unit) =
        MaterialButton(this, null, com.google.android.material.R.attr.borderlessButtonStyle).apply {
            text = label
            setOnClickListener { if (!busy) onClick(it) }
            guard(this)
            buttons.add(this)
        }

    /** Where on the screen a button is; since when it is where another one was, and since when it is gone: 0 where it is not. */
    private data class Place(val at: Rect, val tookAt: Long, val goneAt: Long)

    /** After a layout: which buttons are now where another one was a moment ago. */
    private fun place() {
        buttons.removeAll { !it.isAttachedToWindow }
        val scroll = scroll()
        val now = SystemClock.uptimeMillis()
        // One that is gone counts for a moment more: the body may be built twice.
        places.values.removeAll { it.goneAt > 0 && now - it.goneAt > SETTLED_MS }
        val before = places.toMap()
        val here = buttons.map { it.text.toString() }
        for ((label, place) in before) if (label !in here && place.goneAt == 0L) places[label] = place.copy(goneAt = now)
        for (button in buttons) {
            val label = button.text.toString()
            val at = Rect(0, 0, button.width, button.height)
            scroll.offsetDescendantRectToMyCoords(button, at)
            at.offset(0, -scroll.scrollY)
            val was = before[label]
            val took = when {
                was != null && was.goneAt == 0L && was.at == at -> was.tookAt
                before.any { (other, place) -> other != label && Rect.intersects(place.at, at) } -> now
                else -> was?.tookAt ?: 0L
            }
            places[label] = Place(at, took, 0L)
        }
    }

    /**
     * No touch on a [button] that took another one's place a moment before the
     * finger came down. What comes in by itself adds and takes away lines, and
     * *Move to the wallet* is where *Collect now* was as soon as it is
     * collected: a tap meant for the one must not be one on the other.
     */
    @SuppressLint("ClickableViewAccessibility") // A click that is no touch goes through.
    private fun guard(button: MaterialButton) {
        var refused = false
        button.setOnTouchListener { _, event ->
            if (event.actionMasked == MotionEvent.ACTION_DOWN) {
                val took = places[button.text.toString()]?.tookAt ?: 0L
                refused = took > 0 && event.eventTime < took + SETTLED_MS
            }
            refused
        }
    }

    private fun row(vararg views: View) = LinearLayout(this).apply {
        orientation = LinearLayout.HORIZONTAL
        views.forEach { addView(it) }
    }

    private fun field(type: Int, hint: String? = null) = EditText(this).apply {
        inputType = type
        this.hint = hint
    }

    private fun wide() = LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT)

    private fun dp(n: Int) = (n * resources.displayMetrics.density).toInt()

    companion object {
        private const val POLL_MS = 2000L
        /** How long a button takes no touch where another one was: longer than it takes to see that it moved. */
        private const val SETTLED_MS = 700L
        private const val PACKAGES_SHOWN = 3
        private const val HOTSPOT = SellStore.HOTSPOT

        fun intent(context: Context) = Intent(context, SellActivity::class.java)
    }
}
