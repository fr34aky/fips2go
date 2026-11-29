package org.fips.android

import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.Color
import android.net.Uri
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.text.InputType
import android.view.View
import android.widget.EditText
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView
import androidx.appcompat.app.AlertDialog
import androidx.appcompat.app.AppCompatActivity
import com.google.android.material.appbar.MaterialToolbar
import com.google.android.material.button.MaterialButton
import org.json.JSONObject
import java.io.File
import java.text.DateFormat
import java.util.Date
import java.util.Locale
import kotlin.concurrent.thread

/**
 * Buying access at a paid exit (fips-exit), over the mesh, as this phone:
 * the exit's terms, a package paid with a Cashu token, a Lightning invoice
 * or an address on the chain, and the package whose key is kept.
 *
 * Everything that talks to the exit, checks what it says and keeps orders
 * and keys is `shim/src/shop.rs` ([FipsNative.shop]); this screen shows what
 * that hands it. A token is pasted from a wallet, and an invoice or an
 * address is paid from one. In a build with the shim's `wallet` feature, a
 * token can also come from this app's own wallet ([WalletActivity]): it is
 * written down there before it is made, so one whose purchase was not known
 * to arrive is sent again from here, or taken back there.
 *
 * An order waiting to be paid is asked about every few seconds while this
 * screen is in front, and its name is kept by the shim: leaving the screen
 * loses nothing.
 */
class ShopActivity : AppCompatActivity() {

    private lateinit var npub: String
    private var port = DEFAULT_PORT

