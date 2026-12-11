package org.fips.android

import android.os.Build
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyPermanentlyInvalidatedException
import android.security.keystore.KeyProperties
import android.util.Base64
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * AES-256-GCM encryption backed by a non-exportable Android Keystore key
 * (hardware-backed / TEE on modern devices such as the Pixel). The key never
 * leaves the Keystore; we only ever hand it plaintext to encrypt and
 * ciphertext to decrypt. Used to protect the node's nsec at rest.
 */
object SecureStore {
    private const val KEY_ALIAS = "fips_identity_key"
    private const val ANDROID_KEYSTORE = "AndroidKeyStore"
    private const val TRANSFORMATION = "AES/GCM/NoPadding"
    private const val IV_LEN = 12
    private const val TAG_LEN_BITS = 128

    private fun getOrCreateKey(): SecretKey {
        val ks = KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }
        (ks.getEntry(KEY_ALIAS, null) as? KeyStore.SecretKeyEntry)?.let { return it.secretKey }
        val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, ANDROID_KEYSTORE)
        generator.init(
            KeyGenParameterSpec.Builder(
                KEY_ALIAS,
                KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
            )
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                // The VPN service must decrypt in the background, so no
                // per-use user auth. The key is still non-exportable and
                // hardware-backed.
                .setUserAuthenticationRequired(false)
                .build()
        )
        return generator.generateKey()
    }

    /** A sealed blob that is not one: not base64, or too short for an IV and a tag. */
    class Malformed(why: String) : Exception(why)

    /**
     * Encrypt `plaintext`, returning base64(iv ‖ ciphertext+tag). A key that
     * is [broken] is deleted and made anew first: nothing it sealed can be
     * opened again anyway. That includes the wallet's words, which it seals
     * too: [WalletStore] finds them unreadable already, asks for them, and
     * keeps their sealed copy aside.
     */
    fun encrypt(plaintext: String): String {
        val cipher = Cipher.getInstance(TRANSFORMATION)
        try {
            cipher.init(Cipher.ENCRYPT_MODE, getOrCreateKey())
        } catch (e: Exception) {
            if (!broken(e)) throw e
            KeyStore.getInstance(ANDROID_KEYSTORE).apply { load(null) }.deleteEntry(KEY_ALIAS)
            cipher.init(Cipher.ENCRYPT_MODE, getOrCreateKey())
        }
        val iv = cipher.iv // Keystore generates a fresh random GCM IV
        val ct = cipher.doFinal(plaintext.toByteArray(Charsets.UTF_8))
        val out = ByteArray(iv.size + ct.size)
        System.arraycopy(iv, 0, out, 0, iv.size)
        System.arraycopy(ct, 0, out, iv.size, ct.size)
        return Base64.encodeToString(out, Base64.NO_WRAP)
    }

    /**
     * Is [e], thrown by [decrypt], a blob that cannot be opened here any
     * more: the key that sealed it is gone or does not open it, the key is
     * [broken], or the blob is [Malformed]. [decrypt] makes a new key where
     * there is none (the blob was copied from another phone), and that one
     * fails the tag check. Anything else is worth trying again, an
     * UnrecoverableKeyException included: the Keystore throws one for any
     * failure to load the key, a busy or restarting keystore daemon too.
     */
    fun lost(e: Exception): Boolean =
        e is Malformed || e is javax.crypto.AEADBadTagException || broken(e)

    /**
     * Is the key itself unusable for good: invalidated, or, where Android
     * (13 and later) says which error it was, corrupted.
     */
    private fun broken(e: Throwable): Boolean {
        var cause: Throwable? = e
        repeat(8) {
            val c = cause ?: return false
            if (c is KeyPermanentlyInvalidatedException) return true
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
                c is android.security.KeyStoreException &&
                c.numericErrorCode == android.security.KeyStoreException.ERROR_KEY_CORRUPTED
            ) return true
            cause = c.cause
        }
        return false
    }

    /** Inverse of [encrypt]. Throws if the blob is malformed or the key is gone. */
    fun decrypt(blob: String): String {
        val data = try {
            Base64.decode(blob, Base64.NO_WRAP)
        } catch (e: IllegalArgumentException) {
            throw Malformed("not base64")
        }
        if (data.size < IV_LEN + TAG_LEN_BITS / 8) throw Malformed("${data.size} bytes")
        val iv = data.copyOfRange(0, IV_LEN)
        val ct = data.copyOfRange(IV_LEN, data.size)
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.DECRYPT_MODE, getOrCreateKey(), GCMParameterSpec(TAG_LEN_BITS, iv))
        return String(cipher.doFinal(ct), Charsets.UTF_8)
    }
}
