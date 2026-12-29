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
import android.text.SpannableStringBuilder
import android.text.style.RelativeSizeSpan
import android.graphics.drawable.GradientDrawable
import android.view.Gravity
import android.view.View
import android.widget.ImageButton
import android.widget.ArrayAdapter
import android.widget.EditText
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.RadioButton
import android.widget.RadioGroup
import android.widget.ScrollView
import android.widget.Spinner
import android.widget.TextView
import androidx.activity.result.contract.ActivityResultContracts
import androidx.appcompat.app.AlertDialog
import androidx.appcompat.app.AppCompatActivity
import com.google.android.material.appbar.MaterialToolbar
import com.google.android.material.bottomsheet.BottomSheetDialog
import com.google.android.material.button.MaterialButton
import com.google.android.material.card.MaterialCardView
import com.google.android.material.color.MaterialColors
import org.json.JSONObject
import java.io.File
import java.text.DateFormat
import java.util.Date
import java.util.Locale
import java.util.TimeZone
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
 *
 * *Report a problem* makes a report of this exit with the report tokens of a
 * purchase here (`shim/src/report.rs`, through [FipsNative.reports]); it
 * goes out later, from [ReportJob]. Until it goes it can be withdrawn; and
 * where a NIP-55 signer is installed ([Signer]), the user can put the name
 * of their own Nostr key to it.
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

    /**
     * A name being put to a report, between the signer's two answers: the
     * report key it is for, and the event the signer was asked to sign.
     */
    private var naming: String? = null
    private var unsigned: String? = null
    private val askKey = registerForActivityResult(ActivityResultContracts.StartActivityForResult()) {
        keyGiven(Signer.answer(it.resultCode, it.data))
    }
    private val askSignature = registerForActivityResult(ActivityResultContracts.StartActivityForResult()) {
        signatureGiven(Signer.answer(it.resultCode, it.data))
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // A package's key and a pasted token are money, as the wallet's are:
        // not in screenshots, nor in the list of recent apps.
        Ui.secure(window)
        setContentView(R.layout.activity_shop)
        npub = intent.getStringExtra(EXTRA_NPUB).orEmpty()
        port = intent.getIntExtra(EXTRA_PORT, DEFAULT_PORT)
        order = savedInstanceState?.getString(STATE_ORDER)
        naming = savedInstanceState?.getString(STATE_NAMING)
        unsigned = savedInstanceState?.getString(STATE_UNSIGNED)
        val toolbar = findViewById<MaterialToolbar>(R.id.toolbar)
        toolbar.setNavigationOnClickListener { finish() }
        intent.getStringExtra(EXTRA_NAME)?.takeIf { it.isNotBlank() }?.let { toolbar.title = getString(R.string.shop_title_buy_at, it) }
        // The exit's card is never empty: its name, as the list gave it, until the exit answers.
        findViewById<TextView>(R.id.shop_exit_name).text =
            intent.getStringExtra(EXTRA_NAME)?.takeIf { it.isNotBlank() } ?: (npub.take(16) + "…")
        findViewById<MaterialButton>(R.id.shop_join).setOnClickListener { act("join") }
        findViewById<MaterialButton>(R.id.shop_show_key).setOnClickListener { showKey() }
        findViewById<ImageButton>(R.id.shop_terms_info).setOnClickListener {
            InfoTips.show(it, getString(if (WalletStore.built) R.string.shop_packages_about_wallet else R.string.shop_packages_about))
        }
        loadTerms()
        loadReports()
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
        outState.putString(STATE_NAMING, naming)
        outState.putString(STATE_UNSIGNED, unsigned)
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
            status(getString(R.string.shop_connect_first))
            return
        }
        status(getString(R.string.shop_asking_exit))
        call("terms") { answer ->
            if (answer.has("error")) {
                status(getString(R.string.shop_exit_not_asked, answer.optString("error")))
                return@call
            }
            status(null)
            terms = answer
            renderTerms(answer)
            if (!answer.isNull("kept")) act("package")
        }
    }

    /** A private session's: paid from the wallet alone, and with nothing of the lasting identity's shown. */
    private val inSession get() = SessionStore.active(this)

    private fun renderTerms(t: JSONObject) {
        // Reading the terms asks again for tokens not signed yet.
        loadReports()
        val exit = t.optJSONObject("exit") ?: JSONObject()
        val name = exit.optString("name")
        val shown = name.ifEmpty { npub.take(16) + "…" }
        val country = exit.optString("country").takeIf { it.length == 2 }
        findViewById<TextView>(R.id.shop_exit_name).text = country?.let { "${flag(it)}  $shown" } ?: shown
        val price = getString(R.string.shop_price_short, sat(t.optLong("price_msat_per_gb")))
        findViewById<TextView>(R.id.shop_exit_where).apply {
            text = country?.let { getString(R.string.shop_where_price, countryOnly(it), price) } ?: price
            visibility = View.VISIBLE
        }
        findViewById<View>(R.id.shop_choose_header).visibility = View.VISIBLE
        findViewById<View>(R.id.shop_terms_row).visibility = View.VISIBLE
        findViewById<TextView>(R.id.shop_exit_about).apply {
            val about = exit.optString("about")
            text = about
            visibility = if (about.isEmpty()) View.GONE else View.VISIBLE
        }
        val lines = mutableListOf<String>()
        val you = t.optJSONObject("you")
        val mine = you?.optJSONObject("package")
        if (mine != null) lines += run {
            val id = mine.optString("id")
            val standing = mine.optString("standing")
            val left = bytes(mine.optLong("bytes_left"))
            val inIt = until(mine)?.let { getString(R.string.shop_phone_in_package_until, id, standing, left, it) }
                ?: getString(R.string.shop_phone_in_package, id, standing, left)
            if (mine.optBoolean("ipv4", true)) inIt else getString(R.string.shop_phone_ipv6_only, inIt)
        }
        // The exit's count beside this phone's, since the first time this
        // package was seen here in this run (`shop.rs`, `meter`).
        t.optJSONObject("meter")?.let { m ->
            val since = Ui.since(m.optLong("since"))
            val others = (mine?.optInt("members") ?: 1) > 1
            lines += getString(
                if (others) R.string.shop_meter_short_shared else R.string.shop_meter_short,
                since, bytes(m.optLong("exit_used")), bytes(m.optLong("phone_counted")),
            )
        }
        findViewById<TextView>(R.id.shop_exit).apply {
            text = lines.joinToString("\n")
            visibility = if (lines.isEmpty()) View.GONE else View.VISIBLE
        }

        val list = findViewById<LinearLayout>(R.id.shop_packages)
        list.removeAllViews()
        val methods = t.optJSONArray("methods")
        // A channel is no way to buy a package: it has a section of its own.
        val session = inSession
        val ways = (0 until (methods?.length() ?: 0)).map { methods!!.optString(it) }
            .filter { if (session) it == "cashu" else it != "channel" }
        val packages = t.optJSONArray("packages")
        // A channel can be closed, and what came home of one taken in,
        // whatever the exit sells just now.
        val channels = !session && WalletStore.channels && WalletStore.state(this) is WalletStore.State.Ready
        if (packages == null || packages.length() == 0 || ways.isEmpty()) {
            list.addView(TextView(this).apply {
                setPadding(dp(16), dp(12), dp(16), dp(12))
                text = getString(
                    when {
                        t.optBoolean("paused") -> R.string.shop_paused
                        session && ways.isEmpty() && (methods?.length() ?: 0) > 0 -> R.string.session_no_cash
                        ways.isEmpty() -> R.string.shop_sells_nothing_now
                        else -> R.string.shop_sells_nothing
                    },
                )
            })
            if (channels) list.addView(channelRow())
            return
        }
        val hasKey = !t.isNull("kept")
        val fromWallet = WalletStore.built && "cashu" in ways
        if (fromWallet) list.addView(walletRow(t))
        val perGb = t.optLong("price_msat_per_gb") / 1000
        for (i in 0 until packages.length()) {
            val p = packages.optJSONObject(i) ?: continue
            val id = p.optString("id")
            val offer = Shown(p.optLong("sat"), p.optLong("bytes"), p.optLong("days"), p.optLong("seconds").takeIf { p.has("seconds") })
            list.addView(
                packageCard(id, offer, perGb) {
                    if (session) buy(id, "wallet", hasKey, offer) else choosePay(id, offer, ways, fromWallet, hasKey)
                },
            )
        }
        if (channels) list.addView(channelRow())
    }

    /**
     * A package as a card: its size large, how long it lasts, what a GB of
     * it comes to where that is less than the exit's price per GB, and its
     * price in a pill at the end; its name above where it says more than
     * its size. Tapped, it asks how to pay ([choosePay]).
     */
    /** A size as an exit's package names spell it (1gb, 500mb, 1.5tb), in no language. */
    private fun sizeWord(n: Long): String {
        for ((unit, word) in listOf(1_000_000_000_000L to "tb", 1_000_000_000L to "gb", 1_000_000L to "mb", 1_000L to "kb")) {
            if (n >= unit) return java.math.BigDecimal(n).divide(java.math.BigDecimal(unit)).stripTrailingZeros().toPlainString() + word
        }
        return "${n}b"
    }

    private fun packageCard(id: String, offer: Shown, perGb: Long, onClick: () -> Unit): View {
        val size = bytes(offer.bytes)
        val term = offer.term(this)
        val card = MaterialCardView(this).apply {
            layoutParams = LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT)
                .apply { bottomMargin = dp(10) }
            radius = dp(20).toFloat()
            cardElevation = 0f
            setCardBackgroundColor(MaterialColors.getColor(this, com.google.android.material.R.attr.colorSurfaceContainer))
            strokeWidth = 0
            isClickable = true
            isFocusable = true
            contentDescription = getString(R.string.shop_pay_sheet_title, size, term, whole(offer.sat))
            setOnClickListener { onClick() }
        }
        val row = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPaddingRelative(dp(20), dp(18), dp(16), dp(18))
        }
        val left = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            layoutParams = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
        }
        // The package's own name, only when it says more than its size: compared
        // with the size as an exit spells it, not as the phone's language does.
        val plain = { x: String -> x.lowercase(Locale.ROOT).filter { it.isLetterOrDigit() } }
        if (id.isNotEmpty() && plain(id) != plain(sizeWord(offer.bytes))) {
            left.addView(TextView(this).apply {
                setTextAppearance(com.google.android.material.R.style.TextAppearance_Material3_LabelMedium)
                setTextColor(MaterialColors.getColor(this, com.google.android.material.R.attr.colorPrimary))
                textAlignment = View.TEXT_ALIGNMENT_VIEW_START
                text = id
            })
        }
        left.addView(TextView(this).apply {
            setTextAppearance(com.google.android.material.R.style.TextAppearance_Material3_HeadlineSmall)
            textAlignment = View.TEXT_ALIGNMENT_VIEW_START
            text = size
        })
        val sub = mutableListOf(term)
        if (offer.bytes > 0) {
            val each = Math.round(offer.sat * 1e9 / offer.bytes)
            if (each < perGb) sub += getString(R.string.shop_price_short, whole(each))
        }
        left.addView(TextView(this).apply {
            setTextAppearance(com.google.android.material.R.style.TextAppearance_Material3_BodyMedium)
            setTextColor(MaterialColors.getColor(this, com.google.android.material.R.attr.colorOnSurfaceVariant))
            textAlignment = View.TEXT_ALIGNMENT_VIEW_START
            text = sub.joinToString(" · ")
        })
        row.addView(left)
        row.addView(TextView(this).apply {
            setTextAppearance(com.google.android.material.R.style.TextAppearance_Material3_TitleMedium)
            setTextColor(MaterialColors.getColor(this, com.google.android.material.R.attr.colorOnPrimaryContainer))
            background = GradientDrawable().apply {
                cornerRadius = dp(20).toFloat()
                setColor(MaterialColors.getColor(this@ShopActivity, com.google.android.material.R.attr.colorPrimaryContainer, Color.DKGRAY))
            }
            setPadding(dp(16), dp(8), dp(16), dp(8))
            text = getString(R.string.shop_price_pill, whole(offer.sat))
        })
        card.addView(row)
        return card
    }

    /** How to pay for [id], as [offer], in a sheet from the bottom: a row each way the exit takes. */
    private fun choosePay(id: String, offer: Shown, ways: List<String>, fromWallet: Boolean, hasKey: Boolean) {
        if (busy) return
        val sheet = BottomSheetDialog(this)
        val box = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(8), dp(8), dp(8), dp(24))
        }
        box.addView(TextView(this).apply {
            setTextAppearance(com.google.android.material.R.style.TextAppearance_Material3_TitleLarge)
            setPaddingRelative(dp(16), dp(8), dp(16), dp(4))
            text = getString(R.string.shop_pay_sheet_title, bytes(offer.bytes), offer.term(this@ShopActivity), whole(offer.sat))
        })
        box.addView(TextView(this).apply {
            setTextAppearance(com.google.android.material.R.style.TextAppearance_Material3_BodyMedium)
            setTextColor(MaterialColors.getColor(this, com.google.android.material.R.attr.colorOnSurfaceVariant))
            setPaddingRelative(dp(16), 0, dp(16), dp(12))
            text = getString(R.string.shop_pay_with)
        })
        fun option(icon: String, title: String, sub: String, way: String) {
            val row = LinearLayout(this).apply {
                orientation = LinearLayout.HORIZONTAL
                gravity = Gravity.CENTER_VERTICAL
                setPaddingRelative(dp(16), dp(14), dp(16), dp(14))
                isClickable = true
                isFocusable = true
                val ripple = android.util.TypedValue()
                theme.resolveAttribute(android.R.attr.selectableItemBackground, ripple, true)
                setBackgroundResource(ripple.resourceId)
                setOnClickListener {
                    sheet.dismiss()
                    buy(id, way, hasKey, offer)
                }
            }
            row.addView(TextView(this).apply {
                textSize = 24f
                text = icon
                layoutParams = LinearLayout.LayoutParams(dp(44), LinearLayout.LayoutParams.WRAP_CONTENT)
            })
            val text = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
            text.addView(TextView(this).apply {
                setTextAppearance(com.google.android.material.R.style.TextAppearance_Material3_BodyLarge)
                this.text = title
            })
            text.addView(TextView(this).apply {
                setTextAppearance(com.google.android.material.R.style.TextAppearance_Material3_BodySmall)
                setTextColor(MaterialColors.getColor(this, com.google.android.material.R.attr.colorOnSurfaceVariant))
                this.text = sub
            })
            row.addView(text)
            box.addView(row)
        }
        if ("bolt11" in ways) option("⚡", getString(R.string.shop_pay_lightning), getString(R.string.shop_way_lightning_sub), "bolt11")
        if (fromWallet) {
            val held = walletAtThese
            option("👛", getString(R.string.shop_way_wallet),
                if (held != null) getString(R.string.shop_way_wallet_sub, whole(held)) else getString(R.string.shop_way_wallet_sub_plain), "wallet")
        }
        if ("cashu" in ways) option("🥜", getString(R.string.shop_way_token), getString(R.string.shop_way_token_sub), "cashu")
        if ("onchain" in ways) option("₿", getString(R.string.shop_pay_onchain), getString(R.string.shop_way_onchain_sub), "onchain")
        sheet.setContentView(box)
        Ui.secure(sheet.window) // the activity's flag does not cover a dialog: the wallet's balance is in it
        sheet.show()
    }

    /** A country's flag, from its two letters (regional indicator symbols). */
    private fun flag(code: String): String =
        code.uppercase(Locale.ROOT).map { String(Character.toChars(0x1F1E6 + (it - 'A'))) }.joinToString("")

    /** A country's name alone, or its code where there is none. */
    private fun countryOnly(code: String): String =
        Locale("", code).getDisplayCountry(Locale.getDefault()).takeIf { it.isNotEmpty() && it != code } ?: code

    // ---- paying as it goes, by a channel (shim/src/channel.rs) -----------

    private var channelBox: LinearLayout? = null

    /** What this app's wallet holds at the exit's mints, once [walletRow] has read it. */
    private var walletAtThese: Long? = null

    private fun channelRow(): View {
        val box = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPaddingRelative(dp(16), dp(14), dp(8), dp(6))
        }
        channelBox = box
        box.addView(TextView(this).apply { text = getString(R.string.shop_channel_asking) })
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
            box.addView(line(getString(R.string.shop_channel_error, a.optString("error"))))
            return
        }
        bringHome(a.optJSONArray("over"))
        val offer = a.optJSONObject("offer")
        val ch = a.optJSONObject("channel")
        if (ch == null) {
            if (offer == null) {
                box.addView(line(getString(R.string.shop_channel_none)))
                return
            }
            val hours = offer.optJSONArray("hours")
            box.addView(line(
                getString(R.string.shop_channel_offer, offer.optLong("capacity_most"), hours?.optLong(0), hours?.optLong(1)),
            ))
            box.addView(flat(getString(R.string.shop_channel_open_action)) { askChannel(offer) })
            return
        }
        val view = a.optJSONObject("view")
        val state = ch.optString("state")
        val expires = DateFormat.getDateTimeInstance(DateFormat.MEDIUM, DateFormat.SHORT).format(Date(ch.optLong("expiry") * 1000))
        val lines = mutableListOf(getString(when (state) {
            "open" -> R.string.shop_channel_state_open
            "locked" -> R.string.shop_channel_state_locked
            else -> R.string.shop_channel_state_locking
        }, ch.optString("mint"), expires))
        if (view != null) {
            lines += Ui.sentences(
                this,
                listOf(
                    getString(R.string.shop_channel_paid_bought, view.optLong("balance"), ch.optLong("capacity"), bytes(view.optLong("bytes"))),
                    view.optString("package").takeIf { it.isNotEmpty() && it != "null" }?.let {
                        getString(R.string.shop_channel_package_left, it, bytes(view.optLong("left")), view.optString("standing"))
                    },
                ),
            )
        } else {
            lines += getString(R.string.shop_channel_paid, ch.optLong("balance"), ch.optLong("capacity"))
            a.optString("view_not_had").takeIf { it.isNotEmpty() }?.let { lines += getString(R.string.shop_channel_not_heard, it) }
        }
        if (view?.optBoolean("paused") == true) lines += getString(R.string.shop_channel_paused)
        else if (view != null && full(view, ch)) lines += getString(R.string.shop_channel_full)
        if (a.optBoolean("keeping")) lines += getString(R.string.shop_channel_keeping)
        box.addView(line(lines.joinToString("\n")))
        val buttons = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        if (state == "open") {
            buttons.addView(flat(getString(R.string.shop_channel_pay_more)) { askChannelPay(ch, view) })
            val keeping = a.optBoolean("keeping")
            buttons.addView(flat(getString(if (keeping) R.string.shop_channel_keep_stop else R.string.shop_channel_keep_start)) {
                call("channel_keep", JSONObject().put("on", !keeping)) { k ->
                    if (k.has("error")) status(k.optString("error"))
                    loadChannel()
                }
            })
        } else {
            buttons.addView(flat(getString(R.string.shop_channel_go_on)) { goOn() })
        }
        buttons.addView(flat(getString(R.string.shop_close)) { closeChannel() })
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
            hint = getString(R.string.shop_hint_sat)
            inputType = InputType.TYPE_CLASS_NUMBER
            setText(minOf(most, 1000L).toString())
        }
        val box = LinearLayout(this).apply {
            setPadding(dp(20), dp(8), dp(20), 0)
            addView(field, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT))
        }
        AlertDialog.Builder(this)
            .setTitle(R.string.shop_channel_open_action)
            .setMessage(getString(R.string.shop_channel_open_message, most))
            .setView(box)
            .setPositiveButton(R.string.shop_open) { _, _ ->
                val sat = field.text.toString().toLongOrNull()?.takeIf { it in 1..most } ?: return@setPositiveButton
                val params = JSONObject().put("mints", offer.optJSONArray("mints") ?: org.json.JSONArray())
                    .put("sat", sat).put("npub", npub).put("package", WalletStore.FOR_CHANNEL)
                makeToken(params, forChannel = true) { made ->
                    // Made with no internet: the exit locks the channel, in
                    // the keys the wallet made it by.
                    val open = JSONObject().put("token", made.optString("token"))
                    made.optJSONObject("keyset")?.let { open.put("keyset", it) }
                    channelOpen(open, made.optString("id"))
                }
            }
            .setNegativeButton(R.string.shop_cancel, null)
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
        status(getString(R.string.shop_channel_locking_offering))
        call("channel_open", params) { answer ->
            if (answer.has("error") && !answer.optBoolean("waiting") && tokenId != null) {
                thread(name = "fips-wallet") {
                    val back = WalletStore.call(this, "take_back", JSONObject().put("id", tokenId))
                    runOnUiThread {
                        busy = false
                        status(if (back.has("error")) answer.optString("error") else getString(R.string.shop_token_back, answer.optString("error")))
                        loadChannel()
                    }
                }
                return@call
            }
            busy = false
            if (answer.has("error")) {
                status(answer.optString("error"))
            } else {
                status(getString(R.string.shop_channel_opened))
                tokenId?.let { id ->
                    thread(name = "fips-wallet") { WalletStore.call(this, "settled", JSONObject().put("id", id).put("arrived", true)) }
                }
            }
            loadTermsQuietly()
        }
    }

    /** Whether the exit, one that serves for a while, says it can be paid no more than it was, and the channel has more. */
    private fun full(view: JSONObject, ch: JSONObject) =
        view.optLong("balance") < ch.optLong("capacity") && !view.isNull("balance_most") && view.optLong("balance_most") <= view.optLong("balance")

    private fun askChannelPay(ch: JSONObject, view: JSONObject?) {
        var most = ch.optLong("capacity")
        if (view != null && !view.isNull("balance_most")) most = minOf(most, view.optLong("balance_most"))
        val left = maxOf(0, most - ch.optLong("balance"))
        val field = EditText(this).apply { hint = getString(R.string.shop_hint_sat); inputType = InputType.TYPE_CLASS_NUMBER }
        val box = LinearLayout(this).apply {
            setPadding(dp(20), dp(8), dp(20), 0)
            addView(field, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT))
        }
        AlertDialog.Builder(this)
            .setTitle(R.string.shop_channel_pay_title)
            .setMessage(getString(R.string.shop_channel_pay_message, left))
            .setView(box)
            .setPositiveButton(R.string.shop_pay) { _, _ ->
                val sat = field.text.toString().toLongOrNull() ?: return@setPositiveButton
                busy = true
                call("channel_pay", JSONObject().put("sat", sat)) { a ->
                    busy = false
                    status(
                        if (a.has("error")) {
                            a.optString("error")
                        } else {
                            Ui.sentences(this, listOf(getString(R.string.shop_channel_paid_more, sat), channelTokensNote(a)))
                        },
                    )
                    loadTermsQuietly()
                }
            }
            .setNegativeButton(R.string.shop_cancel, null)
            .show()
    }

    private fun closeChannel() {
        AlertDialog.Builder(this)
            .setTitle(R.string.shop_channel_close_title)
            .setMessage(R.string.shop_channel_close_message)
            .setPositiveButton(R.string.shop_close) { _, _ ->
                busy = true
                status(getString(R.string.shop_channel_closing))
                call("channel_close") { a ->
                    busy = false
                    if (a.has("error")) {
                        status(a.optString("error"))
                        if (!a.optBoolean("waiting")) offerForget(a.optString("error"))
                    } else {
                        val over = getString(
                            if (a.isNull("token")) R.string.shop_channel_over else R.string.shop_channel_over_bringing,
                            a.optLong("home_sat"),
                        )
                        status(Ui.sentences(this, listOf(over, channelTokensNote(a))))
                    }
                    loadTermsQuietly()
                }
            }
            .setNegativeButton(R.string.shop_cancel, null)
            .show()
    }

    /**
     * A channel that cannot be ended stands in the way of another: it can be
     * set aside, its key and proofs kept with the channels that are over.
     */
    private fun offerForget(why: String) {
        AlertDialog.Builder(this)
            .setTitle(R.string.shop_channel_aside_title)
            .setMessage(getString(R.string.shop_channel_aside_message, why))
            .setPositiveButton(R.string.shop_channel_aside_confirm) { _, _ ->
                call("channel_forget") { f ->
                    status(if (f.has("error")) f.optString("error") else getString(R.string.shop_channel_aside_done))
                    loadTermsQuietly()
                }
            }
            .setNegativeButton(R.string.shop_leave_it, null)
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
                    if (!got.has("error")) status(getString(R.string.shop_channel_home, got.optLong("sat")))
                    else if (!taken) status(getString(R.string.shop_channel_home_failed, got.optString("error")))
                }
            }
        }
    }

    /**
     * A package as its row showed it. The shim buys it only as shown
     * (`shop.rs`, `Shown`), whatever the exit's terms say by then.
     */
    private class Shown(val sat: Long, val bytes: Long, val days: Long, val seconds: Long?) {
        /** Its term as the shim shows it: in seconds where it is sold for hours, else in days. */
        private fun termIn(o: JSONObject): JSONObject = if (seconds != null) o.put("seconds", seconds) else o.put("days", days)
        fun into(params: JSONObject): JSONObject = termIn(params.put("sat", sat).put("bytes", bytes))
        fun term(ctx: android.content.Context): String = Ui.term(ctx, termIn(JSONObject()))
    }

    /** Buy [pkg], as [shown]: asks whether to add to the kept package, where one is. */
    private fun buy(pkg: String, way: String, hasKey: Boolean, shown: Shown) {
        if (busy) return
        val go = { add: Boolean ->
            when (way) {
                "cashu" -> askToken(pkg, add, shown)
                "wallet" -> askWallet(pkg, add, shown)
                else -> order(pkg, way, add, shown)
            }
        }
        if (!hasKey) return go(false)
        AlertDialog.Builder(this)
            .setTitle(R.string.shop_add_title)
            .setMessage(R.string.shop_add_message)
            .setPositiveButton(R.string.shop_add_to_it) { _, _ -> go(true) }
            .setNegativeButton(R.string.shop_add_new) { _, _ -> go(false) }
            .show()
    }

    private fun askToken(pkg: String, add: Boolean, shown: Shown) {
        val field = EditText(this).apply {
            hint = "cashuB…"
            Ui.secretInput(this)
            maxLines = 4
        }
        val box = LinearLayout(this).apply {
            setPadding(dp(20), dp(8), dp(20), 0)
            addView(field, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT))
        }
        AlertDialog.Builder(this)
            .setTitle(R.string.shop_token_title)
            .setMessage(R.string.shop_token_message)
            .setView(box)
            .setPositiveButton(R.string.shop_pay) { _, _ ->
                val token = field.text.toString().trim()
                if (token.isEmpty()) return@setPositiveButton
                busy = true
                status(getString(R.string.shop_paying_token))
                val params = shown.into(
                    JSONObject().put("package", pkg).put("method", "cashu").put("token", token).put("add", add),
                )
                call("buy", params) { answer ->
                    busy = false
                    if (answer.has("error")) {
                        status(answer.optString("error"))
                        loadTermsQuietly() // a price that changed shows
                        return@call
                    }
                    status(paidNote(answer, fromWallet = false))
                    loadTermsQuietly()
                }
            }
            .setNegativeButton(R.string.shop_cancel, null)
            .create()
            .apply { Ui.secure(window) } // the activity's flag does not cover a dialog
            .show()
    }

    /**
     * This app's wallet, at this exit: what it holds, a way to it, and the
     * tokens it made for a package here that are not known to have arrived.
     */
    private fun walletRow(t: JSONObject): View {
        val box = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPaddingRelative(dp(16), dp(10), dp(8), dp(6))
        }
        val line = TextView(this).apply { text = getString(R.string.shop_wallet_loading) }
        box.addView(line)
        val mints = t.optJSONArray("mints")
        box.addView(MaterialButton(this, null, com.google.android.material.R.attr.borderlessButtonStyle).apply {
            text = getString(R.string.shop_wallet_open)
            setOnClickListener { startActivity(WalletActivity.intent(this@ShopActivity, mints?.optString(0)?.ifEmpty { null })) }
        })
        if (WalletStore.state(this) !is WalletStore.State.Ready) {
            line.text = getString(R.string.shop_wallet_none)
            return box
        }
        thread(name = "fips-wallet") {
            val b = WalletStore.call(this, "balance", JSONObject().put("mints", mints ?: org.json.JSONArray()))
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                if (b.has("error")) {
                    line.text = getString(R.string.shop_wallet_unreadable, b.optString("error"))
                    return@runOnUiThread
                }
                line.text = getString(R.string.shop_wallet_holds, b.optLong("total"), b.optLong("at_these"))
                walletAtThese = b.optLong("at_these")
                val out = b.optJSONArray("out")
                for (i in 0 until (out?.length() ?: 0)) {
                    val o = out!!.optJSONObject(i) ?: continue
                    // A channel's token is the channel's to lock: not sent
                    // again as a purchase. Nor one the exit said arrived,
                    // which the mint is to strike off when it is reached.
                    // Nor one made under another key, which this exit is not
                    // to see now: it is offered again once that is back.
                    if (o.optString("npub") != npub || o.optBoolean("another_key") || o.optString("package") == WalletStore.FOR_CHANNEL || o.has("arrived")) continue
                    box.addView(TextView(this).apply {
                        text = getString(R.string.shop_wallet_token_unknown, o.optLong("sat"), o.optString("package"))
                    })
                    box.addView(MaterialButton(this, null, com.google.android.material.R.attr.borderlessButtonStyle).apply {
                        text = getString(R.string.shop_wallet_send_again)
                        setOnClickListener { resend(o) }
                    })
                }
            }
        }
        return box
    }

    /** Pay for [pkg], as [shown], with a token from this app's wallet, after asking. */
    private fun askWallet(pkg: String, add: Boolean, shown: Shown) {
        AlertDialog.Builder(this)
            .setTitle(R.string.shop_wallet_pay_title)
            .setMessage(getString(R.string.shop_wallet_pay_message, shown.sat, pkg))
            .setPositiveButton(R.string.shop_pay) { _, _ -> payFromWallet(pkg, shown, add) }
            .setNegativeButton(R.string.shop_cancel, null)
            .show()
    }

    private fun payFromWallet(pkg: String, shown: Shown, add: Boolean, anyway: Boolean = false) {
        val from = SessionStore.payFrom(this)
        if (inSession && !anyway && from != null) {
            AlertDialog.Builder(this)
                .setTitle(R.string.session_pay_wait_title)
                .setMessage(getString(R.string.session_pay_wait_text, Ui.clock(this, from)))
                .setPositiveButton(R.string.shop_cancel, null)
                .setNegativeButton(R.string.session_pay_anyway) { _, _ -> payFromWallet(pkg, shown, add, anyway = true) }
                .show()
            return
        }
        val mints = terms?.optJSONArray("mints") ?: org.json.JSONArray()
        val params = JSONObject().put("mints", mints).put("sat", shown.sat).put("npub", npub).put("package", pkg)
        if (inSession) {
            unsplit = {
                AlertDialog.Builder(this)
                    .setTitle(R.string.session_pay_split_title)
                    .setMessage(getString(R.string.session_pay_split_text, shown.sat))
                    .setPositiveButton(R.string.session_pay_split_now) { _, _ -> splitCoins() }
                    .setNegativeButton(R.string.session_pay_anyway) { _, _ ->
                        makeToken(params.put("split_now", true), forChannel = false) { made ->
                            sendToken(pkg, add, made.optString("id"), made.optString("token"), shown)
                        }
                    }
                    .setNeutralButton(R.string.shop_cancel, null)
                    .show()
            }
        }
        makeToken(params, forChannel = false) { made ->
            sendToken(pkg, add, made.optString("id"), made.optString("token"), shown, made.optJSONObject("change"))
        }
    }

    /** Asks what to do where a session's coins would have to be split for a price ([makeToken]). */
    private var unsplit: (() -> Unit)? = null

    /** Have the mint split the wallet's coins, to be paid with later in this session. */
    private fun splitCoins() {
        if (busy) return
        busy = true
        status(getString(R.string.session_coins_checking))
        val app = applicationContext
        thread(name = "fips-wallet") {
            val done = WalletStore.call(app, "split")
            if (done.optBoolean("split")) SessionStore.noteSplit(app)
            runOnUiThread {
                busy = false
                if (isFinishing || isDestroyed) return@runOnUiThread
                val why = done.optString("error").ifEmpty { if (done.isNull("why")) "" else done.optString("why") }
                val from = SessionStore.payFrom(this)
                status(
                    when {
                        why.isNotEmpty() -> getString(R.string.session_coins_failed, why)
                        from != null -> getString(R.string.session_coins_split, Ui.clock(this, from))
                        else -> getString(R.string.session_coins_ready)
                    },
                )
            }
        }
    }

    /**
     * A token of the wallet's, as [params] ask, handed to [then] on the main
     * thread; or what went wrong, shown. Where the exit gives change, a phone
     * with no internet, or whose mint does not answer, makes it of coins the
     * wallet holds, worth more (fips-exit's docs/paying-offline.md): for a
     * purchase with outputs for the rest; [forChannel], for a channel the
     * exit locks, whose change is the channel's. With internet the token is
     * made at the mint, exact, as ever.
     */
    private fun makeToken(params: JSONObject, forChannel: Boolean, then: (JSONObject) -> Unit) {
        // A session pays exactly, or not.
        val change = !inSession && terms?.optBoolean("change") == true
        val offline = change && terms?.optBoolean("online", true) == false
        busy = true
        status(getString(if (offline) R.string.shop_making_token_offline else R.string.shop_making_token))
        thread(name = "fips-wallet") {
            var made = if (offline) {
                JSONObject().put("error", getString(R.string.shop_wallet_no_internet)).put("unheard", true)
            } else {
                WalletStore.call(this, "send", params)
            }
            if (change && made.optBoolean("unheard")) {
                val keys = shopNow("mint_keys")
                made = when {
                    // The exit gives no keys: what the wallet said stands.
                    keys.has("error") -> made
                    // Internet came back since the terms were read.
                    offline && keys.optBoolean("online") -> WalletStore.call(this, "send", params)
                    else -> {
                        runOnUiThread { status(getString(R.string.shop_making_token_offline)) }
                        val asked = JSONObject(params.toString()).put("keys", keys.optJSONObject("keys"))
                        if (forChannel) asked.put("for_channel", true)
                        WalletStore.call(this, "send_offline", asked)
                    }
                }
            }
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                if (made.has("error")) {
                    busy = false
                    val ask = unsplit
                    if (made.optBoolean("unsplit") && ask != null) {
                        status(null)
                        return@runOnUiThread ask()
                    }
                    return@runOnUiThread status(made.optString("error"))
                }
                then(made)
            }
        }
    }

    /** The shop's [action], asked now: off the main thread. */
    private fun shopNow(action: String, params: JSONObject = JSONObject()): JSONObject = try {
        JSONObject(FipsNative.shop(action, npub, port, params.toString(), shopDir(this).path, TIMEOUT_MS))
    } catch (e: Throwable) {
        JSONObject().put("error", e.toString())
    }

    /** A token given out for a package here before, sent again: the same purchase. */
    private fun resend(o: JSONObject) {
        if (busy) return
        val pkg = o.optString("package")
        val id = o.optString("id")
        val go = { add: Boolean ->
            busy = true
            status(getString(R.string.shop_sending_again))
            thread(name = "fips-wallet") {
                val token = WalletStore.call(this, "token", JSONObject().put("id", id))
                runOnUiThread {
                    if (isFinishing || isDestroyed) return@runOnUiThread
                    if (token.has("error")) {
                        busy = false
                        return@runOnUiThread status(token.optString("error"))
                    }
                    // The same purchase: held to nothing shown since, with
                    // the same outputs for its change, if it asked for any.
                    sendToken(pkg, add, id, token.optString("token"), null, token.optJSONObject("change"), token.optString("was"))
                }
            }
            Unit
        }
        if (terms?.isNull("kept") != false) return go(false)
        AlertDialog.Builder(this)
            .setTitle(R.string.shop_add_title)
            .setMessage(R.string.shop_resend_add_message)
            .setPositiveButton(R.string.shop_add_to_it) { _, _ -> go(true) }
            .setNegativeButton(R.string.shop_add_new) { _, _ -> go(false) }
            .show()
    }

    /**
     * Pay with the wallet's token [id], for the package as [shown], or sent
     * again where that is null. Paid: the wallet is told, so that it strikes
     * the token off once the mint says it is redeemed. Refused: taken back
     * into the wallet, unless it was sent again: the exit may have redeemed
     * it the first time, and taking it back would strike it off, with the
     * purchase's key never come. Not known: left as it is, to be sent again.
     * With [change], the outputs for what the token is worth over the price:
     * the mint's signatures on them, in the answer, are made into the
     * wallet's coins; where they are not in it, the wallet finds them at the
     * mint when it is next reached. [was]: the name an app up to 0.22.0 kept
     * the purchase under, for one sent again.
     */
    private fun sendToken(pkg: String, add: Boolean, id: String, token: String, shown: Shown?, change: JSONObject? = null, was: String = "") {
        status(getString(R.string.shop_paying_wallet_token))
        val params = JSONObject().put("package", pkg).put("method", "cashu").put("token", token).put("add", add)
        if (shown == null) params.put("again", true) else shown.into(params)
        change?.let { params.put("change", it) }
        if (was.isNotEmpty()) params.put("was", was)
        call("buy", params) { answer ->
            if (answer.has("error")) {
                if (answer.optBoolean("waiting") || shown == null) {
                    busy = false
                    status(getString(R.string.shop_token_kept, refused(answer)))
                    loadTermsQuietly()
                    return@call
                }
                thread(name = "fips-wallet") {
                    val back = WalletStore.call(this, "take_back", JSONObject().put("id", id))
                    runOnUiThread {
                        busy = false
                        status(
                            if (back.has("error")) {
                                getString(R.string.shop_refused_not_taken_back, refused(answer), back.optString("error"))
                            } else {
                                getString(R.string.shop_refused_taken_back, refused(answer), back.optLong("sat"))
                            },
                        )
                        loadTermsQuietly()
                    }
                }
                return@call
            }
            busy = false
            val paid = paidNote(answer, fromWallet = true)
            status(paid)
            thread(name = "fips-wallet") {
                if (change != null) {
                    val came = answer.optJSONObject("change")?.let { given ->
                        WalletStore.call(this, "change_came", JSONObject().put("id", id).put("change", given))
                    }
                    val note = when {
                        came != null && !came.has("error") -> getString(R.string.shop_change_came, came.optLong("sat"))
                        else -> getString(R.string.shop_change_to_come)
                    }
                    runOnUiThread { if (!isFinishing && !isDestroyed) status(Ui.sentences(this, listOf(paid, note))) }
                }
                // The exit's word that it arrived, written down where the
                // mint cannot be asked (with no internet).
                WalletStore.call(this, "settled", JSONObject().put("id", id).put("arrived", true))
            }
            loadTermsQuietly()
        }
    }

    /** Why the exit refused; and in a session whose address it cannot carry, what helps: another key. */
    private fun refused(answer: JSONObject): String {
        val why = answer.optString("error")
        return if (inSession && "(no-ipv4)" in why) Ui.sentences(this, listOf(why, getString(R.string.session_no_ipv4))) else why
    }

    /**
     * What a purchase paid with a token came to: what arrived, the package
     * it went into, and what became of its key.
     */
    private fun paidNote(answer: JSONObject, fromWallet: Boolean): String {
        val paid = answer.optLong("paid_sat")
        val fee = answer.optLong("fee_sat")
        val again = answer.optBoolean("again")
        val arrived = when {
            fee > 0 && again -> getString(
                if (fromWallet) R.string.shop_wallet_paid_fee_again else R.string.shop_paid_fee_again, paid, fee,
            )
            fee > 0 -> getString(if (fromWallet) R.string.shop_wallet_paid_fee else R.string.shop_paid_fee, paid, fee)
            again -> getString(if (fromWallet) R.string.shop_wallet_paid_again else R.string.shop_paid_again, paid)
            else -> getString(if (fromWallet) R.string.shop_wallet_paid else R.string.shop_paid, paid)
        }
        return Ui.sentences(this, listOf(arrived, packageNote(answer), keyNote(answer), tokensNote(answer)))
    }

    /**
     * What a paid purchase was given to report a problem with this exit
     * (`tokens`, from `shim/src/shop.rs`; fips-exit's docs/reputation.md,
     * phase 3): tokens for so many sat, none signed yet, or none and whose
     * doing that is. Nothing where none were asked for and none kept.
     */
    private fun tokensNote(answer: JSONObject): String? {
        val tokens = answer.optJSONObject("tokens") ?: return null
        return when (tokens.optString("state")) {
            "given" -> getString(R.string.shop_tokens_given, tokens.optLong("sat"))
            "waiting" -> getString(R.string.shop_tokens_waiting)
            "none" -> getString(
                if (tokens.optBoolean("by_exit")) R.string.shop_tokens_none_exit else R.string.shop_tokens_none,
            )
            else -> null
        }
    }

    /** The package a purchase went into: added to, or new. */
    private fun packageNote(answer: JSONObject): String = getString(
        if (answer.optBoolean("added")) R.string.shop_added_to_package else R.string.shop_new_package,
        answer.optString("package"),
    )

    /** What became of a package's key: kept, or not. */
    private fun keyNote(answer: JSONObject): String? = when {
        answer.has("not_kept") && !answer.isNull("not_kept") ->
            getString(R.string.shop_key_not_kept, answer.optString("not_kept"), answer.optString("key"))
        answer.optBoolean("kept") -> getString(R.string.shop_key_kept)
        else -> null
    }

    /**
     * What a channel was given to report with, after a payment or its close:
     * tokens, or none and why. Those not signed yet go unsaid: the channel
     * asks for them again with its next payment, or its close.
     */
    private fun channelTokensNote(answer: JSONObject): String? =
        answer.optJSONObject("tokens")?.takeIf { it.optString("state") != "waiting" }?.let { tokensNote(answer) }

    private fun order(pkg: String, way: String, add: Boolean, shown: Shown) {
        busy = true
        status(getString(if (way == "bolt11") R.string.shop_asking_invoice else R.string.shop_asking_address))
        call("buy", shown.into(JSONObject().put("package", pkg).put("method", way).put("add", add))) { answer ->
            busy = false
            if (answer.has("error")) {
                status(answer.optString("error"))
                loadTermsQuietly() // a price that changed shows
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
        val days = o.optInt("days")
        findViewById<TextView>(R.id.shop_pay_title).text = if (o.has("seconds") && !o.isNull("seconds")) {
            getString(R.string.shop_order_title_term, o.optString("offer"), bytes(o.optLong("bytes")), Ui.term(this, o), sat)
        } else {
            resources.getQuantityString(R.plurals.shop_order_title, days, o.optString("offer"), bytes(o.optLong("bytes")), days, sat)
        }
        val qr = findViewById<ImageView>(R.id.shop_qr)
        val request = findViewById<TextView>(R.id.shop_request)
        val open = findViewById<MaterialButton>(R.id.shop_open_wallet)
        val copy = findViewById<MaterialButton>(R.id.shop_copy_request)
        val state = findViewById<TextView>(R.id.shop_pay_state)
        val payable = o.optString("state") == "waiting" && o.has("request")
        listOf(qr, request, open, copy).forEach { it.visibility = if (payable) View.VISIBLE else View.GONE }
        val ends = o.optLong("expires").takeIf { it > 0 }?.let { DateFormat.getTimeInstance(DateFormat.SHORT).format(Date(it * 1000)) }
        state.text = when (o.optString("state")) {
            "waiting" -> Ui.sentences(this, listOf(
                if (onchain) {
                    ends?.let { getString(R.string.shop_order_onchain_by, sat, it) } ?: getString(R.string.shop_order_onchain, sat)
                } else {
                    ends?.let { getString(R.string.shop_order_invoice_by, sat, it) } ?: getString(R.string.shop_order_invoice, sat)
                },
                if (o.optBoolean("late")) getString(R.string.shop_order_late) else null,
                getString(R.string.shop_order_waiting),
            ))
            "checking" -> getString(R.string.shop_order_checking)
            "paid" -> Ui.sentences(this, listOf(
                getString(R.string.shop_paid, o.optLong("paid_sat")),
                packageNote(o),
                when {
                    o.has("key") && !o.isNull("key") -> getString(R.string.shop_key_kept)
                    o.has("key_not_had") -> getString(R.string.shop_key_not_had, o.optString("key_not_had"))
                    o.optBoolean("key_not_kept") -> getString(R.string.shop_key_none_kept)
                    else -> null
                },
                tokensNote(o),
            ))
            "expired" -> getString(R.string.shop_order_expired)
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
                Ui.snack(it, getString(R.string.shop_no_wallet_app))
            }
        }
        copy.setOnClickListener {
            Ui.copy(
                it, getString(if (onchain) R.string.shop_clip_address else R.string.shop_clip_invoice),
                o.optString("request"), getString(R.string.shop_copied),
            )
        }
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
        val id = p.optString("id")
        val standing = p.optString("standing")
        val left = bytes(p.optLong("bytes_left"))
        findViewById<TextView>(R.id.shop_package_left).text = getString(R.string.shop_left, left)
        findViewById<TextView>(R.id.shop_package).text =
            until(p)?.let { getString(R.string.shop_package_line_until, id, standing, it) }
                ?: getString(R.string.shop_package_line, id, standing)
        val members = findViewById<LinearLayout>(R.id.shop_members)
        members.removeAllViews()
        val list = p.optJSONArray("members")
        if (list == null || list.length() == 0) {
            members.addView(TextView(this).apply { text = getString(R.string.shop_package_empty) })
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
                text = getString(R.string.shop_remove)
                visibility = if (inSession) View.GONE else View.VISIBLE
                setOnClickListener {
                    call("members", JSONObject().put("remove", org.json.JSONArray().put(m.optString("address")))) { a ->
                        if (a.has("error")) status(a.optString("error")) else loadTermsQuietly()
                    }
                }
            })
            members.addView(row)
        }
        val join = findViewById<MaterialButton>(R.id.shop_join)
        join.visibility = if (inSession) View.GONE else View.VISIBLE // bought from its address, it is in it
        val inIt = p.optBoolean("you")
        join.text = getString(if (inIt) R.string.shop_take_phone_out else R.string.shop_use_on_this_phone)
        join.setOnClickListener { act(if (inIt) "leave" else "join") }
    }

    // ---- reports --------------------------------------------------------------

    /**
     * What this phone keeps to report a problem with this exit, and what it
     * reported (fips-exit's docs/reputation.md, phase 3): from the shop's
     * files alone, so it is shown whatever the exit answers.
     */
    private fun loadReports() {
        if (inSession) return // these are the lasting identity's
        val app = applicationContext
        thread(name = "fips-reports") {
            val listed = ReportJob.call(app, "list", JSONObject().put("npub", npub))
            runOnUiThread { if (!isFinishing && !isDestroyed) renderReports(listed) }
        }
    }

    private fun renderReports(listed: JSONObject) {
        val purchases = listed.optJSONArray("purchases")
        val shown = purchases != null && purchases.length() > 0
        for (id in listOf(R.id.shop_reports_header, R.id.shop_reports_card)) {
            findViewById<View>(id).visibility = if (shown) View.VISIBLE else View.GONE
        }
        if (purchases == null || !shown) return
        val rows = findViewById<LinearLayout>(R.id.shop_reported)
        rows.removeAllViews()
        val signs = Signer.installed(this)
        var waits = false
        for (i in 0 until purchases.length()) {
            val purchase = purchases.optJSONObject(i) ?: continue
            waits = waits || purchase.optBoolean("waits")
            val reported = purchase.optJSONObject("reported") ?: continue
            rows.addView(reportRow(reported, purchase, signs))
        }
        val days = listed.optJSONArray("days")?.takeIf { it.length() > 0 }
        val note = if (days == null) getString(if (waits) R.string.shop_report_waiting else R.string.shop_report_none) else null
        findViewById<TextView>(R.id.shop_reports).apply {
            text = note.orEmpty()
            visibility = if (note == null) View.GONE else View.VISIBLE
        }
        findViewById<MaterialButton>(R.id.shop_report).apply {
            isEnabled = days != null
            setOnClickListener { days?.let { askReport(it) } }
        }
    }

    /**
     * A report kept, and what can be done with it: withdrawn while something
     * of it is still to go, and given a name where a signer is installed and
     * a report of the purchase goes or went (`nameable`).
     */
    private fun reportRow(reported: JSONObject, purchase: JSONObject, signs: Boolean): View {
        val report = purchase.optString("report")
        val named = purchase.optJSONObject("named")
        val lines = listOfNotNull(
            reportedLine(reported, purchase),
            named?.let { getString(R.string.shop_report_named, shortNpub(it.optString("npub"))) },
        )
        val row = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(0, 0, 0, dp(8))
        }
        row.addView(TextView(this).apply { text = lines.joinToString("\n") })
        val buttons = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        val toGo = reported.optBoolean("waits") || named?.optBoolean("waits") == true
        if (toGo) buttons.addView(flat(getString(R.string.report_withdraw)) { withdraw(report) })
        if (signs && named == null && purchase.optBoolean("nameable")) {
            buttons.addView(flat(getString(R.string.report_name)) { askName(report) })
        }
        if (buttons.childCount > 0) row.addView(buttons)
        return row
    }

    /** An npub, shortened for a line: its start and its end. */
    private fun shortNpub(npub: String): String =
        if (npub.length > 20) npub.take(12) + "…" + npub.takeLast(6) else npub

    /** A report kept: of what, of which day, its weight, and whether it went. */
    private fun reportedLine(reported: JSONObject, purchase: JSONObject): String {
        val problem = problemName(reported.optString("problem"))
        val day = utcDay(reported.optLong("created_at"))
        val sat = reported.optLong("sat")
        return when {
            reported.optBoolean("given_up") -> getString(R.string.shop_report_not_sent, problem, day, sat)
            !reported.optBoolean("waits") ->
                getString(R.string.shop_report_sent, problem, day, sat, dateTime(purchase.optLong("sent")))
            !reported.has("due") || reported.isNull("due") -> getString(R.string.shop_report_not_sent, problem, day, sat)
            else -> getString(R.string.shop_report_due, problem, day, sat, dateTime(reported.optLong("due")))
        }
    }

    /** The problem a report's word names, in the user's language. */
    private fun problemName(word: String): String =
        PROBLEMS.firstOrNull { it.word == word }?.let { getString(it.name) } ?: word

    /**
     * What went wrong, and the day: [days] are those a report can be of now
     * (the start of each, UTC), the newest first. The report is made of the
     * newest purchase with tokens that was bought by that day.
     */
    private fun askReport(days: org.json.JSONArray) {
        val group = RadioGroup(this)
        for (problem in PROBLEMS) {
            val text = SpannableStringBuilder(getString(problem.name)).append("\n")
            val start = text.length
            text.append(getString(problem.about))
            text.setSpan(RelativeSizeSpan(0.85f), start, text.length, 0)
            group.addView(RadioButton(this).apply {
                id = View.generateViewId()
                this.text = text
                tag = problem.word
                setPadding(paddingLeft, dp(6), paddingRight, dp(6))
            })
        }
        val starts = (0 until days.length()).map { days.optLong(it) }
        val day = Spinner(this).apply {
            adapter = ArrayAdapter(this@ShopActivity, android.R.layout.simple_spinner_dropdown_item, starts.map { utcDay(it) })
        }
        val box = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(20), dp(8), dp(20), 0)
            addView(group)
            addView(TextView(this@ShopActivity).apply {
                text = getString(R.string.report_day)
                setPadding(0, dp(12), 0, 0)
            })
            addView(day)
        }
        val dialog = AlertDialog.Builder(this)
            .setTitle(R.string.report_title)
            .setMessage(R.string.report_about)
            .setView(ScrollView(this).apply { addView(box) })
            .setPositiveButton(R.string.report_send) { _, _ ->
                val word = group.findViewById<RadioButton>(group.checkedRadioButtonId)?.tag as? String
                val start = starts.getOrNull(day.selectedItemPosition)
                if (word != null && start != null) makeReport(word, start)
            }
            .setNegativeButton(R.string.shop_cancel, null)
            .show()
        val send = dialog.getButton(AlertDialog.BUTTON_POSITIVE)
        send.isEnabled = false
        group.setOnCheckedChangeListener { _, _ -> send.isEnabled = true }
    }

    private fun makeReport(problem: String, day: Long) {
        val app = applicationContext
        val params = JSONObject().put("npub", npub).put("problem", problem).put("day", day)
        thread(name = "fips-reports") {
            val made = ReportJob.call(app, "make", params)
            ReportJob.plan(app, made)
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                status(madeNote(made))
                loadReports()
            }
        }
    }

    /** What became of a report asked for: made, and when it goes; or why not. */
    private fun madeNote(made: JSONObject): String {
        if (!made.has("error")) {
            val done = getString(
                R.string.report_made,
                problemName(made.optString("problem")),
                utcDay(made.optLong("created_at")),
                made.optLong("sat"),
                dateTime(made.optLong("due")),
            )
            val replaced = if (made.isNull("replaced")) null else getString(R.string.report_replaces)
            return Ui.sentences(this, listOf(done, replaced))
        }
        return when (made.optString("code")) {
            "no_tokens" -> getString(R.string.shop_report_none)
            "not_signed" -> getString(R.string.shop_report_waiting)
            else -> getString(R.string.report_not_made, made.optString("error"))
        }
    }

    /** Take back what the purchase of the report key [report] has still to go. */
    private fun withdraw(report: String) {
        val app = applicationContext
        val params = JSONObject().put("npub", npub).put("report", report)
        thread(name = "fips-reports") {
            val taken = ReportJob.call(app, "withdraw", params)
            ReportJob.plan(app, taken, replace = true)
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                status(
                    when {
                        !taken.has("error") -> getString(R.string.report_withdrawn)
                        taken.optString("code") == "sent" -> getString(R.string.report_withdraw_sent)
                        else -> getString(R.string.report_not_withdrawn, taken.optString("error"))
                    },
                )
                loadReports()
            }
        }
    }

    /**
     * Put a name to the report of the report key [report]: said what that
     * tells whom first; then the signer is asked for the user's public key,
     * then to sign the name ([keyGiven], [signatureGiven]).
     */
    private fun askName(report: String) {
        AlertDialog.Builder(this)
            .setTitle(R.string.report_name_title)
            .setMessage(R.string.report_name_about)
            .setPositiveButton(R.string.report_name_continue) { _, _ ->
                naming = report
                try {
                    askKey.launch(Signer.publicKey())
                } catch (e: ActivityNotFoundException) {
                    naming = null
                    status(getString(R.string.report_name_failed))
                }
            }
            .setNegativeButton(R.string.shop_cancel, null)
            .show()
    }

    /** The signer gave the user's public key, or not: the name to be signed is made. */
    private fun keyGiven(answer: Signer.Answer) {
        val report = naming ?: return
        if (answer !is Signer.Answer.Given) return nameEnded(answer)
        val pkg = answer.pkg?.takeIf { it.isNotBlank() } ?: Signer.packages(this).singleOrNull()
            ?: return nameEnded(Signer.Answer.Failed)
        val app = applicationContext
        thread(name = "fips-reports") {
            val params = JSONObject().put("npub", npub).put("report", report)
                .put("reporter", answer.result).put("own", ownNpub())
            val made = ReportJob.call(app, "name", params)
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                val event = made.optJSONObject("event")
                if (made.has("error") || event == null) {
                    naming = null
                    return@runOnUiThread status(nameNote(made))
                }
                unsigned = event.toString()
                try {
                    askSignature.launch(Signer.sign(event.toString(), pkg, answer.result))
                } catch (e: ActivityNotFoundException) {
                    nameEnded(Signer.Answer.Failed)
                }
            }
        }
    }

    /** The signer signed the name, or not: kept to go with the report. */
    private fun signatureGiven(answer: Signer.Answer) {
        val sent = unsigned
        if (naming == null || sent == null) return
        if (answer !is Signer.Answer.Given) return nameEnded(answer)
        val params = JSONObject().put("npub", npub)
        if (!answer.event.isNullOrBlank()) params.put("event", answer.event)
        else params.put("unsigned", sent).put("signature", answer.result)
        naming = null
        unsigned = null
        val app = applicationContext
        thread(name = "fips-reports") {
            params.put("own", ownNpub())
            val kept = ReportJob.call(app, "publish_name", params)
            ReportJob.plan(app, kept)
            runOnUiThread {
                if (isFinishing || isDestroyed) return@runOnUiThread
                status(nameNote(kept))
                loadReports()
            }
        }
    }

    /** A name not put to a report: the signer refused, or failed. */
    private fun nameEnded(answer: Signer.Answer) {
        naming = null
        unsigned = null
        status(
            getString(if (answer is Signer.Answer.Rejected) R.string.report_name_rejected else R.string.report_name_failed),
        )
    }

    /** What became of a name: kept, and when it goes; or why not. */
    private fun nameNote(answer: JSONObject): String = when {
        !answer.has("error") && answer.has("due") -> getString(
            if (answer.optBoolean("with_report")) R.string.report_named_with else R.string.report_named_alone,
            dateTime(answer.optLong("due")),
        )
        answer.optString("code") == "own" -> getString(R.string.report_name_own)
        else -> getString(R.string.report_name_not_made, answer.optString("error"))
    }

    /** This phone's own fips npub, which a name is never of. Off the main thread. */
    private fun ownNpub(): String = try {
        JSONObject(FipsNative.deriveIdentity(IdentityStore.getOrCreate(this))).optString("npub")
    } catch (e: Throwable) {
        ""
    }

    /** The day that starts at [unix], as a date: a report's day is UTC's. */
    private fun utcDay(unix: Long): String =
        DateFormat.getDateInstance(DateFormat.MEDIUM).apply { timeZone = TimeZone.getTimeZone("UTC") }
            .format(Date(unix * 1000))

    private fun dateTime(unix: Long): String =
        DateFormat.getDateTimeInstance(DateFormat.MEDIUM, DateFormat.SHORT).format(Date(unix * 1000))

    private fun showKey() {
        call("key") { answer ->
            val key = answer.optString("key")
            if (key.isEmpty() || answer.isNull("key")) return@call
            AlertDialog.Builder(this)
                .setTitle(getString(R.string.shop_key_title, answer.optString("package")))
                .setMessage(getString(R.string.shop_key_message, key))
                .setPositiveButton(R.string.shop_copy) { _, _ ->
                    Ui.copy(
                        findViewById(R.id.shop_package), getString(R.string.shop_clip_package_key), key,
                        getString(R.string.shop_key_copied), secret = true,
                    )
                }
                .setNegativeButton(R.string.shop_close, null)
                .create()
                .apply { Ui.secure(window) }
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

    /** When a package ends, or null if it names no end. */
    private fun until(p: JSONObject): String? =
        if (p.isNull("until") || !p.has("until")) null else
            DateFormat.getDateTimeInstance(DateFormat.MEDIUM, DateFormat.SHORT).format(Date(p.optLong("until") * 1000))

    private fun dp(n: Int) = (n * resources.displayMetrics.density).toInt()

    /** An amount in msat as sat, with no more decimals than it has. */
    private fun sat(msat: Long): String =
        Ui.decimal(this, java.math.BigDecimal.valueOf(msat).movePointLeft(3).stripTrailingZeros())

    /** A whole number of sat in the screen's digits. */
    private fun whole(n: Long): String = Ui.decimal(this, java.math.BigDecimal.valueOf(n))

    private fun bytes(n: Long) = Ui.bytes(this, n)

    /** A problem a report can say: its word, its name and what it means. */
    private class Problem(val word: String, val name: Int, val about: Int)

    companion object {
        /** As fips-exit-proto's `report::Problem`, in its order. */
        private val PROBLEMS = listOf(
            Problem("unreachable", R.string.report_problem_unreachable, R.string.report_problem_unreachable_about),
            Problem("not-served", R.string.report_problem_not_served, R.string.report_problem_not_served_about),
            Problem("broken", R.string.report_problem_broken, R.string.report_problem_broken_about),
            Problem("advert-wrong", R.string.report_problem_advert_wrong, R.string.report_problem_advert_wrong_about),
        )
        const val EXTRA_NPUB = "npub"
        const val EXTRA_PORT = "port"
        const val EXTRA_NAME = "name"
        /** fips-exit's payment service listens here unless its operator says otherwise. */
        const val DEFAULT_PORT = 5170
        private const val STATE_ORDER = "order"
        private const val STATE_NAMING = "naming"
        private const val STATE_UNSIGNED = "unsigned"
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
