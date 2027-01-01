use super::App;
use crate::core::audio::decode::DecodeError;
use crate::core::queue::{QueueEntry, QueueEntryId, QueueSource, QueueTransition};
use crate::core::sc::api::NO_STREAM;
use crate::core::types::*;
use crate::core::yt::elsewhere::Version;
use crate::core::yt::streams::NOT_PLAYED;
use rand::Rng;
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
pub(super) struct OpenIntent {
    pub(super) autoplay: bool,
    pub(super) resume_ms: Option<u64>,
}

#[derive(Default)]
pub(super) struct Transport {
    active_open: Option<(RequestId, QueueEntryId)>,
    opened_entry: Option<QueueEntryId>,
    primed: Option<QueueTransition>,
    pending_seek: Option<RequestId>,
    pause_requested: Option<bool>,
    /// Set while the queue moves by itself: how many files in a row were
    /// broken or gone. A track the user picked is never skipped.
    skipped: Option<u8>,
    /// Where the song is, or was told to go, and whether it is paused.
    heard: Option<(u64, bool)>,
    /// A YouTube address that stopped working is replaced at this time.
    renew: Option<(Instant, OpenIntent)>,
    /// How many times in a row that was, and the last time.
    renewed: Option<(usize, Instant)>,
}

/// YouTube refuses parts of a song for some seconds now and then, and an
/// address is good for some hours only. A new one plays on from there.
const RENEW_AFTER: [Duration; 4] = [
    Duration::ZERO,
    Duration::from_secs(1),
    Duration::from_secs(3),
    Duration::from_secs(6),
];

/// The user's own server is asked for about a minute: it restarts, or the
/// network comes back after the computer slept.
const SERVER_TRIES: usize = 9;

fn wait_for_server(tries: usize) -> Duration {
    Duration::from_secs((2 * tries as u64).min(10))
}

/// Then something else is wrong (folder or drive gone): stop and say so.
const MAX_SKIPS: u8 = 5;

impl App {
    pub(super) fn start_local_queue(&mut self, order: Vec<TrackId>, start: Option<usize>) {
        let entries = order
            .into_iter()
            .map(|id| (id, QueueSource::Local))
            .collect();
        self.start_queue(entries, start);
    }

    /// Without a `start` (a whole folder or playlist) the first song plays, or
    /// with shuffle any.
    pub(super) fn start_queue(
        &mut self,
        entries: Vec<(TrackId, QueueSource)>,
        start: Option<usize>,
    ) {
        let start = match start {
            None if self.config.shuffle && !entries.is_empty() => {
                rand::rng().random_range(0..entries.len())
            }
            start => start.unwrap_or(0),
        };
        if start >= entries.len() {
            return;
        }
        self.revoke_prime();
        self.queue.replace(entries, start);
        if self.config.shuffle {
            self.arrange_queue();
        }
        self.set_player_revision(self.queue.revision);
        self.open_current();
    }

    /// Puts the queue in shuffled or in list order, as the setting says.
    fn arrange_queue(&mut self) {
        let mut queue = std::mem::take(&mut self.queue);
        queue.reshuffle(self.config.shuffle, |entry| self.queue_key(entry));
        self.queue = queue;
    }

