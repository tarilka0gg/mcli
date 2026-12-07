@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package com.musiccli.android.playback

import android.content.ComponentName
import android.content.Context
import android.net.Uri
import androidx.media3.common.MediaItem
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.common.util.Util
import androidx.media3.session.MediaController
import androidx.media3.session.SessionToken
import com.google.common.util.concurrent.ListenableFuture
import com.musiccli.android.ytm.YtmException
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.guava.await
import kotlinx.coroutines.launch

internal data class PlayingTrack(
    val title: String,
    val artist: String,
    val album: String?,
    val artwork: Uri?,
    val source: String?,
    val format: String?,
)

internal data class PlaybackState(
    val connected: Boolean = false,
    val connectionError: String? = null,
    val error: String? = null,
    val queue: List<PlayingTrack> = emptyList(),
    val currentIndex: Int = 0,
    val playing: Boolean = false,
    val showPause: Boolean = false,
    val buffering: Boolean = false,
    val canSeek: Boolean = false,
    val canPrevious: Boolean = false,
    val canNext: Boolean = false,
    val positionMs: Long = 0,
    val durationMs: Long = 0,
    val shuffle: Boolean = false,
    val repeatMode: Int = Player.REPEAT_MODE_OFF,
) {
    val current: PlayingTrack? get() = queue.getOrNull(currentIndex)
}

internal class PlayerController(context: Context, private val scope: CoroutineScope) : AutoCloseable {
    private val appContext = context.applicationContext
    private val token = SessionToken(appContext, ComponentName(appContext, PlaybackService::class.java))
    private var pending: ListenableFuture<MediaController>? = null
    private var controller: MediaController? = null
    private val mutableState = MutableStateFlow(PlaybackState())
    val state = mutableState.asStateFlow()

    private val listener = object : Player.Listener {
        override fun onEvents(player: Player, events: Player.Events) {
            refreshQueueAndPlayback(events.contains(Player.EVENT_TIMELINE_CHANGED))
        }
    }

    init {
        connect()
    }

    fun connect() {
        if (pending != null) return
        mutableState.value = PlaybackState()
        val future = MediaController.Builder(appContext, token)
            .setListener(object : MediaController.Listener {
                override fun onDisconnected(mediaController: MediaController) {
                    if (controller === mediaController) {
                        mediaController.removeListener(listener)
                        pending = null
                        controller = null
                        mutableState.value = PlaybackState(connectionError = "Lost connection to the player.")
                    }
                }
            })
            .buildAsync()
        pending = future
        scope.launch {
            try {
                val connected = future.await()
                if (pending !== future) return@launch
                controller = connected
                connected.addListener(listener)
                refreshQueueAndPlayback(refreshQueue = true)
            } catch (e: CancellationException) {
                throw e
            } catch (_: Exception) {
                if (pending === future) {
                    pending = null
                    mutableState.value = PlaybackState(connectionError = "Couldn't connect to the player.")
                }
            }
        }
    }

    fun playQueue(tracks: List<QueueTrack>, startIndex: Int) {
        if (startIndex !in tracks.indices) return
        controller?.apply {
            setMediaItems(tracks.map(QueueTrack::toMediaItem), startIndex, 0)
            prepare()
            play()
        }
    }

    fun playAt(index: Int) {
        controller?.apply {
            if (index !in 0 until mediaItemCount) return
            seekToDefaultPosition(index)
            if (playbackState == Player.STATE_IDLE) prepare()
            play()
        }
    }

    fun togglePlay() {
        controller?.let { Util.handlePlayPauseButtonAction(it) }
    }

    fun retryTrack() {
        controller?.apply {
            prepare()
            play()
        }
    }

    fun seek(positionMs: Long) {
        controller?.apply {
            if (isCommandAvailable(Player.COMMAND_SEEK_IN_CURRENT_MEDIA_ITEM)) seekTo(positionMs)
        }
    }

