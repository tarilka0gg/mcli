use super::App;
use crate::core::audio::decode::DecodeError;
use crate::core::queue::{
    QueueEntry, QueueEntryId, QueueSource, QueueTransition, RadioContinuation, ResolveKey,
};
use crate::core::stream::http_source::HttpOpenOptions;
use crate::core::stream::youtube::{CancelOnDrop, ResolveRequest, ResolveResponse, ResolvedSource};
use crate::core::types::*;
use std::time::{Duration, Instant, SystemTime};

const PREFETCH_TTL: Duration = Duration::from_secs(120);

#[derive(Clone, Copy)]
pub(super) struct OpenIntent {
    pub(super) autoplay: bool,
    pub(super) resume_ms: Option<u64>,
}

#[derive(Default)]
pub(super) struct Transport {
    active_open: Option<(RequestId, QueueEntryId)>,
    opened_entry: Option<QueueEntryId>,
    resolving: Option<(ResolveKey, OpenIntent)>,
    prefetch: Option<ResolveKey>,
    prefetched: Option<(ResolveKey, ResolvedSource, Instant)>,
    primed: Option<QueueTransition>,
    retried: bool,
    pending_seek: Option<RequestId>,
    resolve_cancel: Option<CancelOnDrop>,
    prefetch_cancel: Option<CancelOnDrop>,
    open_cancel: Option<CancelOnDrop>,
    opening_source: Option<ResolvedSource>,
    pause_requested: Option<bool>,
}

impl App {
    pub(super) fn discard_ytm_playback(&mut self) {
        if self
            .queue
            .current()
            .is_some_and(|entry| matches!(entry.source, QueueSource::Ytm(_)))
        {
            self.revoke_prime();
            self.queue.replace(Vec::new(), 0, false);
            self.queue.is_mix = false;
            self.audio.set_queue_revision(self.queue.revision);
            self.transport = Transport::default();
            self.pending_stream_meta = None;
            self.stream_now_playing = None;
            self.lyrics = crate::core::lyrics::LyricsState::Idle;
            self.loaded_lyrics_track = None;
            self.loaded_art_track = None;
            self.cover = crate::core::art::CoverRenderer::new();
            self.graphics.invalidate();
            let _ = self.audio.cmd_tx.send(AudioCommand::Stop);
        }
    }

    pub(super) fn start_local_queue(&mut self, order: Vec<TrackId>, start: usize, ordered: bool) {
        let entries = order
            .into_iter()
            .map(|id| (id, QueueSource::Local))
            .collect();
        self.start_queue(entries, start, ordered, None, false);
    }

    pub(super) fn start_queue(
        &mut self,
        entries: Vec<(TrackId, QueueSource)>,
        start: usize,
        ordered: bool,
        continuation: Option<RadioContinuation>,
        mix: bool,
    ) {
        if start >= entries.len() {
            return;
        }
        self.revoke_prime();
        self.queue
            .replace(entries, start, self.config.shuffle && !ordered);
        self.queue.continuation = continuation;
        self.queue.is_mix = mix;
        self.ytm.reset_mix();
        self.audio.set_queue_revision(self.queue.revision);
        self.open_current(None);
    }

    fn send_prime(&self, playable: Option<Playable>, transition: Option<QueueTransition>) {
        let _ = self.audio.cmd_tx.send(AudioCommand::PrimeNext {
            playable,
            transition,
        });
    }

    pub(super) fn send_playable(
        &mut self,
        entry: &QueueEntry,
        playable: Playable,
        intent: OpenIntent,
    ) {
        let request_id = self.alloc_req();
        self.transport.active_open = Some((request_id, entry.id));
        self.transport.pause_requested = (!intent.autoplay).then_some(true);
        let _ = self.audio.cmd_tx.send(AudioCommand::Open {
            playable,
            autoplay: intent.autoplay,
            resume_ms: intent.resume_ms,
            request_id,
            stream_open: self
                .transport
                .open_cancel
                .as_ref()
                .map(|cancel| HttpOpenOptions {
                    cancel: cancel.flag(),
                    retry_initial_403: self.transport.opening_source.as_ref().is_some_and(
                        |source| source.fetched_at.elapsed() < Duration::from_secs(60),
                    ),
                }),
        });
    }

    fn open_current(&mut self, prepared: Option<ResolvedSource>) {
        self.transport = Transport::default();
        let Some(entry) = self.queue.current().cloned() else {
            return;
        };
        self.save_played(&entry.source);
        self.pending_stream_meta = None;
        let intent = OpenIntent {
            autoplay: true,
            resume_ms: None,
        };
        match &entry.source {
            QueueSource::Local | QueueSource::ImportedLocal(_) => {
                self.select_track_in_list(entry.track_id);
                if let Some(playable) = self.queued_local(&entry).map(Playable::from) {
                    self.send_playable(&entry, playable, intent);
                }
            }
            QueueSource::Ytm(_) => {
                self.ytm.playback_error = None;
                if let Some(resolved) = prepared {
                    self.open_resolved(&entry, resolved, intent);
                } else {
                    self.resolve_current(&entry, intent);
                }
            }
            QueueSource::SoundCloud(item) => {
                self.resolve_sc_current(entry.id, item, intent);
            }
        }
        self.prefetch_mix();
    }

