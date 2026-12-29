package org.fips.android

import android.content.Intent
import android.net.VpnService
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.view.View
import android.widget.LinearLayout
import android.widget.RadioButton
import android.widget.TextView
import androidx.activity.result.contract.ActivityResultContracts
import androidx.appcompat.app.AppCompatActivity
import com.google.android.material.appbar.MaterialToolbar
import com.google.android.material.button.MaterialButton
import com.google.android.material.dialog.MaterialAlertDialogBuilder
import org.json.JSONObject
import java.security.SecureRandom
import kotlin.concurrent.thread

/**
 * A private session (fips-exit, docs/private-sessions.md): started here, at
 * an exit the user has chosen for it or one of theirs at random, looked at,
 * and ended. What it may do is the shim's to hold to (`session.rs`,
 * `exitsused.rs`), and its key is [SessionStore]'s; this screen shows which
 * exits are free for one and says what it costs before it starts.
 *
 * Opened with none under way, it has the mint split the wallet's coins where
 * they need it, so that this is long done when a session pays.
 */
class SessionActivity : AppCompatActivity() {
    private val handler = Handler(Looper.getMainLooper())
    /** The exit picked, or null for any at random. */
    private var picked: String? = null
    /** What the wallet's coins are like, once it is known. */
    private var coins: String? = null
    private var splitting = false
    /** A session is being started or ended. */
    private var busy = false

