package org.fips.android

import android.content.Context
import android.util.Log
import org.json.JSONObject
import java.io.File

/**
 * The in-app wallet's words (`shim/src/wallet.rs`, `docs/wallet.md`), sealed
 * by the Android Keystore through [SecureStore], as the nsec is. Only in a
 * build with the shim's `wallet` feature ([built]).
 *
 * The words are the wallet's money. Unlike the nsec ([IdentityStore]), they
 * are never made anew by themselves: where the sealed words cannot be read
 * (the Keystore key was lost), the wallet is [State.Unreadable], and the user
 * is asked for them. Only the user starts a new wallet over an old one, and
 * even then the old sealed words are kept aside, not overwritten. A Keystore
 * that fails for a moment is [State.Failed], to be tried again: not a lost
 * wallet.
 */
object WalletStore {
    private const val PREFS = "fips"
    private const val KEY_WORDS_ENC = "wallet_words_enc"
    private const val TAG = "WalletStore"
    /** What a token made for a channel is for, as the wallet writes it down. */
    const val FOR_CHANNEL = "channel"

    sealed class State {
        /** No wallet was made on this phone. */
        object None : State()
        /** There is one, but its words cannot be read here. */
        object Unreadable : State()
        class Ready(val words: String) : State()
        /** The Keystore failed just now: try again. */
        class Failed(val why: String) : State()
    }

    private fun prefs(context: Context) =
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    /** Is there a wallet in this build at all. */
    val built: Boolean by lazy {
        try {
            JSONObject(FipsNative.features()).optBoolean("wallet")
        } catch (e: Throwable) {
            false
        }
    }

    /** Can this build pay an exit as it goes, by a channel (`shim/src/channel.rs`). */
    val channels: Boolean by lazy {
        try {
            JSONObject(FipsNative.features()).optBoolean("channels")
        } catch (e: Throwable) {
            false
        }
    }

    fun state(context: Context): State {
        val enc = prefs(context).getString(KEY_WORDS_ENC, null) ?: return State.None
        return try {
            State.Ready(SecureStore.decrypt(enc))
        } catch (e: Exception) {
            Log.w(TAG, "the wallet's words could not be decrypted", e)
            // Only a key that is gone, or that does not open them, is a
            // lost key: SecureStore makes a new key where there is none,
            // and that one fails the tag check.
            val lost = e is javax.crypto.AEADBadTagException ||
                e is android.security.keystore.KeyPermanentlyInvalidatedException ||
                e is java.security.UnrecoverableKeyException
            if (lost) State.Unreadable else State.Failed(e.toString())
        }
    }

    fun words(context: Context): String? = (state(context) as? State.Ready)?.words

    /**
     * Seal and keep [words], checked already by the shim. Sealed words kept
     * before are not overwritten: they are kept aside, should a key that
     * opens them come back.
     */
    fun store(context: Context, words: String) {
        val prefs = prefs(context)
        val edit = prefs.edit()
        prefs.getString(KEY_WORDS_ENC, null)?.let { old ->
            edit.putString("${KEY_WORDS_ENC}_aside_${System.currentTimeMillis() / 1000}", old)
        }
        // commit, not apply: the words are the money, and the screen shows
        // them as kept next.
        edit.putString(KEY_WORDS_ENC, SecureStore.encrypt(words)).commit()
    }

    /** Where the shim keeps the wallet: the app's own files. */
    fun dir(context: Context) = File(context.filesDir, "wallet")

    /**
     * Ask the shim's wallet: [action] with [params], on this phone's wallet.
     * Blocking: off the main thread. `{"error": ...}` where it did not happen.
     */
    fun call(context: Context, action: String, params: JSONObject = JSONObject(), words: String? = null): JSONObject {
        if (!built) return JSONObject().put("error", "this build has no wallet")
        val w = words ?: words(context) ?: ""
        return try {
            JSONObject(FipsNative.wallet(action, params.toString(), dir(context).path, w))
        } catch (e: Throwable) {
            JSONObject().put("error", e.toString())
        }
    }
}
