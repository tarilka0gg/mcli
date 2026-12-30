use super::{Command, Events, PlaybackStatus, Shared, Snapshot};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread::{self, JoinHandle};
use std::time::Duration;
use zbus::connection::Builder;
use zbus::zvariant::{ObjectPath, Value};
use zbus::{Result, fdo, interface};

const NAME: &str = "org.mpris.MediaPlayer2.music_cli";
const PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";

pub(super) fn start(shared: Arc<Shared>, events: Events) -> std::io::Result<JoinHandle<()>> {
    thread::Builder::new()
        .name("music-mpris".into())
        .spawn(move || {
            let result =
                async_io::block_on(futures_lite::future::race(serve(&shared, &events), async {
                    shared.wait_until(Shared::stopping).await;
                    Ok(())
                }));
            if let Err(error) = result {
                events.diagnostic(format!("MPRIS unavailable: {error}"));
            }
        })
}

async fn serve(shared: &Arc<Shared>, events: &Events) -> Result<()> {
    let builder = Builder::session()?
        .serve_at(PATH, Root(events.clone()))?
        .serve_at(
            PATH,
            Player {
                shared: Arc::clone(shared),
                events: events.clone(),
            },
        )?;
    let connection = futures_lite::future::race(builder.build(), async {
        async_io::Timer::after(Duration::from_secs(3)).await;
        Err(zbus::Error::Failure(
            "timed out connecting to the D-Bus session".into(),
        ))
    })
    .await?;
    // Never take the name from (or hand it to) another running copy: a second
    // instance registers as `music_cli.instance<pid>`, as MPRIS allows.
    let flags = zbus::fdo::RequestNameFlags::DoNotQueue.into();
    match connection.request_name_with_flags(NAME, flags).await {
        Ok(zbus::fdo::RequestNameReply::PrimaryOwner | zbus::fdo::RequestNameReply::AlreadyOwner) => {}
        Ok(_) | Err(zbus::Error::NameTaken) => {
            let instance = format!("{NAME}.instance{}", std::process::id());
            connection.request_name_with_flags(instance, flags).await?;
        }
        Err(error) => return Err(error.into()),
    }
    let player = connection
        .object_server()
        .interface::<_, Player>(PATH)
        .await?;
    let mut previous = Snapshot::default();
    loop {
        // counted before the look at the state: what comes after wakes us
        let seen = shared.news.load(Ordering::Acquire);
        let current = shared.snapshot();
        let changed = changed_properties(&current, &previous);
        if !changed.is_empty() {
            connection
                .emit_signal(
                    None::<&str>,
                    PATH,
                    "org.freedesktop.DBus.Properties",
                    "PropertiesChanged",
                    &(PLAYER, changed, Vec::<&str>::new()),
                )
                .await?;
        }
        if current.seek_serial != previous.seek_serial
            && current.can_seek
            && current.track_id == previous.track_id
        {
            Player::seeked(player.signal_emitter(), micros(current.position_ms)).await?;
        }
        previous = current;
        shared.wait_until(|s| s.news.load(Ordering::Acquire) != seen).await;
    }
}

struct Root(Events);

#[interface(name = "org.mpris.MediaPlayer2")]
impl Root {
    fn quit(&self) {
        self.0.send(Command::Quit);
    }

    /// `can_raise` is false: a terminal program has no window of its own.
    fn raise(&self) {}

