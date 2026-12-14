package org.fips.android

import android.Manifest
import android.content.pm.PackageManager
import android.os.Bundle
import android.view.LayoutInflater
import androidx.activity.result.contract.ActivityResultContracts
import android.view.View
import android.view.ViewGroup
import android.widget.EditText
import android.widget.TextView
import android.widget.ImageView
import android.widget.LinearLayout
import androidx.activity.OnBackPressedCallback
import androidx.core.widget.doAfterTextChanged
import androidx.fragment.app.Fragment
import com.google.android.material.textfield.TextInputLayout
import com.google.android.material.dialog.MaterialAlertDialogBuilder
import com.google.android.material.floatingactionbutton.ExtendedFloatingActionButton
import com.google.android.material.materialswitch.MaterialSwitch
import com.google.android.material.textfield.MaterialAutoCompleteTextView
import org.fips.android.ConfigStore as CS

/**
 * Settings page. Everything here has a working default seeded by
 * [ConfigStore.applyDefaults], so the page exists to change your mind, not to
 * get connected. The expert knobs sit in a collapsed "Advanced" group.
 */
class SettingsFragment : Fragment() {

    /** Survives rotation so an opened Advanced group does not snap shut. */
    private var advancedExpanded = false

    /**
     * Fine location, requested when the FIPS Hotspot toggle is switched on:
     * Android gates Wi-Fi scan results and SSIDs behind it, and without them
     * the hotspot feature can neither auto-join "!FIPS" via suggestions nor
     * safely re-file its direct request. Denial keeps the toggle usable in a
     * degraded join-once mode.
     */
    private val locationPermission = registerForActivityResult(
        ActivityResultContracts.RequestPermission()
    ) { granted ->
        if (!granted) {
            view?.let {
                Ui.snack(
                    it,
                    getString(R.string.settings_hotspot_location_denied),
                    long = true,
                )
            }
        }
    }

    /**
     * The Bluetooth permissions, requested when its toggle is switched on.
     * A denial leaves the setting on and the radio off; the summary under
     * the switch says what it needs.
     */
    private val blePermissions = registerForActivityResult(
        ActivityResultContracts.RequestMultiplePermissions()
    ) { result ->
        if (result.values.any { !it }) {
            view?.let {
                Ui.snack(it, getString(R.string.settings_ble_permission_denied), long = true)
            }
        }
    }

    private fun ensureLocationPermission() {
        if (requireContext().checkSelfPermission(Manifest.permission.ACCESS_FINE_LOCATION) !=
            PackageManager.PERMISSION_GRANTED
        ) {
            locationPermission.launch(Manifest.permission.ACCESS_FINE_LOCATION)
        }
    }

