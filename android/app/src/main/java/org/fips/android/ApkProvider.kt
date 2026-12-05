package org.fips.android

import android.content.ContentProvider
import android.content.ContentValues
import android.database.Cursor
import android.database.MatrixCursor
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.provider.OpenableColumns
import java.io.File
import java.io.FileNotFoundException

/**
 * This app's own installed APK, for an app it is shared with ([ShareApp]).
 * Not exported: only an app holding the share's grant for the URI reads
 * it, and only reads. Served from where Android installed it, so sharing
 * copies nothing into the app's storage. Whatever the path, the content is
 * that one file; the path's last part is only the name the receiver shows
 * and saves it under.
 */
class ApkProvider : ContentProvider() {

    override fun onCreate(): Boolean = true

    private fun apk(): File =
        File(context?.applicationInfo?.sourceDir ?: throw FileNotFoundException("no context"))

    override fun getType(uri: Uri): String = MIME

    override fun openFile(uri: Uri, mode: String): ParcelFileDescriptor {
        if (mode != "r") throw FileNotFoundException("read-only")
        return ParcelFileDescriptor.open(apk(), ParcelFileDescriptor.MODE_READ_ONLY)
    }

    /** Name and size, as `FileProvider` gives them; other columns are left out. */
    override fun query(
        uri: Uri, projection: Array<out String>?, selection: String?,
        selectionArgs: Array<out String>?, sortOrder: String?,
    ): Cursor {
        val asked = projection ?: arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE)
        val columns = asked.filter { it == OpenableColumns.DISPLAY_NAME || it == OpenableColumns.SIZE }
        val row = columns.map {
            if (it == OpenableColumns.DISPLAY_NAME) uri.lastPathSegment else apk().length()
        }
        return MatrixCursor(columns.toTypedArray(), 1).apply { addRow(row) }
    }

    override fun insert(uri: Uri, values: ContentValues?): Uri? =
        throw UnsupportedOperationException("read-only")

    override fun update(
        uri: Uri, values: ContentValues?, selection: String?, selectionArgs: Array<out String>?,
    ): Int = throw UnsupportedOperationException("read-only")

    override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?): Int =
        throw UnsupportedOperationException("read-only")

    companion object {
        const val AUTHORITY = "org.fips.android.apk"
        const val MIME = "application/vnd.android.package-archive"

        /** The installed APK, to be received as a file called [name]. */
        fun uri(name: String): Uri =
            Uri.Builder().scheme("content").authority(AUTHORITY).appendPath(name).build()
    }
}
