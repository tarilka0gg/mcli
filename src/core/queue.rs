use crate::core::sc::model::ScTrackItem;
use crate::core::types::{RepeatMode, RequestId, TrackId, TrackMeta, YtTrackItem};
use crate::core::ytm::model::{BrowseTarget, Continuation};
use rand::seq::SliceRandom;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueueEntryId(u64);

impl QueueEntryId {
    pub fn media_track_id(self) -> String {
        format!("/org/mpris/MediaPlayer2/Track/{}", self.0)
    }
}

#[derive(Clone, Debug)]
pub enum QueueSource {
    Local,
    ImportedLocal(Arc<TrackMeta>),
    Ytm(YtTrackItem),
    SoundCloud(ScTrackItem),
}

#[derive(Clone, Debug)]
pub struct QueueEntry {
    pub id: QueueEntryId,
    pub track_id: TrackId,
    pub source: QueueSource,
    original_slot: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueueTransition {
    pub token: RequestId,
    pub entry_id: QueueEntryId,
    pub queue_revision: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolveKey {
    pub request_id: RequestId,
    pub entry_id: QueueEntryId,
    pub queue_revision: u64,
    pub session_generation: u64,
}

#[derive(Debug)]
pub struct RadioContinuation {
    pub target: BrowseTarget,
    pub token: Continuation,
}

#[derive(Default)]
pub struct QueueState {
    entries: Vec<QueueEntry>,
    position: Option<usize>,
    last_id: u64,
    pub revision: u64,
    pub continuation: Option<RadioContinuation>,
    pub is_mix: bool,
}

impl QueueState {
    pub fn replace(&mut self, entries: Vec<(TrackId, QueueSource)>, start: usize, shuffle: bool) {
        self.entries.clear();
        self.position = (start < entries.len()).then_some(start);
        self.continuation = None;
        self.append(entries);
        self.reshuffle(shuffle);
    }

    pub fn append(&mut self, entries: Vec<(TrackId, QueueSource)>) {
        for (track_id, source) in entries {
            self.last_id += 1;
            self.entries.push(QueueEntry {
                id: QueueEntryId(self.last_id),
                track_id,
                source,
                original_slot: self.entries.len(),
            });
        }
    }

    #[cfg(test)]
    pub fn position(&self) -> Option<usize> {
        self.position
    }

    pub fn remaining(&self) -> usize {
        self.position.map_or(0, |pos| self.entries.len() - pos - 1)
    }

    pub fn entry(&self, pos: usize) -> Option<&QueueEntry> {
        self.entries.get(pos)
    }

    pub fn current(&self) -> Option<&QueueEntry> {
        self.entry(self.position?)
    }

    pub fn move_to(&mut self, pos: usize) -> Option<QueueEntry> {
        let entry = self.entry(pos)?.clone();
        self.position = Some(pos);
        Some(entry)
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
        } else if repeat == RepeatMode::All && !self.is_mix {
            Some(0)
        } else {
            None
        }
    }

    pub fn reshuffle(&mut self, shuffle: bool) {
        self.revision += 1;
        if let Some(pos) = self.position {
            let tail = &mut self.entries[pos + 1..];
            tail.sort_by_key(|entry| entry.original_slot);
            if shuffle {
                tail.shuffle(&mut rand::rng());
            }
        }
    }

    pub fn transition(&self, pos: usize, token: RequestId) -> Option<QueueTransition> {
        Some(QueueTransition {
            token,
            entry_id: self.entry(pos)?.id,
            queue_revision: self.revision,
        })
    }

    pub fn original_slot_for_local(&self, visible: &[TrackId]) -> Option<usize> {
        if visible.len() != self.entries.len()
            || !self.entries.iter().all(|entry| {
                matches!(entry.source, QueueSource::Local)
                    && visible[entry.original_slot] == entry.track_id
            })
        {
            return None;
        }
        Some(self.current()?.original_slot)
    }

    pub fn contains_track(&self, id: TrackId) -> bool {
        self.entries.iter().any(|entry| entry.track_id == id)
    }

    #[cfg(test)]
    pub fn track_ids(&self) -> Vec<TrackId> {
        self.entries.iter().map(|entry| entry.track_id).collect()
    }
}

pub fn ytm_track_id(video_id: &str) -> TrackId {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    ("ytm", video_id).hash(&mut hasher);
    hasher.finish()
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
            false,
        );
        assert_ne!(queue.entry(0).unwrap().id, queue.entry(1).unwrap().id);
        assert_eq!(queue.next(RepeatMode::One, true), Some(0));
        assert_eq!(queue.next(RepeatMode::One, false), Some(1));
        queue.move_to(2);
        assert_eq!(queue.next(RepeatMode::All, true), Some(0));
        assert_eq!(queue.next(RepeatMode::All, false), Some(0));
        assert_eq!(queue.next(RepeatMode::Off, true), None);
        queue.is_mix = true;
        assert_eq!(queue.next(RepeatMode::All, true), None);
    }

    #[test]
    fn shuffle_preserves_the_played_prefix_and_restores_remaining_original_order() {
        let mut queue = QueueState::default();
        queue.replace(
            (1..=16).map(|id| (id, QueueSource::Local)).collect(),
            2,
            false,
        );
        let prefix: Vec<_> = (0..=2).map(|pos| queue.entry(pos).unwrap().id).collect();
        queue.reshuffle(true);
        assert_eq!(queue.track_ids()[..3], [1, 2, 3]);
        assert_eq!(
            (0..=2)
                .map(|pos| queue.entry(pos).unwrap().id)
                .collect::<Vec<_>>(),
            prefix
        );
        let mut order = queue.track_ids();
        order.sort_unstable();
        assert_eq!(order, (1..=16).collect::<Vec<_>>());
        let next = queue.move_to(3).unwrap();
        queue.reshuffle(false);
        assert_eq!(queue.current().unwrap().id, next.id);
        assert_eq!(
            queue.track_ids()[4..],
            (4..=16)
                .filter(|id| *id != next.track_id)
                .collect::<Vec<_>>()
        );
    }
}
