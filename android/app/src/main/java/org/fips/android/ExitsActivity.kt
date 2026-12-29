package org.fips.android

import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.net.wifi.WifiManager
import android.os.Bundle
import android.view.View
import android.view.inputmethod.EditorInfo
import android.widget.EditText
import android.widget.ImageButton
import android.widget.LinearLayout
import android.widget.RadioButton
import android.widget.TextView
import androidx.appcompat.app.AppCompatActivity
import com.google.android.material.appbar.MaterialToolbar
import com.google.android.material.button.MaterialButton
import com.google.android.material.chip.Chip
import com.google.android.material.color.MaterialColors
import com.google.android.material.textfield.TextInputLayout
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.util.Locale
import kotlin.concurrent.thread
import org.fips.android.ConfigStore as CS

/**
 * Internet route: the mesh apps' internet traffic leaves through the phone's
 * own connection (the shim's forwarder) or through an exit node over the mesh
 * (`shim/src/exit.rs`). Mesh traffic is never affected.
 *
 * Every edit is stored at once. A live tunnel is nudged ONCE, on leaving the
 * screen with a changed selection ([FipsVpnService.requestRebind]); the shim
 * switches the exit in the running node — a config that differs only in
 * `exit_node` keeps the node — and the service rebuilds the tunnel because
 * its IPv6 route follows the selection ([FipsVpnService.wantIpv6Route]).
 */
class ExitsActivity : AppCompatActivity() {

    /** The exit npub the running node was given (null = the phone). */
    private var appliedExit: String? = null

