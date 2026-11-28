package com.aria.player

import android.content.ContentProvider
import android.content.ContentValues
import android.content.Context
import android.database.Cursor
import android.database.MatrixCursor
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.provider.OpenableColumns
import android.util.Log
import java.io.File
import java.io.FileNotFoundException
import java.security.MessageDigest
import java.util.concurrent.ConcurrentHashMap

/**
 * Read-only ContentProvider that serves registered album/track/playlist artwork
 * over `content://` URIs for Android Auto, SystemUI media controls, and Bluetooth AVRCP.
 *
 * Android Auto rejects `file://` URIs because the head-unit projection service runs in
 * a separate process (`com.google.android.projection.gearhead`). Only paths explicitly
 * registered by [AriaPlaybackService] are servable, preventing arbitrary file access.
 */
class AriaArtworkProvider : ContentProvider() {
    companion object {
        private const val TAG = "AriaArtworkProvider"
        private const val MAX_REGISTERED_ENTRIES = 2048

        private val tokenToFile = ConcurrentHashMap<String, File>()
        private val pathToToken = ConcurrentHashMap<String, String>()

        private val ALLOWED_EXTENSIONS = setOf("jpg", "jpeg", "png", "webp", "bmp", "gif")

        fun authority(context: Context): String = "${context.packageName}.artwork"

        /**
         * Registers a local artwork file path and returns a `content://` URI that Android Auto
         * and other media controllers can safely read.
         */
        fun getArtworkUri(context: Context, rawPath: String?): Uri? {
            if (rawPath.isNullOrBlank()) return null
            val file = try {
                File(rawPath).canonicalFile
            } catch (_: Exception) {
                return null
            }
            if (!file.exists() || !file.isFile || !file.canRead()) {
                return null
            }
            val ext = file.extension.lowercase()
            if (ext.isNotEmpty() && ext !in ALLOWED_EXTENSIONS) {
                return null
            }

            val canonicalPath = file.path
            val existingToken = pathToToken[canonicalPath]
            val token = if (existingToken != null) {
                existingToken
            } else {
                if (tokenToFile.size >= MAX_REGISTERED_ENTRIES) {
                    // Evict oldest snapshot cleanly to cap memory in very large libraries
                    tokenToFile.clear()
                    pathToToken.clear()
                }
                val newToken = sha256Hex(canonicalPath).take(32)
                tokenToFile[newToken] = file
                pathToToken[canonicalPath] = newToken
                newToken
            }

            return Uri.Builder()
                .scheme("content")
                .authority(authority(context))
                .appendPath("art")
                .appendPath(token)
                .build()
        }

        private fun sha256Hex(input: String): String {
            val digest = MessageDigest.getInstance("SHA-256").digest(input.toByteArray(Charsets.UTF_8))
            val sb = StringBuilder(digest.size * 2)
            for (b in digest) {
                sb.append(String.format("%02x", b))
            }
            return sb.toString()
        }

        private fun mimeTypeFor(file: File): String {
            return when (file.extension.lowercase()) {
                "png" -> "image/png"
                "webp" -> "image/webp"
                "gif" -> "image/gif"
                "bmp" -> "image/bmp"
                else -> "image/jpeg"
            }
        }
    }

    override fun onCreate(): Boolean = true

    private fun resolveFile(uri: Uri): File {
        val segments = uri.pathSegments
        if (segments.size != 2 || segments[0] != "art") {
            throw FileNotFoundException("Invalid artwork URI: $uri")
        }
        val token = segments[1]
        val file = tokenToFile[token]
            ?: throw FileNotFoundException("Unknown artwork token: $token")
        if (!file.exists() || !file.isFile || !file.canRead()) {
            tokenToFile.remove(token)
            throw FileNotFoundException("Artwork file unavailable: ${file.name}")
        }
        return file
    }

    override fun openFile(uri: Uri, mode: String): ParcelFileDescriptor {
        if (mode != "r") {
            throw SecurityException("AriaArtworkProvider is read-only")
        }
        val file = resolveFile(uri)
        return try {
            ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_READ_ONLY)
        } catch (e: Exception) {
            Log.w(TAG, "Failed to open artwork file for $uri", e)
            throw FileNotFoundException("Could not open artwork: ${e.message}")
        }
    }

    override fun getType(uri: Uri): String? {
        return try {
            mimeTypeFor(resolveFile(uri))
        } catch (_: Exception) {
            null
        }
    }

    override fun query(
        uri: Uri,
        projection: Array<out String>?,
        selection: String?,
        selectionArgs: Array<out String>?,
        sortOrder: String?
    ): Cursor? {
        val file = try {
            resolveFile(uri)
        } catch (_: Exception) {
            return null
        }
        val cols = projection ?: arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE)
        val cursor = MatrixCursor(cols, 1)
        val row = Array<Any?>(cols.size) { idx ->
            when (cols[idx]) {
                OpenableColumns.DISPLAY_NAME -> file.name
                OpenableColumns.SIZE -> file.length()
                else -> null
            }
        }
        cursor.addRow(row)
        return cursor
    }

    override fun insert(uri: Uri, values: ContentValues?): Uri? {
        throw UnsupportedOperationException("AriaArtworkProvider is read-only")
    }

    override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?): Int {
        throw UnsupportedOperationException("AriaArtworkProvider is read-only")
    }

    override fun update(
        uri: Uri,
        values: ContentValues?,
        selection: String?,
        selectionArgs: Array<out String>?
    ): Int {
        throw UnsupportedOperationException("AriaArtworkProvider is read-only")
    }
}
