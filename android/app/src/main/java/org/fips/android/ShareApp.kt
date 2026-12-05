package org.fips.android

import android.content.ClipData
import android.content.Context
import android.content.Intent
import android.text.SpannableStringBuilder
import android.text.Spanned
import android.text.style.TypefaceSpan
import android.view.View
import androidx.appcompat.app.AppCompatActivity
import com.google.android.material.dialog.MaterialAlertDialogBuilder
import java.io.File
import java.util.zip.ZipFile
import kotlin.concurrent.thread

/**
 * Hands this app to the phone next to you (Diagnostics → *Share app*): the
 * installed APK, through Android's share sheet. Quick Share and Bluetooth
 * need no internet, which is the case the mesh cannot serve: a phone
 * without fips2go has no node to fetch anything with.
 *
 * What is sent is the APK as installed ([ApkProvider]), which for a release
 * is byte for byte the published file. So it is named as the release names
 * it (`fips-android-v<version>-<abi, or universal>.apk`), and the dialog
 * shows its SHA-256, to compare with the published one, and the certificate
 * it is signed with, which the other phone's own *Share app* then shows for
 * what it installed.
 */
object ShareApp {

    /**
     * SHA-256 of the certificate fips2go releases are signed with; a test in
     * `update.rs` holds it equal to the README's and the signed releases'.
     */
    private const val RELEASE_CERT =
        "aa905e32bd0058874d252990abba26c78ddd8fca018195ebd1cd232a99a7a8e1"

    private val LIB = Regex("lib/([^/]+)/[^/]+")

    private class Apk(
        val name: String, val size: Long, val sha256: String, val abis: Set<String>, val cert: String?,
    )

    /** A tap is being answered: hashing the universal APK (62 MB) takes a moment. Main thread only. */
    private var busy = false

    fun start(activity: AppCompatActivity) {
        if (busy) return
        busy = true
        val context = activity.applicationContext
        thread(name = "fips-share-app") {
            val result = runCatching { read(context) }
            activity.runOnUiThread {
                busy = false
                if (activity.isFinishing || activity.isDestroyed) return@runOnUiThread
                // The activity's container, not the tab that asked: the tab
                // may have been left meanwhile, and its views with it.
                val root = activity.findViewById<View>(R.id.fragment_container) ?: return@runOnUiThread
                result.fold(
                    onSuccess = { offer(activity, root, it) },
                    onFailure = { Ui.snack(root, "Cannot share the app: ${it.message}", long = true) },
                )
            }
        }
    }

    private fun read(context: Context): Apk {
        val info = context.applicationInfo
        if (!info.splitSourceDirs.isNullOrEmpty()) {
            throw IllegalStateException("it is installed as several files")
        }
        val file = File(info.sourceDir)
        val abis = ZipFile(file).use { zip ->
            zip.entries().asSequence().mapNotNull { LIB.matchEntire(it.name)?.groupValues?.get(1) }.toSortedSet()
        }
        val version = context.packageManager.getPackageInfo(context.packageName, 0).versionName ?: "0"
        val kind = if (abis.size == 1) abis.first() else "universal"
        val cert = Updater.certificate(context)
        // Only a release is named as the release names its files.
        val unofficial = if (cert == RELEASE_CERT) "" else "-unofficial"
        return Apk(
            name = "fips-android-v$version-$kind$unofficial.apk",
            size = file.length(),
            sha256 = Updater.sha256(file),
            abis = abis,
            cert = cert,
        )
    }

    private fun offer(activity: AppCompatActivity, root: View, apk: Apk) {
        val mb = (apk.size + 500_000) / 1_000_000
        val runsOn = when {
            apk.abis.size != 1 -> "It runs on every kind of phone."
            apk.abis.first() == "arm64-v8a" ->
                "It is the build for arm64-v8a phones, which nearly every phone of recent years is, " +
                    "and will not install on others."
            else -> "It is the build for ${apk.abis.first()} phones only and will not install on others."
        }
        val message = SpannableStringBuilder()
            .append(
                "Sends this app to another phone as the file ${apk.name} ($mb MB). " +
                    "Quick Share and Bluetooth need no internet. $runsOn\n\nSHA-256 of the file:\n"
            )
            .mono(apk.sha256)
            .append("\n\n")
        when (apk.cert) {
            null -> message.append("The key it is signed with could not be read.")
            RELEASE_CERT -> message.append("Signed with the fips2go release key, certificate SHA-256:\n").mono(apk.cert)
            else -> message.append("Not a release build: signed with another key, certificate SHA-256:\n").mono(apk.cert)
        }
        message.append(
            "\n\nThe other phone has to allow installs from the app that received the file, and " +
                "Play Protect may warn about an app it does not know. To check the copy, compare its " +
                "SHA-256 with the one published for the release; once installed, Share app there " +
                "shows the key it is signed with."
        )
        MaterialAlertDialogBuilder(activity)
            .setTitle("Share fips2go")
            .setMessage(message)
            .setPositiveButton("Share") { _, _ -> send(activity, apk) }
            .setNeutralButton("Copy SHA-256") { _, _ -> Ui.copy(root, "SHA-256", apk.sha256, "SHA-256 copied") }
            .setNegativeButton("Cancel", null)
            .show()
    }

    private fun SpannableStringBuilder.mono(text: String): SpannableStringBuilder {
        val start = length
        append(text)
        setSpan(TypefaceSpan("monospace"), start, length, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        return this
    }

    private fun send(activity: AppCompatActivity, apk: Apk) {
        val uri = ApkProvider.uri(apk.name)
        val intent = Intent(Intent.ACTION_SEND).apply {
            type = ApkProvider.MIME
            putExtra(Intent.EXTRA_STREAM, uri)
            // The grant travels with the clip, through the chooser to the
            // app picked there.
            clipData = ClipData.newRawUri(apk.name, uri)
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }
        activity.startActivity(Intent.createChooser(intent, "Share fips2go"))
    }
}
