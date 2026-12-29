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
    private const val KEY_EXIT = "exit"
    private const val KEY_EXIT_NAME = "exit_name"
    private const val KEY_WAS_UP = "was_up"
    /** Kept beyond a session: when a mint last gave the wallet coins (unix seconds). */
    private const val PREFS_COINS = "session_coins"
    private const val KEY_SPLIT_AT = "split_at"
    /** How long after that a session had better not pay. */
    private const val WAIT_S = 10 * 60L
    private const val TAG = "SessionStore"

    private fun prefs(context: Context) = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    /** Is a session under way? Its key may still fail to open ([nsec]). */
    fun active(context: Context): Boolean = prefs(context).contains(KEY_NSEC_ENC)

    /** The session's exit, the same for all of it. */
    fun exit(context: Context): ConfigStore.ExitNode? {
        val prefs = prefs(context)
        val npub = prefs.getString(KEY_EXIT, null) ?: return null
        return ConfigStore.ExitNode(prefs.getString(KEY_EXIT_NAME, "") ?: "", npub)
    }

    /** Was the phone connected when it began: it is again once it ends. */
    fun wasUp(context: Context): Boolean = prefs(context).getBoolean(KEY_WAS_UP, true)

    /** Where the shim keeps which exits were used of late (`exitsused.rs`). */
    fun exitsUsed(context: Context) = File(context.filesDir, "exits-used.json")

    /**
     * The exits a session (or, without [session], the lasting identity) is
     * not to use now, each with until when (unix seconds): the other was
     * there of late, and the two would be known as one.
     */
    fun barredExits(context: Context, session: Boolean): Map<String, Long> = try {
        val all = JSONObject(FipsNative.exitsBarred(exitsUsed(context).path, ConfigStore.exitHistory(context).path, session))
        all.keys().asSequence().associateWith { all.getLong(it) }
    } catch (e: Exception) {
        Log.w(TAG, "which exits were used could not be read", e)
        emptyMap() // the shim refuses such an exit all the same
    }

    /** The user's exits that are free for a session: not the one their internet goes through, nor one of late. */
    fun freeExits(context: Context): List<ConfigStore.ExitNode> {
        val route = ConfigStore.selectedExit(context)?.npub
        val barred = barredExits(context, session = true)
        return ConfigStore.exitNodes(context).filter { it.npub != route && it.npub !in barred }
    }

    /** A mint gave the wallet coins just now, for a session, a top-up or as change. */
    fun noteFresh(context: Context) {
        context.getSharedPreferences(PREFS_COINS, Context.MODE_PRIVATE).edit()
            .putLong(KEY_SPLIT_AT, System.currentTimeMillis() / 1000).apply()
    }

    /** From when (unix seconds) a session had better pay, or null: now. */
    fun payFrom(context: Context): Long? {
        val at = context.getSharedPreferences(PREFS_COINS, Context.MODE_PRIVATE).getLong(KEY_SPLIT_AT, 0)
        val now = System.currentTimeMillis() / 1000
        return (at + WAIT_S).takeIf { at <= now && it > now }
    }

    /**
     * Make a key for a new session at [exit]; [up]: the phone is connected
     * now. False where one is under way already, or the Keystore fails just
     * now: nothing is changed then.
     */
    @Synchronized
    fun begin(context: Context, exit: ConfigStore.ExitNode, up: Boolean): Boolean {
        if (active(context)) return false
        return try {
            dropShop(context)
            val nsec = JSONObject(FipsNative.generateIdentity()).getString("nsec")
            prefs(context).edit()
                .putString(KEY_NSEC_ENC, SecureStore.encrypt(nsec))
                .putString(KEY_EXIT, exit.npub)
                .putString(KEY_EXIT_NAME, exit.name)
                .putBoolean(KEY_WAS_UP, up)
                .commit()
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
        dropShop(context)
        return prefs(context).edit().clear().commit()
    }

    /**
     * Delete what the shim kept of sessions' exits (session.rs, shop_dir).
     * Again when the lasting identity connects, or a session begins: what the
     * exit answered while the last one ended was written after [end].
     */
    fun dropShop(context: Context) {
        File(ShopActivity.shopDir(context), "session").deleteRecursively()
    }
}
