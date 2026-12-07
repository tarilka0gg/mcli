package com.musiccli.android.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.RectangleShape
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.musiccli.android.BuildConfig
import com.musiccli.android.LibraryState
import com.musiccli.android.MainViewModel
import com.musiccli.android.SearchState
import com.musiccli.android.UiTab
import com.musiccli.android.playback.PlaybackState
import java.util.Locale

@Composable
internal fun MusicCliApp(
    model: MainViewModel,
    tab: UiTab,
    library: LibraryState,
    ytm: SearchState,
    playback: PlaybackState,
    grantAudio: () -> Unit,
    askNotifications: Boolean,
    grantNotifications: () -> Unit,
    dismissNotifications: () -> Unit,
) {
    Column(
        modifier = Modifier.fillMaxSize().background(TerminalBackground)
            .safeDrawingPadding().imePadding().padding(horizontal = 12.dp, vertical = 8.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Text(
            text = "┌─ music-cli v${BuildConfig.VERSION_NAME} ─────┐",
            modifier = Modifier.fillMaxWidth().background(TerminalSurface)
                .border(1.dp, TerminalBorder).padding(horizontal = 10.dp, vertical = 8.dp)
                .semantics { heading() },
            color = TerminalGreen,
            style = MaterialTheme.typography.titleMedium,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
        Row(
            modifier = Modifier.fillMaxWidth().selectableGroup(),
            horizontalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            TerminalTab("[1] LOCAL", tab == UiTab.Local) { model.selectTab(UiTab.Local) }
            TerminalTab("[2] YT MUSIC", tab == UiTab.YouTube) { model.selectTab(UiTab.YouTube) }
            TerminalTab("[3] PLAYER", tab == UiTab.Player) { model.selectTab(UiTab.Player) }
        }

        if (askNotifications) {
            StatusPanel("Allow player notifications.", TerminalMuted) {
                TerminalButton("Allow", grantNotifications)
                TerminalButton("Later", dismissNotifications, color = TerminalMuted)
            }
        }
        if (playback.connectionError != null) {
            StatusPanel(playback.connectionError, TerminalAmber) {
                TerminalButton("Reconnect", model.player::connect)
            }
        }

        Box(Modifier.weight(1f).fillMaxWidth()) {
            when (tab) {
                UiTab.Local -> LocalScreen(library, model, playback.connected, grantAudio)
                UiTab.YouTube -> YouTubeScreen(ytm, model, playback.connected)
                UiTab.Player -> PlayerScreen(playback, model.player)
            }
        }
        if (tab != UiTab.Player) {
            MiniPlayer(playback, model.player) { model.selectTab(UiTab.Player) }
        }
    }
}

@Composable
private fun RowScope.TerminalTab(text: String, selected: Boolean, onClick: () -> Unit) {
    Box(
        modifier = Modifier.weight(1f).heightIn(min = 48.dp)
            .background(if (selected) TerminalSurface else TerminalBackground)
            .border(1.dp, if (selected) TerminalGreen else TerminalBorder)
            .selectable(selected, role = Role.Tab, onClick = onClick)
            .padding(horizontal = 2.dp, vertical = 6.dp),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            text, color = if (selected) TerminalGreen else TerminalMuted,
            textAlign = TextAlign.Center, style = MaterialTheme.typography.labelSmall,
        )
    }
}

@Composable
internal fun TerminalButton(
    text: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    color: Color = TerminalGreen,
    description: String? = null,
) {
    TextButton(
        onClick = onClick,
        modifier = modifier.then(
            if (description == null) Modifier else Modifier.semantics { contentDescription = description },
        ),
        enabled = enabled,
        shape = RectangleShape,
        border = BorderStroke(1.dp, if (enabled) TerminalBorder else TerminalSurface),
        colors = ButtonDefaults.textButtonColors(
            contentColor = color, disabledContentColor = TerminalMuted.copy(alpha = 0.6f),
        ),
    ) {
        Text(text, textAlign = TextAlign.Center, style = MaterialTheme.typography.labelMedium)
    }
}

@Composable
internal fun StatusPanel(
    message: String,
    color: Color = TerminalMuted,
    actions: (@Composable RowScope.() -> Unit)? = null,
) {
    Column(
        Modifier.fillMaxWidth().background(TerminalSurface)
            .border(1.dp, TerminalBorder).padding(horizontal = 10.dp, vertical = 8.dp),
    ) {
        Text(message, color = color, style = MaterialTheme.typography.bodyMedium)
        if (actions != null) {
            Row(
                Modifier.padding(top = 4.dp),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                content = actions,
            )
        }
    }
}

@Composable
internal fun LoadingIndicator(text: String) {
    Row(
        Modifier.padding(12.dp),
        horizontalArrangement = Arrangement.spacedBy(12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        CircularProgressIndicator(modifier = Modifier.size(24.dp), strokeWidth = 2.dp)
        Text(text, color = TerminalCyan, style = MaterialTheme.typography.bodyMedium)
    }
}

internal fun clockText(durationMs: Long): String {
    val seconds = durationMs.coerceAtLeast(0) / 1000
    return if (seconds >= 3600) {
        String.format(Locale.ROOT, "%d:%02d:%02d", seconds / 3600, seconds / 60 % 60, seconds % 60)
    } else {
        String.format(Locale.ROOT, "%d:%02d", seconds / 60, seconds % 60)
    }
}
