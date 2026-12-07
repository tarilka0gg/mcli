package com.musiccli.android.ytm

import java.io.IOException
import java.util.concurrent.TimeUnit
import kotlin.coroutines.resumeWithException
import kotlinx.coroutines.suspendCancellableCoroutine
import okhttp3.Call
import okhttp3.Callback
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import okhttp3.Response
import org.json.JSONException
import org.json.JSONObject

internal class YtmException @JvmOverloads constructor(message: String, cause: Throwable? = null) :
    IOException(message, cause)

internal class YtmClient {
    private data class Client(
        val name: String,
        val number: String,
        val version: String,
        val userAgent: String,
        val device: Map<String, Any> = emptyMap(),
    )

    suspend fun search(query: String): List<YtmTrack> {
        val call = request(
            MUSIC_ORIGIN, "search", webRemix,
            JSONObject().put("query", query).put("params", "EgWKAQIIAWoKEAkQChAFEAMQBA%3D%3D"),
        )
        return suspendCancellableCoroutine { continuation ->
            continuation.invokeOnCancellation { call.cancel() }
            call.enqueue(object : Callback {
                override fun onFailure(call: Call, e: IOException) {
                    continuation.resumeWithException(networkError(e))
                }

                override fun onResponse(call: Call, response: Response) {
                    val result = runCatching { YtmParser.searchResults(read(response)) }
                    continuation.resumeWith(result)
                }
            })
        }
    }

    // Media3 calls this on its loading thread when it opens or seeks in a stream.
    fun resolve(videoId: String): YtmParser.Audio {
        if (!YtmParser.isVideoId(videoId)) throw YtmException("Invalid YouTube Music track ID.")
        var playbackError: YtmException? = null
        var requestError: IOException? = null
        for (client in playerClients) {
            val root = try {
                request(
                    "https://www.youtube.com", "player", client, JSONObject().put("videoId", videoId),
                ).execute().let(::read)
            } catch (e: IOException) {
                requestError = networkError(e)
                continue
            }
            YtmParser.audio(root)?.let { return it }
            val status = YtmParser.status(root)
            if (playbackError == null || (status != null && status != "OK")) {
                playbackError = YtmException(YtmParser.playabilityError(root))
            }
        }
        throw playbackError ?: requestError ?: YtmException("YouTube Music is unavailable right now.")
    }

    private fun request(origin: String, endpoint: String, client: Client, body: JSONObject): Call {
        val context = JSONObject(client.device)
            .put("clientName", client.name)
            .put("clientVersion", client.version)
            .put("hl", "en")
        body.put("context", JSONObject().put("client", context))

        return http.newCall(
            Request.Builder()
                .url("$origin/youtubei/v1/$endpoint?prettyPrint=false")
                .header("Origin", origin)
                .header("User-Agent", client.userAgent)
                .header("X-YouTube-Client-Name", client.number)
                .header("X-YouTube-Client-Version", client.version)
                .post(body.toString().toRequestBody(json))
                .build(),
        )
    }

    private fun read(response: Response): JSONObject = response.use {
        if (!it.isSuccessful) {
            val message = when (it.code) {
                401 -> "YouTube Music requires signing in."
                403 -> "YouTube Music restricted access (HTTP 403)."
                429 -> "YouTube Music rate-limited requests. Try again later."
                else -> "YouTube Music responded with HTTP error ${it.code}."
            }
            throw YtmException(message)
        }

        val source = it.body?.source() ?: throw YtmException("YouTube Music returned an empty response.")
        if (source.request(8L * 1024 * 1024 + 1)) {
            throw YtmException("The YouTube Music response is too large.")
        }
        try {
            val root = JSONObject(source.readUtf8())
            if (root.has("error")) throw YtmException("YouTube Music rejected the request.")
            root
        } catch (e: JSONException) {
            throw YtmException("YouTube Music returned an unrecognized response.", e)
        }
    }

    private fun networkError(error: IOException): IOException =
        error as? YtmException ?: YtmException("Couldn't reach YouTube Music. Check your connection.", error)

    companion object {
        private const val MUSIC_ORIGIN = "https://music.youtube.com"
        private val json = "application/json; charset=utf-8".toMediaType()
        private val http = OkHttpClient.Builder()
            .callTimeout(10, TimeUnit.SECONDS)
            .followRedirects(false)
            .build()

        private val webRemix = Client("WEB_REMIX", "67", "1.20261125.01.00", "Mozilla/5.0")
        private val playerClients = listOf(
            Client(
                "ANDROID_VR", "28", "1.65.10",
                "com.google.android.apps.youtube.vr.oculus/1.65.10 (Linux; U; Android 12L; eureka-user Build/SQ3A.220605.009.A1) gzip",
                mapOf(
                    "deviceMake" to "Oculus", "deviceModel" to "Quest 3",
                    "androidSdkVersion" to 32, "osName" to "Android", "osVersion" to "12L",
                ),
            ),
            Client(
                "ANDROID_MUSIC", "21", "7.27.52",
                "com.google.android.apps.youtube.music/7.27.52 (Linux; U; Android 14) gzip",
                mapOf("androidSdkVersion" to 34, "osName" to "Android", "osVersion" to "14"),
            ),
        )
    }
}
