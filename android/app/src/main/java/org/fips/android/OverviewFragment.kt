package org.fips.android

import android.animation.ObjectAnimator
import android.animation.ValueAnimator
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.annotation.SuppressLint
import android.content.Intent
import android.content.res.ColorStateList
import android.net.Uri
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.PowerManager
import android.provider.Settings
import android.view.LayoutInflater
import android.view.View
import android.view.ViewGroup
import android.widget.EditText
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.TextView
import androidx.activity.result.contract.ActivityResultContracts
import androidx.appcompat.app.AlertDialog
import androidx.fragment.app.Fragment
import com.google.android.material.button.MaterialButton
import com.google.android.material.dialog.MaterialAlertDialogBuilder
import org.json.JSONArray
import org.json.JSONObject
import kotlin.concurrent.thread

/** Overview page: identity, live status, connect/disconnect, mesh apps. */
class OverviewFragment : Fragment() {

    private val poller = Handler(Looper.getMainLooper())
    private lateinit var headline: TextView
    private lateinit var detail: TextView
    private lateinit var statusDot: View
    private lateinit var halo: View
    private lateinit var toggle: MaterialButton
    private lateinit var statsRow: View
    private lateinit var relaysSummary: TextView
    private lateinit var relaysCount: TextView
    private lateinit var relaysList: LinearLayout

    /** What the connection card is showing; drives the toggle's meaning. */
    private enum class Link { OFF, STARTING, UP }

    private var link: Link? = null

    /** STARTING was entered from UP: a rebind (network flip, hotspot,
     *  changed mesh apps), not a first connect. */
    private var reconnecting = false
    private var haloPulse: ObjectAnimator? = null

    /** Structural fingerprint of the rendered relay rows (see [renderRelays]). */
    private var lastRelaysKey = ""

    override fun onCreateView(
        inflater: LayoutInflater,
        container: ViewGroup?,
        savedInstanceState: Bundle?,
    ): View = inflater.inflate(R.layout.fragment_overview, container, false)

