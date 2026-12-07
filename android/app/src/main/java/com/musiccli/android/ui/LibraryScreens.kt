package com.musiccli.android.ui

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusManager
import androidx.compose.ui.graphics.RectangleShape
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import coil.compose.AsyncImage
import com.musiccli.android.LibraryState
import com.musiccli.android.MainViewModel
import com.musiccli.android.SearchState
import com.musiccli.android.playback.toQueueTrack

@Composable
internal fun LocalScreen(
    state: LibraryState,
    model: MainViewModel,
    connected: Boolean,
    grantAudio: () -> Unit,
) {
    if (!state.permissionGranted) {
        StatusPanel("Grant audio access to open the local library.", TerminalAmber) {
            TerminalButton("Grant access", grantAudio)
        }
        return
    }

    var choosingFolder by remember { mutableStateOf(false) }
    val tracks = remember(state.tracks, state.query, state.folder) {
        val query = state.query.trim()
        state.tracks.filter { track ->
            (state.folder == null || track.folder == state.folder) &&
                (track.title.contains(query, ignoreCase = true) || track.artist.contains(query, ignoreCase = true) ||
                    track.album?.contains(query, ignoreCase = true) == true)
        }
    }
    val focus = LocalFocusManager.current
    Column(Modifier.fillMaxSize(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        SearchField(state.query, model::setLocalQuery, "Filter tracks", focus)
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            TerminalButton(
                state.folder ?: "All folders",
                { choosingFolder = true },
                modifier = Modifier.weight(1f),
                enabled = state.tracks.isNotEmpty(),
                color = TerminalCyan,
            )
            TerminalButton("Refresh", model::reloadLibrary, enabled = !state.loading)
        }
        when {
            state.loading -> LoadingIndicator("Reading library…")
            state.error != null -> StatusPanel(state.error, TerminalAmber) {
                TerminalButton("Retry", model::reloadLibrary)
            }
            state.tracks.isEmpty() -> StatusPanel("Android hasn't found any audio files yet.")
            tracks.isEmpty() -> StatusPanel("Nothing matches this filter.")
            else -> LazyColumn(
                modifier = Modifier.weight(1f),
                verticalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                itemsIndexed(tracks, key = { _, track -> track.uri.toString() }) { index, track ->
                    TrackRow(
                        track.title, track.artist, track.album, track.artwork, track.durationMs, track.format, connected,
                    ) {
                        focus.clearFocus()
                        model.player.playQueue(tracks.map { it.toQueueTrack() }, index)
                    }
                }
            }
        }
    }

    if (choosingFolder) {
        val folders = remember(state.tracks) { state.tracks.map { it.folder }.distinct().sorted() }
        FolderDialog(folders, state.folder, dismiss = { choosingFolder = false }) {
            model.selectFolder(it)
            choosingFolder = false
        }
    }
}

@Composable
private fun FolderDialog(
    folders: List<String>,
    selected: String?,
    dismiss: () -> Unit,
    select: (String?) -> Unit,
) {
    Dialog(onDismissRequest = dismiss) {
        Column(
            Modifier.fillMaxWidth().background(TerminalSurface)
                .border(1.dp, TerminalBorder).padding(12.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Text("Folders", color = TerminalCyan, style = MaterialTheme.typography.titleMedium)
            LazyColumn(
                Modifier.heightIn(max = 380.dp),
                verticalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                item {
                    TerminalButton(
                        "All folders", { select(null) }, Modifier.fillMaxWidth(),
                        color = if (selected == null) TerminalGreen else TerminalText,
                    )
                }
                items(folders, key = { it }) { folder ->
                    TerminalButton(
                        folder, { select(folder) }, Modifier.fillMaxWidth(),
                        color = if (folder == selected) TerminalGreen else TerminalText,
                    )
                }
            }
        }
    }
}

@Composable
internal fun YouTubeScreen(state: SearchState, model: MainViewModel, connected: Boolean) {
    val focus = LocalFocusManager.current
    val submit = {
        focus.clearFocus()
        model.submitYtmSearch()
    }
    Column(Modifier.fillMaxSize(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Row(
            Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            SearchField(
                state.query, model::setYtmQuery, "Search YouTube Music", focus,
                modifier = Modifier.weight(1f), submit = submit,
            )
            TerminalButton("Search", submit, enabled = state.query.isNotBlank())
        }
        when {
            state.loading -> LoadingIndicator("Searching tracks…")
            state.error != null -> StatusPanel(state.error, TerminalAmber) {
                TerminalButton("Retry", { state.submittedQuery?.let(model::submitYtmSearch) })
            }
            state.submittedQuery == null -> StatusPanel("Enter a track title or artist name.")
            state.tracks.isEmpty() -> StatusPanel("Nothing found.")
            else -> LazyColumn(
                Modifier.weight(1f),
                verticalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                itemsIndexed(state.tracks, key = { _, track -> track.videoId }) { index, track ->
                    TrackRow(
                        track.title, track.artist, track.album, track.thumbnailUrl, track.durationMs, "YTM", connected,
                    ) {
                        focus.clearFocus()
                        model.player.playQueue(state.tracks.map { it.toQueueTrack() }, index)
                    }
                }
            }
        }
    }
}

@Composable
private fun SearchField(
    value: String,
    onChange: (String) -> Unit,
    label: String,
    focus: FocusManager,
    modifier: Modifier = Modifier,
    submit: (() -> Unit)? = null,
) {
    OutlinedTextField(
        value = value,
        onValueChange = onChange,
        modifier = modifier.fillMaxWidth(),
        label = { Text(label, maxLines = 1, overflow = TextOverflow.Ellipsis) },
        shape = RectangleShape,
        singleLine = true,
        keyboardOptions = KeyboardOptions(imeAction = if (submit == null) ImeAction.Done else ImeAction.Search),
        keyboardActions = KeyboardActions(onDone = { focus.clearFocus() }, onSearch = { submit?.invoke() }),
    )
}

@Composable
private fun TrackRow(
    title: String,
    artist: String,
    album: String?,
    artwork: Any?,
    durationMs: Long?,
    marker: String,
    connected: Boolean,
    onSelect: () -> Unit,
) {
    Row(
        Modifier.fillMaxWidth().heightIn(min = 56.dp).background(TerminalSurface)
            .border(1.dp, TerminalBorder).clickable(enabled = connected, role = Role.Button, onClick = onSelect)
            .padding(horizontal = 8.dp, vertical = 6.dp),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Box(Modifier.size(40.dp).border(1.dp, TerminalBorder), contentAlignment = Alignment.Center) {
            Text("♫", color = TerminalMuted, style = MaterialTheme.typography.bodySmall)
            AsyncImage(
                model = artwork, contentDescription = null, modifier = Modifier.fillMaxSize(),
                contentScale = ContentScale.Crop,
            )
        }
        Column(Modifier.weight(1f)) {
            Text(title, color = TerminalText, maxLines = 1, overflow = TextOverflow.Ellipsis,
                style = MaterialTheme.typography.bodyMedium)
            val info = listOfNotNull(artist.ifBlank { null }, album).joinToString(" · ")
            if (info.isNotEmpty()) {
                Text(info, color = TerminalMuted, maxLines = 1, overflow = TextOverflow.Ellipsis,
                    style = MaterialTheme.typography.bodySmall)
            }
        }
        Column(horizontalAlignment = Alignment.End) {
            Text(marker, color = TerminalCyan, style = MaterialTheme.typography.labelSmall)
            if (durationMs != null) {
                Text(clockText(durationMs), color = TerminalMuted, style = MaterialTheme.typography.bodySmall)
            }
        }
    }
}
