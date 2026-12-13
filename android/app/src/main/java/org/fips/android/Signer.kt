package org.fips.android

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.net.Uri

/**
 * A NIP-55 signer (Amber, say): an app of the user's that holds their own
 * Nostr key and signs for other apps. fips2go asks one for a name to a
 * report (fips-exit's docs/reputation.md, *A name to a report*;
 * `shim/src/report.rs`), and offers no name where there is none. It never
 * sees the key: it asks for the public key, then for one event to be
 * signed, each time the user puts a name to a report. No permissions are
 * asked for ahead, so the signer asks the user about each.
 */
object Signer {
    private const val SCHEME = "nostrsigner:"

    /** Whether a signer is installed (the manifest's `<queries>` lets the app see it). */
    fun installed(context: Context): Boolean = packages(context).isNotEmpty()

    /** The installed signers' packages. */
    fun packages(context: Context): List<String> =
        context.packageManager.queryIntentActivities(Intent(Intent.ACTION_VIEW, Uri.parse(SCHEME)), 0)
            .map { it.activityInfo.packageName }

    /** What asks a signer for the user's public key: any signer, the user's choice. */
    fun publicKey(): Intent =
        Intent(Intent.ACTION_VIEW, Uri.parse(SCHEME)).putExtra("type", "get_public_key")

    /**
     * What asks the signer [pkg] to sign [event] (JSON) as [user]: its public
     * key as the signer gave it, hex or npub, so that it knows its own.
     */
    fun sign(event: String, pkg: String, user: String): Intent =
        Intent(Intent.ACTION_VIEW, Uri.parse(SCHEME + event))
            .setPackage(pkg)
            .putExtra("type", "sign_event")
            .putExtra("id", REQUEST)
            .putExtra("current_user", user)

    /** What a signer answered. */
    sealed class Answer {
        /** [result]: the public key, or the signature; [event]: the signed event, if it gave it. */
        class Given(val result: String, val pkg: String?, val event: String?) : Answer()
        object Rejected : Answer()
        object Failed : Answer()
    }

    /**
     * The answer in an activity result: given, rejected by the user (`OK`
     * with `rejected`), or failed (any other result, or nothing in it).
     */
    fun answer(resultCode: Int, data: Intent?): Answer {
        if (resultCode != Activity.RESULT_OK || data == null) return Answer.Failed
        if (data.getBooleanExtra("rejected", false)) return Answer.Rejected
        val result = data.getStringExtra("result")?.trim().orEmpty()
        if (result.isEmpty()) return Answer.Failed
        return Answer.Given(result, data.getStringExtra("package"), data.getStringExtra("event"))
    }

    /** The id a request carries, echoed back: fips2go asks one thing at a time. */
    private const val REQUEST = "fips-exit-named"
}