    #[zbus(property)]
    fn can_quit(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn can_raise(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn has_track_list(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn identity(&self) -> &str {
        "music-cli"
    }

    #[zbus(property)]
    fn supported_uri_schemes(&self) -> Vec<&str> {
        vec!["mcli"]
    }

    #[zbus(property)]
    fn supported_mime_types(&self) -> Vec<&str> {
        vec![]
    }
}

struct Player {
    shared: Arc<Shared>,
    events: Events,
}

#[interface(name = "org.mpris.MediaPlayer2.Player")]
impl Player {
    fn play(&self) {
        self.events.send(Command::Play);
    }

    fn pause(&self) {
        self.events.send(Command::Pause);
    }

    fn play_pause(&self) {
        self.events.send(Command::TogglePlayPause);
    }

    fn next(&self) {
        if self.can_go_next() {
            self.events.send(Command::Next);
        }
    }

    fn previous(&self) {
        if self.can_go_previous() {
            self.events.send(Command::Previous);
        }
    }

    fn stop(&self) {
        self.events.send(Command::Stop);
    }

    fn seek(&self, offset: i64) {
        if self.can_seek() {
            self.events.send(Command::SeekRelative(offset / 1000));
        }
    }

    fn set_position(&self, track_id: ObjectPath<'_>, position: i64) {
        let state = self.shared.snapshot();
        if position >= 0
            && state
                .duration_ms
                .is_none_or(|duration| position <= micros(duration))
            && state.accepts_position(track_id.as_str(), (position / 1000) as u64)
        {
            self.events.send(Command::SetPosition {
                track_id: track_id.to_string(),
                position_ms: (position / 1000) as u64,
            });
        }
    }

    /// `mcli:search?q=words` shows what is found, `mcli:play?q=words` also plays the first song.
    fn open_uri(&self, uri: &str) -> fdo::Result<()> {
        let command = search_command(uri).ok_or_else(|| {
            fdo::Error::NotSupported("Only mcli:search?q= and mcli:play?q= can be opened".into())
        })?;
        self.events.send(command);
        Ok(())
    }

    #[zbus(signal)]
    async fn seeked(emitter: &zbus::object_server::SignalEmitter<'_>, position: i64) -> Result<()>;

    #[zbus(property)]
    fn playback_status(&self) -> &str {
        status_name(self.shared.snapshot().status)
    }

    #[zbus(property)]
    fn metadata(&self) -> HashMap<&'static str, Value<'static>> {
        metadata(&self.shared.snapshot())
    }

    #[zbus(property(emits_changed_signal = "false"))]
    fn position(&self) -> i64 {
        micros(self.shared.snapshot().position_ms)
    }

    #[zbus(property)]
    fn can_go_next(&self) -> bool {
        self.shared.snapshot().can_next
    }

    #[zbus(property)]
    fn can_go_previous(&self) -> bool {
        self.shared.snapshot().can_previous
    }

    #[zbus(property)]
    fn can_play(&self) -> bool {
        self.shared.snapshot().can_play
    }

    #[zbus(property)]
    fn can_pause(&self) -> bool {
        self.shared.snapshot().can_pause
    }

    #[zbus(property)]
    fn can_seek(&self) -> bool {
        self.shared.snapshot().can_seek
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn can_control(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    fn set_rate(&self, rate: f64) -> fdo::Result<()> {
        match rate {
            1.0 => Ok(()),
            0.0 => {
                self.pause();
                Ok(())
            }
            _ => Err(fdo::Error::InvalidArgs(
                "Only playback rate 1.0 is supported".into(),
            )),
        }
    }

    #[zbus(property)]
    fn minimum_rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    fn maximum_rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    fn volume(&self) -> f64 {
        f64::from(self.shared.snapshot().volume_percent) / 100.0
    }

    #[zbus(property)]
    fn set_volume(&self, volume: f64) -> fdo::Result<()> {
        if !volume.is_finite() {
            return Err(fdo::Error::InvalidArgs("Volume must be finite".into()));
        }
        self.events.send(Command::SetVolume(
            (volume.clamp(0.0, 1.0) * 100.0).round() as u8
        ));
        Ok(())
    }
}

fn search_command(uri: &str) -> Option<Command> {
    let uri = url::Url::parse(uri).ok().filter(|uri| uri.scheme() == "mcli")?;
    let play = match uri.path() {
        "search" => false,
        "play" => true,
        _ => return None,
    };
    let (_, query) = uri.query_pairs().find(|(key, _)| key == "q")?;
    let query: String = query.chars().filter(|c| !c.is_control()).take(300).collect();
    (!query.trim().is_empty()).then_some(Command::Search { query, play })
}

fn micros(ms: u64) -> i64 {
    ms.saturating_mul(1000).min(i64::MAX as u64) as i64
}

fn status_name(status: PlaybackStatus) -> &'static str {
    match status {
        PlaybackStatus::Playing => "Playing",
        PlaybackStatus::Paused => "Paused",
        PlaybackStatus::Stopped => "Stopped",
    }
}

fn metadata(state: &Snapshot) -> HashMap<&'static str, Value<'static>> {
    let Some(path) = state
        .track_id
        .clone()
        .and_then(|id| ObjectPath::try_from(id).ok())
    else {
        return HashMap::new();
    };
    let mut fields = HashMap::from([
        ("mpris:trackid", Value::from(path)),
        ("xesam:title", Value::from(state.title.clone())),
        ("xesam:artist", Value::from(vec![state.artist.clone()])),
        ("xesam:album", Value::from(state.album.clone())),
    ]);
    if let Some(duration) = state.duration_ms {
        fields.insert("mpris:length", Value::from(micros(duration)));
    }
    if let Some(url) = &state.art_url {
        fields.insert("mpris:artUrl", Value::from(url.clone()));
    }
    fields
}

fn changed_properties(
    current: &Snapshot,
    previous: &Snapshot,
) -> HashMap<&'static str, Value<'static>> {
    let mut changed = HashMap::new();
    if current.metadata_changed(previous) {
        changed.insert("Metadata", Value::from(metadata(current)));
    }
    if current.status != previous.status {
        changed.insert("PlaybackStatus", Value::from(status_name(current.status)));
    }
    if current.volume_percent != previous.volume_percent {
        changed.insert(
            "Volume",
            Value::from(f64::from(current.volume_percent) / 100.0),
        );
    }
    for (name, new, old) in [
        ("CanGoNext", current.can_next, previous.can_next),
        ("CanGoPrevious", current.can_previous, previous.can_previous),
        ("CanPlay", current.can_play, previous.can_play),
        ("CanPause", current.can_pause, previous.can_pause),
        ("CanSeek", current.can_seek, previous.can_seek),
    ] {
        if new != old {
            changed.insert(name, Value::from(new));
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossbeam_channel::{bounded, unbounded};

    fn track() -> Snapshot {
        Snapshot {
            track_id: Some("/org/mpris/MediaPlayer2/Track/1".into()),
            title: "title".into(),
            artist: "artist".into(),
            album: "album".into(),
            duration_ms: Some(5_000),
            position_ms: 2_500,
            can_seek: true,
            status: PlaybackStatus::Playing,
            ..Snapshot::default()
        }
    }

    #[test]
    fn positions_are_in_microseconds_and_seek_requires_a_matching_seekable_track() {
        let shared = Arc::new(Shared::default());
        *shared.state.lock().unwrap() = track();
        let (commands, inbox) = bounded(8);
        let (diagnostics, _) = unbounded();
        let player = Player {
            shared: Arc::clone(&shared),
            events: Events {
                commands,
                diagnostics,
            },
        };
        assert_eq!(player.position(), 2_500_000);
        for (path, position) in [
            ("/stale", 500_000),
            ("/org/mpris/MediaPlayer2/Track/1", -1),
            ("/org/mpris/MediaPlayer2/Track/1", 5_000_001),
        ] {
            player.set_position(ObjectPath::try_from(path).unwrap(), position);
        }
        assert!(inbox.is_empty());
        let id = "/org/mpris/MediaPlayer2/Track/1";
        player.set_position(ObjectPath::try_from(id).unwrap(), 1_234_000);
        player.seek(-700_000);
        assert_eq!(
            inbox.try_recv().unwrap(),
            Command::SetPosition {
                track_id: id.into(),
                position_ms: 1234,
            }
        );
        assert_eq!(inbox.try_recv().unwrap(), Command::SeekRelative(-700));
        shared.state.lock().unwrap().can_seek = false;
        player.set_position(ObjectPath::try_from(id).unwrap(), 500_000);
        player.seek(500_000);
        assert!(inbox.is_empty());
    }

    #[test]
    fn only_mclis_own_links_become_searches() {
        let search = |query: &str, play| {
            Some(Command::Search {
                query: query.into(),
                play,
            })
        };
        assert_eq!(
            search_command("mcli:play?q=a%26b%20%D0%BF"),
            search("a&b \u{43f}", true)
        );
        assert_eq!(search_command("mcli:search?q=a%1Bb"), search("ab", false));
        for uri in ["mcli:play", "mcli:play?q=%20", "mcli:quit?q=a", "file:///a?q=a", "a"] {
            assert_eq!(search_command(uri), None, "{uri}");
        }
    }

    #[test]
    fn only_news_wakes_the_listener() {
        let shared = Arc::new(Shared::default());
        let background = super::super::Background {
            shared: Arc::clone(&shared),
            commands: unbounded().1,
            diagnostics: unbounded().1,
            worker: Some(std::thread::spawn(|| {})),
        };
        let news = || shared.news.load(Ordering::Acquire);
        background.publish(track());
        assert_eq!(news(), 1);
        background.publish(Snapshot { position_ms: 3_000, ..track() });
        assert_eq!((news(), shared.snapshot().position_ms), (1, 3_000));
        background.publish(Snapshot { position_ms: 100, seek_serial: 1, ..track() });
        assert_eq!(news(), 2);
        let waiting = {
            let shared = Arc::clone(&shared);
            std::thread::spawn(move || async_io::block_on(shared.wait_until(Shared::stopping)))
        };
        drop(background);
        waiting.join().unwrap();
    }

    #[test]
    fn changed_properties_skip_position_ticks_and_metadata_uses_an_object_path() {
        let state = track();
        let metadata = metadata(&state);
        assert!(matches!(metadata["mpris:trackid"], Value::ObjectPath(_)));
        assert_eq!(metadata["mpris:length"], Value::I64(5_000_000));
        let mut updated = state.clone();
        updated.position_ms += 1;
        assert!(changed_properties(&updated, &state).is_empty());
        updated.status = PlaybackStatus::Paused;
        updated.can_seek = false;
        let changed = changed_properties(&updated, &state);
        assert_eq!(changed.len(), 2);
        assert_eq!(changed["PlaybackStatus"], Value::from("Paused"));
        assert_eq!(changed["CanSeek"], Value::Bool(false));
    }
}
