package com.musiccli.android.ytm

import java.net.URI
import org.json.JSONArray
import org.json.JSONObject

internal data class YtmTrack(
    val videoId: String,
    val title: String,
    val artist: String,
    val album: String?,
    val durationMs: Long?,
    val thumbnailUrl: String?,
)

internal object YtmParser {
    private val videoIdPattern = Regex("[A-Za-z0-9_-]{11}")
    private val clockPattern = Regex("""(?:\d{1,3}:)?\d{1,3}:[0-5]\d""")
    private val resultTypes = setOf("song", "video", "песня", "трек", "видео")
    private val collectionTypes = setOf(
        "album", "artist", "playlist", "single", "ep", "альбом", "исполнитель", "плейлист",
    )

    fun isVideoId(value: String): Boolean = videoIdPattern.matches(value)

    fun searchResults(root: JSONObject): List<YtmTrack> {
        val tracks = linkedMapOf<String, YtmTrack>()

        fun visit(node: Any?) {
            when (node) {
                is JSONArray -> {
                    for (index in 0 until node.length()) visit(node.opt(index))
                }
                is JSONObject -> {
                    for (key in node.keys()) {
                        val value = node.opt(key)
                        val track = when (key) {
                            "musicResponsiveListItemRenderer" -> (value as? JSONObject)?.let { track(it) }
                            "musicCardShelfRenderer" -> (value as? JSONObject)?.let { track(it, topResult = true) }
                            else -> {
                                visit(value)
                                null
                            }
                        }
                        if (track != null) {
                            val existing = tracks[track.videoId]
                            tracks[track.videoId] = existing?.copy(
                                artist = existing.artist.ifBlank { track.artist },
                                album = existing.album ?: track.album,
                                durationMs = existing.durationMs ?: track.durationMs,
                                thumbnailUrl = existing.thumbnailUrl ?: track.thumbnailUrl,
                            ) ?: track
                        }
                        if (key == "musicCardShelfRenderer") visit((value as? JSONObject)?.opt("contents"))
                    }
                }
            }
        }

        visit(root.opt("contents") ?: root)
        return tracks.values.toList()
    }

    private fun track(renderer: JSONObject, topResult: Boolean = false): YtmTrack? {
        val columns = renderer.optJSONArray("flexColumns")
        val titleNode = if (topResult) renderer.optJSONObject("title") else flexText(columns, 0)
        val subtitleNode = if (topResult) renderer.optJSONObject("subtitle") else flexText(columns, 1)
        val title = text(titleNode)?.trim()?.takeIf(String::isNotEmpty) ?: return null
        val subtitle = subtitleParts(subtitleNode)
        val directEndpoint = renderer.optJSONObject("navigationEndpoint")
            ?: titleNode?.optJSONArray("runs")?.optJSONObject(0)?.optJSONObject("navigationEndpoint")
        if (directEndpoint?.has("browseEndpoint") == true ||
            subtitle.firstOrNull()?.value?.lowercase() in collectionTypes
        ) return null

        val id = sequence {
            yield(renderer.optJSONObject("playlistItemData")?.string("videoId"))
            yield(renderer.string("videoId"))
            yield(directEndpoint?.watchId())
            for (key in listOf("overlay", "thumbnailOverlay")) {
                yield(renderer.optJSONObject(key)?.optJSONObject("musicItemThumbnailOverlayRenderer")
                    ?.optJSONObject("content")?.optJSONObject("musicPlayButtonRenderer")
                    ?.optJSONObject("playNavigationEndpoint")?.watchId())
            }
            if (topResult) {
                for (button in renderer.optJSONArray("buttons").objects()) {
                    yield(button.optJSONObject("buttonRenderer")?.optJSONObject("command")?.watchId())
                }
            }
        }.filterNotNull().firstOrNull(::isVideoId) ?: return null

        val credits = subtitle.filter { part ->
            part.value.lowercase() !in resultTypes &&
                parseDuration(part.value) == null &&
                !part.value.endsWith(" views", ignoreCase = true)
        }
        val taggedAlbum = credits.firstOrNull { it.kind == CreditKind.Album }
        val artist = credits.filter { it.kind == CreditKind.Artist }.joinToString(" • ") { it.value }
            .ifBlank { credits.firstOrNull { it.kind == null }?.value.orEmpty() }
        val album = taggedAlbum?.value ?: credits.drop(1).firstOrNull { it.kind == null }?.value
        val fixedText = renderer.optJSONArray("fixedColumns")?.optJSONObject(0)
            ?.optJSONObject("musicResponsiveListItemFixedColumnRenderer")?.optJSONObject("text")
        val duration = parseDuration(text(renderer.optJSONObject("lengthText")))
            ?: parseDuration(text(fixedText))
            ?: subtitle.firstNotNullOfOrNull { parseDuration(it.value) }

        return YtmTrack(id, title, artist, album, duration, thumbnail(renderer))
    }

    private enum class CreditKind { Artist, Album }
    private data class Credit(val value: String, val kind: CreditKind? = null)

