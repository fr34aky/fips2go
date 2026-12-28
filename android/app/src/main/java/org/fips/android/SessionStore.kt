package org.fips.android

import android.content.Context
import android.util.Log
import org.json.JSONObject
import java.io.File

/**
 * The private session under way, if there is one (fips-exit,
 * docs/private-sessions.md): the node then runs with a key made for it, and
 * not with the phone's lasting one ([IdentityStore], which this never
 * touches). The key is sealed as that one is ([SecureStore]), and kept until
 * the session is ended, over a restart of the app too: an exit answers about
 * a purchase only to the address that made it.
 *
 * A session begins and ends with the tunnel. [begin] and [end] are for while
 * none is up, or for right before the one that is up is taken down: the
 * service reads this when it connects, and holds to what it read
 * ([FipsVpnService]), as the shim does (`engine::another_session`).
 */
object SessionStore {
    private const val PREFS = "session"
    private const val KEY_NSEC_ENC = "nsec_enc"
    private const val TAG = "SessionStore"

    private fun prefs(context: Context) = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    /** Is a session under way? Its key may still fail to open ([nsec]). */
    fun active(context: Context): Boolean = prefs(context).contains(KEY_NSEC_ENC)

    /**
     * Make a key for a new session. False where one is under way already,
     * or the Keystore fails just now: nothing is changed then.
     */
    @Synchronized
    fun begin(context: Context): Boolean {
        if (active(context)) return false
        return try {
            val nsec = JSONObject(FipsNative.generateIdentity()).getString("nsec")
            prefs(context).edit().putString(KEY_NSEC_ENC, SecureStore.encrypt(nsec)).commit()
        } catch (e: Exception) {
            Log.w(TAG, "no session begun", e)
            false
        }
    }

    /**
     * The session's key, or null where it cannot be read. The lasting one is
     * no stand-in for it: whoever asks does not connect then.
     */
    fun nsec(context: Context): String? {
        val sealed = prefs(context).getString(KEY_NSEC_ENC, null) ?: return null
        return try {
            SecureStore.decrypt(sealed)
        } catch (e: Exception) {
            Log.w(TAG, "the session's key could not be read", e)
            null
        }
    }

    /**
     * Forget the session, its key, and what was kept of its exit. False, and
     * nothing is forgotten, while a purchase of it is undecided: the exit
     * says what became of it to the session's address alone, so the token is
     * sent again in the session, or taken back into the wallet, first.
     */
    @Synchronized
    fun end(context: Context): Boolean {
        if (!active(context)) return true
        if (WalletStore.built) {
            val open = WalletStore.call(context, "session_open", words = "").optJSONArray("open")
            // Not known is not none.
            if (open == null || open.length() > 0) return false
        }
        // Where the shim keeps it (session.rs, shop_dir).
        File(ShopActivity.shopDir(context), "session").deleteRecursively()
        return prefs(context).edit().clear().commit()
    }
}
