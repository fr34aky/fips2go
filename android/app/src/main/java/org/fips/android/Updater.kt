package org.fips.android

import android.content.Context
import android.content.pm.PackageInfo
import android.content.pm.PackageManager
import android.os.Build
import android.util.Log
import androidx.core.content.pm.PackageInfoCompat
import org.json.JSONObject
import java.io.File
import java.net.HttpURLConnection
import java.net.URL
import java.security.MessageDigest

/**
 * In-app updater. Blocking network calls throughout — run off the main
 * thread.
 *
 * Which release is the newest, and which file is that release, is asked
 * first of Nostr: the publisher's signed release events (`update.rs`, via
 * [FipsNative.updateCheck]; while connected, of the mesh relays in Settings
 * too), which name the APK by its SHA-256. Any copy with that hash is that
 * file, so it is downloaded from whichever place the event names answers,
 * and where none does, from a mirror on the mesh that holds a copy under
 * that hash ([ConfigStore.updateMirrors]); none of them has to be trusted.
 * Without internet, a connected phone thus finds and fetches an update
 * over the mesh alone. GitHub
 * Releases is asked where Nostr gave nothing (no relay reached, or no
 * release for this app's signing key on them), and, for as long as Nostr
 * announces only the universal APK (`zsp` publishes one file a release),
 * for the APK of this ABI of a newer release Nostr announced; its `.sha256`
 * asset is then the checksum, as before, and the version code the
 * publisher signed still has to match.
 *
 * Whatever the source, the download is checked before it is offered to the
 * system installer: its hash, then the APK itself — this app's package, the
 * version code announced, newer than this app, and signed with this app's
 * own key. The installer enforces the key too; the check here is what says
 * so in words instead of a failed install.
 */
object Updater {
    private const val TAG = "Updater"
    private const val LATEST_URL =
        "https://api.github.com/repos/fr34aky/fips2go/releases/latest"

    /**
     * How long each relay has to answer (`update.rs`): Zapstore's answers in
     * a fifth of a second; a check gives up on Nostr after about twice this.
     */
    private const val NOSTR_TIMEOUT_MS = 5_000

    /** No APK of this app is near this (`update::MAX_APK_BYTES`). */
    private const val MAX_APK_BYTES = 200L * 1024 * 1024

    /**
     * How long a mirror on the mesh may send nothing before it is given up.
     * In all it may take hours (`update::mirror_cap`): a mesh path can be slow.
     */
    private const val MIRROR_STALL_MS = 30_000

    /** Where the checksum the download is held to comes from. */
    enum class Source { NOSTR, GITHUB }

    data class Update(
        val version: String,
        /** The version code the APK must carry; null where only GitHub announced it. */
        val versionCode: Long?,
        val notes: String,
        /** Tried in order; the first whose download has the checksum is kept. */
        val apkUrls: List<String>,
        /** The APK's SHA-256, where announced on Nostr; else read from [sha256Url]. */
        val sha256: String?,
        val sha256Url: String?,
        /** The APK's size in bytes, where known. */
        val size: Long?,
        val source: Source,
        /** The APK carries every ABI: Nostr announced no smaller one for this phone. */
        val universal: Boolean = false,
        /**
         * What to fetch if this cannot be: the universal APK Nostr announced,
         * behind GitHub's smaller one of the same release. Its size and hash
         * are signed, so mirrors on the mesh can serve it too.
         */
        val fallback: Update? = null,
    )

    /** What this app is: what an update must be newer than and signed as. */
    private class Own(val versionName: String, val versionCode: Long, val signers: Signers)

    /**
     * The SHA-256 (hex) of the certificates an APK is signed with, as each of
     * the platform's two fields gives them; null where one is not filled.
     * An app and an archive are compared field by field, never one's field
     * against the other's: before Android 11 an archive's [current] is never
     * filled, and after a key rotation the two need not name the same key.
     */
    private class Signers(val current: Set<String>?, val legacy: Set<String>?) {
        /** The one certificate, where there is exactly one. */
        val single: String? get() = (current ?: legacy)?.singleOrNull()