    fn save_played(&self, source: &QueueSource) {
        use crate::core::autosave::SaveJob;
        if !self.config.auto_save_played {
            return;
        }
        let root = self.save_root();
        let job = match source {
            QueueSource::Ytm(item) => SaveJob::PlayedYtm {
                item: item.clone(),
                session: self.ytm.account.session.clone(),
                root,
            },
            QueueSource::SoundCloud(item) => SaveJob::PlayedSc {
                item: item.clone(),
                root,
            },
            _ => return,
        };
        let _ = self.savers.played.send(job);
    }

    fn queued_local<'a>(&'a self, entry: &'a QueueEntry) -> Option<&'a TrackMeta> {
        match &entry.source {
            QueueSource::Local => self.local_track(entry.track_id),
            QueueSource::ImportedLocal(meta) => Some(meta),
            _ => None,
        }
    }

    fn resolve_key(&mut self, entry_id: QueueEntryId) -> ResolveKey {
        ResolveKey {
            request_id: self.alloc_req(),
            entry_id,
            queue_revision: self.queue.revision,
            session_generation: self.ytm.session_generation,
        }
    }

    fn resolve_current(&mut self, entry: &QueueEntry, intent: OpenIntent) {
        let QueueSource::Ytm(item) = &entry.source else {
            return;
        };
        let force_refresh = self.transport.retried;
        if !force_refresh {
            if self.ytm.account.session.cookies().is_none()
                && let Some(resolved) = self.ytm.resolved_cache.get(&item.id, SystemTime::now())
            {
                self.transport.resolving = None;
                self.open_resolved(entry, resolved, intent);
                return;
            }
            self.set_status(format!("Загрузка потока: {}…", item.title));
        }
        let key = self.resolve_key(entry.id);
        let cancel = CancelOnDrop::default();
        let flag = cancel.flag();
        self.transport.resolve_cancel = Some(cancel);
        self.transport.open_cancel = None;
        self.transport.active_open = None;
        self.transport.resolving = Some((key, intent));
        if self
            .resolve_tx
            .try_send(ResolveRequest {
                session: self.ytm.account.session.clone(),
                key,
                item: item.clone(),
                force_refresh,
                cancel: flag,
            })
            .is_err()
        {
            self.transport.resolving = None;
            self.transport.resolve_cancel = None;
            self.playback_error("Resolver YouTube занят. Повтори запуск трека");
        }
    }

    fn open_resolved(&mut self, entry: &QueueEntry, resolved: ResolvedSource, intent: OpenIntent) {
        self.transport.opening_source = Some(resolved.clone());
        self.transport.open_cancel = Some(CancelOnDrop::default());
        let ResolvedSource {
            item,
            source,
            duration_ms,
            ..
        } = resolved;
        let container = match &source {
            TrackSource::HttpVod { ext, .. } => ext.clone(),
            _ => String::new(),
        };
        let meta = TrackMeta {
            id: entry.track_id,
            source,
            file_name: item.title.clone(),
            title: item.title,
            artist: item.artist,
            album: "YouTube Music".into(),
            year: None,
            album_artist: None,
            track_number: None,
            disc_number: None,
            duration_ms,
            container,
            codec: String::new(),
            sample_rate: None,
            channels: None,
            bit_depth: None,
            bitrate_kbps: None,
            file_size: 0,
            mtime_secs: 0,
            first_seen_secs: 0,
            search_haystack: String::new(),
        };
        let playable = Playable::from(&meta);
        self.pending_stream_meta = Some(meta);
        self.send_playable(entry, playable, intent);
    }

    pub(super) fn handle_resolve(&mut self, response: ResolveResponse) {
        let key = response.key;
        if key.queue_revision != self.queue.revision
            || key.session_generation != self.ytm.session_generation
        {
            return;
        }
        if let Some((_, intent)) = self
            .transport
            .resolving
            .filter(|(pending, _)| *pending == key)
        {
            let Some(entry) = self
                .queue
                .current()
                .filter(|entry| entry.id == key.entry_id)
                .cloned()
            else {
                return;
            };
            self.transport.resolving = None;
            self.transport.resolve_cancel = None;
            match response.result {
                Ok(resolved) => self.open_resolved(&entry, resolved, intent),
                Err(message) => self.playback_error(&message),
            }
        } else if self.transport.prefetch == Some(key) {
            self.transport.prefetch = None;
            self.transport.prefetch_cancel = None;
            if self
                .queue
                .next(self.config.repeat, true)
                .and_then(|pos| self.queue.entry(pos))
                .map(|entry| entry.id)
                == Some(key.entry_id)
                && let Ok(resolved) = response.result
            {
                self.transport.prefetched = Some((key, resolved, Instant::now()));
            }
        }
    }

    fn playback_error(&mut self, message: &str) {
        self.ytm.playback_error = Some(crate::core::diagnostics::redact(message));
        self.set_status(message);
    }

    fn current_audio_request(&self, request_id: RequestId) -> bool {
        self.queue
            .current()
            .is_some_and(|entry| self.transport.active_open == Some((request_id, entry.id)))
    }

    pub(super) fn refresh_prefetch_near_eof(&mut self) {
        if self
            .transport
            .prefetched
            .as_ref()
            .is_some_and(|(_, resolved, time)| {
                time.elapsed() >= PREFETCH_TTL || !resolved.url_is_fresh()
            })
            && self.snapshot.state == TransportState::Playing
            && self.snapshot.duration_ms.is_some_and(|duration| {
                duration.saturating_sub(self.snapshot.position_ms) <= 20_000
            })
        {
            self.transport.prefetched = None;
            self.prime_next_track();
        }
    }

    pub(super) fn play_or_restart_queue(&mut self) {
        if self.transport.resolving.is_some() {
            return;
        }
        if self.queue.current().is_some() {
            self.revoke_prime();
            self.queue.revision += 1;
            self.open_current(None);
        } else {
            self.play_current_tab_selection();
        }
    }