    fn send_prime(&self, playable: Option<Playable>, transition: Option<QueueTransition>) {
        self.send_audio(AudioCommand::PrimeNext {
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
        self.use_player_for(&playable.source);
        self.send_audio(AudioCommand::Open {
            playable,
            autoplay: intent.autoplay,
            resume_ms: intent.resume_ms,
            request_id,
            stream_open: None,
        });
    }

    fn open_current(&mut self) {
        self.open_current_with(OpenIntent {
            autoplay: true,
            resume_ms: None,
        });
    }

    /// Where the song is and whether it is paused, `None` if none is to be heard.
    pub(super) fn song_now(&self) -> Option<(u64, bool)> {
        self.queue.current()?;
        let coming = self.transport.active_open.is_some()
            || self.transport.renew.is_some()
            || self.sc.pending_resolve.is_some()
            || self.yt.is_opening()
            || self.spotify.is_opening();
        if self.snapshot.state == TransportState::Stopped && !coming {
            return None;
        }
        let (position_ms, paused) = self.transport.heard.unwrap_or_default();
        Some((position_ms, self.transport.pause_requested.unwrap_or(paused)))
    }

    pub(super) fn open_current_with(&mut self, intent: OpenIntent) {
        self.transport = Transport::default();
        self.spotify.interrupt();
        self.sub.listening = None;
        let Some(entry) = self.queue.current().cloned() else {
            return;
        };
        self.save_played(&entry.source);
        self.select_playing();
        self.pending_stream_meta = None;
        self.transport.heard = intent.resume_ms.map(|at| (at, !intent.autoplay));
        match &entry.source {
            QueueSource::Local | QueueSource::ImportedLocal(_) => {
                if let Some(playable) = self.queued_local(&entry).map(Playable::from) {
                    self.send_playable(&entry, playable, intent);
                }
            }
            QueueSource::SoundCloud(item) => {
                self.resolve_sc_current(entry.id, item, intent);
            }
            QueueSource::Spotify(song) => self.open_spotify_song(&entry, song, intent),
            QueueSource::YouTube(song) => self.open_youtube_song(&entry, song, intent),
            QueueSource::Subsonic(song) => self.open_subsonic_song(&entry, song, intent),
        }
    }

    fn save_played(&self, source: &QueueSource) {
        use crate::core::autosave::SaveJob;
        if !self.config.auto_save_played {
            return;
        }
        let root = self.save_root();
        let job = match source {
            QueueSource::SoundCloud(item) => SaveJob::PlayedSc {
                item: item.clone(),
                root,
            },
            _ => return,
        };
        let _ = self.savers.played.send(job);
    }

    pub(super) fn queued_local<'a>(&'a self, entry: &'a QueueEntry) -> Option<&'a TrackMeta> {
        match &entry.source {
            QueueSource::Local => self.local_track(entry.track_id),
            QueueSource::ImportedLocal(meta) => Some(meta),
            _ => None,
        }
    }

    fn current_audio_request(&self, request_id: RequestId) -> bool {
        self.queue
            .current()
            .is_some_and(|entry| self.transport.active_open == Some((request_id, entry.id)))
    }

    pub(super) fn play_or_restart_queue(&mut self) {
        if self.queue.current().is_some() {
            self.revoke_prime();
            self.queue.revision += 1;
            self.open_current();
        } else {
            self.play_current_tab_selection();
        }
    }

    pub(super) fn handle_opened(&mut self, request_id: RequestId) {
        if self.current_audio_request(request_id) {
            self.transport.opened_entry = self.transport.active_open.map(|(_, entry)| entry);
            if let Some(meta) = self.pending_stream_meta.take() {
                self.stream_now_playing = Some(meta);
            }
            if let Some(skipped) = &mut self.transport.skipped {
                *skipped = 0;
            }
            self.prime_next_track();
        }
    }

    pub(super) fn handle_source_failed(
        &mut self,
        error: DecodeError,
        request_id: RequestId,
        track_id: TrackId,
    ) {
        if !self.current_audio_request(request_id)
            || !self
                .queue
                .current()
                .is_some_and(|entry| entry.track_id == track_id)
        {
            return;
        }
        if self.renew_address(&error, track_id) {
            return;
        }
        if self.transport.opened_entry.is_none() {
            self.transport.active_open = None;
            self.transport.pause_requested = None;
            self.pending_stream_meta = None;
        }
        let message = match self.queue.current().map(|entry| &entry.source) {
            Some(QueueSource::Subsonic(song))
                if song.converted() && matches!(error, DecodeError::Format(_)) =>
            {
                let format = song.format.to_uppercase();
                format!("mcli does not play {format}, and the server did not convert it")
            }
            _ => error.to_string(),
        };
        if let Some(skipped) = self.transport.skipped
            && skipped < MAX_SKIPS
            && match &error {
                DecodeError::Http(error) => error.only_this_song(),
                DecodeError::Refused(_) => false,
                DecodeError::Format(_) | DecodeError::Other(_) => true,
            }
            && self
                .queue
                .current()
                .is_some_and(|entry| !matches!(entry.source, QueueSource::SoundCloud(_)))
            && let Some(pos) = self.queue.next(self.config.repeat, false)
        {
            self.advance_to(pos);
            self.transport.skipped = Some(skipped + 1);
            self.set_status(format!("Skipped a song that does not play: {message}"));
            return;
        }
        self.set_status(message);
    }

    fn renew_address(&mut self, error: &DecodeError, track_id: TrackId) -> bool {
        let meta = self.pending_stream_meta.as_ref().or(self.stream_now_playing.as_ref());
        let from_youtube = meta.is_some_and(|meta| {
            meta.id == track_id
                && matches!(&meta.source, TrackSource::HttpVod { url, .. } if url.contains(".googlevideo.com/"))
        });
        let refused = matches!(error, DecodeError::Http(error) if error.rejects_url());
        // A song that never played stops at once.
        let played = self.transport.opened_entry.is_some() || self.transport.renewed.is_some();
        let lost = played
            && matches!(error, DecodeError::Http(error) if error.passes())
            && self.queue.current().is_some_and(|entry| matches!(entry.source, QueueSource::Subsonic(_)));
        let times = self.transport.renewed.map_or(0, |(times, _)| times);
        let wait = if lost {
            (times < SERVER_TRIES).then(|| wait_for_server(times))
        } else {
            RENEW_AFTER.get(times).copied().filter(|_| from_youtube && refused)
        };
        let Some(wait) = wait else {
            return false;
        };
        let now = Instant::now();
        let (resume_ms, paused) = self.transport.heard.unzip();
        let paused = self.transport.pause_requested.or(paused).unwrap_or(false);
        let intent = OpenIntent {
            autoplay: !paused,
            resume_ms,
        };
        self.transport.renewed = Some((times + 1, now));
        self.transport.renew = Some((now + wait, intent));
        self.transport.active_open = None;
        self.transport.opened_entry = None;
        self.transport.pending_seek = None;
        if !wait.is_zero() {
            self.set_status(if lost {
                "The music server does not answer, trying again…"
            } else {
                "YouTube refuses this part of the song, trying again…"
            });
        }
        true
    }

    /// Once a tick: notes where the song is, and brings a new address.
    pub(super) fn follow_song(&mut self) {
        let paused = match self.snapshot.state {
            TransportState::Playing => Some(false),
            TransportState::Paused => Some(true),
            _ => None,
        };
        if let Some(paused) = paused
            && self.transport.opened_entry.is_some()
            && self.transport.pending_seek.is_none()
        {
            self.transport.heard = Some((self.snapshot.position_ms, paused));
            self.transport.renewed.take_if(|(_, at)| at.elapsed() > Duration::from_secs(30));
        }
        let now = Instant::now();
        let Some((_, intent)) = self.transport.renew.take_if(|(at, _)| *at <= now) else {
            return;
        };
        let Some(entry) = self.queue.current().cloned() else {
            return;
        };
        match &entry.source {
            QueueSource::SoundCloud(item) => {
                self.ask_for_sc_song(entry.id, item, Version::Any, intent);
            }
            QueueSource::YouTube(song) => self.open_youtube_song(&entry, song, intent),
            QueueSource::Subsonic(song) => self.open_subsonic_song(&entry, song, intent),
            _ => {}
        }
    }

    /// The song never came to its first sound. While the queue moves by
    /// itself the next one is played, if it is only this song's doing.
    pub(super) fn song_has_no_sound(&mut self, message: String) {
        if self.transport.opened_entry.is_some() {
            // it was another version of the song that plays
            self.set_status(message);
            self.reset_queue_requests();
            return;
        }
        let only_this = [NO_STREAM, NOT_PLAYED].iter().any(|start| message.starts_with(start));
        if let Some(skipped) = self.transport.skipped
            && only_this
            && skipped < MAX_SKIPS
            && let Some(pos) = self.queue.next(self.config.repeat, false)
        {
            self.advance_to(pos);
            self.transport.skipped = Some(skipped + 1);
            self.set_status(format!("Skipped a song: {message}"));
            return;
        }
        self.set_status(message);
    }

    /// `y`: the song that plays from YouTube instead of SoundCloud is not the
    /// right one.
    pub fn another_version(&mut self) {
        let current = self.queue.current().cloned();
        let found = self.sc.from_youtube.as_ref();
        let (Some(entry), Some((_, id))) = (
            current,
            found.filter(|(entry, _)| self.queue.current().is_some_and(|now| now.id == *entry)),
        ) else {
            self.set_status("Another version: only for SoundCloud songs that play from YouTube");
            return;
        };
        let QueueSource::SoundCloud(item) = &entry.source else {
            return;
        };
        let version = Version::Another(id.clone());
        self.revoke_prime();
        self.queue.revision += 1;
        let intent = OpenIntent {
            autoplay: true,
            resume_ms: None,
        };
        self.ask_for_sc_song(entry.id, item, version, intent);
        self.set_status(format!("Looking for another version of '{}'…", item.title));
    }

    pub(super) fn prime_next_track(&mut self) {
        let next = self.queue.next(self.config.repeat, true);
        let entry = next.and_then(|pos| self.queue.entry(pos));
        let playable = entry.and_then(|entry| match &entry.source {
            QueueSource::Local | QueueSource::ImportedLocal(_) => {
                self.queued_local(entry).map(Playable::from)
            }
            QueueSource::Spotify(song) => self.spotify_ahead(song),
            QueueSource::Subsonic(song) => self.subsonic_ahead(song),
            QueueSource::SoundCloud(_) | QueueSource::YouTube(_) => None,
        });
        match playable {
            playable @ Some(_) => {
                if self.transport.primed.is_some_and(|primed| {
                    next.and_then(|pos| self.queue.transition(pos, primed.token)) == Some(primed)
                }) {
                    return;
                }
                let token = self.alloc_req();
                let transition = next.and_then(|pos| self.queue.transition(pos, token));
                self.transport.primed = transition;
                self.send_prime(playable, transition);
            }
            None => {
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
        let entry = entry.clone();
        match &entry.source {
            QueueSource::Spotify(song) => {
                self.stream_now_playing = Some(song.to_meta(Default::default()));
            }
            QueueSource::Subsonic(song) => self.subsonic_plays(song),
            _ => {}
        }
        self.sub.listening = None;
        if let Some((request_id, _)) = self.transport.active_open {
            self.transport.active_open = Some((request_id, entry.id));
        }
        self.transport.opened_entry = Some(entry.id);
        self.queue.move_to(pos);
        self.transport.primed = None;
        self.select_playing();
        true
    }

    // Revoking permission and checking the acknowledgement settle the boundary with the callback
    // before navigation or shuffle changes the queue underneath an already consumed block.
    pub(super) fn revoke_prime(&mut self) {
        self.set_player_revision(self.queue.revision + 1);
        if let Some(transition) = self.transport.primed
            && self.player_moved_on(transition.token)
            && let Some(entry) = self
                .queue
                .next(self.config.repeat, true)
                .and_then(|pos| self.queue.entry(pos))
        {
            self.handle_gapless(transition, entry.track_id);
        }
        self.transport.primed = None;
    }

    pub(super) fn advance_to(&mut self, position: usize) {
        if self.queue.move_to(position).is_none() {
            return;
        }
        self.queue.revision += 1;
        self.set_player_revision(self.queue.revision);
        self.open_current();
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
            self.transport.skipped = Some(0);
        } else {
            self.queue.revision += 1;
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
        if self.transport.active_open.is_some() {
            self.prime_next_track();
        }
    }

    pub fn seek_to_ms(&mut self, target_ms: u64) {
        if !self.snapshot.seekable {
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
        let request_id = self.alloc_req();
        self.transport.pending_seek = Some(request_id);
        let paused = self.transport.heard.is_some_and(|(_, paused)| paused);
        self.transport.heard = Some((target_ms, paused));
        self.send_audio(AudioCommand::Seek {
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
            if desired != currently_paused && self.send_audio(AudioCommand::SetPaused(desired)) {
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
        self.transport = Transport::default();
        self.pending_stream_meta = None;
        self.snapshot.state = TransportState::Stopped;
        self.spotify.interrupt();
        self.send_audio(AudioCommand::Stop);
    }

    pub(super) fn refresh_prime_after_output_change(&mut self) {
        self.revoke_prime();
        self.queue.revision += 1;
        self.prime_next_track();
    }

    pub fn toggle_shuffle(&mut self) {
        self.revoke_prime();
        self.config.shuffle = !self.config.shuffle;
        self.persist_config();
        self.arrange_queue();
        self.reset_queue_requests();
        self.set_status(if self.config.shuffle {
            "shuffle on: every song of the list once, in random order"
        } else {
            "shuffle off: goes on in the list's order"
        });
    }

    /// `l`: repeat this track on/off; off goes back to the mode before.
    pub fn toggle_loop(&mut self) {
        use crate::core::types::RepeatMode;
        if self.config.repeat == RepeatMode::One {
            self.config.repeat = self.loop_from.take().unwrap_or(RepeatMode::Off);
            self.set_status("loop off");
        } else {
            self.loop_from = Some(self.config.repeat);
            self.config.repeat = RepeatMode::One;
            self.set_status("loop on: this track plays again when it ends");
        }
        self.revoke_prime();
        self.persist_config();
        self.queue.revision += 1;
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
    use crate::core::media_controls::{Command, PlaybackStatus};
    use crossbeam_channel::Receiver;
    use std::time::{Duration, Instant};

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
    fn shuffle_covers_the_list_from_any_start_without_copies_of_a_song() {
        let fixture = TestLibrary::new();
        let names = ["a [sc-1]", "b [sc-2]", "c", "d", "e", "f"];
        let mut tracks: Vec<_> = names
            .iter()
            .map(|name| fixture.track(&format!("SoundCloud/Likes/{name}.mp3")))
            .collect();
        for name in &names[..2] {
            tracks.push(fixture.track(&format!("SoundCloud/Playlists/Mix/{name}.mp3")));
        }
        let mut config = AppConfig::default();
        config.shuffle = true;
        let (mut app, audio, _) = App::for_test(config);
        for track in &tracks {
            app.tracks_by_id.insert(track.id, track.clone());
        }
        let ids: Vec<_> = tracks.iter().map(|track| track.id).collect();
        // the last row, a copy of "b"
        app.start_local_queue(ids.clone(), Some(7));
        let mut heard = vec![opened(&mut app, &audio).1];
        while app.queue.next(app.config.repeat, false).is_some() {
            audio.try_iter().for_each(drop);
            app.next_track();
            heard.push(opened(&mut app, &audio).1);
        }
        assert_eq!(heard[0], ids[7]);
        let mut songs: Vec<_> = heard
            .iter()
            .map(|id| app.local_track(*id).unwrap().file_name.clone())
            .collect();
        songs.sort_unstable();
        assert_eq!(songs, names);

        // `x` off: the list again, going on after the song that plays
        app.toggle_shuffle();
        assert_eq!(app.queue.track_ids(), ids);
        assert_eq!(app.queue.current().unwrap().track_id, *heard.last().unwrap());

        // a whole folder does not always begin with the same song
        app.toggle_shuffle();
        let firsts: std::collections::HashSet<_> = (0..60)
            .map(|_| {
                app.start_local_queue(ids.clone(), None);
                audio.try_iter().for_each(drop);
                app.queue.current().unwrap().track_id
            })
            .collect();
        assert!(firsts.len() > 2);
        app.toggle_shuffle();
        app.start_local_queue(ids.clone(), None);
        assert_eq!(app.queue.current().unwrap().track_id, ids[0]);
    }

    #[test]
    fn media_commands_dispatch_transport_window_actions_and_quit() {
        let fixture = TestLibrary::new();
        let first = fixture.track("first.mp3");
        let second = fixture.track("second.mp3");
        let (mut app, audio, _) = App::for_test(AppConfig::default());
        app.tracks_by_id.insert(first.id, first.clone());
        app.tracks_by_id.insert(second.id, second.clone());
        app.start_local_queue(vec![first.id, second.id], Some(0));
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
        app.media_command(Command::Quit);
        assert!(app.should_quit);
    }

    #[test]
    fn media_seek_requires_an_open_seekable_occurrence_and_rejects_stale_positions() {
        let fixture = TestLibrary::new();
        let track = fixture.track("first.mp3");
        let (mut app, audio, _) = App::for_test(AppConfig::default());
        app.tracks_by_id.insert(track.id, track.clone());
        app.start_local_queue(vec![track.id, track.id], Some(0));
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
    fn repeat_one_repeats_on_eof_and_manual_next_advances_an_occurrence() {
        let fixture = TestLibrary::new();
        let track = fixture.track("loop.mp3");
        let mut config = AppConfig::default();
        config.repeat = RepeatMode::One;
        let (mut app, audio, _) = App::for_test(config);
        app.tracks_by_id.insert(track.id, track.clone());
        app.start_local_queue(vec![track.id, track.id], Some(0));
        let (open, playing) = opened(&mut app, &audio);
        let occurrence = app.queue.current().unwrap().id;
        audio.try_iter().for_each(drop);
        app.handle_end_event(open, playing);
        assert_eq!(app.queue.current().unwrap().id, occurrence);
        assert!(matches!(audio.try_recv(), Ok(AudioCommand::Open { .. })));
        app.next_track();
        assert_ne!(app.queue.current().unwrap().id, occurrence);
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
            app.start_local_queue(vec![first.id, second.id], Some(0));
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
    fn a_broken_file_is_skipped_only_when_the_queue_moved_by_itself() {
        let fixture = TestLibrary::new();
        let tracks: Vec<_> = ["a.mp3", "b.mp3", "c.mp3"]
            .iter()
            .map(|name| fixture.track(name))
            .collect();
        let (mut app, audio, _) = App::for_test(AppConfig::default());
        for track in &tracks {
            app.tracks_by_id.insert(track.id, track.clone());
        }
        let ids: Vec<_> = tracks.iter().map(|track| track.id).collect();
        let fail = |app: &mut App, audio: &Receiver<AudioCommand>| {
            let (request_id, track_id) = loop {
                if let AudioCommand::Open {
                    request_id,
                    playable,
                    ..
                } = audio.try_recv().unwrap()
                {
                    break (request_id, playable.track_id);
                }
            };
            app.handle_source_failed(
                DecodeError::Format("broken".into()),
                request_id,
                track_id,
            );
        };
        // picked by hand: stays, with the reason shown
        app.start_local_queue(ids.clone(), Some(1));
        fail(&mut app, &audio);
        assert_eq!(app.queue.position(), Some(1));
        // reached at the end of the previous track: the next one plays
        app.start_local_queue(ids.clone(), Some(0));
        let (request_id, playing) = opened(&mut app, &audio);
        audio.try_iter().for_each(drop);
        app.handle_end_event(request_id, playing);
        fail(&mut app, &audio);
        assert_eq!(app.queue.position(), Some(2));
        assert_eq!(opened(&mut app, &audio).1, ids[2]);
        // nothing but broken files on repeat: gives up
        app.config.repeat = RepeatMode::All;
        app.handle_end_event(app.transport.active_open.unwrap().0, ids[2]);
        for _ in 0..=MAX_SKIPS {
            fail(&mut app, &audio);
        }
        assert!(
            !audio
                .try_iter()
                .any(|command| matches!(command, AudioCommand::Open { .. }))
        );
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
}