    /** The order being paid, if one is; and whether this screen waited for it. */
    private var order: String? = null
    private var terms: JSONObject? = null
    @Volatile private var busy = false
    /** Resumed before: what is shown may be stale. */
    private var returning = false
    /** A question about the order is under way: one at a time. */
    private var asking = false
    /** In front: an order is asked about only then. */
    private var resumed = false
    private val handler = Handler(Looper.getMainLooper())
    private val poll = Runnable { askOrder() }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_shop)
        npub = intent.getStringExtra(EXTRA_NPUB).orEmpty()
        port = intent.getIntExtra(EXTRA_PORT, DEFAULT_PORT)
        order = savedInstanceState?.getString(STATE_ORDER)
        val toolbar = findViewById<MaterialToolbar>(R.id.toolbar)
        toolbar.setNavigationOnClickListener { finish() }
        intent.getStringExtra(EXTRA_NAME)?.takeIf { it.isNotBlank() }?.let { toolbar.title = "Buy at $it" }
        findViewById<MaterialButton>(R.id.shop_join).setOnClickListener { act("join") }
        findViewById<MaterialButton>(R.id.shop_show_key).setOnClickListener { showKey() }
        if (WalletStore.built) {
            findViewById<TextView>(R.id.shop_packages_about).text =
                "What the exit sells, as it says itself, asked over the mesh. Paid with a Cashu token of a mint it " +
                    "takes (from this app's wallet, or pasted from another), or with Lightning or bitcoin from a " +
                    "wallet of yours. What is bought is the exit's to give; there are no refunds."
        }
        loadTerms()
    }

    override fun onResume() {
        super.onResume()
        resumed = true
        if (order != null) schedule(0)
        // Back from the wallet's screen: what it holds may have changed.
        if (returning && WalletStore.built && terms != null && !busy) loadTermsQuietly()
        returning = true
    }

    override fun onPause() {
        super.onPause()
        resumed = false
        handler.removeCallbacks(poll)
    }

    /** Ask about the order in [delay] ms: once, and only while in front. */
    private fun schedule(delay: Long) {
        handler.removeCallbacks(poll)
        if (resumed && order != null) handler.postDelayed(poll, delay)
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        outState.putString(STATE_ORDER, order)
    }

    /** Ask the shim, off the main thread; [then] on it with the answer. */
    private fun call(action: String, params: JSONObject = JSONObject(), then: (JSONObject) -> Unit) {
        thread(name = "fips-shop") {
            val answer = try {
                JSONObject(FipsNative.shop(action, npub, port, params.toString(), shopDir(this).path, TIMEOUT_MS))
            } catch (e: Throwable) {
                JSONObject().put("error", e.toString())
            }
            runOnUiThread { if (!isFinishing && !isDestroyed) then(answer) }
        }
    }

    private fun status(text: String?) {
        findViewById<TextView>(R.id.shop_status).apply {
            this.text = text.orEmpty()
            visibility = if (text.isNullOrEmpty()) View.GONE else View.VISIBLE
        }
    }

    private fun loadTerms() {
        if (!FipsNative.isRunning()) {
            status("Connect to the mesh first: the exit is asked over it.")
            return
        }
        status("Asking the exit…")
        call("terms") { answer ->
            if (answer.has("error")) {
                status("The exit could not be asked: ${answer.optString("error")}")
                return@call
            }
            status(null)
            terms = answer
            renderTerms(answer)
            if (!answer.isNull("kept")) act("package")
        }
    }

    private fun renderTerms(t: JSONObject) {
        val exit = t.optJSONObject("exit") ?: JSONObject()
        val lines = mutableListOf<String>()
        val name = exit.optString("name")
        lines += (name.ifEmpty { npub.take(16) + "…" }) +
            (exit.optString("country").takeIf { it.length == 2 }?.let { ", says it is in ${countryName(it)}" } ?: "")
        exit.optString("about").takeIf { it.isNotEmpty() }?.let { lines += it }
        lines += "${sat(t.optLong("price_msat_per_gb"))} per GB, as it says itself."
        val you = t.optJSONObject("you")
        val mine = you?.optJSONObject("package")
        lines += if (mine == null) {
            "This phone is in no package here."
        } else {
            "This phone is in package ${mine.optString("id")}: ${mine.optString("standing")}, " +
                "${bytes(mine.optLong("bytes_left"))} left${until(mine)}" +
                (if (mine.optBoolean("ipv4", true)) "" else ". Carried over IPv6 only: another client has this phone's inner address")
        }
        // The exit's count beside this phone's, since the first time this
        // package was seen here in this run (`shop.rs`, `meter`).
        t.optJSONObject("meter")?.let { m ->
            val since = Ui.since(m.optLong("since"))
            val others = (mine?.optInt("members") ?: 1) > 1
            lines += "Since $since the exit counted ${bytes(m.optLong("exit_used"))} used of it, " +
                "this phone ${bytes(m.optLong("phone_counted"))} sent and received through it" +
                (if (others) " (the package's other members count too)." else ".") +
                " The exit's figure can be a few seconds behind; packets lost on the way, and what " +
                "the exit refuses once the package is used up, make the two differ a little."
        }
        findViewById<TextView>(R.id.shop_exit).text = lines.joinToString("\n")

        val list = findViewById<LinearLayout>(R.id.shop_packages)
        list.removeAllViews()
        val methods = t.optJSONArray("methods")
        // A channel is no way to buy a package: it has a section of its own.
        val ways = (0 until (methods?.length() ?: 0)).map { methods!!.optString(it) }.filter { it != "channel" }
        val packages = t.optJSONArray("packages")
        // A channel can be closed, and what came home of one taken in,
        // whatever the exit sells just now.
        val channels = WalletStore.channels && WalletStore.state(this) is WalletStore.State.Ready
        if (packages == null || packages.length() == 0 || ways.isEmpty()) {
            list.addView(TextView(this).apply {
                setPadding(dp(16), dp(12), dp(16), dp(12))
                text = if (ways.isEmpty()) "It sells no package just now (its mint may be away)." else "It sells no package."
            })
            if (channels) list.addView(channelRow())
            return
        }
        val hasKey = !t.isNull("kept")
        val fromWallet = WalletStore.built && "cashu" in ways
        if (fromWallet) list.addView(walletRow(t))
        for (i in 0 until packages.length()) {
            val p = packages.optJSONObject(i) ?: continue
            val id = p.optString("id")
            val row = LinearLayout(this).apply {
                orientation = LinearLayout.VERTICAL
                setPadding(dp(16), dp(10), dp(8), dp(6))
            }
            row.addView(TextView(this).apply {
                setTextAppearance(com.google.android.material.R.style.TextAppearance_Material3_BodyLarge)
                text = "$id — ${bytes(p.optLong("bytes"))} for ${p.optLong("sat")} sat, ${days(p.optInt("days"))}"
            })
            val buttons = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
            if (fromWallet) {
                buttons.addView(MaterialButton(this, null, com.google.android.material.R.attr.borderlessButtonStyle).apply {
                    text = "Wallet"
                    setOnClickListener { buy(id, "wallet", hasKey) }
                })
            }
            for (way in ways) {
                buttons.addView(MaterialButton(this, null, com.google.android.material.R.attr.borderlessButtonStyle).apply {
                    text = when (way) {
                        "cashu" -> "Token"
                        "bolt11" -> "Lightning"
                        else -> "On-chain"
                    }
                    setOnClickListener { buy(id, way, hasKey) }
                })
            }
            row.addView(buttons)
            list.addView(row)
        }
        if (channels) list.addView(channelRow())
    }

    // ---- paying as it goes, by a channel (shim/src/channel.rs) -----------

    private var channelBox: LinearLayout? = null

    private fun channelRow(): View {
        val box = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(16), dp(14), dp(8), dp(6))
        }
        channelBox = box
        box.addView(TextView(this).apply { text = "Pay as you go: asking the exit…" })
        call("channel") { renderChannel(it) }
        return box
    }

    private fun loadChannel() {
        if (channelBox != null) call("channel") { renderChannel(it) }
    }

    private fun line(s: String) = TextView(this).apply { text = s }

    private fun flat(label: String, onClick: () -> Unit) =
        MaterialButton(this, null, com.google.android.material.R.attr.borderlessButtonStyle).apply {
            text = label
            setOnClickListener { if (!busy) onClick() }
        }

    private fun renderChannel(a: JSONObject) {
        val box = channelBox ?: return
        box.removeAllViews()
        if (a.has("error")) {
            box.addView(line("Pay as you go: ${a.optString("error")}"))
            return
        }
        bringHome(a.optJSONArray("over"))
        val offer = a.optJSONObject("offer")
        val ch = a.optJSONObject("channel")
        if (ch == null) {
            if (offer == null) {
                box.addView(line("Pay as you go: this exit takes no payment channel just now."))
                return
            }
            val hours = offer.optJSONArray("hours")
            box.addView(line(
                "Pay as you go: lock up to ${offer.optLong("capacity_most")} sat of this app's wallet in a channel to " +
                    "this exit, for ${hours?.optLong(0)} to ${hours?.optLong(1)} hours. It pays for bytes as they are " +
                    "used, a little ahead; what it did not pay comes back into the wallet when it is closed, or all " +
                    "of it once it expires, whatever the exit does.",
            ))
            box.addView(flat("Open a channel") { askChannel(offer) })
            return
        }
        val view = a.optJSONObject("view")
        val state = ch.optString("state")
        val expires = DateFormat.getDateTimeInstance(DateFormat.MEDIUM, DateFormat.SHORT).format(Date(ch.optLong("expiry") * 1000))
        val lines = mutableListOf("A channel at ${ch.optString("mint")}: " + when (state) {
            "open" -> "open"
            "locked" -> "locked at the mint, and not taken by the exit yet"
            else -> "being locked at the mint"
        } + ". It expires $expires.")
        if (view != null) {
            lines += "Paid ${view.optLong("balance")} of ${ch.optLong("capacity")} sat, which bought ${bytes(view.optLong("bytes"))}." +
                (view.optString("package").takeIf { it.isNotEmpty() && it != "null" }?.let {
                    " Package $it: ${bytes(view.optLong("left"))} left (${view.optString("standing")})."
                } ?: "")
        } else {
            lines += "Paid ${ch.optLong("balance")} of ${ch.optLong("capacity")} sat."
            a.optString("view_not_had").takeIf { it.isNotEmpty() }?.let { lines += "The exit was not heard: $it" }
        }
        if (a.optBoolean("keeping")) lines += "Paying as it is used: a look every half minute, while the app runs."
        box.addView(line(lines.joinToString("\n")))
        val buttons = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        if (state == "open") {
            buttons.addView(flat("Pay more") { askChannelPay(ch) })
            val keeping = a.optBoolean("keeping")
            buttons.addView(flat(if (keeping) "Stop paying as used" else "Pay as it is used") {
                call("channel_keep", JSONObject().put("on", !keeping)) { k ->
                    if (k.has("error")) status(k.optString("error"))
                    loadChannel()
                }
            })
        } else {
            buttons.addView(flat("Go on with it") { goOn() })
        }
        buttons.addView(flat("Close") { closeChannel() })
        box.addView(buttons)
    }

    /**
     * Go on with the channel under way, which is not open at the exit: with
     * the wallet's token it was made of, so that the wallet is told what
     * became of it.
     */
    private fun goOn() {
        busy = true
        thread(name = "fips-wallet") {
            val b = WalletStore.call(this, "balance")
            val out = b.optJSONArray("out")
            val id = (0 until (out?.length() ?: 0)).mapNotNull { out!!.optJSONObject(it) }
                .lastOrNull { it.optString("npub") == npub && it.optString("package") == WalletStore.FOR_CHANNEL }
                ?.optString("id")
            runOnUiThread { if (!isFinishing && !isDestroyed) channelOpen(JSONObject(), id) }
        }
    }

    private fun askChannel(offer: JSONObject) {
        val most = offer.optLong("capacity_most")
        val field = EditText(this).apply {
            hint = "sat"
            inputType = InputType.TYPE_CLASS_NUMBER
            setText(minOf(most, 1000L).toString())
        }
        val box = LinearLayout(this).apply {
            setPadding(dp(20), dp(8), dp(20), 0)
            addView(field, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT))
        }
        AlertDialog.Builder(this)
            .setTitle("Open a channel")
            .setMessage("How much of the wallet to lock in it, at most $most sat. The mint's fees for locking it and ending it come out of it.")
            .setView(box)
            .setPositiveButton("Open") { _, _ ->
                val sat = field.text.toString().toLongOrNull()?.takeIf { it in 1..most } ?: return@setPositiveButton
                busy = true
                status("Making a token in this app's wallet…")
                val params = JSONObject().put("mints", offer.optJSONArray("mints") ?: org.json.JSONArray())
                    .put("sat", sat).put("npub", npub).put("package", WalletStore.FOR_CHANNEL)
                thread(name = "fips-wallet") {
                    val made = WalletStore.call(this, "send", params)
                    runOnUiThread {
                        if (isFinishing || isDestroyed) return@runOnUiThread
                        if (made.has("error")) {
                            busy = false
                            return@runOnUiThread status(made.optString("error"))
                        }
                        channelOpen(JSONObject().put("token", made.optString("token")), made.optString("id"))
                    }
                }
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    /**
     * Open, or go on with, the channel. [tokenId]: the wallet's token it is
     * made of, which the mint redeems when it locks it. Refused before
     * anything was locked, the token is taken back into the wallet (which
     * asks the mint first: one that was locked cannot be).
     */
    private fun channelOpen(params: JSONObject, tokenId: String?) {
        busy = true
        status("Locking it at the mint, and offering it to the exit…")
        call("channel_open", params) { answer ->
            if (answer.has("error") && !answer.optBoolean("waiting") && tokenId != null) {
                thread(name = "fips-wallet") {
                    val back = WalletStore.call(this, "take_back", JSONObject().put("id", tokenId))
                    runOnUiThread {
                        busy = false
                        status(answer.optString("error") + if (back.has("error")) "" else " The token is back in the wallet.")
                        loadChannel()
                    }
                }
                return@call
            }
            busy = false
            if (answer.has("error")) {
                status(answer.optString("error"))
            } else {
                status("The channel is open: it can pay for bytes now.")
                tokenId?.let { id -> thread(name = "fips-wallet") { WalletStore.call(this, "settled", JSONObject().put("id", id)) } }
            }
            loadTermsQuietly()
        }
    }

    private fun askChannelPay(ch: JSONObject) {
        val left = ch.optLong("capacity") - ch.optLong("balance")
        val field = EditText(this).apply { hint = "sat"; inputType = InputType.TYPE_CLASS_NUMBER }
        val box = LinearLayout(this).apply {
            setPadding(dp(20), dp(8), dp(20), 0)
            addView(field, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT))
        }
        AlertDialog.Builder(this)
            .setTitle("Pay more through the channel")
            .setMessage("It has $left sat left to pay. What is paid buys bytes at the exit's price.")
            .setView(box)
            .setPositiveButton("Pay") { _, _ ->
                val sat = field.text.toString().toLongOrNull() ?: return@setPositiveButton
                busy = true
                call("channel_pay", JSONObject().put("sat", sat)) { a ->
                    busy = false
                    status(if (a.has("error")) a.optString("error") else "Paid $sat sat more.")
                    loadTermsQuietly()
                }
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    private fun closeChannel() {
        AlertDialog.Builder(this)
            .setTitle("Close the channel?")
            .setMessage("The exit takes what was paid to the mint, and what was not comes back into the wallet. Another can be opened after.")
            .setPositiveButton("Close") { _, _ ->
                busy = true
                status("Asking the exit to close it…")
                call("channel_close") { a ->
                    busy = false
                    if (a.has("error")) {
                        status(a.optString("error"))
                        if (!a.optBoolean("waiting")) offerForget(a.optString("error"))
                    } else {
                        status("The channel is over: ${a.optLong("home_sat")} sat came home." +
                            if (a.isNull("token")) "" else " Bringing them into the wallet…")
                    }
                    loadTermsQuietly()
                }
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    /**
     * A channel that cannot be ended stands in the way of another: it can be
     * set aside, its key and proofs kept with the channels that are over.
     */
    private fun offerForget(why: String) {
        AlertDialog.Builder(this)
            .setTitle("Set the channel aside?")
            .setMessage(
                "It could not be ended: $why\n\nSet aside, nothing asks about it any more, and another can be opened. " +
                    "Its key and what it locked stay kept on this phone, with whatever of it is not spent; it is not " +
                    "brought home by itself.",
            )
            .setPositiveButton("Set it aside") { _, _ ->
                call("channel_forget") { f ->
                    status(if (f.has("error")) f.optString("error") else "The channel is set aside.")
                    loadTermsQuietly()
                }
            }
            .setNegativeButton("Leave it", null)
            .show()
    }

    /**
     * What came home of channels that are over, into the wallet: each once.
     * The token stays in what is kept of the channel, should the wallet not
     * take it.
     */
    private fun bringHome(over: org.json.JSONArray?) {
        val prefs = getSharedPreferences("fips", Context.MODE_PRIVATE)
        val had = prefs.getStringSet(KEY_HOME, emptySet()).orEmpty()
        val due = (0 until (over?.length() ?: 0)).mapNotNull { over!!.optJSONObject(it) }
            .filter { !it.isNull("token") && it.optString("channel") !in had }
        if (due.isEmpty()) return
        thread(name = "fips-wallet") {
            for (end in due) {
                val got = WalletStore.call(this, "receive", JSONObject().put("token", end.optString("token")).put("home", true))
                // Spent already: it was taken before, here or by whoever
                // has the token too.
                val taken = !got.has("error") || got.optString("error").contains("spent", ignoreCase = true)
                if (taken) {
                    val now = prefs.getStringSet(KEY_HOME, emptySet()).orEmpty() + end.optString("channel")
                    prefs.edit().putStringSet(KEY_HOME, now).apply()
                }
                runOnUiThread {
                    if (!got.has("error")) status("${got.optLong("sat")} sat of a channel came back into the wallet.")
                    else if (!taken) status("What came home of a channel did not go into the wallet: ${got.optString("error")}")
                }
            }
        }
    }

    /** Buy [pkg]: asks whether to add to the kept package, where one is. */
    private fun buy(pkg: String, way: String, hasKey: Boolean) {
        if (busy) return
        val go = { add: Boolean ->
            when (way) {
                "cashu" -> askToken(pkg, add)
                "wallet" -> askWallet(pkg, add)
                else -> order(pkg, way, add)
            }
        }
        if (!hasKey) return go(false)
        AlertDialog.Builder(this)
            .setTitle("Add to your package?")
            .setMessage("Its bytes can go into the package whose key this phone keeps, or make a package of its own.")
            .setPositiveButton("Add to it") { _, _ -> go(true) }
            .setNegativeButton("A new one") { _, _ -> go(false) }
            .show()
    }

    private fun askToken(pkg: String, add: Boolean) {
        val field = EditText(this).apply {
            hint = "cashuB…"
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS or
                InputType.TYPE_TEXT_FLAG_MULTI_LINE
            maxLines = 4
        }
        val box = LinearLayout(this).apply {
            setPadding(dp(20), dp(8), dp(20), 0)
            addView(field, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT))
        }
        AlertDialog.Builder(this)
            .setTitle("Pay with a Cashu token")
            .setMessage("Paste a token from your wallet, of a mint the exit takes, worth the package's price. The same token again is the same purchase.")
            .setView(box)
            .setPositiveButton("Pay") { _, _ ->
                val token = field.text.toString().trim()
                if (token.isEmpty()) return@setPositiveButton
                busy = true
                status("Paying with the token…")
                val params = JSONObject().put("package", pkg).put("method", "cashu").put("token", token).put("add", add)
                call("buy", params) { answer ->
                    busy = false
                    if (answer.has("error")) {
                        status(answer.optString("error"))
                        return@call
                    }
                    val fee = answer.optLong("fee_sat")
                    status(
                        "Paid: ${answer.optLong("paid_sat")} sat arrived" + (if (fee > 0) " after the mint's fee of $fee sat" else "") +
                            (if (answer.optBoolean("again")) " (this token bought it before)" else "") +
                            ". " + (if (answer.optBoolean("added")) "Added to package " else "Package ") +
                            answer.optString("package") + "." + keyNote(answer),
                    )
                    loadTermsQuietly()
                }
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    /**
     * This app's wallet, at this exit: what it holds, a way to it, and the
     * tokens it made for a package here that are not known to have arrived.
     */
    private fun walletRow(t: JSONObject): View {
        val box = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(16), dp(10), dp(8), dp(6))
        }
        val line = TextView(this).apply { text = "This app's wallet…" }
        box.addView(line)
        val mints = t.optJSONArray("mints")
        box.addView(MaterialButton(this, null, com.google.android.material.R.attr.borderlessButtonStyle).apply {
            text = "Open the wallet"
            setOnClickListener { startActivity(WalletActivity.intent(this@ShopActivity, mints?.optString(0)?.ifEmpty { null })) }
        })
        if (WalletStore.state(this) !is WalletStore.State.Ready) {
            line.text = "This app's wallet: none yet. Made in the wallet's screen, it pays here with a token of a mint this exit takes."
            return box
        }
        thread(name = "fips-wallet") {
            val b = WalletStore.call(this, "balance", JSONObject().put("mints", mints ?: org.json.JSONArray()))
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                if (b.has("error")) {
                    line.text = "This app's wallet could not be read: ${b.optString("error")}"
                    return@runOnUiThread
                }
                line.text = "This app's wallet holds ${b.optLong("total")} sat, ${b.optLong("at_these")} of it at mints this exit takes."
                val out = b.optJSONArray("out")
                for (i in 0 until (out?.length() ?: 0)) {
                    val o = out!!.optJSONObject(i) ?: continue
                    // A channel's token is the channel's to lock: not sent
                    // again as a purchase.
                    if (o.optString("npub") != npub || o.optString("package") == WalletStore.FOR_CHANNEL) continue
                    box.addView(TextView(this).apply {
                        text = "A token of ${o.optLong("sat")} sat for package ${o.optString("package")} is not known to have " +
                            "arrived. The same token again is the same purchase; or take it back in the wallet's screen."
                    })
                    box.addView(MaterialButton(this, null, com.google.android.material.R.attr.borderlessButtonStyle).apply {
                        text = "Send it again"
                        setOnClickListener { resend(o) }
                    })
                }
            }
        }
        return box
    }

    /** Pay for [pkg] with a token from this app's wallet, after asking. */
    private fun askWallet(pkg: String, add: Boolean) {
        val t = terms ?: return
        val packages = t.optJSONArray("packages")
        val price = (0 until (packages?.length() ?: 0)).mapNotNull { packages!!.optJSONObject(it) }
            .firstOrNull { it.optString("id") == pkg }?.optLong("sat") ?: return
        AlertDialog.Builder(this)
            .setTitle("Pay from this app's wallet?")
            .setMessage("$price sat for $pkg, as a token of a mint this exit takes, with the mint's fee to redeem it on top. There are no refunds.")
            .setPositiveButton("Pay") { _, _ -> payFromWallet(pkg, price, add) }
            .setNegativeButton("Cancel", null)
            .show()
    }

    private fun payFromWallet(pkg: String, price: Long, add: Boolean) {
        val mints = terms?.optJSONArray("mints") ?: org.json.JSONArray()
        busy = true
        status("Making a token in this app's wallet…")
        thread(name = "fips-wallet") {
            val params = JSONObject().put("mints", mints).put("sat", price).put("npub", npub).put("package", pkg)
            val made = WalletStore.call(this, "send", params)
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                if (made.has("error")) {
                    busy = false
                    return@runOnUiThread status(made.optString("error"))
                }
                sendToken(pkg, add, made.optString("id"), made.optString("token"))
            }
        }
    }

    /** A token given out for a package here before, sent again: the same purchase. */
    private fun resend(o: JSONObject) {
        if (busy) return
        val pkg = o.optString("package")
        val id = o.optString("id")
        val go = { add: Boolean ->
            busy = true
            status("Sending the token again…")
            thread(name = "fips-wallet") {
                val token = WalletStore.call(this, "token", JSONObject().put("id", id))
                runOnUiThread {
                    if (isFinishing || isDestroyed) return@runOnUiThread
                    if (token.has("error")) {
                        busy = false
                        return@runOnUiThread status(token.optString("error"))
                    }
                    sendToken(pkg, add, id, token.optString("token"))
                }
            }
            Unit
        }
        if (terms?.isNull("kept") != false) return go(false)
        AlertDialog.Builder(this)
            .setTitle("Add to your package?")
            .setMessage("If the token did not arrive the first time, its bytes can go into the package whose key this phone keeps, or make a package of its own. If it did, it bought what it bought then.")
            .setPositiveButton("Add to it") { _, _ -> go(true) }
            .setNegativeButton("A new one") { _, _ -> go(false) }
            .show()
    }

    /**
     * Pay with the wallet's token [id]. Paid: the wallet is told, so that it
     * strikes the token off once the mint says it is redeemed. Refused: taken
     * back into the wallet. Not known: left as it is, to be sent again.
     */
    private fun sendToken(pkg: String, add: Boolean, id: String, token: String) {
        status("Paying with the wallet's token…")
        val params = JSONObject().put("package", pkg).put("method", "cashu").put("token", token).put("add", add)
        call("buy", params) { answer ->
            if (answer.has("error")) {
                if (answer.optBoolean("waiting")) {
                    busy = false
                    status(answer.optString("error") + " It is kept in the wallet: send it again from here.")
                    loadTermsQuietly()
                    return@call
                }
                thread(name = "fips-wallet") {
                    val back = WalletStore.call(this, "take_back", JSONObject().put("id", id))
                    runOnUiThread {
                        busy = false
                        status(
                            "Refused: ${answer.optString("error")}. " + if (back.has("error")) {
                                "The token was not taken back (${back.optString("error")}): see the wallet's screen."
                            } else {
                                "The token was taken back into the wallet: ${back.optLong("sat")} sat."
                            },
                        )
                        loadTermsQuietly()
                    }
                }
                return@call
            }
            busy = false
            val fee = answer.optLong("fee_sat")
            status(
                "Paid from this app's wallet: ${answer.optLong("paid_sat")} sat arrived" +
                    (if (fee > 0) " after the mint's fee of $fee sat" else "") +
                    (if (answer.optBoolean("again")) " (this token bought it before)" else "") +
                    ". " + (if (answer.optBoolean("added")) "Added to package " else "Package ") +
                    answer.optString("package") + "." + keyNote(answer),
            )
            thread(name = "fips-wallet") { WalletStore.call(this, "settled", JSONObject().put("id", id)) }
            loadTermsQuietly()
        }
    }

    /** What became of a package's key: kept, or not. */
    private fun keyNote(answer: JSONObject): String = when {
        answer.has("not_kept") && !answer.isNull("not_kept") ->
            " ITS KEY IS NOT KEPT (${answer.optString("not_kept")}): ${answer.optString("key")} — write it down."
        answer.optBoolean("kept") -> " Its key is kept on this phone."
        else -> ""
    }

    private fun order(pkg: String, way: String, add: Boolean) {
        busy = true
        status(if (way == "bolt11") "Asking for an invoice…" else "Asking for an address…")
        call("buy", JSONObject().put("package", pkg).put("method", way).put("add", add)) { answer ->
            busy = false
            if (answer.has("error")) {
                status(answer.optString("error"))
                return@call
            }
            status(null)
            order = answer.optString("order")
            showOrder(answer)
            schedule(POLL_MS)
        }
    }

    private fun askOrder() {
        val id = order ?: return
        if (asking) return
        asking = true
        call("order", JSONObject().put("order", id).put("waited", true)) { answer ->
            asking = false
            if (answer.has("error")) {
                // The exit away for a moment: asked again. Anything else (the
                // order is not what it was, or the exit refuses): said, and
                // not asked again.
                findViewById<TextView>(R.id.shop_pay_state).text = answer.optString("error")
                if (answer.optBoolean("waiting")) schedule(POLL_MS) else order = null
                return@call
            }
            showOrder(answer)
            when (answer.optString("state")) {
                "paid" -> {
                    order = null
                    loadTermsQuietly()
                }
                "expired" -> order = null
                else -> schedule(POLL_MS)
            }
        }
    }

    private fun showOrder(o: JSONObject) {
        val card = findViewById<View>(R.id.shop_pay_card)
        card.visibility = View.VISIBLE
        val onchain = o.optString("method") == "onchain"
        val sat = o.optLong("sat")
        findViewById<TextView>(R.id.shop_pay_title).text =
            "${o.optString("offer")}: ${bytes(o.optLong("bytes"))}, ${days(o.optInt("days"))}, for $sat sat"
        val qr = findViewById<ImageView>(R.id.shop_qr)
        val request = findViewById<TextView>(R.id.shop_request)
        val open = findViewById<MaterialButton>(R.id.shop_open_wallet)
        val copy = findViewById<MaterialButton>(R.id.shop_copy_request)
        val state = findViewById<TextView>(R.id.shop_pay_state)
        val payable = o.optString("state") == "waiting" && o.has("request")
        listOf(qr, request, open, copy).forEach { it.visibility = if (payable) View.VISIBLE else View.GONE }
        val ends = o.optLong("expires").takeIf { it > 0 }?.let { DateFormat.getTimeInstance(DateFormat.SHORT).format(Date(it * 1000)) }
        state.text = when (o.optString("state")) {
            "waiting" -> (if (onchain) {
                "Send $sat sat to this address. What is confirmed buys at that rate, whatever part of it arrives"
            } else {
                "Pay this invoice of $sat sat from a Lightning wallet"
            }) + (ends?.let { ", by $it" } ?: "") + "." +
                (if (o.optBoolean("late")) " By this phone's clock it has ended already: one of the two clocks is wrong." else "") +
                " Waiting for the payment…"
            "checking" -> "It can be paid no more. What was paid in time is still looked for…"
            "paid" -> "Paid: ${o.optLong("paid_sat")} sat arrived. " +
                (if (o.optBoolean("added")) "Added to package " else "Package ") + o.optString("package") + "." +
                when {
                    o.has("key") && !o.isNull("key") -> " Its key is kept on this phone."
                    o.has("key_not_had") -> " Its key was not had (${o.optString("key_not_had")})."
                    o.optBoolean("key_not_kept") -> " No key of it is kept on this phone."
                    else -> ""
                }
            "expired" -> "The order ended, and nothing was paid for it."
            else -> o.optString("state")
        }
        if (!payable) return
        val link = o.optString("link")
        request.text = o.optString("request")
        o.optJSONObject("qr")?.let { qr.setImageBitmap(qrBitmap(it)) }
        open.setOnClickListener {
            try {
                startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(link)))
            } catch (e: ActivityNotFoundException) {
                Ui.snack(it, "No wallet on this phone opens it: copy it instead")
            }
        }
        copy.setOnClickListener { Ui.copy(it, if (onchain) "address" else "invoice", o.optString("request"), "Copied") }
    }

    private fun loadTermsQuietly() {
        call("terms") { answer ->
            if (answer.has("error")) return@call
            terms = answer
            renderTerms(answer)
            if (!answer.isNull("kept")) act("package")
        }
    }

    /** `package`, `join` or `leave`; and the package card as it is then. */
    private fun act(action: String) {
        call(action) { answer ->
            if (answer.has("error")) {
                if (action != "package") status(answer.optString("error"))
                return@call
            }
            if (action != "package") loadTermsQuietly() else renderPackage(answer)
        }
    }

    private fun renderPackage(p: JSONObject) {
        findViewById<View>(R.id.shop_package_header).visibility = View.VISIBLE
        findViewById<View>(R.id.shop_package_card).visibility = View.VISIBLE
        findViewById<TextView>(R.id.shop_package).text =
            "Package ${p.optString("id")}: ${p.optString("standing")}, ${bytes(p.optLong("bytes_left"))} left${until(p)}. " +
            "Whoever has its key sees who is in it, takes members out and adds to it."
        val members = findViewById<LinearLayout>(R.id.shop_members)
        members.removeAllViews()
        val list = p.optJSONArray("members")
        if (list == null || list.length() == 0) {
            members.addView(TextView(this).apply { text = "Nobody is in it." })
        }
        for (i in 0 until (list?.length() ?: 0)) {
            val m = list!!.optJSONObject(i) ?: continue
            val row = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
            row.addView(TextView(this).apply {
                text = m.optString("name").ifEmpty { m.optString("address") }
                setTextAppearance(R.style.Widget_Fips_Mono)
                layoutParams = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
            })
            row.addView(MaterialButton(this, null, com.google.android.material.R.attr.borderlessButtonStyle).apply {
                text = "Remove"
                setOnClickListener {
                    call("members", JSONObject().put("remove", org.json.JSONArray().put(m.optString("address")))) { a ->
                        if (a.has("error")) status(a.optString("error")) else loadTermsQuietly()
                    }
                }
            })
            members.addView(row)
        }
        val join = findViewById<MaterialButton>(R.id.shop_join)
        val inIt = p.optBoolean("you")
        join.text = if (inIt) "Take this phone out" else "Use it on this phone"
        join.setOnClickListener { act(if (inIt) "leave" else "join") }
    }

    private fun showKey() {
        call("key") { answer ->
            val key = answer.optString("key")
            if (key.isEmpty() || answer.isNull("key")) return@call
            AlertDialog.Builder(this)
                .setTitle("Package ${answer.optString("package")}")
                .setMessage(
                    "Its key:\n\n$key\n\nWhoever has it sees who is in the package, takes members out of it and " +
                        "adds to it. Give it to another device of yours to put it in the package too.",
                )
                .setPositiveButton("Copy") { _, _ ->
                    Ui.copy(findViewById(R.id.shop_package), "package key", key, "Key copied")
                }
                .setNegativeButton("Close", null)
                .show()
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
        // Scaled up without smoothing: the image view stretches it.
        return Bitmap.createScaledBitmap(bitmap, size * 8, size * 8, false)
    }

    private fun until(p: JSONObject): String =
        if (p.isNull("until") || !p.has("until")) "" else ", until " +
            DateFormat.getDateTimeInstance(DateFormat.MEDIUM, DateFormat.SHORT).format(Date(p.optLong("until") * 1000))

    private fun days(n: Int) = if (n == 1) "1 day" else "$n days"

    private fun dp(n: Int) = (n * resources.displayMetrics.density).toInt()

    private fun countryName(code: String): String {
        val name = Locale("", code).getDisplayCountry(Locale.getDefault())
        return if (name.isEmpty() || name == code) code else "$name ($code)"
    }

    private fun sat(msat: Long): String =
        "${java.math.BigDecimal.valueOf(msat).movePointLeft(3).stripTrailingZeros().toPlainString()} sat"

    private fun bytes(n: Long) = Ui.bytes(n)

    companion object {
        const val EXTRA_NPUB = "npub"
        const val EXTRA_PORT = "port"
        const val EXTRA_NAME = "name"
        /** fips-exit's payment service listens here unless its operator says otherwise. */
        const val DEFAULT_PORT = 5170
        private const val STATE_ORDER = "order"
        /** The channels whose tokens the wallet took. */
        private const val KEY_HOME = "channel_home_received"
        private const val POLL_MS = 5000L
        private const val TIMEOUT_MS = 40_000

        /** Where the shim keeps orders and package keys: the app's own files. */
        fun shopDir(context: Context) = File(context.filesDir, "shop")

        fun intent(context: Context, npub: String, port: Int, name: String) =
            Intent(context, ShopActivity::class.java)
                .putExtra(EXTRA_NPUB, npub)
                .putExtra(EXTRA_PORT, port)
                .putExtra(EXTRA_NAME, name)
    }
}