    override fun onViewCreated(view: View, savedInstanceState: Bundle?) {
        headline = view.findViewById(R.id.status_headline)
        detail = view.findViewById(R.id.status_detail)
        statusDot = view.findViewById(R.id.status_dot)
        halo = view.findViewById(R.id.power_halo)
        toggle = view.findViewById(R.id.connect_toggle)
        statsRow = view.findViewById(R.id.stats_row)
        relaysSummary = view.findViewById(R.id.relays_summary)
        relaysCount = view.findViewById(R.id.relays_count)
        relaysList = view.findViewById(R.id.relays_list)
        // A recreated view starts from the layout's defaults.
        link = null
        lastRelaysKey = ""

        toggle.setOnClickListener {
            val main = activity as? MainActivity ?: return@setOnClickListener
            // While starting, the tap means "cancel": only OFF may connect,
            // so a repeated tap never stacks a second ACTION_CONNECT.
            // (link is null only if no status has rendered; ask the engine.)
            val off = link?.let { it == Link.OFF }
                ?: !(FipsVpnService.tunnelActive ||
                    runCatching { FipsNative.isRunning() }.getOrDefault(false))
            if (off) main.connect() else main.disconnect()
            renderStatus()
            // The 2 s poll is too slow to acknowledge a tap.
            for (delay in FOLLOW_UP_POLLS_MS) poller.postDelayed(followUp, delay)
        }
        view.findViewById<MaterialButton>(R.id.copy_npub).setOnClickListener {
            val npub = view.findViewById<TextView>(R.id.identity_npub).text
            Ui.copy(view, "npub", npub, getString(R.string.identity_public_key_copied))
        }
        view.findViewById<MaterialButton>(R.id.copy_address).setOnClickListener {
            val address = view.findViewById<TextView>(R.id.identity_address).text
            Ui.copy(
                view, getString(R.string.identity_clip_address), address,
                getString(R.string.identity_mesh_address_copied),
            )
        }
        view.findViewById<MaterialButton>(R.id.backup_identity).setOnClickListener {
            showBackup()
        }
        view.findViewById<MaterialButton>(R.id.restore_identity).setOnClickListener {
            if (requireDisconnected()) showRestore()
        }
        view.findViewById<MaterialButton>(R.id.regenerate).setOnClickListener {
            if (requireDisconnected()) confirmRegenerate()
        }
        val pickApps = View.OnClickListener {
            startActivity(Intent(requireContext(), AppPickerActivity::class.java))
        }
        view.findViewById<View>(R.id.pick_apps).setOnClickListener(pickApps)
        view.findViewById<View>(R.id.manage_relays).setOnClickListener {
            startActivity(Intent(requireContext(), RelaysActivity::class.java))
        }
        view.findViewById<View>(R.id.mesh_apps_card).setOnClickListener(pickApps)
        view.findViewById<View>(R.id.internet_route_card).setOnClickListener {
            // In a private session the route is its exit, and not changed.
            val screen = if (SessionStore.active(requireContext())) SessionActivity::class.java else ExitsActivity::class.java
            startActivity(Intent(requireContext(), screen))
        }
        if (SellStore.built) {
            view.findViewById<View>(R.id.sell_card).apply {
                visibility = View.VISIBLE
                setOnClickListener { startActivity(SellActivity.intent(requireContext())) }
            }
        }
        if (WalletStore.built) {
            view.findViewById<View>(R.id.session_card).apply {
                visibility = View.VISIBLE
                setOnClickListener { startActivity(Intent(requireContext(), SessionActivity::class.java)) }
            }
            view.findViewById<View>(R.id.wallet_card).apply {
                visibility = View.VISIBLE
                setOnClickListener { startActivity(WalletActivity.intent(requireContext())) }
            }
        }
        view.findViewById<View>(R.id.mesh_names_card).setOnClickListener {
            startActivity(Intent(requireContext(), HostsActivity::class.java))
        }
        view.findViewById<MaterialButton>(R.id.battery_allow).setOnClickListener {
            requestBatteryExemption()
        }
        view.findViewById<MaterialButton>(R.id.battery_dismiss).setOnClickListener {
            ConfigStore.prefs(requireContext()).edit()
                .putLong(
                    ConfigStore.BATTERY_PROMPT_SNOOZED_UNTIL,
                    System.currentTimeMillis() + ConfigStore.BATTERY_PROMPT_SNOOZE_MS,
                )
                .apply()
            updateBatteryCard()
        }
        InfoTips.attach(view)
    }

    // ---- Battery-optimisation exemption -----------------------------------

    /**
     * Returning from the exemption screen re-checks rather than trusting the
     * result code: ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS reports
     * RESULT_CANCELED even when the user granted it.
     */
    private val batteryExemption =
        registerForActivityResult(ActivityResultContracts.StartActivityForResult()) {
            updateBatteryCard()
        }