    private fun subtitleParts(node: JSONObject?): List<Credit> {
        val runs = node?.optJSONArray("runs").objects().toList()
        if (runs.isEmpty()) {
            return text(node).orEmpty().split('•', '·').mapNotNull { value ->
                value.trim().takeIf(String::isNotEmpty)?.let { Credit(it) }
            }
        }

        val credits = mutableListOf<Credit>()
        val current = StringBuilder()
        var kind: CreditKind? = null
        fun emit() {
            val value = current.toString().trim()
            if (value.isNotEmpty()) credits += Credit(value, kind)
            current.clear()
            kind = null
        }

        for (run in runs) {
            val browse = run.optJSONObject("navigationEndpoint")?.optJSONObject("browseEndpoint")
            val browseId = browse?.string("browseId").orEmpty()
            val page = browse?.optJSONObject("browseEndpointContextSupportedConfigs")
                ?.optJSONObject("browseEndpointContextMusicConfig")?.string("pageType")
            val runKind = when {
                page == "MUSIC_PAGE_TYPE_ALBUM" || browseId.startsWith("MPRE") -> CreditKind.Album
                page == "MUSIC_PAGE_TYPE_ARTIST" || page == "MUSIC_PAGE_TYPE_USER_CHANNEL" ||
                    browseId.startsWith("UC") -> CreditKind.Artist
                else -> null
            }
            for (char in run.string("text").orEmpty()) {
                if (char == '•' || char == '·') {
                    emit()
                } else {
                    if (runKind != null) kind = runKind
                    current.append(char)
                }
            }
        }
        emit()
        return credits
    }

    private fun thumbnail(renderer: JSONObject): String? =
        sequenceOf("thumbnail", "thumbnailRenderer")
            .mapNotNull(renderer::optJSONObject)
            .flatMap { container ->
                sequenceOf(
                    container.optJSONObject("musicThumbnailRenderer")?.optJSONObject("thumbnail"),
                    container.optJSONObject("croppedSquareThumbnailRenderer")?.optJSONObject("thumbnail"),
                    container,
                ).filterNotNull()
            }
            .flatMap { it.optJSONArray("thumbnails").objects() }
            .mapNotNull { thumb ->
                val url = thumb.string("url")?.let { if (it.startsWith("//")) "https:$it" else it }
                url?.takeIf(::isHttpsUrl)?.let { thumb.optInt("width") to it }
            }
            .maxByOrNull { it.first }?.second

    internal data class Audio(val url: String, val mimeType: String, val bitrate: Long)

    fun audio(root: JSONObject): Audio? {
        if (status(root) != "OK") return null
        return root.optJSONObject("streamingData")?.optJSONArray("adaptiveFormats")
            .objects()
            .mapNotNull { format ->
                val mime = format.string("mimeType")?.substringBefore(';')?.trim()
                val url = format.string("url")
                if (mime !in setOf("audio/mp4", "audio/webm") || url == null || !isHttpsUrl(url)) {
                    null
                } else {
                    Audio(url, checkNotNull(mime), format.optLong("bitrate", 0))
                }
            }
            .maxByOrNull { it.bitrate }
    }

    fun status(root: JSONObject): String? = root.optJSONObject("playabilityStatus")?.string("status")

    fun playabilityError(root: JSONObject): String {
        val status = status(root)
        val reason = root.optJSONObject("playabilityStatus")?.string("reason").orEmpty().lowercase()
        return when {
            status == "LOGIN_REQUIRED" || status == "AGE_CHECK_REQUIRED" ||
                status == "AGE_VERIFICATION_REQUIRED" -> "YouTube requires signing in for this track."
            status == "GEO_RESTRICTED" || "country" in reason || "region" in reason ->
                "This track isn't available in your region."
            status == "LIVE_STREAM_OFFLINE" || status == "UNPLAYABLE" || status == "ERROR" ->
                "YouTube doesn't allow playing this track."
            else -> "YouTube didn't provide a direct audio stream for this track."
        }
    }

    private fun isHttpsUrl(value: String): Boolean {
        val url = runCatching { URI(value) }.getOrNull() ?: return false
        return url.scheme == "https" && !url.host.isNullOrEmpty() && url.userInfo == null
    }

    private fun parseDuration(value: String?): Long? {
        val clock = value?.trim() ?: return null
        if (!clockPattern.matches(clock)) return null
        val parts = clock.split(':').map(String::toLong)
        if (parts.size == 3 && parts[1] > 59) return null
        return parts.fold(0L) { total, part -> total * 60 + part } * 1000
    }

    private fun flexText(columns: JSONArray?, index: Int): JSONObject? =
        columns?.optJSONObject(index)?.optJSONObject("musicResponsiveListItemFlexColumnRenderer")
            ?.optJSONObject("text")

    private fun text(node: JSONObject?): String? = node?.string("simpleText")
        ?: node?.optJSONArray("runs")?.objects()?.joinToString("") { it.string("text").orEmpty() }

    private fun JSONObject.watchId(): String? = optJSONObject("watchEndpoint")?.string("videoId")
    private fun JSONObject.string(key: String): String? = opt(key) as? String

    private fun JSONArray?.objects(): Sequence<JSONObject> = sequence {
        val array = this@objects ?: return@sequence
        for (index in 0 until array.length()) array.optJSONObject(index)?.let { yield(it) }
    }
}