    pub(super) fn handle_opened(&mut self, request_id: RequestId) {
        if self.current_audio_request(request_id) {
            self.transport.opened_entry = self.transport.active_open.map(|(_, entry)| entry);
            self.transport.open_cancel = None;
            if let Some(resolved) = self.transport.opening_source.take()
                && self.ytm.account.session.cookies().is_none()
            {
                self.ytm.resolved_cache.insert(&resolved, SystemTime::now());
            }
            if let Some(meta) = self.pending_stream_meta.take() {
                self.stream_now_playing = Some(meta);
            }
            self.prime_next_track();
        }
    }

    pub fn ytm_audio_waiting(&self) -> bool {
        self.transport.opening_source.is_some()
    }

    pub(super) fn handle_source_failed(
        &mut self,
        error: DecodeError,
        request_id: RequestId,
        track_id: TrackId,
        position_ms: u64,
        autoplay: bool,
    ) {
        if !self.current_audio_request(request_id) {
            return;
        }
        let Some(entry) = self
            .queue
            .current()
            .filter(|entry| entry.track_id == track_id)
            .cloned()
        else {
            return;
        };
        if !matches!(entry.source, QueueSource::Ytm(_)) {
            if self.transport.opened_entry.is_none() {
                self.transport.active_open = None;
                self.transport.pause_requested = None;
                self.pending_stream_meta = None;
            }
            self.set_status(error.to_string());
            return;
        }
        self.transport.open_cancel = None;
        self.transport.pending_seek = None;
        let opening = self.transport.opening_source.take();
        if let DecodeError::Http(kind) = &error
            && kind.rejects_url()
        {
            if let Some(source) = opening
                .as_ref()
                .map(|resolved| &resolved.source)
                .or_else(|| self.stream_now_playing.as_ref().map(|meta| &meta.source))
                && let QueueSource::Ytm(item) = &entry.source
            {
                self.ytm.resolved_cache.invalidate(&item.id, source);
            }
            self.transport.prefetch = None;
            self.transport.prefetch_cancel = None;
            self.transport.prefetched = None;
        }
        if self.transport.retried
            || !matches!(&error, DecodeError::Http(kind) if kind.needs_refresh())
        {
            self.transport.active_open = None;
            self.transport.pause_requested = None;
            self.playback_error(&error.to_string());
            return;
        }
        self.transport.retried = true;
        self.set_status("Обновляю ссылку на аудио…");
        self.resolve_current(
            &entry,
            OpenIntent {
                autoplay,
                resume_ms: Some(position_ms),
            },
        );
    }

    pub(super) fn prime_next_track(&mut self) {
        let next = self.queue.next(self.config.repeat, true);
        let entry = next.and_then(|pos| self.queue.entry(pos)).cloned();
        match entry {
            Some(
                entry @ QueueEntry {
                    source: QueueSource::Local | QueueSource::ImportedLocal(_),
                    ..
                },
            ) => {
                if self.transport.primed.is_some_and(|primed| {
                    next.and_then(|pos| self.queue.transition(pos, primed.token)) == Some(primed)
                }) {
                    return;
                }
                let playable = self.queued_local(&entry).map(Playable::from);
                let token = self.alloc_req();
                let transition = next.and_then(|pos| self.queue.transition(pos, token));
                self.transport.primed = transition;
                self.send_prime(playable, transition);
            }
            Some(QueueEntry {
                id,
                source: QueueSource::Ytm(item),
                ..
            }) => {
                if self
                    .transport
                    .prefetch
                    .is_some_and(|key| key.entry_id == id)
                    || self
                        .transport
                        .prefetched
                        .as_ref()
                        .is_some_and(|(key, resolved, time)| {
                            key.entry_id == id
                                && time.elapsed() < PREFETCH_TTL
                                && resolved.url_is_fresh()
                        })
                {
                    return;
                }
                let key = self.resolve_key(id);
                if self.ytm.account.session.cookies().is_none()
                    && let Some(resolved) = self.ytm.resolved_cache.get(&item.id, SystemTime::now())
                {
                    self.transport.prefetched = Some((key, resolved, Instant::now()));
                    return;
                }
                let cancel = CancelOnDrop::default();
                if self
                    .prefetch_tx
                    .try_send(ResolveRequest {
                        session: self.ytm.account.session.clone(),
                        key,
                        item,
                        force_refresh: false,
                        cancel: cancel.flag(),
                    })
                    .is_ok()
                {
                    self.transport.prefetch = Some(key);
                    self.transport.prefetch_cancel = Some(cancel);
                }
            }
            _ => {
                self.transport.primed = None;
                self.send_prime(None, None);
            }
        }
    }

    pub(super) fn handle_gapless(
        &mut self,
        transition: QueueTransition,
        track_id: TrackId,
    ) -> bool {
        if self.transport.primed != Some(transition)
            || transition.queue_revision != self.queue.revision
        {
            return false;
        }
        let Some(pos) = self.queue.next(self.config.repeat, true) else {
            return false;
        };
        let Some(entry) = self
            .queue
            .entry(pos)
            .filter(|entry| entry.id == transition.entry_id && entry.track_id == track_id)
        else {
            return false;
        };
        if let Some((request_id, _)) = self.transport.active_open {
            self.transport.active_open = Some((request_id, entry.id));
        }
        self.transport.opened_entry = Some(entry.id);
        self.queue.move_to(pos);
        self.transport.primed = None;
        self.select_track_in_list(track_id);
        true
    }

