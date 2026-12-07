package com.musiccli.android.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Slider
import androidx.compose.material3.SliderDefaults
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.media3.common.Player
import coil.compose.AsyncImage
import com.musiccli.android.playback.PlaybackState
import com.musiccli.android.playback.PlayerController
import com.musiccli.android.playback.PlayingTrack
import kotlin.math.roundToInt
import kotlin.math.roundToLong
import kotlinx.coroutines.delay

@Composable
internal fun MiniPlayer(state: PlaybackState, player: PlayerController, openPlayer: () -> Unit) {
    val track = state.current
    Row(
        Modifier.fillMaxWidth().background(TerminalSurface).border(1.dp, TerminalBorder).padding(6.dp),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(
            Modifier.weight(1f).heightIn(min = 48.dp)
                .clickable(role = Role.Button, onClickLabel = "Open player", onClick = openPlayer)
                .padding(start = 4.dp),
            verticalArrangement = Arrangement.Center,
        ) {
            Text(
                track?.title ?: "Nothing playing",
                color = if (track == null) TerminalMuted else TerminalText,
                style = MaterialTheme.typography.bodyMedium, maxLines = 1, overflow = TextOverflow.Ellipsis,
            )
            val detail = when {
                state.error != null -> state.error
                state.buffering -> "Loading audio…"
                track != null -> listOfNotNull(track.source, track.artist.ifBlank { null }).joinToString(" · ")
                !state.connected && state.connectionError == null -> "Connecting player…"
                else -> null
            }
            if (!detail.isNullOrBlank()) {
                Text(
                    detail, color = if (state.error == null) TerminalMuted else TerminalAmber,
                    style = MaterialTheme.typography.bodySmall,
                    maxLines = if (state.error == null) 1 else 3,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
        TerminalButton(
            if (state.showPause) "❚❚" else "▶", player::togglePlay,
            enabled = track != null, description = if (state.showPause) "Pause" else "Play",
        )
        TerminalButton(">|", player::next, enabled = state.canNext, description = "Next track")
    }
}

@Composable
internal fun PlayerScreen(state: PlaybackState, player: PlayerController) {
    val track = state.current
    if (track == null) {
        if (!state.connected && state.connectionError == null) {
            LoadingIndicator("Connecting player…")
        } else if (state.connected) {
            StatusPanel("The queue is empty. Pick a track from the library or YouTube Music.")
        }
        return
    }

    LazyColumn(
        Modifier.fillMaxSize(),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        item {
            Column(
                Modifier.fillMaxWidth().background(TerminalSurface)
                    .border(1.dp, TerminalBorder).padding(12.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                Artwork(track)
                Text(
                    track.title, color = TerminalText, style = MaterialTheme.typography.titleLarge,
                    modifier = Modifier.fillMaxWidth().semantics { heading() },
                )
                val credits = listOfNotNull(track.artist.ifBlank { null }, track.album).joinToString(" · ")
                if (credits.isNotBlank()) {
                    Text(
                        credits, modifier = Modifier.fillMaxWidth(), color = TerminalMuted,
                        style = MaterialTheme.typography.bodyMedium,
                    )
                }
                val format = listOfNotNull(track.source, track.format).joinToString(" · ")
                if (format.isNotEmpty()) {
                    Text(
                        format, modifier = Modifier.align(Alignment.Start).border(1.dp, TerminalCyan)
                            .padding(horizontal = 8.dp, vertical = 4.dp),
                        color = TerminalCyan, style = MaterialTheme.typography.labelSmall,
                    )
                }
                SeekControls(state, player)
                Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    TerminalButton("|<", player::previous, Modifier.weight(1f),
                        enabled = state.canPrevious, description = "Previous track")
                    TerminalButton(if (state.showPause) "❚❚" else "▶", player::togglePlay, Modifier.weight(1f),
                        description = if (state.showPause) "Pause" else "Play")
                    TerminalButton(">|", player::next, Modifier.weight(1f),
                        enabled = state.canNext, description = "Next track")
                }
                Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    val repeat = when (state.repeatMode) {
                        Player.REPEAT_MODE_ONE -> "Track"
                        Player.REPEAT_MODE_ALL -> "Queue"
                        else -> "Off"
                    }
                    TerminalButton(
                        "Repeat · $repeat", player::toggleRepeat, Modifier.weight(1f),
                        color = if (state.repeatMode == Player.REPEAT_MODE_OFF) TerminalMuted else TerminalGreen,
                    )
                    TerminalButton(
                        if (state.shuffle) "Shuffle · On" else "Shuffle · Off",
                        player::toggleShuffle, Modifier.weight(1f),
                        color = if (state.shuffle) TerminalGreen else TerminalMuted,
                    )
                }
            }
        }
        if (state.error != null) {
            item {
                StatusPanel(state.error, TerminalAmber) { TerminalButton("Retry", player::retryTrack) }
            }
        } else if (state.buffering) {
            item { LoadingIndicator("Loading audio…") }
        }
        item {
            Text(
                "Queue · ${state.queue.size}", color = TerminalCyan,
                modifier = Modifier.padding(vertical = 4.dp).semantics { heading() },
                style = MaterialTheme.typography.titleMedium,
            )
        }
        itemsIndexed(state.queue) { index, queued ->
            val active = index == state.currentIndex
            Row(
                Modifier.fillMaxWidth().heightIn(min = 48.dp).background(TerminalSurface)
                    .border(1.dp, if (active) TerminalGreen else TerminalBorder)
                    .clickable(role = Role.Button) { player.playAt(index) }
                    .padding(horizontal = 8.dp, vertical = 6.dp),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                if (active) Text("▶", color = TerminalGreen, style = MaterialTheme.typography.labelSmall)
                Column(Modifier.weight(1f)) {
                    Text(
                        queued.title, color = if (active) TerminalGreen else TerminalText,
                        style = MaterialTheme.typography.bodyMedium, maxLines = 1, overflow = TextOverflow.Ellipsis,
                    )
                    if (queued.artist.isNotBlank()) {
                        Text(
                            queued.artist, color = TerminalMuted, style = MaterialTheme.typography.bodySmall,
                            maxLines = 1, overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
                queued.source?.let {
                    Text(it, color = TerminalCyan, style = MaterialTheme.typography.labelSmall)
                }
            }
        }
    }
}

@Composable
private fun Artwork(track: PlayingTrack) {
    Box(
        Modifier.widthIn(max = 220.dp).fillMaxWidth().aspectRatio(1f)
            .background(TerminalBackground).border(1.dp, TerminalCyan).padding(4.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text("[ ♫ ]", color = TerminalMuted, style = MaterialTheme.typography.headlineSmall)
        AsyncImage(
            model = track.artwork, contentDescription = null, modifier = Modifier.fillMaxSize(),
            contentScale = ContentScale.Crop,
        )
    }
}

@Composable
private fun SeekControls(state: PlaybackState, player: PlayerController) {
    var position by remember { mutableLongStateOf(state.positionMs) }
    var dragging by remember(state.currentIndex, state.current) { mutableStateOf(false) }
    var dragFraction by remember { mutableFloatStateOf(0f) }

    LaunchedEffect(state.currentIndex, state.current, state.playing, state.positionMs) {
        position = state.positionMs
        if (state.playing) {
            while (true) {
                position = player.positionMs()
                delay(250)
            }
        }
    }

    val duration = state.durationMs
    val fraction = if (dragging) dragFraction else if (duration > 0) {
        (position.toDouble() / duration).toFloat().coerceIn(0f, 1f)
    } else {
        0f
    }
    val shownMs = if (dragging) (duration.toDouble() * fraction).roundToLong() else position
    val length = 20
    val completed = (fraction * length).roundToInt()
    Column(Modifier.fillMaxWidth()) {
        Row(
            Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(clockText(shownMs), color = TerminalText, style = MaterialTheme.typography.labelSmall)
            Text(
                "[" + "━".repeat(completed) + "─".repeat(length - completed) + "]",
                color = TerminalCyan, style = MaterialTheme.typography.labelSmall, maxLines = 1,
                overflow = TextOverflow.Clip, modifier = Modifier.padding(horizontal = 4.dp).weight(1f, fill = false),
            )
            Text(
                if (duration > 0) clockText(duration) else "—:—",
                color = TerminalText, style = MaterialTheme.typography.labelSmall,
            )
        }
        Slider(
            value = fraction,
            onValueChange = {
                dragFraction = it
                dragging = true
            },
            onValueChangeFinished = {
                if (dragging) {
                    position = (duration.toDouble() * dragFraction).roundToLong()
                    player.seek(position)
                    dragging = false
                }
            },
            enabled = duration > 0 && state.canSeek,
            colors = SliderDefaults.colors(
                inactiveTrackColor = TerminalBorder,
                disabledInactiveTrackColor = TerminalBorder,
            ),
            modifier = Modifier.fillMaxWidth().semantics { contentDescription = "Playback position" },
        )
    }
}
