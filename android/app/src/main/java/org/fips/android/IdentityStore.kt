package org.fips.android

import android.content.Context
import android.util.Log
import org.json.JSONObject

/**
 * Stores the node's nsec, encrypted at rest via [SecureStore] (Android
 * Keystore). Shared by the UI and the VPN service so the nsec is decrypted
 * only in-process, on demand — never written in plaintext and never passed
 * through an Intent.
 *
 * The identity is what exits, fips-ui allow-lists and other people's mesh
 * names know this phone by, so it is replaced by itself only where its
 * sealed copy cannot be opened here any more ([SecureStore.lost]: the
 * Keystore key is gone or broken, as after the app's data was moved to
 * another phone, or the copy is not a sealed blob at all), and never while
 * a node runs on it. The old sealed copy is then kept aside, not
 * overwritten, and Overview tells the user ([replacedAt]). A Keystore that
 * fails for a moment is [Unavailable]: nothing changes, and the caller tries
 * again later. This follows [WalletStore], except that a wallet is never
 * made anew by itself.
 */
object IdentityStore {
    private const val PREFS = "fips"
    private const val KEY_NSEC_ENC = "nsec_enc"
    private const val KEY_NSEC_LEGACY = "nsec" // pre-Keystore plaintext
    /** When an unreadable identity was replaced, in Unix seconds, until Overview has said so. */
    private const val KEY_REPLACED_AT = "nsec_replaced_at"
    private const val TAG = "IdentityStore"

    /** The Keystore failed just now. The identity is not lost: try again. */
    class Unavailable(cause: Exception) : Exception(cause.toString(), cause)

    private fun prefs(context: Context) =
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    /**
     * The stored nsec (decrypted), creating and persisting a fresh identity if
     * none exists. Migrates a legacy plaintext nsec into the Keystore, and
     * replaces an identity whose sealed copy cannot be opened here any more
     * (see the class). Throws [Unavailable] where the Keystore fails, having
     * changed nothing. While a node runs, it only reads, as [current] does:
     * Overview, the exit list and a second connect all come through here,
     * and the next rebind would take a new identity up.
     */
    @Synchronized
    fun getOrCreate(context: Context): String {
        val prefs = prefs(context)
        val running = FipsVpnService.tunnelActive || FipsNative.isRunning()

        prefs.getString(KEY_NSEC_LEGACY, null)?.let { legacy ->
            Log.i(TAG, "migrating legacy plaintext nsec into the Keystore")
            store(context, legacy)
            return legacy
        }

        val enc = prefs.getString(KEY_NSEC_ENC, null)
        if (enc == null) {
            if (running) throw Unavailable(IllegalStateException("no identity is kept, and a node is running"))
            return regenerate(context)
        }
        try {
            return SecureStore.decrypt(enc)
        } catch (e: Exception) {
            if (!SecureStore.lost(e)) {
                Log.w(TAG, "nsec decrypt failed; keeping the identity, try again", e)
                throw Unavailable(e)
            }
            if (running) {
                Log.w(TAG, "nsec cannot be decrypted, but a node runs on it; replacing it only once it stops", e)
                throw Unavailable(e)
            }
            Log.w(TAG, "nsec cannot be decrypted here any more; replacing the identity", e)
        }
        val nsec = generate()
        val now = System.currentTimeMillis() / 1000
        // commit, not apply: the old copy must be aside before anything
        // reads the new one.
        prefs.edit()
            .putString("${KEY_NSEC_ENC}_aside_$now", enc)
            .putString(KEY_NSEC_ENC, seal(nsec))
            .putLong(KEY_REPLACED_AT, now)
            .commit()
        return nsec
    }

    /**
     * The stored nsec, or null where there is none or it cannot be read
     * just now. Never makes or replaces one: for a node already running on
     * it, which must not see its identity change underneath.
     */
    fun current(context: Context): String? {
        val enc = prefs(context).getString(KEY_NSEC_ENC, null) ?: return null
        return try {
            SecureStore.decrypt(enc)
        } catch (e: Exception) {
            Log.w(TAG, "nsec decrypt failed", e)
            null
        }
    }

    /**
     * Encrypt and persist `nsec`, dropping any legacy plaintext copy. Throws
     * [Unavailable] where the Keystore fails, having stored nothing.
     */
    fun store(context: Context, nsec: String) {
        prefs(context).edit()
            .putString(KEY_NSEC_ENC, seal(nsec))
            .remove(KEY_NSEC_LEGACY)
            .apply()
    }

    /** Generate a brand-new identity, persist it, and return the new nsec. */
    fun regenerate(context: Context): String {
        val nsec = generate()
        store(context, nsec)
        return nsec
    }

    /**
     * When [getOrCreate] last replaced an identity it could not read, in
     * Unix seconds, or 0. Overview says so, then calls [told].
     */
    fun replacedAt(context: Context): Long = prefs(context).getLong(KEY_REPLACED_AT, 0L)

    fun told(context: Context) {
        prefs(context).edit().remove(KEY_REPLACED_AT).apply()
    }

    private fun generate(): String = JSONObject(FipsNative.generateIdentity()).getString("nsec")

    private fun seal(nsec: String): String = try {
        SecureStore.encrypt(nsec)
    } catch (e: Exception) {
        throw Unavailable(e)
    }
}