    // Revoking permission and checking the acknowledgement settle the boundary with the callback
    // before navigation or shuffle changes the queue underneath an already consumed block.
    pub(super) fn revoke_prime(&mut self) {
        self.audio.set_queue_revision(self.queue.revision + 1);
        if let Some(transition) = self.transport.primed
            && self.audio.transition_consumed(transition.token)
            && let Some(entry) = self
                .queue
                .next(self.config.repeat, true)
                .and_then(|pos| self.queue.entry(pos))
        {
            self.handle_gapless(transition, entry.track_id);
        }
        self.transport.primed = None;
    }

    fn advance_to(&mut self, position: usize) {
        let Some(entry) = self.queue.move_to(position) else {
            return;
        };
        let prepared = self
            .transport
            .prefetched
            .take()
            .filter(|(key, resolved, time)| {
                key.entry_id == entry.id
                    && key.queue_revision == self.queue.revision
                    && key.session_generation == self.ytm.session_generation
                    && time.elapsed() < PREFETCH_TTL
                    && resolved.url_is_fresh()
            })
            .map(|(_, resolved, _)| resolved);
        self.queue.revision += 1;
        self.audio.set_queue_revision(self.queue.revision);
        self.open_current(prepared);
    }

    pub(super) fn handle_end_event(&mut self, request_id: RequestId, track_id: TrackId) {
        if self.current_audio_request(request_id)
            && self
                .queue
                .current()
                .is_some_and(|entry| entry.track_id == track_id)
        {
            self.transport.active_open = None;
            self.handle_track_ended();
        }
    }

    pub(super) fn handle_track_ended(&mut self) {
        self.revoke_prime();
        if let Some(pos) = self.queue.next(self.config.repeat, true) {
            self.advance_to(pos);
        } else {
            self.queue.revision += 1;
            self.wait_for_mix();
        }
    }

    pub fn next_track(&mut self) {
        if self.queue.current().is_none() {
            self.play_current_tab_selection();
            return;
        }
        self.revoke_prime();
        if let Some(pos) = self.queue.next(self.config.repeat, false) {
            self.advance_to(pos);
        } else {
            self.queue.revision += 1;
            self.reset_queue_requests();
        }
    }

    pub fn prev_track(&mut self) {
        if self.snapshot.position_ms > 3000
            && self.snapshot.seekable
            && matches!(
                self.snapshot.state,
                TransportState::Playing | TransportState::Paused
            )
        {
            self.seek_to_ms(0);
            return;
        }
        self.revoke_prime();
        if let Some(pos) = self.queue.previous() {
            self.advance_to(pos);
        } else {
            self.queue.revision += 1;
            self.reset_queue_requests();
        }
    }

    pub(super) fn reset_queue_requests(&mut self) {
        self.transport.prefetch = None;
        self.transport.prefetch_cancel = None;
        self.transport.prefetched = None;
        if let Some((_, intent)) = self.transport.resolving.take()
            && let Some(entry) = self.queue.current().cloned()
        {
            self.resolve_current(&entry, intent);
        } else if self.transport.active_open.is_some() {
            self.prime_next_track();
        }
    }

    pub fn seek_to_ms(&mut self, target_ms: u64) {
        if !self.snapshot.seekable || self.transport.resolving.is_some() {
            return;
        }
        self.revoke_prime();
        self.send_seek(target_ms);
    }

    pub(super) fn media_entry(&self) -> Option<&QueueEntry> {
        self.queue.current().filter(|entry| {
            self.transport.opened_entry == Some(entry.id)
                && self.snapshot.track_id == Some(entry.track_id)
        })
    }

    pub(super) fn seek_for_media(&mut self, track_id: &str, position_ms: u64) {
        if !self
            .media_snapshot()
            .accepts_position(track_id, position_ms)
        {
            return;
        }
        self.revoke_prime();
        // The callback may have just consumed the gapless transition.
        if self
            .media_snapshot()
            .accepts_position(track_id, position_ms)
        {
            self.send_seek(position_ms);
        } else {
            self.queue.revision += 1;
            self.reset_queue_requests();
        }
    }

    fn send_seek(&mut self, target_ms: u64) {
        self.queue.revision += 1;
        self.transport.prefetch = None;
        self.transport.prefetched = None;
        let request_id = self.alloc_req();
        self.transport.pending_seek = Some(request_id);
        let _ = self.audio.cmd_tx.send(AudioCommand::Seek {
            target_ms,
            request_id,
        });
    }

    pub(super) fn handle_seek_completed(&mut self, request_id: RequestId, actual_ms: u64) {
        if self.transport.pending_seek == Some(request_id) {
            self.transport.pending_seek = None;
            self.snapshot.position_ms = actual_ms;
            self.media_seek_serial += 1;
            self.prime_next_track();
        }
    }

    pub(super) fn refresh_pause_request(&mut self) {
        let confirmed = match self.snapshot.state {
            TransportState::Playing => Some(false),
            TransportState::Paused => Some(true),
            _ => None,
        };
        if self.transport.pause_requested == confirmed {
            self.transport.pause_requested = None;
        }
    }

