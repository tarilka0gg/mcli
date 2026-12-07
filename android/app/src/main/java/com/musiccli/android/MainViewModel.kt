package com.musiccli.android

import android.app.Application
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import com.musiccli.android.library.LocalLibraryRepository
import com.musiccli.android.library.LocalTrack
import com.musiccli.android.playback.PlayerController
import com.musiccli.android.ytm.YtmClient
import com.musiccli.android.ytm.YtmException
import com.musiccli.android.ytm.YtmTrack
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

internal enum class UiTab { Local, YouTube, Player }

internal data class LibraryState(
    val permissionGranted: Boolean = false,
    val query: String = "",
    val folder: String? = null,
    val tracks: List<LocalTrack> = emptyList(),
    val loading: Boolean = false,
    val error: String? = null,
)

internal data class SearchState(
    val query: String = "",
    val submittedQuery: String? = null,
    val tracks: List<YtmTrack> = emptyList(),
    val loading: Boolean = false,
    val error: String? = null,
)

internal class MainViewModel(application: Application) : AndroidViewModel(application) {
    private val repository = LocalLibraryRepository(application)
    private val ytm = YtmClient()
    private var scanJob: Job? = null
    private var searchJob: Job? = null

    private val selectedTab = MutableStateFlow(UiTab.Local)
    val tab = selectedTab.asStateFlow()
    private val library = MutableStateFlow(LibraryState())
    val localState = library.asStateFlow()
    private val search = MutableStateFlow(SearchState())
    val ytmState = search.asStateFlow()
    val player = PlayerController(application, viewModelScope)

    fun selectTab(tab: UiTab) {
        selectedTab.value = tab
    }

    fun setAudioPermission(granted: Boolean) {
        if (library.value.permissionGranted == granted) return
        if (granted) {
            library.update { it.copy(permissionGranted = true) }
            reloadLibrary()
        } else {
            scanJob?.cancel()
            library.value = LibraryState()
        }
    }

    fun reloadLibrary() {
        if (!library.value.permissionGranted) return
        scanJob?.cancel()
        library.update { it.copy(loading = true, error = null) }
        scanJob = viewModelScope.launch {
            try {
                val tracks = repository.scan()
                library.update { state ->
                    val folder = state.folder?.takeIf { folder -> tracks.any { it.folder == folder } }
                    state.copy(tracks = tracks, folder = folder, loading = false)
                }
            } catch (e: CancellationException) {
                throw e
            } catch (_: Exception) {
                library.update {
                    it.copy(loading = false, error = "Couldn't read the media library. Check audio access.")
                }
            }
        }
    }

    fun setLocalQuery(query: String) {
        library.update { it.copy(query = query) }
    }

    fun selectFolder(folder: String?) {
        library.update { it.copy(folder = folder) }
    }

    fun setYtmQuery(query: String) {
        search.update { it.copy(query = query) }
    }

    fun submitYtmSearch(query: String = search.value.query) {
        val term = query.trim()
        if (term.isEmpty()) return
        searchJob?.cancel()
        search.update { it.copy(submittedQuery = term, loading = true, tracks = emptyList(), error = null) }
        searchJob = viewModelScope.launch {
            try {
                val tracks = ytm.search(term)
                search.update { it.copy(loading = false, tracks = tracks) }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                val message = (e as? YtmException)?.message
                    ?: "Couldn't load results. Check your connection."
                search.update { it.copy(loading = false, error = message) }
            }
        }
    }

    override fun onCleared() {
        player.close()
        super.onCleared()
    }
}