    override fun onCreateView(
        inflater: LayoutInflater,
        container: ViewGroup?,
        savedInstanceState: Bundle?,
    ): View = inflater.inflate(R.layout.fragment_settings, container, false)

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        outState.putBoolean(STATE_ADVANCED, advancedExpanded)
        // The Theme dropdown does not keep its text itself: after a change of
        // language its labels are other words. Its value is kept instead.
        view?.let { outState.putString(STATE_THEME, themeValue(it)) }
    }

    override fun onViewCreated(view: View, savedInstanceState: Bundle?) {
        advancedExpanded = savedInstanceState?.getBoolean(STATE_ADVANCED) ?: false
        load(view)
        savedInstanceState?.getString(STATE_THEME)?.let { showTheme(view, it) }
        // Applied at once, not with Save: AppCompat keeps it, not our settings.
        // Always passed on (a choice that changes nothing changes nothing):
        // an app locale with no translation (zh-TW) shows as the phone's
        // language, and choosing that must still clear it.
        drop(view, R.id.language).setOnItemClickListener { _, _, position, _ ->
            languageTags().getOrNull(position)?.let { AppLanguage.choose(it) }
        }
        // After load: a switch it disabled keeps its explanation showing.
        InfoTips.attach(view)
        setupBootstrapDropdown(view)
        setupAdvancedToggle(view)
        sw(view, R.id.hotspot).setOnCheckedChangeListener { _, checked ->
            // Flipping the toggle on is an explicit request for the feature,
            // so the system prompt needs no preamble.
            if (checked) {
                HotspotLocation.markAsked(requireContext())
                ensureLocationPermission()
            }
            syncSaveButton(view)
        }
        sw(view, R.id.ble).setOnCheckedChangeListener { _, checked ->
            if (checked && !FipsBle.granted(requireContext())) {
                blePermissions.launch(FipsBle.permissions())
            }
            syncSaveButton(view)
        }
        // Merely opening Settings is not a request for anything. The toggle
        // now defaults to on, so prompting off the back of "isChecked" would
        // throw a bare system location dialog at every new user — explain
        // first, and only once (shared one-shot with the connect flow).
        if (sw(view, R.id.hotspot).isChecked && HotspotLocation.shouldAsk(requireContext())) {
            HotspotLocation.markAsked(requireContext())
            HotspotLocation.explain(requireContext(), onContinue = { ensureLocationPermission() })
        }
        view.findViewById<View>(R.id.save).setOnClickListener {
            if (save(view)) {
                // The theme changed: the activity is recreated in the new
                // colours, which is the confirmation (a snackbar would die
                // with it).
                CS.applyTheme(requireContext())
            } else {
                Ui.snack(view, savedMessage())
            }
            syncSaveButton(view)
        }
        watchForEdits(view)
        // Only when the page is first built: after a rotation the fold is as
        // the user left it.
        if (savedInstanceState == null) openAdvancedOnError(view)
        // Backing out of the activity destroys unsaved edits too.
        requireActivity().onBackPressedDispatcher.addCallback(
            viewLifecycleOwner,
            object : OnBackPressedCallback(true) {
                override fun handleOnBackPressed() {
                    val leave = {
                        isEnabled = false
                        requireActivity().onBackPressedDispatcher.onBackPressed()
                    }
                    if (!interceptUnsaved(leave)) leave()
                }
            }
        )
    }

    /**
     * If the widgets differ from the persisted settings, ask Save / Discard /
     * Cancel and return true; [proceed] runs unless cancelled (Discard reverts
     * the widgets first, so a re-entered check comes up clean). Returns false
     * when there is nothing unsaved — the caller just proceeds itself.
     */
    fun interceptUnsaved(proceed: () -> Unit): Boolean {
        val v = view ?: return false
        if (!hasUnsavedChanges(v)) return false
        MaterialAlertDialogBuilder(requireContext())
            .setTitle(R.string.settings_unsaved_title)
            .setMessage(R.string.settings_unsaved_message)
            .setPositiveButton(R.string.settings_unsaved_save) { _, _ ->
                val theme = save(v)
                if (!theme) Ui.snack(v, savedMessage())
                proceed()
                // After leaving: a recreate racing a finish() would relaunch
                // a closing activity. When the activity stays, it is rebuilt
                // in the new colours; when it closes, the next start has them.
                if (theme && !requireActivity().isFinishing) {
                    CS.applyTheme(requireContext())
                }
            }
            .setNegativeButton(R.string.settings_unsaved_discard) { _, _ ->
                load(v)
                proceed()
            }
            .setNeutralButton(R.string.settings_unsaved_cancel, null)
            .show()
        return true
    }

    /** Settings are read at connect time, so a running node needs a reconnect. */
    private fun savedMessage() =
        if (FipsVpnService.tunnelActive ||
            runCatching { FipsNative.isRunning() }.getOrDefault(false)
        ) {
            getString(R.string.settings_saved_reconnect)
        } else {
            getString(R.string.settings_saved)
        }

    /**
     * The Save button doubles as the unsaved-edits indicator: it is on screen
     * exactly while [hasUnsavedChanges] holds. Every widget reports into
     * [syncSaveButton], which re-derives that from scratch rather than
     * tracking a dirty flag — so flipping a switch back, [load] on Discard,
     * and the view-state restore after a rotation all come out right.
     */
    private fun watchForEdits(view: View) {
        for (id in SWITCHES) {
            // The hotspot and Bluetooth switches already report from their
            // own listeners.
            if (id != R.id.hotspot && id != R.id.ble) {
                sw(view, id).setOnCheckedChangeListener { _, _ -> syncSaveButton(view) }
            }
        }
        // Dropdowns are EditTexts too; a picked item arrives as a text change.
        for (id in TEXT_FIELDS) edit(view, id).doAfterTextChanged { syncSaveButton(view) }
        // Invalid mesh relays are dropped on the way to the shim; say so here
        // rather than let the user believe offline verification is set up.
        val relays = edit(view, R.id.names_mesh_relays)
        val showInvalid = {
            val bad = CS.invalidMeshRelays(relays.text.toString())
            view.findViewById<TextInputLayout>(R.id.names_mesh_relays_layout).error =
                if (bad.isEmpty()) null
                else getString(R.string.settings_mesh_relays_invalid, bad.joinToString(", "))
        }
        relays.doAfterTextChanged { showInvalid() }
        showInvalid()
        val exitRelays = edit(view, R.id.exit_mesh_relays)
        val showInvalidExit = {
            val bad = CS.invalidMeshRelays(exitRelays.text.toString())
            view.findViewById<TextInputLayout>(R.id.exit_mesh_relays_layout).error =
                if (bad.isEmpty()) null
                else getString(R.string.settings_mesh_relays_invalid, bad.joinToString(", "))
        }
        exitRelays.doAfterTextChanged { showInvalidExit() }
        showInvalidExit()
        // Kept as typed, and used only where it is an npub (CS.nostrNpub).
        val nostrNpub = edit(view, R.id.nostr_npub)
        val showInvalidNpub = {
            val typed = nostrNpub.text.toString().trim()
            view.findViewById<TextInputLayout>(R.id.nostr_npub_layout).error =
                if (typed.isEmpty() || CS.isNpub(typed)) null else getString(R.string.hosts_error_npub)
        }
        nostrNpub.doAfterTextChanged { showInvalidNpub() }
        showInvalidNpub()
        val mirrors = edit(view, R.id.update_mirrors)
        val showInvalidMirror = {
            val bad = CS.invalidMirrors(mirrors.text.toString())
            view.findViewById<TextInputLayout>(R.id.update_mirrors_layout).error =
                if (bad.isEmpty()) null
                else getString(R.string.settings_update_mirrors_invalid, bad.joinToString(", "))
        }
        mirrors.doAfterTextChanged { showInvalidMirror() }
        showInvalidMirror()
        // Witnesses: invalid lines, a list without a mesh relay to read
        // attestations from, and a k no list could reach are each a silent
        // no-op in the shim — say so here.
        val witnesses = edit(view, R.id.names_witnesses)
        val k = edit(view, R.id.names_attestation_k)
        val fromHosts = sw(view, R.id.names_witnesses_from_hosts)
        // The hosts file is read once per toggle or resume, not per keystroke.
        hostWitnesses = CS.hostWitnesses(requireContext())
        val showWitnessState = {
            val text = witnesses.text.toString()
            val bad = CS.invalidWitnesses(text)
            val typed = CS.validWitnesses(text)
            val hosts = if (fromHosts.isChecked) hostWitnesses else emptyList()
            // Exactly what the shim would get, so the count and the k check
            // agree with it.
            val valid = CS.combinedWitnesses(typed, hosts)
            val added = valid.size - typed.size
            fromHosts.text =
                if (added > 0) getString(R.string.settings_names_witnesses_from_hosts_adds, added)
                else getString(R.string.settings_names_witnesses_from_hosts)
            val relays = CS.invalidMeshRelays(relays.text.toString()).isEmpty() &&
                relays.text.toString().lines().any { CS.normalizeMeshRelay(it) != null }
            view.findViewById<TextInputLayout>(R.id.names_witnesses_layout).error = when {
                bad.isNotEmpty() ->
                    getString(R.string.settings_names_witnesses_invalid, bad.joinToString(", "))
                valid.isNotEmpty() && !relays ->
                    getString(R.string.settings_names_witnesses_no_relay)
                else -> null
            }
            val threshold = CS.parseAttestationThreshold(k.text.toString())
            view.findViewById<TextInputLayout>(R.id.names_attestation_k_layout).error =
                if (valid.isNotEmpty() && threshold > valid.size) {
                    resources.getQuantityString(
                        R.plurals.settings_names_attestation_k_too_high, valid.size, valid.size
                    )
                } else {
                    null
                }
            // With the proof path closed, witnesses are the only way a domain
            // never seen verifies offline. Said under the switch, which is
            // where it is turned off: the witnesses sit in Advanced, folded.
            val noProof =
                !sw(view, R.id.names_dnssec).isChecked && (valid.isEmpty() || threshold == 0)
            view.findViewById<TextView>(R.id.names_dnssec_summary).text = getString(
                if (noProof) R.string.settings_names_attestation_k_no_dnssec
                else R.string.settings_names_dnssec_summary
            )
        }
        witnesses.doAfterTextChanged { showWitnessState() }
        k.doAfterTextChanged { showWitnessState() }
        relays.doAfterTextChanged { showWitnessState() }
        sw(view, R.id.names_dnssec).setOnCheckedChangeListener { _, _ ->
            showWitnessState()
            syncSaveButton(view)
        }
        fromHosts.setOnCheckedChangeListener { _, _ ->
            hostWitnesses = CS.hostWitnesses(requireContext())
            showWitnessState()
            syncSaveButton(view)
        }
        refreshWitnessState = {
            hostWitnesses = CS.hostWitnesses(requireContext())
            showWitnessState()
        }
        showWitnessState()
        view.findViewById<View>(R.id.names_forget_pins).setOnClickListener { v ->
            val gone = CS.forgetNamesPins(requireContext())
            Ui.snack(
                v,
                if (gone) getString(R.string.settings_names_pins_forgotten)
                else getString(R.string.settings_names_no_pins)
            )
        }
        syncSaveButton(view)
    }

    /** The hosts file's witnesses, cached for the state hints. */
    private var hostWitnesses: List<String> = emptyList()

    /** Re-reads the hosts file into the witness hints; set by watchForEdits. */
    private var refreshWitnessState: (() -> Unit)? = null

    override fun onResume() {
        super.onResume()
        // Mesh names may have changed meanwhile (an edit, a sync).
        refreshWitnessState?.invoke()
    }

    private fun syncSaveButton(view: View) {
        val save = view.findViewById<ExtendedFloatingActionButton>(R.id.save)
        if (hasUnsavedChanges(view)) save.show() else save.hide()
    }

    /** Compare widgets against prefs, mirroring save()'s normalization. */
    private fun hasUnsavedChanges(view: View): Boolean {
        val p = CS.prefs(requireContext())
        fun e(id: Int) = edit(view, id).text.toString().trim()
        return e(R.id.peer_npub) != p.getString(CS.PEER_NPUB, "") ||
            e(R.id.peer_endpoint) != p.getString(CS.PEER_ENDPOINT, "") ||
            e(R.id.peer_transport).ifEmpty { CS.DEF_PEER_TRANSPORT } !=
            p.getString(CS.PEER_TRANSPORT, CS.DEF_PEER_TRANSPORT) ||
            sw(view, R.id.inbound_filter).isChecked !=
            p.getBoolean(CS.INBOUND_FILTER, CS.DEF_INBOUND_FILTER) ||
            e(R.id.inbound_ports) != p.getString(CS.INBOUND_PORTS, "") ||
            sw(view, R.id.battery_saver).isChecked !=
            p.getBoolean(CS.BATTERY_SAVER, CS.DEF_BATTERY_SAVER) ||
            sw(view, R.id.lan_mdns).isChecked != CS.lanMdns(requireContext()) ||
            sw(view, R.id.public_names).isChecked != CS.publicNames(requireContext()) ||
            sw(view, R.id.names_dnssec).isChecked != CS.namesDnssec(requireContext()) ||
            sw(view, R.id.names_direct_servers).isChecked !=
            CS.namesDirectServers(requireContext()) ||
            sw(view, R.id.names_witnesses_from_hosts).isChecked !=
            CS.namesWitnessesFromHosts(requireContext()) ||
            e(R.id.names_mesh_relays) != p.getString(CS.NAMES_MESH_RELAYS, "") ||
            e(R.id.exit_mesh_relays) != p.getString(CS.EXIT_MESH_RELAYS, "") ||
            e(R.id.nostr_npub) != p.getString(CS.NOSTR_NPUB, "") ||
            e(R.id.update_mirrors) != p.getString(CS.UPDATE_MIRRORS, "") ||
            e(R.id.names_witnesses) != p.getString(CS.NAMES_WITNESSES, "") ||
            CS.parseAttestationThreshold(e(R.id.names_attestation_k)) !=
            p.getInt(CS.NAMES_ATTESTATION_K, CS.DEF_NAMES_ATTESTATION_K) ||
            sw(view, R.id.nostr_discovery).isChecked !=
            p.getBoolean(CS.NOSTR_DISCOVERY, CS.DEF_NOSTR_DISCOVERY) ||
            sw(view, R.id.bootstrap_fallbacks).isChecked !=
            p.getBoolean(CS.BOOTSTRAP_FALLBACKS, CS.DEF_BOOTSTRAP_FALLBACKS) ||
            sw(view, R.id.hotspot).isChecked != CS.hotspotEnabled(requireContext()) ||
            sw(view, R.id.ble).isChecked != CS.bleEnabled(requireContext()) ||
            sw(view, R.id.auto_update).isChecked !=
            p.getBoolean(CS.AUTO_UPDATE, CS.DEF_AUTO_UPDATE) ||
            sw(view, R.id.forward_clearnet).isChecked !=
            p.getBoolean(CS.FORWARD_CLEARNET, CS.DEF_FORWARD_CLEARNET) ||
            (e(R.id.worker_threads).toIntOrNull() ?: CS.DEF_WORKER_THREADS).coerceIn(0, 16) !=
            p.getInt(CS.WORKER_THREADS, CS.DEF_WORKER_THREADS) ||
            e(R.id.log_level).ifEmpty { CS.DEF_LOG_LEVEL } !=
            p.getString(CS.LOG_LEVEL, CS.DEF_LOG_LEVEL) ||
            themeValue(view) != CS.theme(requireContext())
    }

    /** The Theme dropdown's entries, in [CS.THEMES]' order, in the user's language. */
    private fun themeLabels(): List<String> = CS.THEMES.map {
        getString(
            when (it) {
                "light" -> R.string.settings_theme_light
                "system" -> R.string.settings_theme_system
                else -> R.string.settings_theme_dark
            }
        )
    }

    private fun showTheme(view: View, value: String) {
        val themes = themeLabels()
        drop(view, R.id.theme).setSimpleItems(themes.toTypedArray())
        drop(view, R.id.theme).setText(themes[CS.THEMES.indexOf(value).coerceAtLeast(0)], false)
    }

    /** The Language dropdown's entries: "" for the phone's language, then each translation. */
    private fun languageTags(): List<String> = listOf("") + AppLanguage.available(requireContext())

    /** Each language by its own name, so it can be found from any other. */
    private fun showLanguage(view: View) {
        val tags = languageTags()
        // Each name runs in the screen's direction, isolated: on its own, a
        // name in another script aligns to its side (فارسی to the right in
        // English) and, on a right-to-left screen, "中文 (…)" loses its ")".
        val rtl = resources.configuration.layoutDirection == View.LAYOUT_DIRECTION_RTL
        val mark = if (rtl) "\u200F" else "\u200E"
        val labels = tags.map {
            if (it.isEmpty()) getString(R.string.settings_language_system)
            else "$mark\u2068${AppLanguage.name(it)}\u2069"
        }
        drop(view, R.id.language).setSimpleItems(labels.toTypedArray())
        drop(view, R.id.language).setText(labels[tags.indexOf(AppLanguage.chosen(tags))], false)
        // Every translation so far is a machine's: its own resources say so.
        view.findViewById<View>(R.id.language_machine).visibility =
            if (resources.getBoolean(R.bool.translation_by_machine)) View.VISIBLE else View.GONE
    }

    /** The stored value ([CS.THEMES]) of the entry the Theme dropdown shows. */
    private fun themeValue(view: View): String =
        CS.THEMES.getOrNull(themeLabels().indexOf(edit(view, R.id.theme).text.toString().trim()))
            ?: CS.DEF_THEME

    private fun edit(view: View, id: Int) = view.findViewById<EditText>(id)
    private fun sw(view: View, id: Int) = view.findViewById<MaterialSwitch>(id)

    // Dropdown fields need setText(value, false) — plain setText would run the
    // autocomplete filter and shrink the dropdown to the current value.
    private fun drop(view: View, id: Int) = view.findViewById<MaterialAutoCompleteTextView>(id)

    /**
     * Advanced holds the technical fields (the mesh relays, witnesses, update
     * mirrors): one that shows an error (the watchers in [watchForEdits] have
     * just checked them) opens it, so the error is not hidden behind a fold.
     * Every error there is a value the shim would drop or that cannot work;
     * an advisory belongs outside, by what it is about (DNSSEC off is said
     * under its switch).
     */
    private fun openAdvancedOnError(view: View) {
        val content = view.findViewById<LinearLayout>(R.id.advanced_content)
        fun hasError(v: View): Boolean = when (v) {
            is TextInputLayout -> v.error != null
            is ViewGroup -> (0 until v.childCount).any { hasError(v.getChildAt(it)) }
            else -> false
        }
        if (!advancedExpanded && hasError(content)) {
            setAdvancedExpanded(content, view.findViewById(R.id.advanced_chevron), true)
        }
    }

    /** Expand/collapse the Advanced group, flipping the chevron with it. */
    private fun setupAdvancedToggle(view: View) {
        val content = view.findViewById<LinearLayout>(R.id.advanced_content)
        val chevron = view.findViewById<ImageView>(R.id.advanced_chevron)
        setAdvancedExpanded(content, chevron, advancedExpanded)
        view.findViewById<View>(R.id.advanced_header).setOnClickListener {
            setAdvancedExpanded(content, chevron, !advancedExpanded)
        }
    }

    private fun setAdvancedExpanded(content: View, chevron: ImageView, expanded: Boolean) {
        advancedExpanded = expanded
        content.visibility = if (expanded) View.VISIBLE else View.GONE
        chevron.rotation = if (expanded) 180f else 0f
        chevron.contentDescription =
            getString(
                if (expanded) R.string.settings_advanced_collapse
                else R.string.settings_advanced_expand
            )
    }

    /**
     * Bootstrap dropdown: picking a public test-mesh server fills the npub and
     * endpoint fields; "custom" reveals them for manual entry. Hand-editing
     * either field flips the selection back to whatever now matches.
     *
     * The custom fields sit directly under the dropdown rather than in
     * Advanced: whenever they are what the node is actually peering with, they
     * have to be visible and editable where the server is chosen.
     */
    private fun setupBootstrapDropdown(view: View) {
        val dd = drop(view, R.id.bootstrap_server)
        // Dropdown entry for a manually configured peer.
        val custom = getString(R.string.settings_bootstrap_custom)
        dd.setSimpleItems(
            (CS.BOOTSTRAP_PEERS.map { it.name } + custom).toTypedArray()
        )
        val npubField = edit(view, R.id.peer_npub)
        val endpointField = edit(view, R.id.peer_endpoint)
        val customGroup = view.findViewById<View>(R.id.custom_peer_group)
        fun matchedPeer() = CS.BOOTSTRAP_PEERS.firstOrNull {
            it.npub == npubField.text.toString().trim() &&
                it.endpoint == endpointField.text.toString().trim()
        }
        // One rule drives both the label and the fields: anything that is not
        // exactly a listed server is "custom" and must be visible. A half-typed
        // entry matches nothing, so the fields cannot vanish mid-edit.
        val syncSelection = {
            val match = matchedPeer()
            dd.setText(match?.name ?: custom, false)
            customGroup.visibility = if (match == null) View.VISIBLE else View.GONE
        }
        syncSelection()
        dd.setOnItemClickListener { _, _, pos, _ ->
            val peer = CS.BOOTSTRAP_PEERS.getOrNull(pos)
            if (peer != null) {
                npubField.setText(peer.npub)
                endpointField.setText(peer.endpoint)
            } else {
                // Switching a preset → custom starts from an empty pair, so the
                // preset's values are not left looking like the user's own. An
                // existing custom entry is left alone to be edited.
                if (matchedPeer() != null) {
                    npubField.setText("")
                    endpointField.setText("")
                }
                syncSelection()
                npubField.requestFocus()
            }
        }
        npubField.doAfterTextChanged { syncSelection() }
        endpointField.doAfterTextChanged { syncSelection() }
    }

    private fun load(view: View) {
        val p = CS.prefs(requireContext())
        view.findViewById<TextView>(R.id.nostr_discovery_summary).text =
            resources.getQuantityString(
                R.plurals.settings_nostr_discovery_info,
                CS.DEF_NOSTR_DISCOVERY_MAX_PEERS,
                CS.DEF_NOSTR_DISCOVERY_MAX_PEERS,
            )
        edit(view, R.id.peer_npub).setText(p.getString(CS.PEER_NPUB, ""))
        edit(view, R.id.peer_endpoint).setText(p.getString(CS.PEER_ENDPOINT, ""))
        drop(view, R.id.peer_transport)
            .setText(p.getString(CS.PEER_TRANSPORT, CS.DEF_PEER_TRANSPORT), false)
        sw(view, R.id.inbound_filter).isChecked =
            p.getBoolean(CS.INBOUND_FILTER, CS.DEF_INBOUND_FILTER)
        edit(view, R.id.inbound_ports).setText(p.getString(CS.INBOUND_PORTS, ""))
        edit(view, R.id.names_mesh_relays).setText(p.getString(CS.NAMES_MESH_RELAYS, ""))
        edit(view, R.id.exit_mesh_relays).setText(p.getString(CS.EXIT_MESH_RELAYS, ""))
        edit(view, R.id.nostr_npub).setText(p.getString(CS.NOSTR_NPUB, ""))
        edit(view, R.id.update_mirrors).setText(p.getString(CS.UPDATE_MIRRORS, ""))
        edit(view, R.id.names_witnesses).setText(p.getString(CS.NAMES_WITNESSES, ""))
        edit(view, R.id.names_attestation_k)
            .setText(p.getInt(CS.NAMES_ATTESTATION_K, CS.DEF_NAMES_ATTESTATION_K).toString())
        sw(view, R.id.battery_saver).isChecked =
            p.getBoolean(CS.BATTERY_SAVER, CS.DEF_BATTERY_SAVER)
        sw(view, R.id.lan_mdns).isChecked = CS.lanMdns(requireContext())
        sw(view, R.id.public_names).isChecked = CS.publicNames(requireContext())
        sw(view, R.id.names_dnssec).isChecked = CS.namesDnssec(requireContext())
        sw(view, R.id.names_direct_servers).isChecked = CS.namesDirectServers(requireContext())
        sw(view, R.id.names_witnesses_from_hosts).isChecked =
            CS.namesWitnessesFromHosts(requireContext())
        sw(view, R.id.nostr_discovery).isChecked =
            p.getBoolean(CS.NOSTR_DISCOVERY, CS.DEF_NOSTR_DISCOVERY)
        sw(view, R.id.bootstrap_fallbacks).isChecked =
            p.getBoolean(CS.BOOTSTRAP_FALLBACKS, CS.DEF_BOOTSTRAP_FALLBACKS)
        sw(view, R.id.hotspot).isChecked = CS.hotspotEnabled(requireContext())
        sw(view, R.id.auto_update).isChecked = p.getBoolean(CS.AUTO_UPDATE, CS.DEF_AUTO_UPDATE)
        if (android.os.Build.VERSION.SDK_INT < android.os.Build.VERSION_CODES.Q) {
            sw(view, R.id.hotspot).isEnabled = false
        }
        sw(view, R.id.ble).isChecked = CS.bleEnabled(requireContext())
        sw(view, R.id.ble).isEnabled = FipsBle.supported(requireContext())
        sw(view, R.id.forward_clearnet).isChecked =
            p.getBoolean(CS.FORWARD_CLEARNET, CS.DEF_FORWARD_CLEARNET)
        edit(view, R.id.worker_threads)
            .setText(p.getInt(CS.WORKER_THREADS, CS.DEF_WORKER_THREADS).toString())
        drop(view, R.id.log_level).setText(p.getString(CS.LOG_LEVEL, CS.DEF_LOG_LEVEL), false)
        showTheme(view, CS.theme(requireContext()))
        showLanguage(view)
    }

    /** Persists every field; `true` when the theme changed, which the caller applies. */
    private fun save(view: View): Boolean {
        val workers = edit(view, R.id.worker_threads).text.toString().trim().toIntOrNull()
            ?: CS.DEF_WORKER_THREADS
        val theme = CS.theme(requireContext())
        CS.prefs(requireContext()).edit()
            .putString(CS.PEER_NPUB, edit(view, R.id.peer_npub).text.toString().trim())
            .putString(CS.PEER_ENDPOINT, edit(view, R.id.peer_endpoint).text.toString().trim())
            .putString(
                CS.PEER_TRANSPORT,
                edit(view, R.id.peer_transport).text.toString().trim()
                    .ifEmpty { CS.DEF_PEER_TRANSPORT }
            )
            .putBoolean(CS.INBOUND_FILTER, sw(view, R.id.inbound_filter).isChecked)
            .putString(CS.INBOUND_PORTS, edit(view, R.id.inbound_ports).text.toString().trim())
            .putBoolean(CS.BATTERY_SAVER, sw(view, R.id.battery_saver).isChecked)
            .putBoolean(CS.LAN_MDNS, sw(view, R.id.lan_mdns).isChecked)
            .putBoolean(CS.PUBLIC_NAMES, sw(view, R.id.public_names).isChecked)
            .putBoolean(CS.NAMES_DNSSEC, sw(view, R.id.names_dnssec).isChecked)
            .putBoolean(CS.NAMES_DIRECT_SERVERS, sw(view, R.id.names_direct_servers).isChecked)
            .putBoolean(
                CS.NAMES_WITNESSES_FROM_HOSTS,
                sw(view, R.id.names_witnesses_from_hosts).isChecked
            )
            .putString(CS.NAMES_MESH_RELAYS, edit(view, R.id.names_mesh_relays).text.toString().trim())
            .putString(CS.EXIT_MESH_RELAYS, edit(view, R.id.exit_mesh_relays).text.toString().trim())
            .putString(CS.NOSTR_NPUB, edit(view, R.id.nostr_npub).text.toString().trim())
            .putString(CS.UPDATE_MIRRORS, edit(view, R.id.update_mirrors).text.toString().trim())
            .putString(CS.NAMES_WITNESSES, edit(view, R.id.names_witnesses).text.toString().trim())
            .putInt(
                CS.NAMES_ATTESTATION_K,
                CS.parseAttestationThreshold(edit(view, R.id.names_attestation_k).text.toString())
            )
            .putBoolean(CS.NOSTR_DISCOVERY, sw(view, R.id.nostr_discovery).isChecked)
            .putBoolean(CS.BOOTSTRAP_FALLBACKS, sw(view, R.id.bootstrap_fallbacks).isChecked)
            .putBoolean(CS.HOTSPOT, sw(view, R.id.hotspot).isChecked)
            .putBoolean(CS.BLE, sw(view, R.id.ble).isChecked)
            .putBoolean(CS.AUTO_UPDATE, sw(view, R.id.auto_update).isChecked)
            .putBoolean(CS.FORWARD_CLEARNET, sw(view, R.id.forward_clearnet).isChecked)
            .putInt(CS.WORKER_THREADS, workers.coerceIn(0, 16))
            .putString(
                CS.LOG_LEVEL,
                edit(view, R.id.log_level).text.toString().trim().ifEmpty { CS.DEF_LOG_LEVEL }
            )
            .putString(CS.THEME, themeValue(view))
            .apply()
        return theme != CS.theme(requireContext())
    }

    private companion object {
        const val STATE_ADVANCED = "advanced_expanded"
        const val STATE_THEME = "theme"

        /** Every persisted widget; [watchForEdits] must see all of them. */
        val SWITCHES = intArrayOf(
            R.id.inbound_filter, R.id.lan_mdns, R.id.hotspot, R.id.ble, R.id.battery_saver,
            R.id.bootstrap_fallbacks, R.id.nostr_discovery, R.id.public_names, R.id.names_dnssec,
            R.id.names_witnesses_from_hosts, R.id.names_direct_servers,
            R.id.auto_update, R.id.forward_clearnet,
        )
        val TEXT_FIELDS = intArrayOf(
            R.id.peer_npub, R.id.peer_endpoint, R.id.peer_transport, R.id.inbound_ports,
            R.id.worker_threads, R.id.log_level, R.id.theme, R.id.names_mesh_relays, R.id.exit_mesh_relays,
            R.id.nostr_npub,
            R.id.names_witnesses, R.id.names_attestation_k, R.id.update_mirrors,
        )
    }
}