    pub(super) fn control_pause(&mut self, paused: Option<bool>) {
        if let Some((_, intent)) = &mut self.transport.resolving {
            intent.autoplay = paused.map_or(!intent.autoplay, |paused| !paused);
            return;
        }
        let opening = self.transport.active_open.is_some() && self.transport.opened_entry.is_none();
        let currently_paused = match self.snapshot.state {
            _ if opening => Some(false),
            TransportState::Playing => Some(false),
            TransportState::Paused => Some(true),
            _ => None,
        }
        .map(|confirmed| self.transport.pause_requested.unwrap_or(confirmed));
        if let Some(currently_paused) = currently_paused {
            let desired = paused.unwrap_or(!currently_paused);
            if desired != currently_paused
                && self
                    .audio
                    .cmd_tx
                    .send(AudioCommand::SetPaused(desired))
                    .is_ok()
            {
                self.transport.pause_requested = Some(desired);
            }
        } else if self.snapshot.state == TransportState::Stopped
            && (paused.is_none() || (paused == Some(false) && self.media_snapshot().can_play))
        {
            self.play_or_restart_queue();
        }
    }

    pub(super) fn stop_from_media(&mut self) {
        self.revoke_prime();
        self.queue.revision += 1;
        self.ytm.reset_mix();
        self.transport = Transport::default();
        self.pending_stream_meta = None;
        self.snapshot.state = TransportState::Stopped;
        let _ = self.audio.cmd_tx.send(AudioCommand::Stop);
    }

    pub(super) fn refresh_prime_after_output_change(&mut self) {
        self.revoke_prime();
        self.queue.revision += 1;
        if self.transport.resolving.is_some() {
            self.reset_queue_requests();
        } else {
            self.transport.prefetch = None;
            self.transport.prefetched = None;
            self.prime_next_track();
        }
    }

    pub fn toggle_shuffle(&mut self) {
        self.revoke_prime();
        self.config.shuffle = !self.config.shuffle;
        self.persist_config();
        self.queue.reshuffle(self.config.shuffle);
        self.reset_queue_requests();
    }