    private val consent = registerForActivityResult(ActivityResultContracts.StartActivityForResult()) {
        if (it.resultCode == RESULT_OK) begin()
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_session)
        picked = savedInstanceState?.getString(STATE_PICKED)
        findViewById<MaterialToolbar>(R.id.toolbar).setNavigationOnClickListener { finish() }
        InfoTips.attach(findViewById(android.R.id.content))
        findViewById<View>(R.id.session_wallet).setOnClickListener { startActivity(WalletActivity.intent(this)) }
        findViewById<View>(R.id.session_start).setOnClickListener { askStart() }
        findViewById<View>(R.id.session_end).setOnClickListener { askEnd() }
        findViewById<View>(R.id.session_shop).setOnClickListener {
            SessionStore.exit(this)?.let {
                startActivity(ShopActivity.intent(this, it.npub, ShopActivity.DEFAULT_PORT, ConfigStore.exitLabel(it)))
            }
        }
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        outState.putString(STATE_PICKED, picked)
    }

    override fun onResume() {
        super.onResume()
        render()
        splitCoins()
        handler.postDelayed(tick, POLL_MS)
    }

    override fun onPause() {
        handler.removeCallbacks(tick)
        super.onPause()
    }

    private val tick = object : Runnable {
        override fun run() {
            if (SessionStore.active(this@SessionActivity)) renderRunning()
            handler.postDelayed(this, POLL_MS)
        }
    }

    private fun render() {
        val under = SessionStore.active(this)
        findViewById<View>(R.id.session_new).visibility = if (under) View.GONE else View.VISIBLE
        findViewById<View>(R.id.session_running).visibility = if (under) View.VISIBLE else View.GONE
        if (under) renderRunning() else renderNew()
    }

    // ---- none under way ---------------------------------------------------

    private fun renderNew() {
        val barred = SessionStore.barredExits(this, session = true)
        val free = SessionStore.freeExits(this)
        if (free.none { it.npub == picked }) picked = null
        val list = findViewById<LinearLayout>(R.id.session_exits)
        list.removeAllViews()
        fun row(title: String, detail: String?, checked: Boolean, pick: (() -> Unit)?) {
            val v = layoutInflater.inflate(R.layout.item_exit, list, false)
            v.findViewById<TextView>(R.id.exit_title).text = title
            v.findViewById<TextView>(R.id.exit_detail).apply {
                text = detail
                visibility = if (detail == null) View.GONE else View.VISIBLE
                if (pick == null) { // a sentence, which wraps
                    isSingleLine = false
                    ellipsize = null
                }
            }
            v.findViewById<RadioButton>(R.id.exit_radio).apply {
                isChecked = checked
                isEnabled = pick != null
            }
            v.findViewById<View>(R.id.exit_remove).visibility = View.GONE
            v.isEnabled = pick != null
            if (pick != null) v.setOnClickListener { pick(); renderNew() }
            list.addView(v)
        }
        if (free.size > 1) row(getString(R.string.session_exit_random), null, picked == null) { picked = null }
        val route = ConfigStore.selectedExit(this)?.npub
        for (exit in ConfigStore.exitNodes(this)) {
            val until = barred[exit.npub]
            val why = when {
                exit.npub == route -> getString(R.string.session_exit_yours)
                until != null -> getString(R.string.session_exit_barred, Ui.clock(this, until))
                else -> null
            }
            val on = if (free.size == 1) why == null else exit.npub == picked
            row(ConfigStore.exitLabel(exit), why ?: exit.npub, on, if (why == null) ({ picked = exit.npub }) else null)
        }
        findViewById<View>(R.id.session_exits_none).visibility = if (free.isEmpty()) View.VISIBLE else View.GONE
        val wallet = WalletStore.state(this) is WalletStore.State.Ready
        findViewById<TextView>(R.id.session_coins).text =
            if (!wallet) getString(R.string.session_wallet_none) else coins ?: getString(R.string.session_coins_checking)
        findViewById<MaterialButton>(R.id.session_start).isEnabled = wallet && free.isNotEmpty() && !splitting && !busy
    }

    /** See the class: the mint is asked only where the coins need it. */
    private fun splitCoins() {
        if (splitting || SessionStore.active(this) || WalletStore.state(this) !is WalletStore.State.Ready) return
        splitting = true
        renderNew()
        val app = applicationContext
        thread(name = "fips-wallet") {
            val done = WalletStore.call(app, "split")
            if (done.optBoolean("split")) SessionStore.noteSplit(app)
            runOnUiThread {
                splitting = false
                if (isFinishing || isDestroyed) return@runOnUiThread
                val why = done.optString("error").ifEmpty { if (done.isNull("why")) "" else done.optString("why") }
                val wait = SessionStore.payFrom(this)
                coins = when {
                    why.isNotEmpty() -> getString(R.string.session_coins_failed, why)
                    done.optLong("sat") == 0L -> getString(R.string.session_coins_empty)
                    wait != null -> getString(R.string.session_coins_split, Ui.clock(this, wait))
                    else -> getString(R.string.session_coins_ready)
                }
                render()
            }
        }
    }

    private fun askStart() {
        if (busy) return
        MaterialAlertDialogBuilder(this)
            .setTitle(R.string.session_start_title)
            .setMessage(getString(R.string.session_warning) + "\n\n" + getString(R.string.session_mesh_warning))
            .setPositiveButton(R.string.session_start) { _, _ ->
                val ask = VpnService.prepare(this)
                if (ask != null) consent.launch(ask) else begin()
            }
            .setNegativeButton(R.string.ui_cancel, null)
            .show()
    }

    private fun begin() {
        if (busy) return
        busy = true
        renderNew()
        val app = applicationContext
        val want = picked
        thread(name = "fips-session") {
            // Asked again now: a purchase or a sale may have begun since.
            val selling = SellStore.built && (SellStore.session(app) != null || SellStore.ending(app))
            val free = SessionStore.freeExits(app)
            val exit = when {
                want != null -> free.firstOrNull { it.npub == want }
                free.isEmpty() -> null
                else -> free[SecureRandom().nextInt(free.size)]
            }
            val begun = !selling && exit != null && SessionStore.begin(app, exit, FipsVpnService.tunnelActive)
            if (begun) FipsVpnService.reconnect(app, up = true)
            runOnUiThread {
                busy = false
                if (isFinishing || isDestroyed) return@runOnUiThread
                render()
                if (!begun && exit != null) {
                    tell(if (selling) R.string.session_selling else R.string.session_not_started)
                }
            }
        }
    }

    // ---- one under way ----------------------------------------------------

    private fun renderRunning() {
        val exit = SessionStore.exit(this)
        findViewById<TextView>(R.id.session_via).text = exit?.let { getString(R.string.session_via, ConfigStore.exitLabel(it)) }
        val status = runCatching { JSONObject(FipsNative.status()) }.getOrNull()
        val linked = (status?.optJSONObject("status")?.optInt("link_count") ?: 0) > 0
        // The tunnel up may still be the lasting identity's, being taken down.
        val on = FipsVpnService.privateSession && status?.optBoolean("running") == true && linked
        findViewById<TextView>(R.id.session_state).setText(
            when {
                on -> R.string.session_state_on
                FipsVpnService.tunnelActive || FipsVpnService.tearingDown -> R.string.session_state_joining
                else -> R.string.session_state_off
            },
        )
        findViewById<View>(R.id.session_no_apps).visibility =
            if (AppPickerActivity.storedMeshApps(this).isEmpty()) View.VISIBLE else View.GONE
        findViewById<View>(R.id.session_shop).isEnabled = on && exit != null
        findViewById<View>(R.id.session_end).isEnabled = !busy
    }

    private fun askEnd() {
        if (busy) return
        MaterialAlertDialogBuilder(this)
            .setTitle(R.string.session_end_title)
            .setMessage(R.string.session_end_text)
            .setPositiveButton(R.string.session_end) { _, _ -> end() }
            .setNegativeButton(R.string.ui_cancel, null)
            .show()
    }

    private fun end() {
        if (busy) return
        busy = true
        renderRunning()
        val app = applicationContext
        thread(name = "fips-session") {
            // Taken down by hand meanwhile, it stays down.
            val up = SessionStore.wasUp(app) && FipsVpnService.tunnelActive
            val ended = SessionStore.end(app)
            if (ended) FipsVpnService.reconnect(app, up)
            runOnUiThread {
                busy = false
                if (isFinishing || isDestroyed) return@runOnUiThread
                coins = null
                render()
                if (ended) splitCoins() else tell(R.string.session_end_open)
            }
        }
    }

    private fun tell(message: Int) {
        MaterialAlertDialogBuilder(this).setMessage(message).setPositiveButton(R.string.ui_ok, null).show()
    }

    private companion object {
        const val STATE_PICKED = "picked"
        const val POLL_MS = 2000L
    }
}
