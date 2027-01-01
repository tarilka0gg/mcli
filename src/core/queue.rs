use crate::core::sc::model::ScTrackItem;
use crate::core::spotify::model::SpTrack;
use crate::core::subsonic::model::SubSong;
use crate::core::yt::model::YtTrack;
use crate::core::types::{RepeatMode, RequestId, TrackId, TrackMeta};
use rand::Rng;
use rand::seq::SliceRandom;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueEntryId(u64);

impl QueueEntryId {
    pub fn media_track_id(self) -> String {
        format!("/org/mpris/MediaPlayer2/Track/{}", self.0)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum QueueSource {
    Local,
    #[serde(with = "shared")]
    ImportedLocal(Arc<TrackMeta>),
    SoundCloud(ScTrackItem),
    Spotify(SpTrack),
    YouTube(YtTrack),
    Subsonic(SubSong),
}

/// serde has no `Arc` without a feature.
mod shared {
    use super::{Arc, Deserialize, Serialize, TrackMeta};

    pub fn serialize<S: serde::Serializer>(meta: &Arc<TrackMeta>, to: S) -> Result<S::Ok, S::Error> {
        (**meta).serialize(to)
    }

    pub fn deserialize<'de, D: serde::Deserializer<'de>>(from: D) -> Result<Arc<TrackMeta>, D::Error> {
        TrackMeta::deserialize(from).map(Arc::new)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct QueueEntry {
    pub id: QueueEntryId,
    pub track_id: TrackId,
    pub source: QueueSource,
    original_slot: usize,
    /// When it was played in this round, counted up.
    heard: Option<u64>,
    /// Chosen to play next, and not played since.
    #[serde(default)]
    chosen: bool,
}

/// What [`QueueState::play_next`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayNext {
    /// Nothing: it is the current song.
    Playing,
    /// It comes after the current one and so many others chosen before.
    After(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueueTransition {
    pub token: RequestId,
    pub entry_id: QueueEntryId,
    pub queue_revision: u64,
}

#[derive(Default, Serialize, Deserialize)]
pub struct QueueState {
    entries: Vec<QueueEntry>,
    /// Further copies of songs in `entries`, left out while shuffled.
    spare: Vec<QueueEntry>,
    position: Option<usize>,
    last_id: u64,
    shuffled: bool,
    clock: u64,
    /// Where the next shuffled round starts, once this one is over.
    again: usize,
    pub revision: u64,
}

impl QueueState {
    /// A new queue in the order given.
    pub fn replace(&mut self, entries: Vec<(TrackId, QueueSource)>, start: usize) {
        self.entries.clear();
        self.spare.clear();
        self.shuffled = false;
        self.revision += 1;
        for (track_id, source) in entries {
            self.last_id += 1;
            self.entries.push(QueueEntry {
                id: QueueEntryId(self.last_id),
                track_id,
                source,
                original_slot: self.entries.len(),
                heard: None,
                chosen: false,
            });
        }
        self.position = None;
        self.move_to(start);
    }

    pub fn position(&self) -> Option<usize> {
        self.position
    }

    /// In the order they are played.
    pub fn entries(&self) -> &[QueueEntry] {
        &self.entries
    }

    pub fn entry(&self, pos: usize) -> Option<&QueueEntry> {
        self.entries.get(pos)
    }

    pub fn current(&self) -> Option<&QueueEntry> {
        self.entry(self.position?)
    }

    pub fn move_to(&mut self, pos: usize) -> Option<QueueEntry> {
        let entry = self.entry(pos)?.clone();
        let last = self.entries.len() - 1;
        if self.shuffled && last > 0 && self.position == Some(last) && pos == self.again {
            self.start_round(pos);
        } else {
            self.position = Some(pos);
        }
        self.mark_heard();
        Some(entry)
    }

    /// To a song picked in the queue as it is: never the start of a new round.
    pub fn jump_to(&mut self, id: QueueEntryId) -> bool {
        let place = self.place_of(id);
        if place.is_some() {
            self.position = place;
            self.mark_heard();
        }
        place.is_some()
    }

    /// Puts the entry right behind the current one. `false`: nothing to do.
    pub fn play_after_current(&mut self, id: QueueEntryId) -> bool {
        let (Some(current), Some(from)) = (self.current().map(|entry| entry.id), self.place_of(id))
        else {
            return false;
        };
        if id == current {
            return false;
        }
        self.revision += 1;
        let mut entry = self.entries.remove(from);
        entry.chosen = true;
        self.position = self.place_of(current);
        let behind = self.position.map_or(0, |now| now + 1);
        self.entries.insert(behind, entry);
        true
    }

    /// A song from any list, behind the current one and those chosen so
    /// before. If the queue has it, or a copy (`same`), that one is moved.
    pub fn play_next(
        &mut self,
        track_id: TrackId,
        source: QueueSource,
        same: impl Fn(&QueueEntry) -> bool,
    ) -> PlayNext {
        let current = self.current().map(|entry| entry.id);
        if self.current().is_some_and(&same) {
            return PlayNext::Playing;
        }
        self.revision += 1;
        let ahead = self.position.map_or(0, |now| now + 1);
        let from = (ahead..self.entries.len())
            .chain(0..ahead)
            .find(|at| same(&self.entries[*at]));
        let moved = from.map(|at| self.entries.remove(at));
        self.position = current.and_then(|id| self.place_of(id));
        let first = self.position.map_or(0, |now| now + 1);
        let others = self.entries[first..].iter().take_while(|entry| entry.chosen).count();
        let entry = match moved {
            Some(entry) => QueueEntry {
                heard: None,
                chosen: true,
                ..entry
            },
            None => {
                // in the list's own order it is behind the song before it, too
                let before = (first + others).checked_sub(1);
                let slot = before.map_or(0, |at| self.entries[at].original_slot + 1);
                for entry in self.entries.iter_mut().chain(&mut self.spare) {
                    entry.original_slot += usize::from(entry.original_slot >= slot);
                }
                self.last_id += 1;
                QueueEntry {
                    id: QueueEntryId(self.last_id),
                    track_id,
                    source,
                    original_slot: slot,
                    heard: None,
                    chosen: true,
                }
            }
        };
        self.entries.insert(first + others, entry);
        PlayNext::After(others)
    }

    /// The chosen songs stay next in a queue that was put in another order.
    fn bring_chosen(&mut self, chosen: &[QueueEntryId], current: Option<QueueEntryId>) {
        let entries = std::mem::take(&mut self.entries);
        let (mut next, rest): (Vec<_>, Vec<_>) =
            entries.into_iter().partition(|entry| chosen.contains(&entry.id));
        next.sort_by_key(|entry| chosen.iter().position(|id| *id == entry.id));
        self.entries = rest;
        let behind = current.and_then(|id| self.place_of(id)).map_or(0, |now| now + 1);
        self.entries.splice(behind..behind, next);
    }

    fn mark_heard(&mut self) {
        self.clock += 1;
        if let Some(pos) = self.position {
            self.entries[pos].heard = Some(self.clock);
            self.entries[pos].chosen = false;
        }
    }

    /// Everything once more, in another order, with the song at `first` first.
    fn start_round(&mut self, first: usize) {
        for entry in &mut self.entries {
            entry.heard = None;
            entry.chosen = false;
        }
        self.entries.swap(0, first);
        self.entries[1..].shuffle(&mut rand::rng());
        self.position = Some(0);
        self.pick_again();
    }

    /// From the first half: nothing that was playing just before.
    fn pick_again(&mut self) {
        self.again = rand::rng().random_range(0..(self.entries.len() / 2).max(1));
    }

    pub fn previous(&self) -> Option<usize> {
        self.position?.checked_sub(1)
    }

    pub fn next(&self, repeat: RepeatMode, eof: bool) -> Option<usize> {
        let current = self.position?;
        if eof && repeat == RepeatMode::One {
            return Some(current);
        }
        let next = current + 1;
        if next < self.entries.len() {
            Some(next)
        } else if repeat == RepeatMode::All {
            Some(if self.shuffled { self.again } else { 0 })
        } else {
            None
        }
    }

    /// Shuffled: what was played stays behind the current song, and all the
    /// rest of the list comes up in random order, wherever the start was. Of
    /// songs with the same key only one copy is played.
    /// Not shuffled: the list's own order, going on from the current song.
    pub fn reshuffle(&mut self, shuffle: bool, key: impl Fn(&QueueEntry) -> String) {
        self.revision += 1;
        self.shuffled = shuffle;
        let current = self.current().map(|entry| entry.id);
        let chosen = self.entries.iter().filter(|entry| entry.chosen);
        let chosen: Vec<_> = chosen.map(|entry| entry.id).collect();
        self.entries.append(&mut self.spare);
        if shuffle {
            let is_current = |entry: &QueueEntry| Some(entry.id) == current;
            if self.entries.iter().all(|entry| entry.heard.is_some()) {
                for entry in &mut self.entries {
                    entry.heard = entry.heard.filter(|_| Some(entry.id) == current);
                }
            }
            self.entries.shuffle(&mut rand::rng());
            self.entries.sort_by_key(|entry| match entry.heard {
                _ if is_current(entry) => (1, 0),
                Some(when) => (0, when),
                None => (2, 0),
            });
            self.bring_chosen(&chosen, current);
            let mut seen: HashSet<String> = self.current_key(current, &key).into_iter().collect();
            let (once, copies) = std::mem::take(&mut self.entries)
                .into_iter()
                .partition(|entry| is_current(entry) || seen.insert(key(entry)));
            (self.entries, self.spare) = (once, copies);
            self.pick_again();
        } else {
            self.entries.sort_by_key(|entry| entry.original_slot);
            self.bring_chosen(&chosen, current);
        }
        self.position = current.and_then(|id| self.place_of(id));
    }

    fn current_key(
        &self,
        current: Option<QueueEntryId>,
        key: impl Fn(&QueueEntry) -> String,
    ) -> Option<String> {
        self.entries
            .iter()
            .find(|entry| Some(entry.id) == current)
            .map(key)
    }

    pub fn place_of(&self, id: QueueEntryId) -> Option<usize> {
        self.entries.iter().position(|entry| entry.id == id)
    }

    /// Takes out the entries of deleted files; the current one stays.
    pub fn forget(&mut self, gone: impl Fn(&QueueEntry) -> bool) {
        self.revision += 1;
        let current = self.current().map(|entry| entry.id);
        self.entries
            .retain(|entry| Some(entry.id) == current || !gone(entry));
        self.spare.retain(|entry| !gone(entry));
        self.position = current.and_then(|id| self.place_of(id));
        let mut left: Vec<_> = self.entries.iter_mut().chain(&mut self.spare).collect();
        left.sort_by_key(|entry| entry.original_slot);
        for (slot, entry) in left.into_iter().enumerate() {
            entry.original_slot = slot;
        }
        self.pick_again();
    }

    pub fn transition(&self, pos: usize, token: RequestId) -> Option<QueueTransition> {
        Some(QueueTransition {
            token,
            entry_id: self.entry(pos)?.id,
            queue_revision: self.revision,
        })
    }

    pub fn original_slot_for_local(&self, visible: &[TrackId]) -> Option<usize> {
        if visible.len() != self.entries.len() + self.spare.len()
            || !self.entries.iter().chain(&self.spare).all(|entry| {
                matches!(entry.source, QueueSource::Local)
                    && visible[entry.original_slot] == entry.track_id
            })
        {
            return None;
        }
        Some(self.current()?.original_slot)
    }

    #[cfg(test)]
    pub fn track_ids(&self) -> Vec<TrackId> {
        self.entries.iter().map(|entry| entry.track_id).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_occurrences_repeat_and_wrap_by_queue_identity() {
        let mut queue = QueueState::default();
        queue.replace(
            vec![
                (11, QueueSource::Local),
                (11, QueueSource::Local),
                (12, QueueSource::Local),
            ],
            0,
        );
        assert_ne!(queue.entry(0).unwrap().id, queue.entry(1).unwrap().id);
        assert_eq!(queue.next(RepeatMode::One, true), Some(0));
        assert_eq!(queue.next(RepeatMode::One, false), Some(1));
        queue.move_to(2);
        assert_eq!(queue.next(RepeatMode::All, true), Some(0));
        assert_eq!(queue.next(RepeatMode::All, false), Some(0));
        assert_eq!(queue.next(RepeatMode::Off, true), None);
    }

    fn queue(ids: std::ops::RangeInclusive<TrackId>, start: usize) -> QueueState {
        let mut queue = QueueState::default();
        queue.replace(ids.map(|id| (id, QueueSource::Local)).collect(), start);
        queue
    }

    fn own(entry: &QueueEntry) -> String {
        entry.track_id.to_string()
    }

    /// Plays on to the end of the queue or for `most` songs.
    fn play(queue: &mut QueueState, repeat: RepeatMode, most: usize) -> Vec<TrackId> {
        let mut heard = Vec::new();
        while heard.len() < most
            && let Some(next) = queue.next(repeat, true)
        {
            heard.push(queue.move_to(next).unwrap().track_id);
        }
        heard
    }

    #[test]
    fn shuffle_plays_the_whole_list_once_wherever_it_starts() {
        for start in [0, 7, 15] {
            let mut queue = queue(1..=16, start);
            queue.reshuffle(true, own);
            let first = queue.current().unwrap().track_id;
            assert_eq!(first, start as TrackId + 1);
            assert_eq!(queue.previous(), None, "nothing was played before it");
            let mut heard = play(&mut queue, RepeatMode::Off, 100);
            assert_eq!(heard.len(), 15);
            heard.push(first);
            heard.sort_unstable();
            assert_eq!(heard, (1..=16).collect::<Vec<_>>());
        }
    }

    #[test]
    fn shuffle_in_the_middle_keeps_what_was_played_and_off_goes_on_in_the_list() {
        let mut queue = queue(1..=16, 4);
        assert_eq!(play(&mut queue, RepeatMode::Off, 2), [6, 7]);
        queue.reshuffle(true, own);
        assert_eq!(queue.track_ids()[..3], [5, 6, 7]);
        assert_eq!(queue.position(), Some(2));
        let heard = play(&mut queue, RepeatMode::Off, 3);
        assert!(heard.iter().all(|id| ![5, 6, 7].contains(id)));
        queue.reshuffle(false, own);
        assert_eq!(queue.track_ids(), (1..=16).collect::<Vec<_>>());
        assert_eq!(queue.current().unwrap().track_id, heard[2]);
        // on again: still nothing twice
        queue.reshuffle(true, own);
        let rest = play(&mut queue, RepeatMode::Off, 100);
        assert_eq!(rest.len(), 16 - 6);
        assert!(rest.iter().all(|id| !heard.contains(id)));
        // all played: shuffle starts over
        queue.reshuffle(true, own);
        assert_eq!(play(&mut queue, RepeatMode::Off, 100).len(), 15);
    }

    #[test]
    fn copies_of_a_song_play_once_and_come_back_without_shuffle() {
        let key = |entry: &QueueEntry| (entry.track_id % 10).to_string();
        let mut queue = queue(1..=30, 12);
        let visible: Vec<_> = (1..=30).collect();
        queue.reshuffle(true, key);
        assert_eq!(queue.original_slot_for_local(&visible), Some(12));
        let mut songs: Vec<_> = play(&mut queue, RepeatMode::Off, 100)
            .iter()
            .map(|id| id % 10)
            .collect();
        songs.push(13 % 10);
        songs.sort_unstable();
        assert_eq!(songs, (0..10).collect::<Vec<_>>());
        // the current song would stay
        let current = queue.current().unwrap().track_id;
        let gone = if current == 1 { 2 } else { 1 };
        queue.forget(|entry| entry.track_id == gone);
        queue.reshuffle(false, key);
        let left: Vec<_> = (1..=30).filter(|id| *id != gone).collect();
        assert_eq!(queue.track_ids(), left);
        assert_eq!(queue.original_slot_for_local(&left).map(|slot| left[slot]), Some(current));
    }

    #[test]
    fn repeat_all_plays_everything_again_in_another_order() {
        for size in [1, 2, 3, 40] {
            let mut queue = queue(1..=size, 0);
            queue.reshuffle(true, own);
            let count = size as usize;
            let mut before = vec![1];
            before.extend(play(&mut queue, RepeatMode::All, count - 1));
            for _ in 0..20 {
                let round = play(&mut queue, RepeatMode::All, count);
                let mut all = round.clone();
                all.sort_unstable();
                assert_eq!(all, (1..=size).collect::<Vec<_>>());
                assert!(count == 1 || round[0] != before[count - 1], "same song twice in a row");
                assert!(size < 40 || round != before);
                before = round;
            }
            let shown = queue.previous();
            assert_eq!(shown, (count > 1).then(|| count - 2));
        }
    }
}