    fun previous() {
        controller?.apply {
            if (isCommandAvailable(Player.COMMAND_SEEK_TO_PREVIOUS)) seekToPrevious()
        }
    }

    fun next() {
        controller?.apply {
            if (isCommandAvailable(Player.COMMAND_SEEK_TO_NEXT_MEDIA_ITEM)) seekToNextMediaItem()
        }
    }

    fun toggleShuffle() {
        controller?.apply { shuffleModeEnabled = !shuffleModeEnabled }
    }

    fun toggleRepeat() {
        controller?.apply {
            repeatMode = when (repeatMode) {
                Player.REPEAT_MODE_OFF -> Player.REPEAT_MODE_ALL
                Player.REPEAT_MODE_ALL -> Player.REPEAT_MODE_ONE
                else -> Player.REPEAT_MODE_OFF
            }
        }
    }

    fun positionMs(): Long = controller?.currentPosition?.coerceAtLeast(0) ?: 0

    private fun refreshQueueAndPlayback(refreshQueue: Boolean) {
        val player = controller ?: return
        val queue = if (refreshQueue && player.isCommandAvailable(Player.COMMAND_GET_TIMELINE)) {
            List(player.mediaItemCount) { index -> player.getMediaItemAt(index).toPlayingTrack() }
        } else {
            mutableState.value.queue
        }
        mutableState.value = PlaybackState(
            connected = true,
            error = player.playerError?.let(::errorText),
            queue = queue,
            currentIndex = player.currentMediaItemIndex,
            playing = player.isPlaying,
            showPause = player.playWhenReady && player.playbackState in Player.STATE_BUFFERING..Player.STATE_READY,
            buffering = player.playbackState == Player.STATE_BUFFERING,
            canPrevious = player.isCommandAvailable(Player.COMMAND_SEEK_TO_PREVIOUS) && queue.isNotEmpty(),
            canNext = player.isCommandAvailable(Player.COMMAND_SEEK_TO_NEXT_MEDIA_ITEM),
            canSeek = player.isCommandAvailable(Player.COMMAND_SEEK_IN_CURRENT_MEDIA_ITEM),
            positionMs = player.currentPosition.coerceAtLeast(0),
            durationMs = player.duration.takeIf { it > 0 }
                ?: player.currentMediaItem?.mediaMetadata?.durationMs ?: 0,
            shuffle = player.shuffleModeEnabled,
            repeatMode = player.repeatMode,
        )
    }

    private fun MediaItem.toPlayingTrack(): PlayingTrack = PlayingTrack(
        title = mediaMetadata.title?.toString() ?: "Untitled",
        artist = mediaMetadata.artist?.toString().orEmpty(),
        album = mediaMetadata.albumTitle?.toString(),
        artwork = mediaMetadata.artworkUri,
        source = mediaMetadata.extras?.getString(QueueTrack.SOURCE_KEY),
        format = mediaMetadata.extras?.getString(QueueTrack.FORMAT_KEY),
    )

    private fun errorText(error: PlaybackException): String {
        generateSequence(error.cause) { it.cause }
            .filterIsInstance<YtmException>()
            .firstOrNull()?.message?.let { return it }

        return when (error.errorCode) {
            PlaybackException.ERROR_CODE_IO_NO_PERMISSION -> "No access to the audio file."
            PlaybackException.ERROR_CODE_IO_FILE_NOT_FOUND -> "Audio file not found."
            PlaybackException.ERROR_CODE_IO_BAD_HTTP_STATUS -> "YouTube rejected the audio download. Try again."
            PlaybackException.ERROR_CODE_IO_NETWORK_CONNECTION_FAILED,
            PlaybackException.ERROR_CODE_IO_NETWORK_CONNECTION_TIMEOUT -> "The stream was interrupted. Check your connection."
            else -> "Couldn't play the track."
        }
    }

    override fun close() {
        controller?.removeListener(listener)
        controller = null
        pending?.let(MediaController::releaseFuture)
        pending = null
    }
}
