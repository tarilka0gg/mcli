package com.musiccli.android.library

import android.content.ContentUris
import android.content.Context
import android.database.Cursor
import android.net.Uri
import android.os.Build
import android.provider.MediaStore
import android.provider.MediaStore.Audio.Media
import java.io.IOException
import java.util.Locale
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

internal data class LocalTrack(
    val uri: Uri,
    val title: String,
    val artist: String,
    val album: String?,
    val artwork: Uri?,
    val folder: String,
    val format: String,
    val durationMs: Long?,
)

internal class LocalLibraryRepository(context: Context) {
    private val resolver = context.contentResolver

    suspend fun scan(): List<LocalTrack> = withContext(Dispatchers.IO) {
        val folderColumn = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            MediaStore.MediaColumns.RELATIVE_PATH
        } else {
            // Access through the content URI. DATA only supplies the display folder on older Android.
            @Suppress("DEPRECATION")
            MediaStore.MediaColumns.DATA
        }
        val projection = arrayOf(
            Media._ID, Media.TITLE, Media.ARTIST, Media.ALBUM, Media.ALBUM_ID,
            Media.DURATION, Media.DISPLAY_NAME, Media.MIME_TYPE, folderColumn,
        )
        val external = Media.EXTERNAL_CONTENT_URI
        resolver.query(external, projection, null, null, Media.TITLE + " COLLATE NOCASE ASC")
            ?.use { cursor ->
                val columns = projection.associateWith(cursor::getColumnIndexOrThrow)
                fun index(name: String): Int = columns.getValue(name)

                buildList {
                    while (cursor.moveToNext()) {
                        val filename = cursor.label(index(Media.DISPLAY_NAME))
                        val extension = filename?.substringAfterLast('.', "")?.lowercase(Locale.ROOT)
                        val mime = cursor.label(index(Media.MIME_TYPE))?.lowercase(Locale.ROOT)
                        val format = extension?.takeIf(formats::contains) ?: mimeFormats[mime] ?: continue
                        val path = cursor.label(index(folderColumn))
                        val folder = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                            path?.trimEnd('/')
                        } else {
                            path?.substringBeforeLast('/', "")
                        }
                        val albumId = cursor.getLong(index(Media.ALBUM_ID))
                        add(
                            LocalTrack(
                                uri = ContentUris.withAppendedId(external, cursor.getLong(index(Media._ID))),
                                title = cursor.label(index(Media.TITLE))
                                    ?: filename?.substringBeforeLast('.') ?: "Untitled",
                                artist = cursor.label(index(Media.ARTIST)).orEmpty(),
                                album = cursor.label(index(Media.ALBUM)),
                                artwork = albumId.takeIf { it > 0 }?.let {
                                    ContentUris.withAppendedId(albumArt, it)
                                },
                                folder = folder?.ifBlank { null } ?: "No folder",
                                format = format.uppercase(Locale.ROOT),
                                durationMs = cursor.getLong(index(Media.DURATION)).takeIf { it > 0 },
                            ),
                        )
                    }
                }
            } ?: throw IOException("Couldn't open the Android media library.")
    }

    private fun Cursor.label(index: Int): String? =
        getString(index)?.trim()?.takeUnless { it.isEmpty() || it == MediaStore.UNKNOWN_STRING }

    private companion object {
        val albumArt: Uri = Uri.parse("content://media/external/audio/albumart")
        val formats = setOf("flac", "mp3", "wav", "ogg", "opus", "m4a", "aac")
        val mimeFormats = mapOf(
            "audio/flac" to "flac", "audio/x-flac" to "flac",
            "audio/mpeg" to "mp3", "audio/mp3" to "mp3",
            "audio/wav" to "wav", "audio/x-wav" to "wav", "audio/vnd.wave" to "wav",
            "audio/ogg" to "ogg", "application/ogg" to "ogg", "audio/opus" to "opus",
            "audio/mp4" to "m4a", "audio/x-m4a" to "m4a", "audio/m4a" to "m4a",
            "audio/aac" to "aac", "audio/aac-adts" to "aac", "audio/x-aac" to "aac",
        )
    }
}