        /** False only where both name certificates in a field and they differ. */
        fun sameAs(other: Signers): Boolean = when {
            current != null && other.current != null -> current == other.current
            legacy != null && other.legacy != null -> legacy == other.legacy
            else -> true
        }
    }

    /** The newest release if it is newer than this app, else null. */
    fun check(context: Context, abi: String): Update? {
        val own = own(context)
        val announced = own.signers.single?.let { cert ->
            runCatching { nostr(abi, cert) }
                .onFailure { Log.i(TAG, "no update check on Nostr: ${it.message}") }
                .getOrNull()
        }
        if (announced == null) {
            Log.i(TAG, "nothing announced on Nostr for this app; asking GitHub")
            return github(context, own.versionName, abi)
        }
        Log.i(
            TAG,
            "announced on Nostr: v${announced.version} (${announced.versionCode}), " +
                if (announced.universal) "universal APK" else "APK for $abi",
        )
        if (announced.versionCode!! <= own.versionCode) return null
        if (!announced.universal) return announced
        // Only the universal APK is announced (zsp publishes one file per
        // release): GitHub's APK for this ABI of the same release is a third
        // of its size, and the version code the publisher signed still holds.
        val perAbi = runCatching { github(context, own.versionName, abi) }.getOrNull()
        if (perAbi != null && perAbi.version == announced.version) {
            return perAbi.copy(versionCode = announced.versionCode, fallback = announced)
        }
        return announced
    }

    /** The release announced on Nostr, newer or not; null where none was found. */
    private fun nostr(abi: String, cert: String): Update? {
        val json = JSONObject(FipsNative.updateCheck(abi, cert, NOSTR_TIMEOUT_MS))
        json.optString("error").takeIf { it.isNotEmpty() }?.let { throw IllegalStateException(it) }
        if (!json.optBoolean("found")) return null
        val urls = json.getJSONArray("urls").let { a ->
            (0 until a.length()).map { a.getString(it) }.filter { it.startsWith("https://") }
        }
        if (urls.isEmpty()) return null
        return Update(
            version = json.getString("version"),
            versionCode = json.getLong("version_code"),
            notes = json.optString("notes"),
            apkUrls = urls,
            sha256 = json.getString("sha256").lowercase(),
            sha256Url = null,
            size = json.getLong("size"),
            source = Source.NOSTR,
            universal = json.optBoolean("universal"),
        )
    }

    /** Latest GitHub release if strictly newer than [currentVersion], else null. */
    private fun github(context: Context, currentVersion: String, abi: String): Update? {
        val json = JSONObject(get(context, LATEST_URL, github = true))
        val version = json.getString("tag_name").removePrefix("v")
        if (!isNewer(version, currentVersion)) return null

        var apkUrl: String? = null
        var shaUrl: String? = null
        val assets = json.optJSONArray("assets") ?: return null
        for (i in 0 until assets.length()) {
            val a = assets.getJSONObject(i)
            val name = a.getString("name")
            when {
                name.endsWith("-$abi.apk") -> apkUrl = a.getString("browser_download_url")
                name.endsWith("-$abi.apk.sha256") -> shaUrl = a.getString("browser_download_url")
            }
        }
        return apkUrl?.let {
            Update(
                version = version,
                versionCode = null,
                notes = json.optString("body"),
                apkUrls = listOf(it),
                sha256 = null,
                sha256Url = shaUrl,
                size = null,
                source = Source.GITHUB,
            )
        }
    }

    /**
     * Download the update APK (reusing a previous verified download if
     * present), verify it against its checksum, then the APK itself (see
     * the class comment). Returns the ready-to-install file.
     *
     * One at a time: the startup check's offer and Diagnostics' button can
     * both be taken, and the two would write and delete the same file. The
     * second waits, then finds the first one's verified download.
     *
     * [said] hears where the download goes on to, for the screen: a mirror
     * on the mesh can take minutes.
     */
    @Synchronized
    fun fetch(context: Context, update: Update, said: (String) -> Unit = {}): File =
        try {
            fetchOne(context, update, said)
        } catch (e: Exception) {
            val fallback = update.fallback ?: throw e
            Log.i(TAG, "v${update.version} for this ABI not fetched (${e.message}); the universal APK then")
            fetchOne(context, fallback, said)
        }

