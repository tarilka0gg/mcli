@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package com.musiccli.android.playback

import android.app.PendingIntent
import android.content.Intent
import android.net.Uri
import android.os.SystemClock
import android.util.LruCache
import androidx.media3.common.AudioAttributes
import androidx.media3.common.C
import androidx.media3.common.MediaItem
import androidx.media3.common.Player
import androidx.media3.datasource.DefaultDataSource
import androidx.media3.datasource.HttpDataSource
import androidx.media3.datasource.ResolvingDataSource
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.source.DefaultMediaSourceFactory
import androidx.media3.exoplayer.upstream.DefaultLoadErrorHandlingPolicy
import androidx.media3.exoplayer.upstream.LoadErrorHandlingPolicy.LoadErrorInfo
import androidx.media3.session.MediaSession
import androidx.media3.session.MediaSessionService
import com.google.common.util.concurrent.Futures
import com.google.common.util.concurrent.ListenableFuture
import com.musiccli.android.MainActivity
import com.musiccli.android.ytm.YtmClient
import com.musiccli.android.ytm.YtmException
import com.musiccli.android.ytm.YtmParser

class PlaybackService : MediaSessionService() {
    private var session: MediaSession? = null
    private val ytm = YtmClient()
    private data class CachedStream(val uri: Uri, val validUntil: Long)
    private val streams = LruCache<Uri, CachedStream>(24)

    override fun onCreate() {
        super.onCreate()
        val dataSources = ResolvingDataSource.Factory(
            DefaultDataSource.Factory(this),
            ResolvingDataSource.Resolver { spec ->
                if (spec.uri.scheme == QueueTrack.YTM_SCHEME) spec.withUri(resolveStream(spec.uri)) else spec
            },
        )
        val loadPolicy = object : DefaultLoadErrorHandlingPolicy() {
            override fun getRetryDelayMsFor(loadErrorInfo: LoadErrorInfo): Long {
                val error = loadErrorInfo.exception
                if (error is YtmException) return C.TIME_UNSET
                val uri = loadErrorInfo.loadEventInfo.dataSpec.uri
                if (uri.scheme == QueueTrack.YTM_SCHEME &&
                    error is HttpDataSource.InvalidResponseCodeException &&
                    error.responseCode in setOf(403, 410)
                ) {
                    streams.remove(uri)
                }
                return super.getRetryDelayMsFor(loadErrorInfo)
            }
        }
        val player = ExoPlayer.Builder(this)
            .setMediaSourceFactory(DefaultMediaSourceFactory(dataSources).setLoadErrorHandlingPolicy(loadPolicy))
            .setAudioAttributes(
                AudioAttributes.Builder().setUsage(C.USAGE_MEDIA).setContentType(C.AUDIO_CONTENT_TYPE_MUSIC).build(),
                true,
            )
            .setHandleAudioBecomingNoisy(true)
            .setWakeMode(C.WAKE_MODE_NETWORK)
            .build()

        val activity = Intent(this, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP)
            .putExtra(MainActivity.OPEN_PLAYER, true)
        val sessionActivity = PendingIntent.getActivity(this, 0, activity, PendingIntent.FLAG_IMMUTABLE)
        session = MediaSession.Builder(this, player)
            .setSessionActivity(sessionActivity)
            .setCallback(SessionCallback())
            .build()
    }

    private fun resolveStream(uri: Uri): Uri {
        val cached = streams.get(uri)
        if (cached != null && cached.validUntil > SystemClock.elapsedRealtime()) return cached.uri

        val id = uri.lastPathSegment?.takeIf(YtmParser::isVideoId)
            ?: throw YtmException("Invalid YouTube Music track ID.")
        val resolved = Uri.parse(ytm.resolve(id).url)
        // Signed URLs expire. Reuse a URL briefly for range requests, then resolve it again.
        streams.put(uri, CachedStream(resolved, SystemClock.elapsedRealtime() + 120_000L))
        return resolved
    }

    override fun onGetSession(controllerInfo: MediaSession.ControllerInfo): MediaSession? = session

    override fun onDestroy() {
        session?.let {
            it.player.release()
            it.release()
        }
        session = null
        super.onDestroy()
    }

    private inner class SessionCallback : MediaSession.Callback {
        override fun onConnect(
            session: MediaSession,
            controller: MediaSession.ControllerInfo,
        ): MediaSession.ConnectionResult {
            val result = MediaSession.ConnectionResult.AcceptedResultBuilder(session)
            if (controller.packageName != packageName) {
                val commands = MediaSession.ConnectionResult.DEFAULT_PLAYER_COMMANDS.buildUpon()
                    .remove(Player.COMMAND_SET_MEDIA_ITEM)
                    .remove(Player.COMMAND_CHANGE_MEDIA_ITEMS)
                    .build()
                result.setAvailablePlayerCommands(commands)
            }
            return result.build()
        }

        override fun onAddMediaItems(
            mediaSession: MediaSession,
            controller: MediaSession.ControllerInfo,
            mediaItems: List<MediaItem>,
        ): ListenableFuture<List<MediaItem>> {
            if (controller.packageName != packageName) {
                return Futures.immediateFailedFuture(SecurityException("Only music-cli can load tracks."))
            }
            val playable = mediaItems.map { item ->
                val uri = item.requestMetadata.mediaUri
                if (uri == null) {
                    return Futures.immediateFailedFuture(IllegalArgumentException("Track URI is missing."))
                }
                item.buildUpon().setUri(uri).build()
            }
            return Futures.immediateFuture(playable)
        }
    }
}