    pub fn cycle_repeat(&mut self) {
        self.revoke_prime();
        self.config.repeat = self.config.repeat.next();
        self.persist_config();
        self.queue.revision += 1;
        self.reset_queue_requests();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::core::audio::AudioEngine;
    use crate::core::library::tests::TestLibrary;
    use crate::core::media_controls::{Command, PlaybackStatus, WindowAction};
    use crate::core::queue::ytm_track_id;
    use crate::core::stream::http_source::HttpAudioError;
    use crate::core::stream::http_source::tests::{Server, range, ranged_response, response};
    use crossbeam_channel::{Receiver, bounded};

    fn ytm(id: &str) -> (TrackId, QueueSource) {
        (
            ytm_track_id(id),
            QueueSource::Ytm(YtTrackItem {
                id: id.into(),
                webpage_url: format!("https://music.youtube.com/watch?v={id}"),
                title: id.into(),
                artist: "Artist".into(),
                duration_ms: None,
                thumbnail: None,
            }),
        )
    }

    fn resolved(request: ResolveRequest, url: &str) -> ResolveResponse {
        ResolveResponse {
            key: request.key,
            result: Ok(ResolvedSource {
                item: request.item,
                fetched_at: Instant::now(),
                source: TrackSource::HttpVod {
                    url: url.into(),
                    ext: "wav".into(),
                    headers: vec![],
                    cover_url: None,
                },
                duration_ms: None,
            }),
        }
    }

    fn workers(app: &mut App) -> (Receiver<ResolveRequest>, Receiver<ResolveRequest>) {
        let (resolve, requested) = bounded(8);
        let (prefetch, prefetched) = bounded(8);
        app.resolve_tx = resolve;
        app.prefetch_tx = prefetch;
        (requested, prefetched)
    }

    fn opened(app: &mut App, audio: &Receiver<AudioCommand>) -> (RequestId, TrackId) {
        let AudioCommand::Open {
            request_id,
            playable,
            ..
        } = audio.try_recv().unwrap()
        else {
            panic!("expected Open")
        };
        app.handle_opened(request_id);
        (request_id, playable.track_id)
    }

    fn playing_snapshot(app: &mut App, track_id: TrackId) {
        app.snapshot.track_id = Some(track_id);
        app.snapshot.state = TransportState::Playing;
        app.snapshot.duration_ms = Some(12_000);
        app.snapshot.position_ms = 1_234;
        app.snapshot.seekable = true;
    }

    #[test]
    fn media_commands_dispatch_transport_window_actions_and_quit() {
        let fixture = TestLibrary::new();
        let first = fixture.track("first.mp3");
        let second = fixture.track("second.mp3");
        let (mut app, audio, _) = App::for_test(AppConfig::default());
        app.tracks_by_id.insert(first.id, first.clone());
        app.tracks_by_id.insert(second.id, second.clone());
        app.start_local_queue(vec![first.id, second.id], 0, true);
        opened(&mut app, &audio);
        audio.try_iter().for_each(drop);
        playing_snapshot(&mut app, first.id);

        app.media_command(Command::Play);
        assert!(audio.is_empty());
        app.media_command(Command::Pause);
        app.media_command(Command::TogglePlayPause);
        for paused in [true, false] {
            assert!(
                matches!(audio.try_recv(), Ok(AudioCommand::SetPaused(value)) if value == paused)
            );
        }
        app.snapshot.state = TransportState::Paused;
        app.transport.pause_requested = None;
        app.media_command(Command::Pause);
        assert!(audio.is_empty());
        app.media_command(Command::Play);
        app.media_command(Command::TogglePlayPause);
        for paused in [false, true] {
            assert!(
                matches!(audio.try_recv(), Ok(AudioCommand::SetPaused(value)) if value == paused)
            );
        }

        app.media_command(Command::Next);
        assert_eq!(opened(&mut app, &audio).1, second.id);
        assert_eq!(app.queue.position(), Some(1));
        audio.try_iter().for_each(drop);
        playing_snapshot(&mut app, second.id);
        app.media_command(Command::Previous);
        assert_eq!(opened(&mut app, &audio).1, first.id);
        assert_eq!(app.queue.position(), Some(0));
        audio.try_iter().for_each(drop);
        app.media_command(Command::Stop);
        assert!(matches!(audio.try_recv(), Ok(AudioCommand::Stop)));
        assert!(app.media_snapshot().track_id.is_none());
        assert_eq!(
            app.media_command(Command::ShowWindow),
            Some(WindowAction::Show)
        );
        assert_eq!(
            app.media_command(Command::ToggleWindowVisibility),
            Some(WindowAction::Toggle)
        );
        app.media_command(Command::Quit);
        assert!(app.should_quit);
    }

    #[test]
    fn media_seek_requires_an_open_seekable_occurrence_and_rejects_stale_positions() {
        let fixture = TestLibrary::new();
        let track = fixture.track("first.mp3");
        let (mut app, audio, _) = App::for_test(AppConfig::default());
        app.tracks_by_id.insert(track.id, track.clone());
        app.start_local_queue(vec![track.id, track.id], 0, true);
        opened(&mut app, &audio);
        audio.try_iter().for_each(drop);
        playing_snapshot(&mut app, track.id);

        let state = app.media_snapshot();
        assert_eq!(state.title, track.title);
        assert_eq!(state.artist, track.artist);
        assert_eq!(state.album, track.album);
        assert_eq!(state.status, PlaybackStatus::Playing);
        assert!(state.can_seek && state.can_next && !state.can_previous);
        assert_eq!(state.duration_ms, Some(12_000));
        assert_eq!(state.position_ms, 1_234);
        let first_id = state.track_id.unwrap();
        for (track_id, position_ms) in [("/stale".into(), 5_000), (first_id.clone(), 12_001)] {
            app.media_command(Command::SetPosition {
                track_id,
                position_ms,
            });
        }
        assert!(audio.is_empty());
        app.media_command(Command::SetPosition {
            track_id: first_id.clone(),
            position_ms: 5_000,
        });
        let Ok(AudioCommand::Seek {
            target_ms: 5_000,
            request_id,
        }) = audio.try_recv()
        else {
            panic!("expected matching absolute seek");
        };
        app.handle_seek_completed(request_id + 1, 4_999);
        assert_eq!(app.media_snapshot().seek_serial, 0);
        app.handle_seek_completed(request_id, 4_999);
        assert_eq!(app.media_snapshot().seek_serial, 1);
        assert_eq!(app.media_snapshot().position_ms, 4_999);
        audio.try_iter().for_each(drop);
        app.media_command(Command::SeekRelative(-10_000));
        assert!(matches!(
            audio.try_recv(),
            Ok(AudioCommand::Seek { target_ms: 0, .. })
        ));

        app.media_command(Command::Next);
        app.media_command(Command::SetPosition {
            track_id: first_id.clone(),
            position_ms: 7_000,
        });
        assert_eq!(opened(&mut app, &audio).1, track.id);
        assert_ne!(
            app.media_snapshot().track_id.as_deref(),
            Some(first_id.as_str())
        );
        audio.try_iter().for_each(drop);
        app.media_command(Command::SetPosition {
            track_id: first_id,
            position_ms: 7_000,
        });
        assert!(audio.is_empty());
    }

    #[test]
    fn media_snapshot_uses_decoder_seekability_for_youtube() {
        let (mut app, audio, _) = App::for_test(AppConfig::default());
        let (requested, _) = workers(&mut app);
        app.start_queue(vec![ytm("SampleID001")], 0, true, None, false);
        let request = requested.try_recv().unwrap();
        app.handle_resolve(resolved(request, "http://youtube.invalid/fixture"));
        let (_, playing) = opened(&mut app, &audio);
        playing_snapshot(&mut app, playing);
        let youtube = app.media_snapshot();
        assert_eq!(youtube.title, "SampleID001");
        assert_eq!(youtube.artist, "Artist");
        assert_eq!(youtube.album, "YouTube Music");
        assert!(youtube.can_seek);
        app.snapshot.seekable = false;
        assert!(!app.media_snapshot().can_seek);
        audio.try_iter().for_each(drop);

    }

    #[test]
    fn late_resolve_and_prefetch_are_ignored_and_eof_uses_prepared_source() {
        let (mut app, audio, _) = App::for_test(AppConfig::default());
        let (requested, prefetched) = workers(&mut app);
        let first = "SampleID001";
        let second = "SampleID002";
        let third = "SampleID003";
        app.start_queue(
            vec![ytm(first), ytm(second), ytm(third)],
            0,
            false,
            None,
            false,
        );
        let stale_resolve = requested.try_recv().unwrap();
        app.next_track();
        let current = requested.try_recv().unwrap();

        app.handle_resolve(resolved(stale_resolve, "http://stale.invalid"));
        assert!(audio.try_recv().is_err());
        assert!(app.stream_now_playing.is_none());
        app.handle_resolve(resolved(current, "http://current.invalid"));
        let (open, playing) = opened(&mut app, &audio);
        assert_eq!(playing, ytm_track_id(second));
        let stale_prefetch = prefetched.try_recv().unwrap();
        app.toggle_shuffle();
        let next = prefetched.try_recv().unwrap();
        app.handle_resolve(resolved(stale_prefetch, "http://stale-prefetch.invalid"));
        assert!(app.transport.prefetched.is_none());
        assert_eq!(app.stream_now_playing.as_ref().unwrap().id, playing);

        app.switch_tab(SourceTab::YouTube);
        app.ytm.search.set("new query");
        app.submit_search();
        app.switch_tab(SourceTab::Local);
        assert_eq!(
            app.queue.track_ids(),
            [
                ytm_track_id(first),
                ytm_track_id(second),
                ytm_track_id(third)
            ]
        );
        assert_eq!(app.queue.position(), Some(1));

        app.handle_resolve(resolved(next, "http://prepared.invalid"));
        assert!(audio.try_recv().is_err());
        app.handle_end_event(open, playing);
        let AudioCommand::Open { playable, .. } = audio.try_recv().unwrap() else {
            panic!("expected prepared Open")
        };
        assert_eq!(playable.track_id, ytm_track_id(third));
        assert!(
            matches!(playable.source, TrackSource::HttpVod { url, .. } if url == "http://prepared.invalid")
        );
        assert!(requested.try_recv().is_err());
    }

    #[test]
    fn repeat_one_repeats_on_eof_and_manual_next_advances_an_occurrence() {
        let mut config = AppConfig::default();
        config.repeat = RepeatMode::One;
        let (mut app, audio, _) = App::for_test(config);
        let (requested, _) = workers(&mut app);
        let id = "SampleID001";
        app.start_queue(vec![ytm(id), ytm(id)], 0, true, None, false);
        let first = requested.try_recv().unwrap();
        let occurrence = first.key.entry_id;
        app.handle_resolve(resolved(first, "http://first.invalid"));
        let (open, playing) = opened(&mut app, &audio);
        app.ytm.resolved_cache = Default::default();
        app.transport.prefetched = None;
        app.handle_end_event(open, playing);
        let repeated = requested.try_recv().unwrap();
        assert_eq!(repeated.key.entry_id, occurrence);
        app.next_track();
        let next = requested.try_recv().unwrap();
        assert_ne!(next.key.entry_id, occurrence);
        assert_eq!(next.item.id, id);
        app.handle_resolve(resolved(repeated, "http://late.invalid"));
        assert!(audio.try_recv().is_err());
        assert_eq!(app.queue.position(), Some(1));
    }

    #[test]
    fn gapless_changes_occurrence_at_pcm_boundary_and_rejects_a_revoked_staged_block() {
        for revoke in [false, true] {
            let fixture = TestLibrary::new();
            let samples = 20 * crate::core::audio::BLOCK_FRAMES;
            let mut wav = wave_fixture();
            let size = (samples * 2) as u32;
            wav[4..8].copy_from_slice(&(36 + size).to_le_bytes());
            wav[40..44].copy_from_slice(&size.to_le_bytes());
            wav.truncate(44 + size as usize);
            let first = fixture.track("first.wav");
            let second = fixture.track("second.wav");
            let path = fixture.file("first.wav", &wav);
            let other = fixture.file("second.wav", &wav);
            assert_eq!(first.source, TrackSource::Local(path));
            assert_eq!(second.source, TrackSource::Local(other));

            let mut config = AppConfig::default();
            config.repeat = if revoke {
                RepeatMode::All
            } else {
                RepeatMode::Off
            };
            let (mut app, _, _) = App::for_test(config);
            let (audio, mut pull) = AudioEngine::for_stream_test();
            app.audio = audio;
            app.tracks_by_id.insert(first.id, first.clone());
            app.tracks_by_id.insert(second.id, second.clone());
            app.start_local_queue(vec![first.id, second.id], 0, true);
            let deadline = Instant::now() + Duration::from_secs(3);
            let marker = loop {
                app.tick(0.0);
                if let Some(transition) = app.transport.primed {
                    break transition;
                }
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(1));
            };
            for _ in 0..7 {
                let block = pull().unwrap();
                assert_eq!(block.track_id, first.id);
            }
            while !app.audio.transition_armed(marker.token) {
                assert!(Instant::now() < deadline, "prime was never staged");
                std::thread::sleep(Duration::from_millis(1));
            }
            app.tick(0.0);
            assert_eq!(app.queue.position(), Some(0));
            assert_eq!(app.snapshot.track_id, Some(first.id));
            if revoke {
                app.cycle_repeat();
                assert_eq!(app.config.repeat, RepeatMode::One);
            }
            let boundary = loop {
                app.tick(0.0);
                if let Some(block) = pull() {
                    if block.transition.is_some() || block.is_track_end {
                        break block;
                    }
                    assert_eq!(block.track_id, first.id);
                }
                assert!(Instant::now() < deadline, "no PCM boundary");
                std::thread::sleep(Duration::from_millis(1));
            };
            if revoke {
                assert_ne!(boundary.transition, Some(marker));
                assert_eq!(boundary.track_id, first.id);
                assert_eq!(app.queue.position(), Some(0));
            } else {
                assert_eq!(boundary.transition, Some(marker));
                assert_eq!(boundary.track_id, second.id);
                while app.queue.position() != Some(1) {
                    app.tick(0.0);
                    assert!(Instant::now() < deadline, "boundary was not confirmed");
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        }
    }

    #[test]
    fn relative_seek_saturates_with_unknown_duration() {
        let (mut app, audio, _) = App::for_test(AppConfig::default());
        app.snapshot.seekable = true;
        app.snapshot.duration_ms = None;
        app.snapshot.position_ms = 25_100;
        app.seek_relative_ms(10_000);
        app.seek_relative_ms(i64::MIN);
        app.snapshot.position_ms = u64::MAX - 10;
        app.seek_relative_ms(i64::MAX);
        for expected in [35_100, 0, u64::MAX] {
            assert!(
                matches!(audio.try_recv().unwrap(), AudioCommand::Seek { target_ms, .. } if target_ms == expected)
            );
        }
    }

    fn wave_fixture() -> Vec<u8> {
        let bytes = 9 * 48_000 * 2;
        let mut wav = b"RIFF".to_vec();
        wav.extend((36 + bytes as u32).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend(1u16.to_le_bytes());
        wav.extend(1u16.to_le_bytes());
        wav.extend(48_000u32.to_le_bytes());
        wav.extend(96_000u32.to_le_bytes());
        wav.extend(2u16.to_le_bytes());
        wav.extend(16u16.to_le_bytes());
        wav.extend(b"data");
        wav.extend((bytes as u32).to_le_bytes());
        wav.resize(44 + bytes, 0);
        wav
    }

    fn check_signed_url_expiry(status: &str) {
        let data = wave_fixture();
        let status = status.to_owned();
        let server = Server::start(move |request| {
            let (start, _) = range(request);
            let fresh = request.starts_with("GET /audio?fresh ");
            let expired_page = if fresh { 2 } else { 1 };
            if start >= expired_page * 256 * 1024 {
                response(&status, "", &[])
            } else {
                ranged_response(&data, request)
            }
        });
        let (mut app, _, _) = App::for_test(AppConfig::default());
        let (audio, mut pull) = AudioEngine::for_stream_test();
        app.audio = audio;
        let (requested, _) = workers(&mut app);
        app.start_queue(vec![ytm("SampleID001")], 0, true, None, false);
        let first = requested.try_recv().unwrap();
        let entry_id = first.key.entry_id;
        app.handle_resolve(resolved(first, &server.url));
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut last_position = 0;
        let retry = loop {
            app.tick(0.0);
            if let Ok(request) = requested.try_recv() {
                break request;
            }
            while let Some(block) = pull() {
                last_position = block.end_ms;
            }
            assert!(Instant::now() < deadline, "expired range was not retried");
            std::thread::sleep(Duration::from_millis(1));
        };
        let (_, intent) = app.transport.resolving.unwrap();
        assert_eq!(retry.key.entry_id, entry_id);
        assert_eq!(intent.resume_ms, Some(last_position));
        assert!(
            last_position > 500,
            "expected playback before expiry: {last_position}"
        );

        app.handle_resolve(resolved(retry, &format!("{}?fresh", server.url)));
        let first_after_reopen = loop {
            app.tick(0.0);
            if let Some(block) = pull() {
                break block;
            }
            assert!(Instant::now() < deadline, "refreshed source never resumed");
            std::thread::sleep(Duration::from_millis(1));
        };
        assert_eq!(first_after_reopen.start_ms, last_position);
        loop {
            app.tick(0.0);
            if app.ytm.playback_error.as_deref() == Some(HttpAudioError::Gone.to_string().as_str())
            {
                break;
            }
            while pull().is_some() {}
            assert!(Instant::now() < deadline, "second expiry was not surfaced");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(requested.try_recv().is_err(), "more than one re-resolve");
        assert!(
            server
                .requests()
                .iter()
                .any(|request| request.starts_with("GET /audio?fresh "))
        );
    }

    #[test]
    fn rejects_late_forbidden_without_refresh_and_evicts_the_cached_url() {
        let (mut app, audio, _) = App::for_test(AppConfig::default());
        let (requests, _) = workers(&mut app);
        let id = "FixtureAt01";
        app.start_queue(vec![ytm(id)], 0, true, None, false);
        app.handle_resolve(resolved(
            requests.try_recv().unwrap(),
            "https://audio.invalid/fresh",
        ));
        assert!(app.ytm_audio_waiting());
        assert!(app.ytm.resolved_cache.get(id, SystemTime::now()).is_none());
        let (request, track_id) = opened(&mut app, &audio);
        assert!(app.ytm.resolved_cache.get(id, SystemTime::now()).is_some());
        app.handle_source_failed(
            DecodeError::Http(HttpAudioError::Forbidden),
            request,
            track_id,
            2000,
            true,
        );
        assert!(app.ytm.resolved_cache.get(id, SystemTime::now()).is_none());
        assert!(
            app.ytm
                .playback_error
                .as_deref()
                .is_some_and(|error| error.contains("403"))
        );
        assert!(requests.try_recv().is_err());
    }

    #[test]
    fn changing_tracks_cancels_resolution_and_a_pending_audio_open() {
        use std::sync::atomic::Ordering;
        let (mut app, audio, _) = App::for_test(AppConfig::default());
        let (requests, _) = workers(&mut app);
        app.start_queue(
            vec![ytm("FixtureAt01"), ytm("FixtureAt02")],
            0,
            true,
            None,
            false,
        );
        let first = requests.try_recv().unwrap();
        app.next_track();
        assert!(first.cancel.load(Ordering::Acquire));
        let second = requests.try_recv().unwrap();
        app.handle_resolve(resolved(second, "https://audio.invalid/second"));
        let AudioCommand::Open {
            stream_open: Some(options),
            ..
        } = audio.try_recv().unwrap()
        else {
            panic!("expected cancellable audio open");
        };
        app.prev_track();
        assert!(options.cancel.load(Ordering::Acquire));
        assert!(!app.ytm_audio_waiting());
    }

    #[test]
    fn signed_410_reresolves_once_and_restores_position() {
        check_signed_url_expiry("410 Gone");
    }
}