    /**
     * Deletes the downloads kept in the cache that will not be installed:
     * the APK an update was installed from (25 MB; the universal one, 62),
     * which otherwise stays until the next update is fetched, and whatever
     * a download cut short left behind. A complete APK of this app with a
     * higher version code is kept for [KEEP_MS], for an offer put off with
     * "Later". Local files only, for app start, off the main thread; one at
     * a time with [fetch], so no download is under way meanwhile and a part
     * file is always a leftover.
     */
    @Synchronized
    fun forgetInstalled(context: Context) {
        val files = File(context.cacheDir, UPDATES_DIR).listFiles() ?: return
        val own = own(context).versionCode
        val now = System.currentTimeMillis()
        for (file in files) {
            val why = when {
                !file.name.endsWith(".apk") -> "not a finished download"
                now - file.lastModified() > KEEP_MS -> "kept 30 days and not installed"
                else -> {
                    val code = context.packageManager.getPackageArchiveInfo(file.path, 0)
                        ?.takeIf { it.packageName == context.packageName }
                        ?.let { PackageInfoCompat.getLongVersionCode(it) }
                    when {
                        code == null -> "not a complete APK of this app"
                        code <= own -> "not newer than this app"
                        else -> null
                    }
                }
            }
            if (why != null && file.delete()) Log.i(TAG, "deleted ${file.name}: $why")
        }
    }

    /** How long a download put off with "Later" is kept. */
    private const val KEEP_MS = 30L * 24 * 60 * 60 * 1000

    private const val UPDATES_DIR = "updates"

    private fun fetchOne(context: Context, update: Update, said: (String) -> Unit): File {
        // The version names the cached file; the shim allows no other
        // characters, and a GitHub tag gets no more.
        if (!update.version.matches(Regex("[0-9A-Za-z.+-]{1,64}"))) {
            throw IllegalStateException(context.getString(R.string.update_error_odd_version, update.version))
        }
        val dir = File(context.cacheDir, UPDATES_DIR).apply { mkdirs() }
        // One file per version; stale versions are cleaned out.
        val apk = File(dir, "fips-android-v${update.version}.apk")
        dir.listFiles()?.filter { it != apk }?.forEach { it.delete() }

        // No checksum means no verification, so refuse rather than hand an
        // unchecked APK to the installer. The installer still enforces the
        // signing key, but that is the last line of defence, not the only one.
        val expected = update.sha256 ?: run {
            val shaUrl = update.sha256Url
                ?: throw IllegalStateException(
                    context.getString(R.string.update_error_no_sha256, update.version)
                )
            get(context, shaUrl).trim().split(Regex("\\s+")).first().lowercase()
        }
        if (expected.length != 64 || !expected.all { it.isDigit() || it in 'a'..'f' }) {
            throw IllegalStateException(context.getString(R.string.update_error_malformed_checksum, update.version))
        }
        if (!(apk.exists() && sha256(apk) == expected)) {
            apk.delete()
            var failure: Exception? = null
            for (url in update.apkUrls) {
                try {
                    download(context, url, apk, update.size ?: MAX_APK_BYTES)
                    if (update.size != null && apk.length() != update.size) {
                        throw IllegalStateException(
                            context.resources.getQuantityString(
                                R.plurals.update_error_wrong_size, quantity(apk.length()),
                                host(url), apk.length(), update.size,
                            )
                        )
                    }
                    if (sha256(apk) != expected) {
                        throw IllegalStateException(
                            context.getString(R.string.update_error_checksum_mismatch, host(url))
                        )
                    }
                    failure = null
                    break
                } catch (e: Exception) {
                    Log.i(TAG, "download from ${host(url)} failed: ${e.message}")
                    apk.delete()
                    failure = e
                }
            }
            if (!apk.exists()) {
                failure = fromMirrors(context, update, expected, apk, failure, said) ?: failure
            }
            if (!apk.exists()) {
                throw failure
                    ?: IllegalStateException(context.getString(R.string.update_error_no_download, update.version))
            }
        }
        try {
            checkApk(context, apk, update)
        } catch (e: Exception) {
            apk.delete()
            throw e
        }
        return apk
    }