    @SuppressLint("BatteryLife")
    private fun requestBatteryExemption() {
        try {
            batteryExemption.launch(
                Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS)
                    .setData(Uri.parse("package:${requireContext().packageName}"))
            )
        } catch (e: Exception) {
            toast(getString(R.string.overview_battery_settings_failed, e.message))
        }
    }

    private fun isBatteryExempt(): Boolean {
        val pm = requireContext().getSystemService(PowerManager::class.java) ?: return true
        return pm.isIgnoringBatteryOptimizations(requireContext().packageName)
    }

    /**
     * Show the card only while it is actionable: the app is not exempt and the
     * user has not snoozed it recently. Because the exemption is re-read every
     * time, a revoked exemption brings the card back on its own.
     */
    private fun updateBatteryCard() {
        val card = view?.findViewById<View>(R.id.battery_card) ?: return
        val snoozedUntil = ConfigStore.prefs(requireContext()).getLong(ConfigStore.BATTERY_PROMPT_SNOOZED_UNTIL, 0L)
        val show = !isBatteryExempt() && System.currentTimeMillis() >= snoozedUntil
        card.visibility = if (show) View.VISIBLE else View.GONE
    }

    /**
     * At every resume, not once per view: the service or the Internet route
     * screen may have replaced an identity they could not read, and a
     * Keystore that failed is tried again.
     */
    private fun showIdentity() {
        // The key shown is the lasting one: in a private session, not the one in use.
        view?.findViewById<View>(R.id.identity_session)?.visibility =
            if (SessionStore.active(requireContext())) View.VISIBLE else View.GONE
        val nsec = try {
            IdentityStore.getOrCreate(requireContext())
        } catch (e: IdentityStore.Unavailable) {
            view?.findViewById<TextView>(R.id.identity_npub)?.text = ""
            view?.findViewById<TextView>(R.id.identity_address)?.text = ""
            unavailable(e)
            return
        }
        val info = JSONObject(FipsNative.deriveIdentity(nsec))
        val npub = info.optString("npub")
        view?.findViewById<TextView>(R.id.identity_npub)?.text = npub
        view?.findViewById<TextView>(R.id.identity_address)?.text = info.optString("address")
        tellReplaced(npub)
    }

    private var replacedDialog: AlertDialog? = null

    /**
     * Once, after IdentityStore replaced an identity it could not read any
     * more: what this phone is known by on the mesh has changed, and only a
     * backup of the old key brings it back.
     */
    private fun tellReplaced(npub: String) {
        val app = requireContext().applicationContext
        if (IdentityStore.replacedAt(app) == 0L) return
        if (replacedDialog?.isShowing == true) return
        replacedDialog = MaterialAlertDialogBuilder(requireContext())
            .setTitle(R.string.identity_replaced_title)
            .setMessage(getString(R.string.identity_replaced_text, npub))
            .setPositiveButton(R.string.ui_ok) { _, _ -> IdentityStore.told(app) }
            .setCancelable(false)
            .show()
    }

    // ---- Identity backup / restore ----------------------------------------

    /** Reveal the nsec so it can be copied somewhere safe. */
    private fun showBackup() {
        val nsec = try {
            IdentityStore.getOrCreate(requireContext())
        } catch (e: IdentityStore.Unavailable) {
            unavailable(e)
            return
        }
        val info = JSONObject(FipsNative.deriveIdentity(nsec))
        val npub = info.optString("npub")
        val body = layoutInflater.inflate(R.layout.dialog_identity_backup, null)
        body.findViewById<TextView>(R.id.backup_nsec).text = nsec
        body.findViewById<TextView>(R.id.backup_npub).text = getString(R.string.identity_backup_npub, npub)
        MaterialAlertDialogBuilder(requireContext())
            .setTitle(R.string.identity_backup_title)
            .setView(body)
            .setPositiveButton(R.string.identity_backup_copy) { _, _ -> copySecret(nsec) }
            .setNegativeButton(R.string.identity_backup_done, null)
            .create()
            .apply { Ui.secure(window) } // not in screenshots, nor in recent apps
            .show()
    }

    /**
     * Copy the nsec, flagged sensitive so Android 13+ keeps it out of the
     * clipboard preview toast and out of clipboard history.
     */
    private fun copySecret(nsec: String) {
        val clip = Ui.sensitive(ClipData.newPlainText("fips nsec", nsec))
        requireContext().getSystemService(ClipboardManager::class.java)?.setPrimaryClip(clip)
        toast(getString(R.string.identity_secret_copied))
    }

    /** Prompt for a pasted nsec. */
    private fun showRestore() {
        val body = layoutInflater.inflate(R.layout.dialog_identity_restore, null)
        val input = body.findViewById<EditText>(R.id.restore_nsec)
        val dialog = MaterialAlertDialogBuilder(requireContext())
            .setTitle(R.string.identity_restore_title)
            .setView(body)
            .setPositiveButton(R.string.identity_restore, null)
            .setNegativeButton(R.string.ui_cancel, null)
            .create()
        Ui.secure(dialog.window) // the pasted key, as the backup dialog's
        dialog.show()
        // Overridden after show() so a bad key leaves the dialog open.
        dialog.getButton(AlertDialog.BUTTON_POSITIVE).setOnClickListener {
            val key = input.text.toString().trim()
            if (key.isEmpty()) {
                input.error = getString(R.string.identity_enter_secret_key)
            } else {
                dialog.dismiss()
                confirmRestore(key)
            }
        }
    }

    /**
     * Validate the key through the shim and show the identity it resolves to
     * before overwriting the current one — the npub is the only way the user
     * can tell they are restoring the backup they meant.
     */
    private fun confirmRestore(key: String) {
        // deriveIdentity refuses an empty key too (it never makes one; only
        // generateIdentity does), but this says so in the user's words.
        if (key.isBlank()) {
            toast(getString(R.string.identity_no_key))
            return
        }
        val info = runCatching { JSONObject(FipsNative.deriveIdentity(key)) }.getOrNull()
        if (info == null || info.has("error")) {
            MaterialAlertDialogBuilder(requireContext())
                .setTitle(R.string.identity_invalid_title)
                .setMessage(
                    info?.optString("error")?.takeIf { it.isNotEmpty() }
                        ?: getString(R.string.identity_invalid_text)
                )
                .setPositiveButton(R.string.ui_ok, null)
                .show()
            return
        }
        MaterialAlertDialogBuilder(requireContext())
            .setTitle(R.string.identity_restore_confirm_title)
            .setMessage(
                getString(
                    R.string.identity_restore_confirm_text,
                    info.optString("npub"), info.optString("address"),
                )
            )
            .setPositiveButton(R.string.identity_restore) { _, _ ->
                // Persist the normalized nsec deriveIdentity echoed back, not
                // the raw input — the shim also accepts a hex secret, and this
                // keeps what is stored identical in form to a generated one.
                try {
                    IdentityStore.store(requireContext(), info.optString("nsec").ifEmpty { key })
                } catch (e: IdentityStore.Unavailable) {
                    unavailable(e)
                    return@setPositiveButton
                }
                showIdentity()
                toast(getString(R.string.identity_restored))
            }
            .setNegativeButton(R.string.ui_cancel, null)
            .show()
    }

    /**
     * Changing the identity under a running node would leave the mesh talking
     * to the old key until the next restart, so make the user disconnect.
     */
    private fun requireDisconnected(): Boolean {
        // tunnelActive as well: during a rebind the engine reports not-running
        // for a couple of seconds while the tunnel — built around the CURRENT
        // identity's address — is still up.
        val live = FipsVpnService.tunnelActive ||
            runCatching { FipsNative.isRunning() }.getOrDefault(false)
        if (!live) return true
        MaterialAlertDialogBuilder(requireContext())
            .setTitle(R.string.identity_disconnect_first_title)
            .setMessage(R.string.identity_disconnect_first_text)
            .setPositiveButton(R.string.ui_ok, null)
            .show()
        return false
    }

    private fun toast(message: String) {
        view?.let { Ui.snack(it, message, long = true) }
    }

    /** The identity could not be read just now; says that it is not lost. */
    private fun unavailable(e: IdentityStore.Unavailable) {
        val message = getString(R.string.identity_unavailable, e.message)
        view?.let { Ui.snack(it, message, long = true, lines = 6) } // the cause is long
    }

    private fun confirmRegenerate() {
        MaterialAlertDialogBuilder(requireContext())
            .setTitle(R.string.identity_regenerate_title)
            .setMessage(R.string.identity_regenerate_text)
            .setPositiveButton(R.string.identity_regenerate) { _, _ ->
                try {
                    IdentityStore.regenerate(requireContext())
                } catch (e: IdentityStore.Unavailable) {
                    unavailable(e)
                    return@setPositiveButton
                }
                showIdentity()
            }
            .setNegativeButton(R.string.ui_cancel, null)
            .show()
    }

    override fun onResume() {
        super.onResume()
        showIdentity()
        updateBatteryCard()
        updateMeshApps()
        updateMeshNames()
        poller.post(pollStatus)
    }

    override fun onPause() {
        poller.removeCallbacks(pollStatus)
        poller.removeCallbacks(followUp)
        // An infinite animator on a paused page is pure battery; onResume's
        // first render restarts it if the node is still starting.
        haloPulse?.cancel()
        haloPulse = null
        link = null
        super.onPause()
    }

    /**
     * "Internet route" card. While the node runs it says what the node does
     * (`status.exit`, null for the phone's connection), not what is stored:
     * the two differ while a change is being applied, and after a rebind
     * that could not build the new tunnel. Disconnected, no exit is in use
     * and nothing is blocked — covered apps are not covered then — so the
     * stored choice is shown as what applies once connected.
     */
    /**
     * What the last probe of an exit found ([FipsNative.exitProbe]): can it
     * be reached, and do full-size packets get through. For [npub] only: a
     * result is not shown for another exit than the one it was made for.
     */
    private data class ExitProbe(val npub: String, val reachable: Boolean, val fullSize: Boolean)
    @Volatile private var exitProbe: ExitProbe? = null
    @Volatile private var probing = false
    private var probedAt = 0L

    /**
     * Probe [npub], the exit in use, unless that was done in the last
     * [PROBE_EVERY_MS]. Only from the status poll, so only while this page
     * is on screen: two small exchanges every half minute, and nothing at
     * all in the background.
     */
    private fun probeExit(npub: String) {
        val now = android.os.SystemClock.elapsedRealtime()
        if (probing || (exitProbe?.npub == npub && now - probedAt < PROBE_EVERY_MS)) return
        probing = true
        probedAt = now
        thread(name = "fips-exit-probe") {
            val result = try {
                val json = JSONObject(FipsNative.exitProbe(PROBE_TIMEOUT_MS))
                if (json.has("error") || json.optString("exit") != npub) null
                else ExitProbe(npub, json.optBoolean("reachable"), json.optBoolean("full_size"))
            } catch (e: Throwable) {
                null
            }
            // No result (not connected, the exit changed meanwhile) says
            // nothing about the exit: keep quiet rather than guess.
            exitProbe = result
            probing = false
        }
    }

    private fun updateInternetRoute(status: JSONObject) {
        val ctx = context ?: return
        val session = SessionStore.active(ctx)
        val stored = if (session) SessionStore.exit(ctx) else ConfigStore.selectedExit(ctx)
        view?.findViewById<TextView>(R.id.session_summary)?.text =
            if (session && stored != null) ctx.getString(R.string.session_summary_on, ConfigStore.exitLabel(stored))
            else ctx.getString(R.string.session_summary_off)
        val running = status.optBoolean("running")
        val live = if (running) {
            status.optJSONObject("exit")?.optString("npub")?.takeIf { it.isNotEmpty() }
        } else null
        val label = { npub: String ->
            ConfigStore.exitNodes(ctx).firstOrNull { it.npub == npub }
                ?.let { ConfigStore.exitLabel(it) }
                ?: ConfigStore.exitLabel(ConfigStore.ExitNode("", npub))
        }
        val noApps = AppPickerActivity.storedMeshApps(ctx).isEmpty()
        view?.findViewById<TextView>(R.id.internet_route_summary)?.text = when {
            !running && stored == null -> ctx.getString(R.string.overview_route_phone)
            // Starting, or a rebind restarting the node: the tunnel is up and
            // nothing leaves it until the node is.
            !running && FipsVpnService.tunnelActive ->
                ctx.getString(R.string.overview_route_exit_starting, ConfigStore.exitLabel(stored!!))
            !running ->
                ctx.getString(R.string.overview_route_exit_offline, ConfigStore.exitLabel(stored!!))
            live != null && stored?.npub != live ->
                stored?.let {
                    ctx.getString(
                        R.string.overview_route_switching_to_exit, label(live), ConfigStore.exitLabel(it),
                    )
                } ?: ctx.getString(R.string.overview_route_switching_to_phone, label(live))
            live != null && noApps ->
                ctx.getString(R.string.overview_route_exit_no_apps, label(live))
            live != null -> {
                probeExit(live)
                val probe = exitProbe?.takeIf { it.npub == live }
                when {
                    probe != null && !probe.reachable ->
                        ctx.getString(R.string.overview_route_exit_unreachable, label(live))
                    // Names resolve and nothing loads: say why, since nothing
                    // else on the phone does.
                    probe != null && !probe.fullSize ->
                        ctx.getString(R.string.overview_route_exit_large_packets_lost, label(live))
                    else -> counted(ctx, label(live), status.optJSONObject("exit"))
                }
            }
            stored != null ->
                ctx.getString(R.string.overview_route_switching_from_phone, ConfigStore.exitLabel(stored))
            else -> ctx.getString(R.string.overview_route_phone)
        }
    }

    /**
     * What this phone sent through the exit and had from it in this run, as
     * the exit counts it (`ExitSwitch::counted` in the shim): beside a paid
     * exit's own figure on its purchase screen, a difference shows.
     */
    private fun counted(ctx: Context, label: String, exit: JSONObject?): String {
        val plain = ctx.getString(R.string.overview_route_exit_in_use, label)
        exit ?: return plain
        val sent = exit.optLong("sent")
        val received = exit.optLong("received")
        if (sent + received == 0L) return plain
        val since = Ui.since(exit.optLong("since"))
        return ctx.getString(
            R.string.overview_route_exit_in_use_counted,
            label, since, Ui.bytes(ctx, sent), Ui.bytes(ctx, received),
        )
    }

    /** Sell internet's card: how selling stands, as the service last saw it. */
    private fun updateSell() {
        if (!SellStore.built) return
        view?.findViewById<TextView>(R.id.sell_summary)?.text =
            FipsVpnService.sellLine ?: getString(R.string.overview_sell_off)
    }

    private fun updateMeshNames() {
        val names = HostsStore.effective(requireContext()).map { "${it.name}.fips" }
        view?.findViewById<TextView>(R.id.mesh_names_summary)?.text = when {
            names.isEmpty() -> getString(R.string.overview_names_empty)
            names.size <= MAX_MESH_NAMES_SHOWN -> names.joinToString(", ")
            else -> names.take(MAX_MESH_NAMES_SHOWN).joinToString(", ") +
                " +${names.size - MAX_MESH_NAMES_SHOWN}"
        }
    }

    private fun updateMeshApps() {
        val root = view ?: return
        val selected = AppPickerActivity.storedMeshApps(requireContext())
        val n = selected.size
        root.findViewById<TextView>(R.id.mesh_apps_summary).text = when (n) {
            0 -> getString(R.string.overview_mesh_apps_none)
            else -> resources.getQuantityString(R.plurals.overview_mesh_apps_count, n, n)
        }
        root.findViewById<MaterialButton>(R.id.pick_apps).text = getString(
            if (n == 0) R.string.overview_select_mesh_apps else R.string.overview_change_mesh_apps
        )

        // Icons of the first few selected apps, then "+N". A package that was
        // uninstalled since it was picked has no icon and is skipped here; it
        // still counts above, exactly as the tunnel setup sees the set.
        val icons = root.findViewById<LinearLayout>(R.id.mesh_apps_icons)
        icons.removeAllViews()
        val pm = requireContext().packageManager
        val size = (MESH_APP_ICON_DP * resources.displayMetrics.density).toInt()
        val gap = (MESH_APP_ICON_GAP_DP * resources.displayMetrics.density).toInt()
        var shown = 0
        for (pkg in selected.sorted()) {
            if (shown == MAX_MESH_APP_ICONS) break
            val icon = runCatching { pm.getApplicationIcon(pkg) }.getOrNull() ?: continue
            icons.addView(
                ImageView(requireContext()).apply {
                    setImageDrawable(icon)
                    importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
                },
                LinearLayout.LayoutParams(size, size).apply { marginEnd = gap },
            )
            shown++
        }
        if (n > shown && shown > 0) {
            icons.addView(
                TextView(requireContext()).apply {
                    text = getString(R.string.overview_mesh_apps_more, n - shown)
                    setTextAppearance(
                        com.google.android.material.R.style.TextAppearance_Material3_LabelLarge
                    )
                }
            )
        }
        icons.visibility = if (shown > 0) View.VISIBLE else View.GONE
    }

    /** One-shot re-render after a tap; the steady poll is [pollStatus]. */
    private val followUp = Runnable { renderStatus() }

    private val pollStatus = object : Runnable {
        override fun run() {
            renderStatus()
            poller.postDelayed(this, 2000)
        }
    }

    private fun renderStatus() {
        val root = view ?: return
        try {
            val status = JSONObject(FipsNative.status())
            renderRelays(status)
            updateInternetRoute(status)
            updateSell()
            val running = status.optBoolean("running")
            val s = status.optJSONObject("status")
            if (running) MainActivity.connectSettled()
            when {
                // Running without a snapshot yet is still "starting" to the user.
                running && s != null -> {
                    showLink(Link.UP)
                    val mesh = s.optInt("estimated_mesh_size", s.optInt("mesh_size", -1))
                    val links = s.optInt("link_count", -1)
                    root.findViewById<TextView>(R.id.stat_mesh).text =
                        if (mesh >= 0) mesh.toString() else "–"
                    root.findViewById<TextView>(R.id.stat_links).text =
                        if (links >= 0) links.toString() else "–"
                    root.findViewById<TextView>(R.id.stat_role).text =
                        getString(
                            if (s.optBoolean("is_leaf_only", false)) R.string.overview_role_leaf
                            else R.string.overview_role_interior
                        )
                }
                // Not (fully) up, but the service holds a tunnel: a first
                // start, or a rebind restarting the node on the same tun fd.
                // Either way the toggle has to mean "disconnect".
                running || FipsVpnService.tunnelActive || MainActivity.isConnecting() ->
                    showLink(Link.STARTING)
                else -> showLink(Link.OFF)
            }
        } catch (e: Exception) {
            detail.text = getString(R.string.overview_status_error, e.message)
        }
    }

    /**
     * Put the connection card into [state]. The toggle's colours come from
     * XML state lists (activated = up, selected = starting). Everything here
     * is idempotent except the halo animation, which only restarts on an
     * actual state change — the poll calls this every 2 s.
     */
    private fun showLink(state: Link) {
        if (state != link) reconnecting = state == Link.STARTING && link == Link.UP
        headline.text = getString(
            when (state) {
                Link.OFF -> R.string.overview_status_disconnected
                Link.STARTING ->
                    if (reconnecting) R.string.overview_status_reconnecting
                    else R.string.overview_status_connecting
                Link.UP -> R.string.overview_status_connected
            }
        )
        // The last connect could not read the identity: say why, not only
        // "tap to connect".
        val identityError = FipsVpnService.identityError.takeIf { state == Link.OFF }
        detail.text = if (identityError != null) {
            getString(R.string.identity_unavailable, identityError)
        } else getString(
            when (state) {
                Link.OFF -> R.string.overview_tap_to_connect
                Link.STARTING ->
                    if (reconnecting) R.string.overview_applying_changes
                    else R.string.overview_starting_tap_to_cancel
                Link.UP -> R.string.overview_tap_to_disconnect
            }
        )
        statsRow.visibility = if (state == Link.UP) View.VISIBLE else View.GONE
        if (state == link) return
        link = state

        toggle.isActivated = state == Link.UP
        toggle.isSelected = state == Link.STARTING
        toggle.contentDescription = getString(
            if (state == Link.OFF) R.string.overview_connect_description
            else R.string.overview_disconnect_description
        )
        statusDot.backgroundTintList = ColorStateList.valueOf(
            requireContext().getColor(
                when (state) {
                    Link.OFF -> R.color.status_off
                    Link.STARTING -> R.color.status_warn
                    Link.UP -> R.color.status_ok
                }
            )
        )

        haloPulse?.cancel()
        haloPulse = null
        when (state) {
            Link.OFF -> halo.animate().alpha(0f).setDuration(HALO_FADE_MS).start()
            Link.UP -> halo.animate().alpha(HALO_ALPHA).setDuration(HALO_FADE_MS).start()
            Link.STARTING -> {
                halo.animate().cancel()
                haloPulse = ObjectAnimator.ofFloat(halo, View.ALPHA, 0.04f, HALO_ALPHA).apply {
                    duration = HALO_PULSE_MS
                    repeatMode = ValueAnimator.REVERSE
                    repeatCount = ValueAnimator.INFINITE
                    start()
                }
            }
        }
    }

    /**
     * "Nostr relays" card: the node's relay pool (`status.relays`, refreshed
     * by the shim on every status poll) with per-relay connection state —
     * the only place short of logcat that shows whether rendezvous is
     * actually working.
     */
    private fun renderRelays(status: JSONObject) {
        val running = status.optBoolean("running")
        // A private session's node has no relays, nor will the next one it connects with.
        val session = SessionStore.active(requireContext())
        val relays = status.optJSONArray("relays")?.takeUnless { session } ?: JSONArray()
        var connected = 0
        val rows = ArrayList<Triple<String, String, Boolean>>()
        // Not running: there is no pool to report, so show the CONFIGURED
        // relays, stateless, rather than an empty card — it is what the next
        // connect will use, and where an edit in the relay editor shows up.
        if (!running && !session) {
            for (url in ConfigStore.effectiveRelays(requireContext())) {
                rows.add(Triple(url.removePrefix("wss://").removePrefix("ws://"), "", false))
            }
        }
        for (i in 0 until relays.length()) {
            val r = relays.getJSONObject(i)
            val up = r.optBoolean("connected")
            if (up) connected++
            rows.add(
                Triple(
                    r.optString("url").removePrefix("wss://").removePrefix("ws://"),
                    r.optString("status").lowercase(),
                    up,
                )
            )
        }
        relaysList.visibility = if (rows.isEmpty()) View.GONE else View.VISIBLE
        relaysCount.visibility = if (running && rows.isNotEmpty()) View.VISIBLE else View.GONE
        relaysCount.text = getString(R.string.overview_relays_count, connected, rows.size)
        relaysSummary.text = getString(
            when {
                session -> R.string.session_relays_unused
                !running -> R.string.overview_relays_not_running
                rows.isEmpty() -> R.string.overview_relays_connecting
                connected == 0 -> R.string.overview_relays_none_connected
                else -> R.string.overview_relays_purpose
            }
        )

        // Rebuild only on change: this runs every 2 s.
        val key = rows.joinToString("|")
        if (key == lastRelaysKey) return
        lastRelaysKey = key
        relaysList.removeAllViews()
        for ((host, state, up) in rows) {
            val row = layoutInflater.inflate(R.layout.item_relay, relaysList, false)
            row.findViewById<TextView>(R.id.relay_host).text = host
            row.findViewById<TextView>(R.id.relay_state).text =
                RELAY_STATES[state]?.let { getString(it) } ?: state
            row.findViewById<View>(R.id.relay_dot).backgroundTintList = ColorStateList.valueOf(
                requireContext().getColor(
                    when {
                        up -> R.color.status_ok
                        state in RELAY_PENDING_STATES -> R.color.status_warn
                        else -> R.color.status_off
                    }
                )
            )
            relaysList.addView(row)
        }
    }

    private companion object {
        /** Extra renders after a toggle tap, until the 2 s poll takes over. */
        val FOLLOW_UP_POLLS_MS = longArrayOf(400, 1000, 2000, 3500)

        /** How often the exit in use is probed while this page is shown. */
        const val PROBE_EVERY_MS = 30_000L
        /** Per echo; a probe sends up to two (small, then full-size). */
        const val PROBE_TIMEOUT_MS = 3000

        const val HALO_ALPHA = 0.16f
        const val HALO_FADE_MS = 250L
        const val HALO_PULSE_MS = 900L

        const val MAX_MESH_APP_ICONS = 6
        const val MAX_MESH_NAMES_SHOWN = 3
        const val MESH_APP_ICON_DP = 32
        const val MESH_APP_ICON_GAP_DP = 8

        /** nostr-sdk relay states that are on their way up, not down. */
        val RELAY_PENDING_STATES = setOf("initialized", "pending", "connecting")

        /** nostr-sdk's relay states (`RelayStatus`), in the user's language; another shows as it comes. */
        val RELAY_STATES = mapOf(
            "initialized" to R.string.overview_relay_initialized,
            "pending" to R.string.overview_relay_pending,
            "connecting" to R.string.overview_relay_connecting,
            "connected" to R.string.overview_relay_connected,
            "disconnected" to R.string.overview_relay_disconnected,
            "terminated" to R.string.overview_relay_terminated,
            "banned" to R.string.overview_relay_banned,
            "sleeping" to R.string.overview_relay_sleeping,
        )
    }
}