    /** The last search's answer ([FipsNative.findExits]), kept across a rotation. */
    private var foundJson: String? = null
    /** What others can see of the exits it listed ([FipsNative.othersOf]), once had. */
    private var othersJson: String? = null
    /** Counts the searches: what others see, asked after one, is shown only while it is the last. */
    private var searchRound = 0
    @Volatile private var searching = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_exits)
        findViewById<MaterialToolbar>(R.id.toolbar).apply {
            setNavigationOnClickListener { finish() }
            InfoTips.onToolbar(this, getString(R.string.exits_summary))
        }
        appliedExit = if (savedInstanceState?.containsKey(STATE_APPLIED) == true) {
            savedInstanceState.getString(STATE_APPLIED)
        } else {
            CS.selectedExit(this)?.npub
        }

        val ownNpub = ownNpub()
        findViewById<TextView>(R.id.exit_own_npub).text = ownNpub
        findViewById<MaterialButton>(R.id.exit_copy_npub).setOnClickListener {
            Ui.copy(it, "npub", ownNpub, getString(R.string.exits_npub_copied))
        }

        val name = findViewById<EditText>(R.id.exit_name)
        val npub = findViewById<EditText>(R.id.exit_npub)
        val npubLayout = findViewById<TextInputLayout>(R.id.exit_npub_layout)
        val addForm = findViewById<View>(R.id.exit_add_form)
        val add = {
            val error = addExit(name.text.toString(), npub.text.toString(), ownNpub)
            npubLayout.error = error
            if (error == null) {
                name.setText("")
                npub.setText("")
                addForm.visibility = View.GONE
            }
        }
        findViewById<MaterialButton>(R.id.exit_add_toggle).setOnClickListener {
            val open = addForm.visibility != View.VISIBLE
            addForm.visibility = if (open) View.VISIBLE else View.GONE
            if (open) name.requestFocus()
        }
        findViewById<MaterialButton>(R.id.exit_add).setOnClickListener { add() }
        npub.setOnEditorActionListener { _, action, _ ->
            if (action == EditorInfo.IME_ACTION_DONE) add()
            action == EditorInfo.IME_ACTION_DONE
        }
        foundJson = savedInstanceState?.getString(STATE_FOUND)
        othersJson = savedInstanceState?.getString(STATE_OTHERS)
        findViewById<MaterialButton>(R.id.exit_find).setOnClickListener { search() }
        findViewById<EditText>(R.id.exit_country).setOnEditorActionListener { _, action, _ ->
            if (action == EditorInfo.IME_ACTION_SEARCH) search()
            action == EditorInfo.IME_ACTION_SEARCH
        }
        render()
        renderFound()
        InfoTips.attach(findViewById(android.R.id.content))
    }

    /**
     * Ask the relays for exit adverts, and listen for exits announced on
     * this network (`shim/src/exitfind.rs`). Only ever from this button:
     * the search tells a public relay, and the network, that this phone is
     * looking for an exit.
     */
    private fun search() {
        if (searching) return
        val status = findViewById<TextView>(R.id.exit_find_status)
        // Only exits that say they are in this country. The shim checks it
        // against the codes that exist; it is never sent to a relay.
        val countryLayout = findViewById<TextInputLayout>(R.id.exit_country_layout)
        val country = findViewById<EditText>(R.id.exit_country).text.toString().trim().uppercase(Locale.ROOT)
        if (country.isNotEmpty() && !country.matches(Regex("[A-Z]{2}"))) {
            countryLayout.error = getString(R.string.exits_country_two_letters)
            return
        }
        countryLayout.error = null
        if (!FipsNative.isRunning()) {
            status.text = getString(R.string.exits_connect_first)
            status.visibility = View.VISIBLE
            return
        }
        searching = true
        othersJson = null
        val round = ++searchRound
        findViewById<MaterialButton>(R.id.exit_find).isEnabled = false
        status.text = getString(R.string.exits_searching)
        status.visibility = View.VISIBLE
        val lan = lanInterfaces()
        // Where the operators' lists are kept, and the user's own exits,
        // whose operators' lists stay kept (shim/src/runby.rs).
        val keepDir = File(filesDir, "exits").path
        // What the shop bought of each exit: each package weighs what was
        // paid for it in the history's verdict.
        val shopDir = ShopActivity.shopDir(this).path
        val ownExits = JSONArray(CS.exitNodes(this).map { it.npub }).toString()
        thread(name = "fips-find-exits") {
            // Wi-Fi filters multicast out unless a lock asks otherwise: the
            // answers to the search's mDNS question would not arrive. Held
            // for the search alone, and only where there is a network to ask
            // (the VPN's own lock is held only while fips's LAN discovery is
            // on).
            val lock = if (lan.isEmpty()) null else try {
                applicationContext.getSystemService(WifiManager::class.java)
                    ?.createMulticastLock("fips-exit-find")
                    ?.apply { setReferenceCounted(false); acquire() }
            } catch (e: Exception) {
                null
            }
            val json = try {
                FipsNative.findExits(SEARCH_MS, country, JSONArray(lan).toString(), keepDir, shopDir, ownExits)
            } catch (e: Throwable) {
                JSONObject().put("error", e.toString()).toString()
            } finally {
                lock?.takeIf { it.isHeld }?.release()
            }
            runOnUiThread {
                searching = false
                foundJson = json
                // A code of two letters that is no country (UK, EU): the shim
                // knows the assigned ones. Said on the field it was typed in.
                val refused = try {
                    JSONObject(json).optString("error").startsWith("not a country")
                } catch (e: Exception) {
                    false
                }
                if (refused) countryLayout.error = getString(R.string.exits_country_unknown)
                if (!isFinishing && !isDestroyed) {
                    findViewById<MaterialButton>(R.id.exit_find).isEnabled = true
                    renderFound()
                }
            }
            // Then what others can see of the exits listed, asked of the
            // relays that carried each (shim/src/others.rs): each exit's (i)
            // fills in once it is had.
            val listed = try {
                (JSONObject(json).optJSONArray("exits")?.length() ?: 0) > 0
            } catch (e: Exception) {
                false
            }
            if (!listed) return@thread
            val others = try {
                FipsNative.othersOf(json, OTHERS_MS, keepDir, CS.nostrNpub(this))
            } catch (e: Throwable) {
                JSONObject().put("error", e.toString()).toString()
            }
            runOnUiThread {
                if (round != searchRound) return@runOnUiThread
                othersJson = others
                if (!isFinishing && !isDestroyed) renderFound()
            }
        }
    }

    /**
     * What others can see of each exit listed, by npub, and whether whom
     * the user follows was had ([FipsNative.othersOf]); nothing before it
     * is had, or where it failed.
     */
    private fun othersByNpub(): Pair<Map<String, JSONObject>, String?> {
        val others = try {
            othersJson?.let { JSONObject(it) }
        } catch (e: Exception) {
            null
        }
        if (others == null || others.has("error")) return emptyMap<String, JSONObject>() to null
        val exits = others.optJSONArray("exits")
        val byNpub = (0 until (exits?.length() ?: 0)).mapNotNull { exits!!.optJSONObject(it) }
            .associateBy { it.optString("npub") }
        return byNpub to others.optString("follows").takeIf { !others.isNull("follows") }
    }

    /** Show [foundJson]: the adverts, or why there are none. */
    private fun renderFound() {
        val status = findViewById<TextView>(R.id.exit_find_status)
        val card = findViewById<View>(R.id.exit_found_card)
        val list = findViewById<LinearLayout>(R.id.exit_found)
        list.removeAllViews()
        val found = try {
            foundJson?.let { JSONObject(it) }
        } catch (e: Exception) {
            null
        }
        if (found == null) {
            card.visibility = View.GONE
            if (!searching) status.visibility = View.GONE
            return
        }
        val exits = found.optJSONArray("exits")
        val country = found.optString("country").takeIf { it.length == 2 && !found.isNull("country") }
            ?.let { countryName(it) }
        val meshRelays = found.optInt("mesh_relays")
        val publicRelays = found.optInt("public_relays")
        val here = found.optInt("announced_here")
        val none = exits == null || exits.length() == 0
        status.visibility = View.VISIBLE
        status.text = when {
            found.has("error") -> getString(R.string.exits_search_failed, found.optString("error"))
            meshRelays + publicRelays == 0 && none -> getString(R.string.exits_no_relay)
            none -> if (country == null) {
                getString(R.string.exits_found_none, relayCount(meshRelays, publicRelays))
            } else {
                getString(R.string.exits_found_none_in, country, relayCount(meshRelays, publicRelays))
            }
            else -> {
                val n = exits!!.length()
                val relays = if (meshRelays + publicRelays > 0) relayCount(meshRelays, publicRelays) else null
                // One whole sentence for each set of the parts that may be
                // left out, its arguments in the order the sentences take them.
                val id = when {
                    country == null && relays == null ->
                        if (here > 0) R.plurals.exits_found_here else R.plurals.exits_found
                    country == null ->
                        if (here > 0) R.plurals.exits_found_relays_here else R.plurals.exits_found_relays
                    relays == null ->
                        if (here > 0) R.plurals.exits_found_in_here else R.plurals.exits_found_in
                    else ->
                        if (here > 0) R.plurals.exits_found_in_relays_here else R.plurals.exits_found_in_relays
                }
                val args = listOfNotNull<Any>(n, country, relays, here.takeIf { it > 0 })
                resources.getQuantityString(id, n, *args.toTypedArray())
            }
        }
        if (exits == null || exits.length() == 0) {
            card.visibility = View.GONE
            return
        }
        card.visibility = View.VISIBLE
        val ownNpub = ownNpub()
        val (others, follows) = othersByNpub()
        for (i in 0 until exits.length()) {
            val exit = exits.optJSONObject(i) ?: continue
            val npub = exit.optString("npub")
            val name = exit.optString("name")
            val v = layoutInflater.inflate(R.layout.item_found_exit, list, false)
            v.findViewById<TextView>(R.id.found_title).text =
                name.ifEmpty { CS.exitLabel(CS.ExitNode("", npub)) }
            showOthers(v.findViewById(R.id.found_others), exit, others[npub], follows, name.ifEmpty { npub })
            showHistory(v.findViewById(R.id.found_history), exit)
            v.findViewById<TextView>(R.id.found_access).text = when (exit.optString("access")) {
                "open" -> getString(R.string.exits_access_open)
                "paid" -> getString(R.string.exits_access_paid)
                else -> getString(R.string.exits_access_allow_list)
            }
            v.findViewById<TextView>(R.id.found_terms).apply {
                text = termsLine(exit)
                visibility = if (text.isEmpty()) View.GONE else View.VISIBLE
            }
            v.findViewById<TextView>(R.id.found_about).apply {
                text = exit.optString("about")
                visibility = if (text.isEmpty()) View.GONE else View.VISIBLE
            }
            v.findViewById<TextView>(R.id.found_operator).apply {
                val operator = operatorNpub(exit)
                text = if (operator == null) "" else operatorLine(exit, operator, found.optInt("relays_reached"))
                visibility = if (operator == null) View.GONE else View.VISIBLE
                if (operator != null) {
                    setOnClickListener { Ui.copy(it, "npub", operator, getString(R.string.exits_npub_copied)) }
                } else {
                    setOnClickListener(null)
                    isClickable = false
                }
            }
            v.findViewById<TextView>(R.id.found_npub).text = npub
            exit.optJSONObject("terms")?.let { terms ->
                v.findViewById<MaterialButton>(R.id.found_buy).apply {
                    visibility = View.VISIBLE
                    contentDescription = getString(R.string.exits_buy_at, name.ifEmpty { npub })
                    setOnClickListener {
                        startActivity(ShopActivity.intent(this@ExitsActivity, npub, terms.optInt("port", ShopActivity.DEFAULT_PORT), name))
                    }
                }
            }
            val add = v.findViewById<MaterialButton>(R.id.found_add)
            val known = CS.exitNodes(this).any { it.npub == npub }
            add.isEnabled = !known
            add.text = getString(if (known) R.string.exits_found_added else R.string.exits_found_add)
            add.contentDescription = getString(R.string.exits_add_named, name.ifEmpty { npub })
            add.setOnClickListener {
                // Adds to the list above; choosing it stays a separate tap.
                val error = addExit(name, npub, ownNpub)
                if (error != null) Ui.snack(it, error) else renderFound()
            }
            list.addView(v)
        }
    }

    /**
     * The (i) after a found exit's name, where there is anything of what
     * others can see of it or of what it says of itself, and the balloon it
     * opens ([othersDetails]). The chip after it stays this phone's own.
     */
    private fun showOthers(button: ImageButton, exit: JSONObject, others: JSONObject?, follows: String?, label: String) {
        val lines = othersDetails(exit, others, follows)
        if (lines.isEmpty()) {
            button.visibility = View.GONE
            button.setOnClickListener(null)
            return
        }
        button.visibility = View.VISIBLE
        button.contentDescription = getString(R.string.info_about, label)
        button.setOnClickListener { InfoTips.show(it, lines.joinToString("\n")) }
    }

    /**
     * The balloon behind the (i), a short line each, as fips-exit-pay find
     * says the same (fips-exit's `docs/reputation.md`, *Reading reports*,
     * *Reading the age*): what [others] (the exit's, from
     * [FipsNative.othersOf]) shows, its buyers' reports of the last 30 days
     * and the sat that back them, each problem's count, and the npubs that
     * put a name to them, those the user follows first and said so (whether
     * [follows] could be had); that it gives no report tokens, or changed
     * its token keys this period; how long its key has provably been on
     * Nostr, or that a block that proves it could not be checked; and last,
     * after a blank line and a heading that says it is unverified, what the
     * exit says of itself in its advert (`says`): its bandwidth (the uplink)
     * and its uptime of the last 30 days, a line each. Last, so that nothing
     * that is checked reads as under that heading. None where there is
     * nothing to say.
     */
    private fun othersDetails(exit: JSONObject, others: JSONObject?, follows: String?): List<String> {
        val lines = mutableListOf<String>()
        others?.optJSONObject("reports")?.takeIf { it.optInt("count") > 0 }?.let { reports ->
            val count = reports.optInt("count")
            val sat = Ui.decimal(this, java.math.BigDecimal.valueOf(reports.optLong("sat")))
            lines += resources.getQuantityString(R.plurals.exits_others_reports, count, count, sat)
            val problems = reports.optJSONArray("by_problem")
            for (i in 0 until (problems?.length() ?: 0)) {
                val problem = problems!!.optJSONObject(i) ?: continue
                // The report screen's own words for each.
                val label = when (problem.optString("problem")) {
                    "unreachable" -> R.string.report_problem_unreachable
                    "not-served" -> R.string.report_problem_not_served
                    "broken" -> R.string.report_problem_broken
                    "advert-wrong" -> R.string.report_problem_advert_wrong
                    else -> continue
                }
                lines += getString(R.string.exits_others_problem, getString(label), problem.optInt("count"))
            }
            val namedReports = reports.optInt("named_reports")
            val named = reports.optJSONArray("named")
            if (namedReports > 0 && named != null && named.length() > 0) {
                lines += resources.getQuantityString(R.plurals.exits_others_named, namedReports, namedReports)
                for (i in 0 until named.length()) {
                    val name = named.optJSONObject(i) ?: continue
                    val npub = CS.exitLabel(CS.ExitNode("", name.optString("npub")))
                    val followed = !name.isNull("follow") && name.optBoolean("follow")
                    lines += if (followed) getString(R.string.exits_others_you_follow, npub) else npub
                }
                val more = reports.optInt("named_more")
                if (more > 0) lines += resources.getQuantityString(R.plurals.exits_others_named_more, more, more)
                if (follows == "not_had") lines += getString(R.string.exits_others_follows_not_had)
            }
        }
        when (others?.optString("token_keys")) {
            "none" -> lines += getString(R.string.exits_others_no_tokens)
            "changed" -> lines += getString(R.string.exits_others_changed_keys)
        }
        val age = others?.optJSONObject("age")
        if (age != null) {
            val since = day(age.optLong("since"))
            val periods = age.optInt("periods")
            lines += if (periods <= 1) {
                getString(R.string.exits_others_age_one, since)
            } else {
                resources.getQuantityString(R.plurals.exits_others_age, periods, since, age.optInt("certified"), periods)
            }
        } else if (others != null && !others.isNull("age_not_shown")) {
            lines += getString(R.string.exits_others_age_not_shown)
        }
        exit.optJSONObject("says")?.let { says ->
            val mbit = says.optLong("uplink_mbit").takeIf { !says.isNull("uplink_mbit") && it > 0 }
            val up = says.optInt("up_permille", -1).takeIf { !says.isNull("up_permille") && it in 0..1000 }
            val speed = mbit?.let { Ui.decimal(this, java.math.BigDecimal.valueOf(it)) }
            // Per mille as a percentage to a tenth: 995 is 99.5, 1000 is 100.
            val share = up?.let { Ui.decimal(this, java.math.BigDecimal.valueOf(it.toLong(), 1).stripTrailingZeros()) }
            // A paid exit's live packages, by the lower bound of its band (the shim read it as one).
            val active = says.optLong("active_packages").takeIf { !says.isNull("active_packages") && it >= 5 }
                ?.let { Ui.decimal(this, java.math.BigDecimal.valueOf(it)) }
            if (speed != null || share != null || active != null) {
                if (lines.isNotEmpty()) lines += ""
                lines += getString(R.string.exits_says_head)
                speed?.let { lines += getString(R.string.exits_says_bandwidth, it) }
                share?.let { lines += getString(R.string.exits_says_uptime, it) }
                active?.let { lines += getString(R.string.exits_says_active, it) }
            }
        }
        return lines
    }

    /**
     * The chip after a found exit this phone used: what its own sessions
     * say (`history`, from `shim/src/history.rs`), "Worked for you" or
     * "Avoid", and the details in a balloon when tapped. Nothing for an
     * exit it never used, or one that is neither (fips-exit's
     * `docs/reputation.md`, phase 2).
     */
    private fun showHistory(chip: Chip, exit: JSONObject) {
        val history = exit.optJSONObject("history")
        val state = history?.optString("state")
        if (history == null || (state != "worked" && state != "avoid")) {
            chip.visibility = View.GONE
            chip.setOnClickListener(null)
            return
        }
        val avoid = state == "avoid"
        chip.visibility = View.VISIBLE
        chip.text = getString(if (avoid) R.string.exits_history_chip_avoid else R.string.exits_history_chip_worked)
        if (avoid) {
            chip.chipBackgroundColor = android.content.res.ColorStateList.valueOf(
                MaterialColors.getColor(chip, com.google.android.material.R.attr.colorErrorContainer))
            chip.setTextColor(MaterialColors.getColor(chip, com.google.android.material.R.attr.colorOnErrorContainer))
        }
        val knownSince = exit.optLong("known_since").takeIf { !exit.isNull("known_since") && it > 0 }
        chip.setOnClickListener { InfoTips.show(it, historyDetails(history, knownSince, exit.optJSONObject("tokens"))) }
    }

    /**
     * The balloon behind the chip, a short line each: why to avoid it, where
     * that is the state; the sessions and the last; how they went; the
     * purchases it gave no report tokens for; when this phone first listed
     * it; and that this is its own, published nowhere.
     */
    private fun historyDetails(history: JSONObject, knownSince: Long?, tokens: JSONObject?): String {
        val lines = mutableListOf<String>()
        val sessions = history.optInt("sessions")
        val reached = history.optInt("reached")
        val days = ((System.currentTimeMillis() / 1000 - history.optLong("last")) / 86_400).toInt().coerceAtLeast(0)
        val last = if (days == 0) {
            getString(R.string.exits_history_last_today)
        } else {
            resources.getQuantityString(R.plurals.exits_history_last_days, days, days)
        }
        if (history.optString("state") == "avoid") {
            // Not served as paid says more than not reached: it is said
            // where both hold, as fips-exit-pay find says it.
            val unserved = !history.isNull("served_as_paid") && !history.optBoolean("served_as_paid")
            lines += if (unserved) {
                val at = if (history.isNull("unserved")) history.optLong("last") else history.optLong("unserved")
                getString(R.string.exits_history_unserved, day(at))
            } else {
                getString(R.string.exits_history_unreached, AVOID_AFTER, day(history.optLong("last")))
            }
        }
        // Each measure a whole message on a line of its own: none is
        // pieced together from parts here.
        lines += resources.getQuantityString(R.plurals.exits_history_sessions, sessions, sessions, last)
        lines += getString(R.string.exits_history_reached, reached, sessions)
        if (!history.isNull("latency_ms")) {
            lines += getString(R.string.exits_history_latency, history.optInt("latency_ms"))
        }
        if (!history.isNull("mbit_s")) {
            val mbit = java.math.BigDecimal.valueOf(history.optDouble("mbit_s")).stripTrailingZeros()
            lines += getString(R.string.exits_history_speed, Ui.decimal(this, mbit))
        }
        if (reached > 0) {
            val drops = history.optInt("drops")
            lines += if (drops == 0) {
                getString(R.string.exits_history_no_drops)
            } else {
                resources.getQuantityString(R.plurals.exits_history_drops, drops, drops)
            }
        }
        // Its packages that are over, each judged whole; and of the one in
        // use, what went unserved so far, where any did: it is judged once
        // it is over (fips-exit's docs/reputation.md, phase 1c).
        val served = history.optInt("packages_served")
        val over = served + history.optInt("packages_unserved")
        if (over > 0) {
            lines += getString(R.string.exits_history_packages, served, over)
        }
        history.optJSONObject("running")?.let { running ->
            // Of its time not paused, as it is judged (fips-exit-proto,
            // `InUse::served`): a pause is neither served nor unserved.
            val seconds = (running.optLong("seconds") - running.optLong("paused_seconds")).coerceAtLeast(0)
            val unserved = running.optLong("unserved_seconds")
            if (seconds > 0 && unserved > 0) {
                val percent = ((unserved * 100 + seconds - 1) / seconds).toInt().coerceIn(1, 100)
                lines += getString(R.string.exits_history_running, percent)
            }
        }
        // Of its purchases in the last 90 days, those it gave no report
        // tokens for, where there were any (`tokens`, from the shop's file;
        // fips-exit's docs/reputation.md, phase 3).
        tokens?.let {
            val none = it.optInt("none")
            if (none > 0) lines += getString(R.string.exits_history_no_tokens, none, none + it.optInt("given"))
        }
        knownSince?.let { lines += getString(R.string.exits_history_known_since, day(it)) }
        lines += getString(R.string.exits_history_own)
        return lines.joinToString("\n")
    }

    private fun day(unix: Long): String =
        java.text.DateFormat.getDateInstance(java.text.DateFormat.MEDIUM).format(java.util.Date(unix * 1000))

    /** The npub of the organization that runs [exit], where the shim found that both say so. */
    private fun operatorNpub(exit: JSONObject): String? =
        exit.optJSONObject("operator")?.optString("npub")?.takeIf { it.startsWith("npub1") }

    /**
     * Who runs [exit]: its advert names the organization [npub], and the
     * organization's own newest list names the exit (`shim/src/runby.rs`
     * checked both). Its name is its word, as an exit's is, and anyone can
     * call a list anything: the npub, in full, is what the user can look up.
     * A list kept on this phone from an earlier search says its date, and
     * why it is the one shown: no relay was reached ([reached] is none), or
     * none gave a newer one.
     */
    private fun operatorLine(exit: JSONObject, npub: String, reached: Int): String {
        val operator = exit.optJSONObject("operator") ?: return ""
        val bidi = android.text.BidiFormatter.getInstance()
        val key = bidi.unicodeWrap(npub)
        val name = operator.optString("name")
        val line = if (name.isNotEmpty()) {
            getString(R.string.exits_run_by_named, bidi.unicodeWrap(name), key)
        } else {
            getString(R.string.exits_run_by, key)
        }
        if (operator.optBoolean("current")) return line
        val date = java.text.DateFormat.getDateInstance(java.text.DateFormat.MEDIUM)
            .format(java.util.Date(operator.optLong("list_at") * 1000))
        val note = getString(if (reached == 0) R.string.exits_run_by_unreached else R.string.exits_run_by_kept, date)
        return line + getString(R.string.ui_sentence_space) + note
    }

    /**
     * Where an exit says it is and, for a paid one, what it says it costs:
     * the price per GB and the cheapest package. All the operator's word
     * (`shim/src/exitfind.rs` has checked only that it is well formed); the
     * exit is asked for its own terms before anything is paid.
     */
    private fun termsLine(exit: JSONObject): String {
        val parts = mutableListOf<String>()
        // Announced here: which is all that is known, not that the exit is
        // here (anyone on the network can announce a copy of an advert).
        if (exit.optBoolean("announced_here")) parts += getString(R.string.exits_announced_here)
        exit.optString("country").takeIf { it.length == 2 && !exit.isNull("country") }?.let {
            parts += getString(R.string.exits_says_in_country, countryName(it))
        }
        val terms = exit.optJSONObject("terms")
        if (terms != null) {
            parts += getString(R.string.exits_price_per_gb, sat(terms.optLong("price_msat_per_gb")))
            val packages = terms.optJSONArray("packages")
            var cheapest: JSONObject? = null
            for (i in 0 until (packages?.length() ?: 0)) {
                val p = packages!!.optJSONObject(i) ?: continue
                if (cheapest == null || p.optLong("sat") < cheapest.optLong("sat")) cheapest = p
            }
            cheapest?.let {
                val days = it.optInt("days")
                parts += if (it.has("seconds") && !it.isNull("seconds")) {
                    getString(R.string.exits_packages_from_term, it.optLong("sat"), bytes(it.optLong("bytes")), Ui.term(this, it))
                } else {
                    resources.getQuantityString(R.plurals.exits_packages_from, days, it.optLong("sat"), bytes(it.optLong("bytes")), days)
                }
            }
        }
        return parts.joinToString(" · ")
    }

    /** A country's name in this phone's language, with its code. */
    private fun countryName(code: String): String {
        val name = Locale("", code).getDisplayCountry(Locale.getDefault())
        return if (name.isEmpty() || name == code) code else getString(R.string.exits_country_with_code, name, code)
    }

    /** Millisatoshi as sat (the number alone), with a fraction only where there is one. */
    private fun sat(msat: Long): String =
        Ui.decimal(this, java.math.BigDecimal.valueOf(msat).movePointLeft(3).stripTrailingZeros())

    private fun bytes(n: Long) = Ui.bytes(this, n)

    private fun relayCount(mesh: Int, public: Int): String {
        val parts = listOfNotNull(
            mesh.takeIf { it > 0 }?.let { resources.getQuantityString(R.plurals.exits_mesh_relays, it, it) },
            public.takeIf { it > 0 }?.let { resources.getQuantityString(R.plurals.exits_public_relays, it, it) },
        )
        return if (parts.size == 2) getString(R.string.exits_relays_and, parts[0], parts[1]) else parts.joinToString("")
    }

    /**
     * The interfaces of every Wi-Fi (or Ethernet) the phone is on, which the
     * search listens on for exits announced there: its own Wi-Fi, the FIPS
     * Hotspot's `!FIPS` beside it (FipsVpnService's WifiNetworkSpecifier, a
     * second, local-only connection), a Wi-Fi with no internet. A seller on
     * `!FIPS` is heard though the phone's main Wi-Fi is another one. None on
     * mobile data alone, where it asks nobody around it.
     */
    private fun lanInterfaces(): List<String> {
        val connectivity = getSystemService(ConnectivityManager::class.java) ?: return emptyList()
        val names = mutableListOf<String>()
        @Suppress("DEPRECATION")
        for (network in connectivity.allNetworks) {
            val caps = connectivity.getNetworkCapabilities(network) ?: continue
            if (caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN)) continue
            if (caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) ||
                caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET)
            ) {
                val name = connectivity.getLinkProperties(network)?.interfaceName ?: continue
                if (name !in names) names += name
            }
        }
        return names
    }

    private fun ownNpub(): String = try {
        JSONObject(FipsNative.deriveIdentity(IdentityStore.getOrCreate(this))).optString("npub")
    } catch (e: Exception) {
        ""
    }

    /** Returns the error to show under the npub field, or null when added. */
    private fun addExit(typedName: String, typedNpub: String, ownNpub: String): String? {
        if (typedNpub.isBlank()) return getString(R.string.exits_error_empty)
        val info = JSONObject(FipsNative.resolveNpub(typedNpub.trim()))
        if (info.has("error")) return getString(R.string.exits_error_not_npub)
        val npub = info.getString("npub")
        if (npub == ownNpub) return getString(R.string.exits_error_own)
        val current = CS.exitNodes(this)
        if (current.any { it.npub == npub }) return getString(R.string.exits_error_known)
        if (current.size >= CS.MAX_EXITS) return resources.getQuantityString(R.plurals.exits_error_full, CS.MAX_EXITS, CS.MAX_EXITS)
        CS.setExitNodes(this, current + CS.ExitNode(typedName.trim(), npub))
        render()
        return null
    }

    private fun render() {
        val list = findViewById<LinearLayout>(R.id.exit_list)
        list.removeAllViews()
        val selected = CS.selectedExit(this)?.npub

        fun row(
            title: String,
            detail: String,
            checked: Boolean,
            onRemove: (() -> Unit)?,
            sentence: Boolean = false,
            onPick: () -> Unit,
        ) {
            val v = layoutInflater.inflate(R.layout.item_exit, list, false)
            v.findViewById<TextView>(R.id.exit_title).text = title
            v.findViewById<TextView>(R.id.exit_detail).apply {
                text = detail
                // An npub is cut in the middle; a sentence wraps, as it runs
                // longer in most translations.
                if (sentence) {
                    isSingleLine = false
                    ellipsize = null
                }
            }
            v.findViewById<RadioButton>(R.id.exit_radio).isChecked = checked
            val remove = v.findViewById<MaterialButton>(R.id.exit_remove)
            if (onRemove == null) {
                remove.visibility = View.INVISIBLE
            } else {
                remove.contentDescription = getString(R.string.exits_remove_named, title)
                remove.setOnClickListener { onRemove() }
            }
            v.setOnClickListener { onPick() }
            list.addView(v)
        }

        row(
            getString(R.string.exits_route_phone), getString(R.string.exits_route_phone_detail),
            selected == null, null, sentence = true,
        ) {
            CS.selectExit(this, null)
            render()
        }
        for (node in CS.exitNodes(this)) {
            row(CS.exitLabel(node), node.npub, node.npub == selected, {
                CS.setExitNodes(this, CS.exitNodes(this).filter { it.npub != node.npub })
                render()
            }) {
                // One that carried a private session is none for a while: the
                // shim refuses it too, and the phone would be left offline.
                val until = SessionStore.barredExits(this, session = false)[node.npub]
                if (until == null) {
                    CS.selectExit(this, node.npub)
                } else {
                    com.google.android.material.dialog.MaterialAlertDialogBuilder(this)
                        .setMessage(getString(R.string.session_route_barred, Ui.clock(this, until)))
                        .setPositiveButton(R.string.ui_ok, null)
                        .show()
                }
                render()
            }
        }
        updateHint()
        // The selected exit's purchase screen; whether it sells anything,
        // the exit says there. Its service at the port fips-exit uses unless
        // told otherwise.
        val chosen = CS.selectedExit(this)
        findViewById<MaterialButton>(R.id.exit_shop).apply {
            visibility = if (chosen == null) View.GONE else View.VISIBLE
            setOnClickListener {
                chosen?.let { startActivity(ShopActivity.intent(this@ExitsActivity, it.npub, ShopActivity.DEFAULT_PORT, CS.exitLabel(it))) }
            }
        }
        // An exit removed above can be added again from the list below.
        if (foundJson != null) renderFound()
    }

    private fun updateHint() {
        val changed = CS.selectedExit(this)?.npub != appliedExit
        findViewById<View>(R.id.exit_apply_hint).visibility =
            if (FipsVpnService.tunnelActive && changed) View.VISIBLE else View.GONE
    }

    override fun onResume() {
        super.onResume()
        updateHint()
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        outState.putString(STATE_APPLIED, appliedExit)
        outState.putString(STATE_FOUND, foundJson)
        outState.putString(STATE_OTHERS, othersJson)
    }

    /** onPause: still in the foreground, so startService is legal; see RelaysActivity. */
    override fun onPause() {
        super.onPause()
        if (isChangingConfigurations) return
        val now = CS.selectedExit(this)?.npub
        if (now == appliedExit) return
        appliedExit = now
        FipsVpnService.requestRebind(this)
    }

    private companion object {
        const val STATE_APPLIED = "applied_exit"
        const val STATE_FOUND = "found_exits"
        const val STATE_OTHERS = "others_of_exits"
        const val SEARCH_MS = 8000
        /** What others can see of the exits: several questions of each relay, and the block explorers. */
        const val OTHERS_MS = 15_000
        /** The newest sessions none of which reached an exit to avoid (fips-exit-proto's `AVOID_AFTER`). */
        const val AVOID_AFTER = 3
    }
}