    /**
     * The file [expected] names, from the mirrors on the mesh in Settings,
     * into [apk]: null once it is there or where no mirror was asked, else
     * why not. Only while connected (the mirrors are reached through the
     * node) and where the size is known, which a mirror is held to; the shim
     * moves the file into place only once it has that size and hash, and it
     * is checked here again. [before]: why the URLs gave nothing.
     */
    private fun fromMirrors(
        context: Context, update: Update, expected: String, apk: File, before: Exception?,
        said: (String) -> Unit,
    ): Exception? {
        val mirrors = ConfigStore.updateMirrors(context)
        val size = update.size
        if (mirrors.isEmpty() || size == null) return null
        if (!FipsNative.isRunning()) {
            // What went wrong stays the news; the mirrors are the way round it.
            val why = before?.message
                ?: context.getString(R.string.update_error_no_download, update.version)
            return IllegalStateException(context.getString(R.string.update_error_connect_for_mirror, why))
        }
        var failure: Exception? = null
        for (mirror in mirrors) {
            val name = mirrorName(mirror)
            said(context.getString(R.string.update_downloading_mirror, update.version, name))
            try {
                val json = JSONObject(
                    FipsNative.updateFromMirror(mirror, expected, size, apk.path, MIRROR_STALL_MS)
                )
                json.optString("error").takeIf { it.isNotEmpty() }?.let {
                    throw IllegalStateException(context.getString(R.string.update_error_mirror, name, it))
                }
                if (apk.length() != size || sha256(apk) != expected) {
                    throw IllegalStateException(context.getString(R.string.update_error_checksum_mismatch, name))
                }
                Log.i(TAG, "v${update.version} downloaded from $name")
                return null
            } catch (e: Exception) {
                Log.i(TAG, "download from mirror $name failed: ${e.message}")
                apk.delete()
                failure = e
            }
        }
        return failure
    }

    /** A mirror as the screen names it: its npub, shortened. */
    private fun mirrorName(mirror: String): String {
        val npub = mirror.removePrefix("http://").substringBefore('.')
        return "${npub.take(9)}…${npub.takeLast(4)}"
    }

    /**
     * The APK is this app, the version announced, newer than this app, and
     * signed with this app's key. Where the platform reads no signer from
     * the archive, the installer's own check is what remains.
     */
    private fun checkApk(context: Context, apk: File, update: Update) {
        val own = own(context)
        val info = context.packageManager.getPackageArchiveInfo(apk.path, SIGNER_FLAGS)
            ?: throw IllegalStateException(context.getString(R.string.update_error_not_apk))
        if (info.packageName != context.packageName) {
            throw IllegalStateException(context.getString(R.string.update_error_other_app, info.packageName))
        }
        val code = PackageInfoCompat.getLongVersionCode(info)
        if (update.versionCode != null && code != update.versionCode) {
            throw IllegalStateException(
                context.getString(
                    R.string.update_error_version_code, code.toString(), update.versionCode.toString(),
                )
            )
        }
        if (code <= own.versionCode) {
            throw IllegalStateException(context.getString(R.string.update_error_not_newer))
        }
        if (!signers(info).sameAs(own.signers)) {
            throw IllegalStateException(context.getString(R.string.update_error_other_key))
        }
    }

    @Suppress("DEPRECATION")
    private val SIGNER_FLAGS =
        if (Build.VERSION.SDK_INT >= 28) {
            // An archive's signers are read only with GET_SIGNATURES before
            // Android 11; with it, both fields are filled.
            PackageManager.GET_SIGNATURES or PackageManager.GET_SIGNING_CERTIFICATES
        } else {
            PackageManager.GET_SIGNATURES
        }

