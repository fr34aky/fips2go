package org.fips.android

import android.content.ActivityNotFoundException
import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.Color
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.PersistableBundle
import android.text.InputType
import android.view.View
import android.view.WindowManager
import android.widget.EditText
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView
import androidx.appcompat.app.AlertDialog
import androidx.appcompat.app.AppCompatActivity
import com.google.android.material.appbar.MaterialToolbar
import com.google.android.material.button.MaterialButton
import org.json.JSONArray
import org.json.JSONObject
import java.text.DateFormat
import java.util.Date
import kotlin.concurrent.thread

/**
 * The in-app wallet (`shim/src/wallet.rs`, `docs/wallet.md`): only in a build
 * with the shim's `wallet` feature. What it holds, at which mints, and at most;
 * a top-up by a Lightning invoice paid from another wallet; a token sent out
 * to another wallet, or received from one; what it gave out that is not known
 * to be redeemed, to take back; its words, and the money found again from
 * them.
 *
 * A top-up under way is kept (its invoice, in the app's preferences; the
 * quote, in the wallet): leaving the screen loses nothing, and it is asked
 * about again on return.
 */
class WalletActivity : AppCompatActivity() {

    @Volatile private var busy = false
    private var resumed = false
    private var asking = false
    private val handler = Handler(Looper.getMainLooper())
    private val poll = Runnable { askTopUp() }
    /** The line of the top-up under way that says what became of it. */
    private var topUpState: TextView? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // Its words and its tokens are money: not in screenshots, nor in the
        // list of recent apps.
        window.setFlags(WindowManager.LayoutParams.FLAG_SECURE, WindowManager.LayoutParams.FLAG_SECURE)
        setContentView(R.layout.activity_wallet)
        findViewById<MaterialToolbar>(R.id.toolbar).setNavigationOnClickListener { finish() }
    }

    override fun onResume() {
        super.onResume()
        resumed = true
        refresh()
    }

    override fun onPause() {
        super.onPause()
        resumed = false
        handler.removeCallbacks(poll)
    }

    /** Ask the wallet, off the main thread; [then] on it with the answer. */
    private fun call(action: String, params: JSONObject = JSONObject(), words: String? = null, then: (JSONObject) -> Unit) {
        thread(name = "fips-wallet") {
            val answer = WalletStore.call(this, action, params, words)
            runOnUiThread { if (!isFinishing && !isDestroyed) then(answer) }
        }
    }

    private fun status(text: String?) {
        findViewById<TextView>(R.id.wallet_status).apply {
            this.text = text.orEmpty()
            visibility = if (text.isNullOrEmpty()) View.GONE else View.VISIBLE
        }
    }

    private fun body() = findViewById<LinearLayout>(R.id.wallet_body)

    private fun refresh() {
        topUpState = null
        val body = body()
        body.removeAllViews()
        when (WalletStore.state(this)) {
            WalletStore.State.None -> {
                body.addView(text(getString(R.string.wallet_intro, CAP_SAT)))
                body.addView(row(
                    button(getString(R.string.wallet_make)) { make() },
                    button(getString(R.string.wallet_restore_from_words)) { askWords() },
                ))
            }
            WalletStore.State.Unreadable -> {
                body.addView(text(getString(R.string.wallet_unreadable)))
                body.addView(row(
                    button(getString(R.string.wallet_enter_words)) { askWords() },
                    button(getString(R.string.wallet_start_new)) { startOver() },
                ))
            }
            is WalletStore.State.Failed -> {
                body.addView(text(getString(R.string.wallet_failed, (WalletStore.state(this) as? WalletStore.State.Failed)?.why ?: "")))
                body.addView(row(button(getString(R.string.wallet_try_again)) { refresh() }))
            }
            is WalletStore.State.Ready -> {
                body.addView(text(getString(R.string.wallet_asking)))
                call("balance") { render(it) }
            }
        }
    }

    private fun render(b: JSONObject) {
        val body = body()
        body.removeAllViews()
        if (b.has("error")) {
            body.addView(text(getString(R.string.wallet_read_error, b.optString("error"))))
            return
        }
        val mints = b.optJSONArray("mints") ?: JSONArray()
        val lines = mutableListOf(getString(R.string.wallet_total, b.optLong("total"), b.optLong("cap")))
        for (i in 0 until mints.length()) {
            val m = mints.optJSONObject(i) ?: continue
            lines += getString(R.string.wallet_at_mint, m.optLong("sat"), m.optString("mint"))
        }
        if (mints.length() == 0) lines += getString(R.string.wallet_no_mint_yet)
        b.optLong("minted").takeIf { it > 0 }?.let { lines += getString(R.string.wallet_minted, it) }
        b.optLong("unlisted").takeIf { it > 0 }?.let {
            lines += getString(R.string.wallet_unlisted, it)
        }
        val unheard = b.optJSONArray("unheard")
        for (i in 0 until (unheard?.length() ?: 0)) lines += getString(R.string.wallet_unheard, unheard!!.optString(i))
        body.addView(header(getString(R.string.wallet_holds)))
        body.addView(text(lines.joinToString("\n")))
        body.addView(row(
            button(getString(R.string.wallet_top_up)) { askTopUpAmount(b) },
            button(getString(R.string.wallet_receive_token)) { askReceive() },
        ))
        body.addView(row(
            button(getString(R.string.wallet_send_token)) { askSend(b) },
            button(getString(R.string.wallet_restore_at_mint)) { askRestore(b) },
        ))

        pendingTopUp()?.let { body.addView(header(getString(R.string.wallet_top_up_under_way))); body.addView(topUpCard(it)); schedule(0) }

        val out = b.optJSONArray("out") ?: JSONArray()
        if (out.length() > 0) {
            body.addView(header(getString(R.string.wallet_given_out)))
            body.addView(text(getString(R.string.wallet_given_out_explained)))
            for (i in out.length() - 1 downTo 0) body.addView(outRow(out.optJSONObject(i) ?: continue))
        }

        body.addView(header(getString(R.string.wallet_its_words)))
        body.addView(text(getString(R.string.wallet_words_explained)))
        body.addView(row(button(getString(R.string.wallet_show_words)) { showWords() }))
    }

    private fun outRow(o: JSONObject): View {
        val box = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL; setPadding(0, dp(6), 0, dp(6)) }
        val at = DateFormat.getDateTimeInstance(DateFormat.MEDIUM, DateFormat.SHORT).format(Date(o.optLong("at") * 1000))
        val sat = o.optLong("sat")
        val mint = o.optString("mint")
        val exit = "${o.optString("npub").take(16)}…"
        box.addView(text(when {
            o.isNull("npub") -> getString(R.string.wallet_out_elsewhere, sat, mint, at)
            o.optString("package") == WalletStore.FOR_CHANNEL -> getString(R.string.wallet_out_channel, sat, mint, exit, at)
            else -> getString(R.string.wallet_out_package, sat, mint, o.optString("package"), exit, at)
        }))
        val id = o.optString("id")
        box.addView(row(
            button(getString(R.string.wallet_copy_it)) {
                call("token", JSONObject().put("id", id)) { a ->
                    if (a.has("error")) status(a.optString("error")) else copySecret(getString(R.string.wallet_clip_token), a.optString("token"))
                }
            },
            button(getString(R.string.wallet_redeemed_q)) {
                call("settled", JSONObject().put("id", id)) { a ->
                    status(when {
                        a.has("error") -> a.optString("error")
                        a.optString("state") == "redeemed" -> getString(R.string.wallet_redeemed)
                        a.optString("state") == "gone" -> getString(R.string.wallet_gone)
                        a.optString("state") == "under-way" -> getString(R.string.wallet_under_way)
                        else -> getString(R.string.wallet_not_redeemed)
                    })
                    refresh()
                }
            },
            button(getString(R.string.wallet_take_back)) { takeBack(id) },
        ))
        return box
    }

    private fun takeBack(id: String) {
        AlertDialog.Builder(this)
            .setTitle(R.string.wallet_take_back_title)
            .setMessage(R.string.wallet_take_back_message)
            .setPositiveButton(R.string.wallet_take_back) { _, _ ->
                status(getString(R.string.wallet_taking_back))
                call("take_back", JSONObject().put("id", id)) { a ->
                    status(if (a.has("error")) a.optString("error") else getString(R.string.wallet_taken_back, a.optLong("sat")))
                    refresh()
                }
            }
            .setNegativeButton(R.string.wallet_cancel, null)
            .show()
    }

    // ---- words ----------------------------------------------------------

    private fun make() {
        if (busy) return
        busy = true
        call("new_words") { a ->
            busy = false
            if (a.has("error")) return@call status(a.optString("error"))
            val words = a.optString("words")
            WalletStore.store(this, words)
            showWords(words, made = true)
        }
    }

    private fun showWords(given: String? = null, made: Boolean = false) {
        val words = given ?: WalletStore.words(this) ?: return
        val numbered = words.split(" ").mapIndexed { i, w -> "${i + 1}. $w" }.joinToString("\n")
        AlertDialog.Builder(this)
            .setTitle(if (made) R.string.wallet_write_down_title else R.string.wallet_words_title)
            .setMessage(if (made) getString(R.string.wallet_made_message, numbered) else numbered)
            .setPositiveButton(R.string.wallet_wrote_them_down) { _, _ -> refresh() }
            .setCancelable(false)
            .show()
    }

    private fun askWords() {
        val field = EditText(this).apply {
            hint = getString(R.string.wallet_words_hint)
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS or
                InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD or InputType.TYPE_TEXT_FLAG_MULTI_LINE
            maxLines = 4
        }
        AlertDialog.Builder(this)
            .setTitle(R.string.wallet_words_title)
            .setMessage(R.string.wallet_words_message)
            .setView(boxed(field))
            .setPositiveButton(R.string.wallet_use_them) { _, _ ->
                call("check_words", JSONObject().put("words", field.text.toString())) { a ->
                    if (a.has("error")) return@call status(a.optString("error"))
                    WalletStore.store(this, a.optString("words"))
                    status(getString(R.string.wallet_words_kept))
                    refresh()
                }
            }
            .setNegativeButton(R.string.wallet_cancel, null)
            .show()
    }

    private fun startOver() {
        AlertDialog.Builder(this)
            .setTitle(R.string.wallet_start_over_title)
            .setMessage(R.string.wallet_start_over_message)
            .setPositiveButton(R.string.wallet_start_new_one) { _, _ -> make() }
            .setNegativeButton(R.string.wallet_cancel, null)
            .show()
    }

    // ---- money in and out -----------------------------------------------

    private fun knownMints(b: JSONObject): List<String> {
        val mints = b.optJSONArray("mints") ?: JSONArray()
        val known = (0 until mints.length()).mapNotNull { mints.optJSONObject(it)?.optString("mint") }
        return (listOfNotNull(intent.getStringExtra(EXTRA_MINT)) + known).distinct()
    }

    private fun askTopUpAmount(b: JSONObject) {
        val sat = numberField(getString(R.string.wallet_sat_hint))
        val mint = EditText(this).apply {
            hint = "https://mint…"
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI
            setText(knownMints(b).firstOrNull().orEmpty())
        }
        AlertDialog.Builder(this)
            .setTitle(R.string.wallet_top_up_title)
            .setMessage(R.string.wallet_top_up_message)
            .setView(boxed(sat, mint))
            .setPositiveButton(R.string.wallet_ask_invoice) { _, _ ->
                val n = sat.text.toString().toLongOrNull() ?: return@setPositiveButton
                busy = true
                status(getString(R.string.wallet_asking_invoice))
                call("top_up", JSONObject().put("mint", mint.text.toString().trim()).put("sat", n)) { a ->
                    busy = false
                    if (a.has("error")) return@call status(a.optString("error"))
                    status(null)
                    keepTopUp(a)
                    refresh()
                }
            }
            .setNegativeButton(R.string.wallet_cancel, null)
            .show()
    }

    private fun topUpCard(t: JSONObject): View {
        val box = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        val ends = t.optLong("expires").takeIf { it > 0 }?.let { DateFormat.getTimeInstance(DateFormat.SHORT).format(Date(it * 1000)) }
        val pay = if (ends != null) {
            getString(R.string.wallet_pay_invoice_by, t.optLong("sat"), ends, t.optString("mint"))
        } else {
            getString(R.string.wallet_pay_invoice, t.optLong("sat"), t.optString("mint"))
        }
        box.addView(text(pay).also { topUpState = it })
        t.optJSONObject("qr")?.let { qr ->
            box.addView(ImageView(this).apply {
                adjustViewBounds = true
                maxWidth = dp(320)
                contentDescription = getString(R.string.wallet_qr_description)
                setImageBitmap(qrBitmap(qr))
            })
        }
        box.addView(TextView(this).apply {
            text = t.optString("request")
            maxLines = 3
            ellipsize = android.text.TextUtils.TruncateAt.MIDDLE
            setTextAppearance(R.style.Widget_Fips_Mono)
            setTextIsSelectable(true)
        })
        box.addView(row(
            button(getString(R.string.wallet_open_in_wallet)) {
                try {
                    startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(t.optString("link"))))
                } catch (e: ActivityNotFoundException) {
                    Ui.snack(it, getString(R.string.wallet_no_wallet_app))
                }
            },
            button(getString(R.string.wallet_copy)) {
                Ui.copy(it, getString(R.string.wallet_clip_invoice), t.optString("request"), getString(R.string.wallet_copied))
            },
            button(getString(R.string.wallet_forget_it)) {
                AlertDialog.Builder(this)
                    .setTitle(R.string.wallet_forget_title)
                    .setMessage(R.string.wallet_forget_message)
                    .setPositiveButton(R.string.wallet_stop_waiting) { _, _ ->
                        val params = JSONObject().put("mint", t.optString("mint")).put("quote", t.optString("quote"))
                        call("forget_top_up", params) { a ->
                            when {
                                a.has("error") -> status(getString(R.string.wallet_forget_not_heard, a.optString("error")))
                                !a.optBoolean("forgotten") -> status(getString(R.string.wallet_forget_paid_already))
                                else -> forgetTopUp()
                            }
                            refresh()
                        }
                    }
                    .setNegativeButton(R.string.wallet_cancel, null)
                    .show()
            },
        ))
        return box
    }

    private fun schedule(delay: Long) {
        handler.removeCallbacks(poll)
        if (resumed && pendingTopUp() != null) handler.postDelayed(poll, delay)
    }

    private fun askTopUp() {
        val t = pendingTopUp() ?: return
        if (asking) return
        asking = true
        call("top_up_state", JSONObject().put("mint", t.optString("mint")).put("quote", t.optString("quote"))) { a ->
            asking = false
            val state = topUpState
            when {
                a.has("error") -> {
                    state?.text = getString(R.string.wallet_mint_not_heard_retry, a.optString("error"))
                    schedule(POLL_MS)
                }
                a.optString("state") == "minted" -> {
                    forgetTopUp()
                    status(getString(R.string.wallet_topped_up, a.optLong("sat")))
                    refresh()
                }
                a.optString("state") == "issued" -> {
                    forgetTopUp()
                    status(getString(R.string.wallet_issued_before, a.optLong("sat")))
                    refresh()
                }
                else -> {
                    // By this phone's clock: which may be wrong. Asked no more,
                    // but not lost if it was paid even so (the wallet mints it
                    // when it is next opened).
                    val ended = t.optLong("expires").let { it > 0 && it + ENDED_GRACE_S < System.currentTimeMillis() / 1000 }
                    if (ended) {
                        forgetTopUp()
                        status(getString(R.string.wallet_invoice_ended))
                        refresh()
                    } else {
                        schedule(POLL_MS)
                    }
                }
            }
        }
    }

    private fun askReceive() {
        val field = EditText(this).apply {
            hint = "cashuB…"
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS or InputType.TYPE_TEXT_FLAG_MULTI_LINE
            maxLines = 4
        }
        AlertDialog.Builder(this)
            .setTitle(R.string.wallet_receive_title)
            .setMessage(R.string.wallet_receive_message)
            .setView(boxed(field))
            .setPositiveButton(R.string.wallet_receive) { _, _ ->
                status(getString(R.string.wallet_receiving))
                call("receive", JSONObject().put("token", field.text.toString().trim())) { a ->
                    status(if (a.has("error")) a.optString("error") else getString(R.string.wallet_received, a.optLong("sat"), a.optString("mint")))
                    refresh()
                }
            }
            .setNegativeButton(R.string.wallet_cancel, null)
            .show()
    }

    private fun askSend(b: JSONObject) {
        val sat = numberField(getString(R.string.wallet_sat_hint))
        AlertDialog.Builder(this)
            .setTitle(R.string.wallet_send_title)
            .setMessage(R.string.wallet_send_message)
            .setView(boxed(sat))
            .setPositiveButton(R.string.wallet_make_it) { _, _ ->
                val n = sat.text.toString().toLongOrNull() ?: return@setPositiveButton
                val mints = JSONArray(knownMints(b))
                call("send", JSONObject().put("mints", mints).put("sat", n)) { a ->
                    if (a.has("error")) return@call status(a.optString("error"))
                    copySecret(getString(R.string.wallet_clip_token), a.optString("token"))
                    status(getString(R.string.wallet_sent_copied, a.optLong("sat")))
                    refresh()
                }
            }
            .setNegativeButton(R.string.wallet_cancel, null)
            .show()
    }

    private fun askRestore(b: JSONObject) {
        val mint = EditText(this).apply {
            hint = "https://mint…"
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI
            setText(knownMints(b).firstOrNull().orEmpty())
        }
        AlertDialog.Builder(this)
            .setTitle(R.string.wallet_restore_title)
            .setMessage(R.string.wallet_restore_message)
            .setView(boxed(mint))
            .setPositiveButton(R.string.wallet_restore) { _, _ ->
                status(getString(R.string.wallet_restoring))
                call("restore", JSONObject().put("mint", mint.text.toString().trim())) { a ->
                    status(if (a.has("error")) a.optString("error") else
                        getString(R.string.wallet_restored, a.optLong("unspent"), a.optLong("spent"), a.optLong("pending")))
                    refresh()
                }
            }
            .setNegativeButton(R.string.wallet_cancel, null)
            .show()
    }

    // ---- what is kept of a top-up ---------------------------------------

    private fun prefs() = getSharedPreferences("fips", Context.MODE_PRIVATE)

    private fun pendingTopUp(): JSONObject? =
        prefs().getString(KEY_TOPUP, null)?.let { runCatching { JSONObject(it) }.getOrNull() }

    private fun keepTopUp(t: JSONObject) {
        prefs().edit().putString(KEY_TOPUP, t.toString()).apply()
    }

    private fun forgetTopUp() {
        prefs().edit().remove(KEY_TOPUP).apply()
        handler.removeCallbacks(poll)
    }

    // ---- views ----------------------------------------------------------

    private fun copySecret(label: String, text: String) {
        val clip = ClipData.newPlainText(label, text)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            clip.description.extras = PersistableBundle().apply { putBoolean(ClipDescription.EXTRA_IS_SENSITIVE, true) }
        }
        getSystemService(ClipboardManager::class.java)?.setPrimaryClip(clip)
    }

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
        }

    private fun row(vararg views: View) = LinearLayout(this).apply {
        orientation = LinearLayout.HORIZONTAL
        views.forEach { addView(it) }
    }

    private fun numberField(hint: String) = EditText(this).apply {
        this.hint = hint
        inputType = InputType.TYPE_CLASS_NUMBER
    }

    private fun boxed(vararg fields: View) = LinearLayout(this).apply {
        orientation = LinearLayout.VERTICAL
        setPadding(dp(20), dp(8), dp(20), 0)
        fields.forEach {
            addView(it, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT))
        }
    }

    private fun qrBitmap(qr: JSONObject): Bitmap {
        val width = qr.optInt("width")
        val modules = qr.optString("modules")
        val quiet = 4
        val size = width + 2 * quiet
        val bitmap = Bitmap.createBitmap(size, size, Bitmap.Config.ARGB_8888)
        for (y in 0 until size) for (x in 0 until size) {
            val inside = x in quiet until quiet + width && y in quiet until quiet + width
            val dark = inside && modules.getOrNull((y - quiet) * width + (x - quiet)) == '1'
            bitmap.setPixel(x, y, if (dark) Color.BLACK else Color.WHITE)
        }
        return Bitmap.createScaledBitmap(bitmap, size * 8, size * 8, false)
    }

    private fun dp(n: Int) = (n * resources.displayMetrics.density).toInt()

    companion object {
        /** The shim's cap (`wallet::CAP_SAT`), for the words before a wallet exists. */
        const val CAP_SAT = 20_000
        /** A mint to offer first: one the exit whose screen led here takes. */
        const val EXTRA_MINT = "mint"
        private const val KEY_TOPUP = "wallet_topup"
        private const val POLL_MS = 3000L
        /** Asked about this long past its end by this phone's clock. */
        private const val ENDED_GRACE_S = 120L

        fun intent(context: Context, mint: String? = null) =
            Intent(context, WalletActivity::class.java).apply { mint?.let { putExtra(EXTRA_MINT, it) } }
    }
}
