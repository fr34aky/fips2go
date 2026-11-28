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
                body.addView(text(
                    "This app can hold a little money in a Cashu wallet of its own, to pay paid exits with: at most " +
                        "${CAP_SAT} sat. It is filled from another wallet, by Lightning, and what it holds goes back " +
                        "out as a token. Its money is twelve words, which you write down: they are not this phone's " +
                        "fips identity, and any Cashu wallet that restores from words finds the money again with them.",
                ))
                body.addView(row(button("Make a wallet") { make() }, button("Restore from words") { askWords() }))
            }
            WalletStore.State.Unreadable -> {
                body.addView(text(
                    "This phone has a wallet, but its words cannot be read here any more (the key that sealed them " +
                        "is gone). Its money is not lost while you have the words: enter them, then restore at the " +
                        "mints it was at.",
                ))
                body.addView(row(button("Enter its words") { askWords() }, button("Start a new wallet") { startOver() }))
            }
            is WalletStore.State.Failed -> {
                body.addView(text("The wallet's words could not be read just now (${(WalletStore.state(this) as? WalletStore.State.Failed)?.why ?: ""}). They are not lost: try again."))
                body.addView(row(button("Try again") { refresh() }))
            }
            is WalletStore.State.Ready -> {
                body.addView(text("Asking the wallet and its mints…"))
                call("balance") { render(it) }
            }
        }
    }

    private fun render(b: JSONObject) {
        val body = body()
        body.removeAllViews()
        if (b.has("error")) {
            body.addView(text("The wallet could not be read: ${b.optString("error")}"))
            return
        }
        val mints = b.optJSONArray("mints") ?: JSONArray()
        val lines = mutableListOf("${b.optLong("total")} sat, of at most ${b.optLong("cap")}.")
        for (i in 0 until mints.length()) {
            val m = mints.optJSONObject(i) ?: continue
            lines += "${m.optLong("sat")} sat at ${m.optString("mint")}"
        }
        if (mints.length() == 0) lines += "It has been at no mint yet: a top-up names one."
        b.optLong("minted").takeIf { it > 0 }?.let { lines += "$it sat of a top-up paid before were minted just now." }
        b.optLong("unlisted").takeIf { it > 0 }?.let {
            lines += "$it sat are of keysets their mint no longer lists: they are no use there, and are kept aside, not spent."
        }
        val unheard = b.optJSONArray("unheard")
        for (i in 0 until (unheard?.length() ?: 0)) lines += "Not heard just now: ${unheard!!.optString(i)}."
        body.addView(header("Holds"))
        body.addView(text(lines.joinToString("\n")))
        body.addView(row(button("Top up") { askTopUpAmount(b) }, button("Receive a token") { askReceive() }))
        body.addView(row(button("Send as a token") { askSend(b) }, button("Restore at a mint") { askRestore(b) }))

        pendingTopUp()?.let { body.addView(header("Top-up under way")); body.addView(topUpCard(it)); schedule(0) }

        val out = b.optJSONArray("out") ?: JSONArray()
        if (out.length() > 0) {
            body.addView(header("Given out, not known to be redeemed"))
            body.addView(text(
                "A token is the wallet's money until whoever it is for redeems it. One whose purchase was not known " +
                    "to arrive can be sent again from the exit's screen (the same token is the same purchase), or " +
                    "taken back here while nobody redeemed it.",
            ))
            for (i in out.length() - 1 downTo 0) body.addView(outRow(out.optJSONObject(i) ?: continue))
        }

        body.addView(header("Its words"))
        body.addView(text("Twelve words are this wallet's money: whoever has them has it. Write them down, away from this phone."))
        body.addView(row(button("Show its words") { showWords() }))
    }

    private fun outRow(o: JSONObject): View {
        val box = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL; setPadding(0, dp(6), 0, dp(6)) }
        val forWhom = when {
            o.isNull("npub") -> "for you to take elsewhere"
            o.optString("package") == WalletStore.FOR_CHANNEL -> "for a channel at ${o.optString("npub").take(16)}…"
            else -> "for package ${o.optString("package")} at ${o.optString("npub").take(16)}…"
        }
        val at = DateFormat.getDateTimeInstance(DateFormat.MEDIUM, DateFormat.SHORT).format(Date(o.optLong("at") * 1000))
        box.addView(text("${o.optLong("sat")} sat at ${o.optString("mint")}, $forWhom, since $at"))
        val id = o.optString("id")
        box.addView(row(
            button("Copy it") {
                call("token", JSONObject().put("id", id)) { a ->
                    if (a.has("error")) status(a.optString("error")) else copySecret("Cashu token", a.optString("token"))
                }
            },
            button("Redeemed?") {
                call("settled", JSONObject().put("id", id)) { a ->
                    status(when {
                        a.has("error") -> a.optString("error")
                        a.optString("state") == "redeemed" -> "It was redeemed: it is struck off."
                        a.optString("state") == "gone" -> "Nothing of it is out any more (redeemed, or taken back): struck off."
                        a.optString("state") == "under-way" -> "The wallet is still at work on it: ask again in a moment."
                        else -> "Not redeemed yet."
                    })
                    refresh()
                }
            },
            button("Take back") { takeBack(id) },
        ))
        return box
    }

    private fun takeBack(id: String) {
        AlertDialog.Builder(this)
            .setTitle("Take the token back?")
            .setMessage("Whoever has it can redeem it no more, once it is back. If it bought a package that was not known to have arrived, that package is not paid then.")
            .setPositiveButton("Take back") { _, _ ->
                status("Taking it back…")
                call("take_back", JSONObject().put("id", id)) { a ->
                    status(if (a.has("error")) a.optString("error") else "${a.optLong("sat")} sat back in the wallet, after the mint's fee.")
                    refresh()
                }
            }
            .setNegativeButton("Cancel", null)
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
            .setTitle(if (made) "Write these words down" else "The wallet's words")
            .setMessage(
                (if (made) "The wallet is made. These twelve words are its money: with them, it can be restored on " +
                    "another phone, or in another Cashu wallet. Without them, a lost phone is lost money.\n\n" else "") +
                    numbered,
            )
            .setPositiveButton("I wrote them down") { _, _ -> refresh() }
            .setCancelable(false)
            .show()
    }

    private fun askWords() {
        val field = EditText(this).apply {
            hint = "twelve words"
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS or
                InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD or InputType.TYPE_TEXT_FLAG_MULTI_LINE
            maxLines = 4
        }
        AlertDialog.Builder(this)
            .setTitle("The wallet's words")
            .setMessage("Then restore at each mint the wallet was at: the words find what it had there.")
            .setView(boxed(field))
            .setPositiveButton("Use them") { _, _ ->
                call("check_words", JSONObject().put("words", field.text.toString())) { a ->
                    if (a.has("error")) return@call status(a.optString("error"))
                    WalletStore.store(this, a.optString("words"))
                    status("The words are kept. Restore at a mint to find its money.")
                    refresh()
                }
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    private fun startOver() {
        AlertDialog.Builder(this)
            .setTitle("Start a new wallet?")
            .setMessage("The old wallet's money can then be had only with its words, in another wallet or here. Without them, it is lost.")
            .setPositiveButton("Start a new one") { _, _ -> make() }
            .setNegativeButton("Cancel", null)
            .show()
    }

    // ---- money in and out -----------------------------------------------

    private fun knownMints(b: JSONObject): List<String> {
        val mints = b.optJSONArray("mints") ?: JSONArray()
        val known = (0 until mints.length()).mapNotNull { mints.optJSONObject(it)?.optString("mint") }
        return (listOfNotNull(intent.getStringExtra(EXTRA_MINT)) + known).distinct()
    }

    private fun askTopUpAmount(b: JSONObject) {
        val sat = numberField("sat")
        val mint = EditText(this).apply {
            hint = "https://mint…"
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI
            setText(knownMints(b).firstOrNull().orEmpty())
        }
        AlertDialog.Builder(this)
            .setTitle("Top up")
            .setMessage("An invoice from the mint, to pay from another Lightning wallet. Take a mint the exits you use take.")
            .setView(boxed(sat, mint))
            .setPositiveButton("Ask for an invoice") { _, _ ->
                val n = sat.text.toString().toLongOrNull() ?: return@setPositiveButton
                busy = true
                status("Asking the mint for an invoice…")
                call("top_up", JSONObject().put("mint", mint.text.toString().trim()).put("sat", n)) { a ->
                    busy = false
                    if (a.has("error")) return@call status(a.optString("error"))
                    status(null)
                    keepTopUp(a)
                    refresh()
                }
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    private fun topUpCard(t: JSONObject): View {
        val box = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        val ends = t.optLong("expires").takeIf { it > 0 }?.let { DateFormat.getTimeInstance(DateFormat.SHORT).format(Date(it * 1000)) }
        box.addView(text("Pay this invoice of ${t.optLong("sat")} sat from a Lightning wallet" + (ends?.let { ", by $it" } ?: "") +
            ". The mint ${t.optString("mint")} makes it into money here. Waiting for the payment…").also { topUpState = it })
        t.optJSONObject("qr")?.let { qr ->
            box.addView(ImageView(this).apply {
                adjustViewBounds = true
                maxWidth = dp(320)
                contentDescription = "QR code of the invoice"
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
            button("Open in a wallet") {
                try {
                    startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(t.optString("link"))))
                } catch (e: ActivityNotFoundException) {
                    Ui.snack(it, "No wallet on this phone opens it: copy it instead")
                }
            },
            button("Copy") { Ui.copy(it, "invoice", t.optString("request"), "Copied") },
            button("Forget it") {
                AlertDialog.Builder(this)
                    .setTitle("Stop waiting for it?")
                    .setMessage("It counts under the wallet's cap no more. Paid even so, it is not lost: the wallet mints what was paid whenever it is opened, up to a day after the invoice ends.")
                    .setPositiveButton("Stop waiting") { _, _ ->
                        val params = JSONObject().put("mint", t.optString("mint")).put("quote", t.optString("quote"))
                        call("forget_top_up", params) { a ->
                            when {
                                a.has("error") -> status("The mint was not heard (${a.optString("error")}): it is still waited for.")
                                !a.optBoolean("forgotten") -> status("It was paid already: it is made into money here.")
                                else -> forgetTopUp()
                            }
                            refresh()
                        }
                    }
                    .setNegativeButton("Cancel", null)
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
                    state?.text = "The mint was not heard (${a.optString("error")}); asked again."
                    schedule(POLL_MS)
                }
                a.optString("state") == "minted" -> {
                    forgetTopUp()
                    status("Topped up: ${a.optLong("sat")} sat.")
                    refresh()
                }
                a.optString("state") == "issued" -> {
                    forgetTopUp()
                    status("The mint says it was paid and made into money here before: ${a.optLong("sat")} sat. If the wallet does not show it, restore at the mint.")
                    refresh()
                }
                else -> {
                    // By this phone's clock: which may be wrong. Asked no more,
                    // but not lost if it was paid even so (the wallet mints it
                    // when it is next opened).
                    val ended = t.optLong("expires").let { it > 0 && it + ENDED_GRACE_S < System.currentTimeMillis() / 1000 }
                    if (ended) {
                        forgetTopUp()
                        status("The invoice ended unpaid, by this phone's clock. Paid even so, it is minted when the wallet is next opened.")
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
            .setTitle("Receive a token")
            .setMessage("Paste a token from another wallet. Its mint becomes one of this wallet's.")
            .setView(boxed(field))
            .setPositiveButton("Receive") { _, _ ->
                status("Receiving…")
                call("receive", JSONObject().put("token", field.text.toString().trim())) { a ->
                    status(if (a.has("error")) a.optString("error") else "${a.optLong("sat")} sat received at ${a.optString("mint")}.")
                    refresh()
                }
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    private fun askSend(b: JSONObject) {
        val sat = numberField("sat")
        AlertDialog.Builder(this)
            .setTitle("Send as a token")
            .setMessage("A token to paste into another wallet: it is money, until that wallet redeems it. Until then it can be taken back here.")
            .setView(boxed(sat))
            .setPositiveButton("Make it") { _, _ ->
                val n = sat.text.toString().toLongOrNull() ?: return@setPositiveButton
                val mints = JSONArray(knownMints(b))
                call("send", JSONObject().put("mints", mints).put("sat", n)) { a ->
                    if (a.has("error")) return@call status(a.optString("error"))
                    copySecret("Cashu token", a.optString("token"))
                    status("A token of ${a.optLong("sat")} sat is copied: paste it into the other wallet.")
                    refresh()
                }
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    private fun askRestore(b: JSONObject) {
        val mint = EditText(this).apply {
            hint = "https://mint…"
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI
            setText(knownMints(b).firstOrNull().orEmpty())
        }
        AlertDialog.Builder(this)
            .setTitle("Restore at a mint")
            .setMessage("Find, from the words, what this wallet has at a mint: after the words were entered on a new phone.")
            .setView(boxed(mint))
            .setPositiveButton("Restore") { _, _ ->
                status("Asking the mint; this can take a while…")
                call("restore", JSONObject().put("mint", mint.text.toString().trim())) { a ->
                    status(if (a.has("error")) a.optString("error") else
                        "Found ${a.optLong("unspent")} sat at the mint; ${a.optLong("spent")} spent before, ${a.optLong("pending")} under way.")
                    refresh()
                }
            }
            .setNegativeButton("Cancel", null)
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