    /** SHA-256 of the certificate this app is signed with; null where not exactly one. */
    fun certificate(context: Context): String? = own(context).signers.single

    private fun own(context: Context): Own {
        val info = context.packageManager.getPackageInfo(context.packageName, SIGNER_FLAGS)
        return Own(
            versionName = info.versionName ?: "0",
            versionCode = PackageInfoCompat.getLongVersionCode(info),
            signers = signers(info),
        )
    }

    @Suppress("DEPRECATION")
    private fun signers(info: PackageInfo): Signers {
        fun hashes(certs: Array<android.content.pm.Signature>?): Set<String>? =
            certs?.takeIf { it.isNotEmpty() }?.map { hex(digest(it.toByteArray())) }?.toSet()
        val current = if (Build.VERSION.SDK_INT >= 28) hashes(info.signingInfo?.apkContentsSigners) else null
        return Signers(current = current, legacy = hashes(info.signatures))
    }

    /** Numeric dotted-version comparison; non-numeric parts compare as 0. */
    fun isNewer(latest: String, current: String): Boolean {
        fun parts(v: String) =
            v.substringBefore('-').split('.').map { it.toIntOrNull() ?: 0 }
        val l = parts(latest)
        val c = parts(current)
        for (i in 0 until maxOf(l.size, c.size)) {
            val a = l.getOrElse(i) { 0 }
            val b = c.getOrElse(i) { 0 }
            if (a != b) return a > b
        }
        return false
    }

    private fun host(url: String): String = runCatching { URL(url).host }.getOrDefault(url)

    /** A byte count as a plural quantity (which form of "bytes"). */
    private fun quantity(n: Long): Int = n.coerceIn(0L, Int.MAX_VALUE.toLong()).toInt()

    private fun connect(url: String, github: Boolean = false): HttpURLConnection =
        (URL(url).openConnection() as HttpURLConnection).apply {
            setRequestProperty("User-Agent", "fips-android-updater")
            if (github) setRequestProperty("Accept", "application/vnd.github+json")
            connectTimeout = 15_000
            readTimeout = 30_000
        }

    private fun get(context: Context, url: String, github: Boolean = false): String = connect(url, github).run {
        try {
            if (responseCode !in 200..299) {
                throw IllegalStateException(context.getString(R.string.update_error_http, responseCode.toString(), url))
            }
            inputStream.bufferedReader().readText()
        } finally {
            disconnect()
        }
    }

    /** [url] into [dest], refusing more than [limit] bytes. */
    private fun download(context: Context, url: String, dest: File, limit: Long) = connect(url).run {
        try {
            if (responseCode !in 200..299) {
                throw IllegalStateException(
                    context.getString(R.string.update_error_http, responseCode.toString(), host(url))
                )
            }
            dest.outputStream().use { out ->
                val buf = ByteArray(64 * 1024)
                var total = 0L
                while (true) {
                    val n = inputStream.read(buf)
                    if (n < 0) break
                    total += n
                    if (total > limit) {
                        throw IllegalStateException(
                            context.resources.getQuantityString(
                                R.plurals.update_error_too_large, quantity(limit), host(url), limit,
                            )
                        )
                    }
                    out.write(buf, 0, n)
                }
            }
        } finally {
            disconnect()
        }
    }

    private fun digest(bytes: ByteArray): ByteArray = MessageDigest.getInstance("SHA-256").digest(bytes)

    private fun hex(bytes: ByteArray): String = bytes.joinToString("") { "%02x".format(it) }

    fun sha256(file: File): String {
        val md = MessageDigest.getInstance("SHA-256")
        file.inputStream().use { input ->
            val buf = ByteArray(64 * 1024)
            while (true) {
                val n = input.read(buf)
                if (n < 0) break
                md.update(buf, 0, n)
            }
        }
        return hex(md.digest())
    }
}
