//! Changes to the SoundCloud account: likes and the user's own playlists.
//! The requests are the ones soundcloud.com itself makes.

use super::api::{BROWSER_CHECK, ScApi, collection, json_id};
use super::save::sanitize_file_name;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// A list on the account that was changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    Likes,
    Playlist(String),
}

/// Where to look for the song besides the likes.
#[derive(Clone, Debug, Default)]
pub struct Lists {
    /// The open playlist: id and title.
    pub open: Option<(String, String)>,
    /// Folders under `SoundCloud/Playlists` the song was saved in.
    pub folders: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Change {
    Remove,
    Top,
}

const BLOCK_PAUSE: Duration = Duration::from_secs(10 * 60);
const RELIKE_WAIT: Duration = Duration::from_millis(if cfg!(test) { 5 } else { 1_500 });

fn refused(status: u16) -> String {
    super::api::sc_http_error(status)
}

impl ScApi {
    fn like_path(&mut self, id: &str) -> Result<String, String> {
        Ok(format!("/users/{}/track_likes/{id}", self.ensure_user_id()?))
    }

    fn put_like(&mut self, path: &str) -> Result<(), String> {
        // Asking again and again would only make it more suspicious.
        if self.likes_blocked.is_some_and(|until| Instant::now() < until) {
            return Err(BROWSER_CHECK.into());
        }
        let result = self.write("PUT", path, None);
        if result.as_ref().is_err_and(|error| error == BROWSER_CHECK) {
            self.likes_blocked = Some(Instant::now() + BLOCK_PAUSE);
        }
        match result? {
            200..300 => Ok(()),
            status => Err(refused(status)),
        }
    }

    /// Whether there was a like to take back.
    fn drop_like(&mut self, path: &str) -> Result<bool, String> {
        match self.write("DELETE", path, None)? {
            200..300 => Ok(true),
            404 => Ok(false),
            status => Err(refused(status)),
        }
    }

    pub(super) fn is_liked(&mut self, id: &str) -> Result<bool, String> {
        let mut value = self.get_json("/me/track_likes/ids", &[("limit", "5000")], true)?;
        for _ in 0..20 {
            if collection(&value)
                .iter()
                .any(|entry| json_id(Some(entry)).as_deref() == Some(id))
            {
                return Ok(true);
            }
            let Some(next) = value.get("next_href").and_then(Value::as_str) else {
                break;
            };
            let next = next.to_string();
            value = self.get_json(&next, &[], true)?;
        }
        Ok(false)
    }

    /// Likes are ordered by when they were given, so the top is a new like.
    /// `add`: like the song if it is not liked yet. Returns whether it is on top.
    pub fn like_on_top(&mut self, id: &str, add: bool) -> Result<bool, String> {
        let path = self.like_path(id)?;
        if !self.is_liked(id)? {
            if add {
                self.put_like(&path)?;
            }
            return Ok(add);
        }
        // Liking a liked song changes nothing, but shows that likes can be
        // given right now, before the old one is taken back.
        self.put_like(&path)?;
        self.drop_like(&path)?;
        let mut result = self.put_like(&path);
        for attempt in 1..=4 {
            if result.is_ok() {
                break;
            }
            std::thread::sleep(RELIKE_WAIT * attempt);
            result = self.put_like(&path);
        }
        result.map(|()| true).map_err(|error| {
            format!("The song LOST its like, press u on it again to like it ({error})")
        })
    }

    fn change_playlist(&mut self, list: &str, id: &str, change: Change) -> Result<bool, String> {
        let user = self.ensure_user_id()?;
        let path = format!("/playlists/{list}");
        let value = self.get_json(&path, &[], true)?;
        if json_id(value.get("user").and_then(|user| user.get("id"))).as_deref() != Some(&*user) {
            return Err("not your playlist".into());
        }
        let ids: Vec<String> = value
            .get("tracks")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|track| json_id(track.get("id")))
            .collect();
        // The whole list is sent back, so a partial one would lose songs.
        if value.get("track_count").and_then(Value::as_u64) != Some(ids.len() as u64) {
            return Err("SoundCloud did not send the whole playlist, left as it is".into());
        }
        if !ids.iter().any(|entry| entry == id) {
            return Ok(false);
        }
        let mut next: Vec<&str> = Vec::with_capacity(ids.len());
        if change == Change::Top {
            next.push(id);
        }
        next.extend(ids.iter().map(String::as_str).filter(|entry| *entry != id));
        if next == ids {
            return Ok(true);
        }
        let numbers = next
            .iter()
            .map(|entry| entry.parse::<u64>())
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| "SoundCloud sent an unknown kind of track id")?;
        match self.write("PUT", &path, Some(&json!({"playlist": {"tracks": numbers}})))? {
            200..300 => Ok(true),
            status => Err(refused(status)),
        }
    }

    /// Ids and titles of the playlists `lists` names.
    fn find_lists(&mut self, lists: &Lists) -> Result<Vec<(String, String)>, String> {
        let mut found: Vec<_> = lists.open.clone().into_iter().collect();
        if !lists.folders.is_empty() {
            for playlist in self.own_playlists()? {
                if lists.folders.contains(&sanitize_file_name(&playlist.title))
                    && !found.iter().any(|(id, _)| *id == playlist.id)
                {
                    found.push((playlist.id, playlist.title));
                }
            }
        }
        Ok(found)
    }

    /// Takes the song out of the likes and out of `lists`.
    pub fn remove_song(&mut self, id: &str, lists: &Lists) -> (Vec<Place>, Result<String, String>) {
        let mut done = Vec::new();
        let mut names = Vec::new();
        let mut errors = Vec::new();
        match self.like_path(id).and_then(|path| self.drop_like(&path)) {
            Ok(true) => {
                done.push(Place::Likes);
                names.push("your likes".to_string());
            }
            Ok(false) => {}
            // Without a login nothing else will work either.
            Err(error) => return (done, Err(error)),
        }
        match self.find_lists(lists) {
            Ok(found) => {
                for (list, title) in found {
                    match self.change_playlist(&list, id, Change::Remove) {
                        Ok(true) => {
                            done.push(Place::Playlist(list));
                            names.push(format!("'{title}'"));
                        }
                        Ok(false) => {}
                        Err(error) => errors.push(format!("'{title}': {error}")),
                    }
                }
            }
            Err(error) => errors.push(error),
        }
        let text = if names.is_empty() {
            "not in your likes or playlists on SoundCloud".to_string()
        } else {
            format!("removed from {} on SoundCloud", names.join(" and "))
        };
        let result = if errors.is_empty() {
            Ok(text)
        } else {
            Err(format!("{text}; {}", errors.join("; ")))
        };
        (done, result)
    }

    /// Moves the song to the top of the playlists in `lists`, or of the likes
    /// when there are none.
    pub fn song_on_top(
        &mut self,
        id: &str,
        lists: &Lists,
        add: bool,
    ) -> (Vec<Place>, Result<String, String>) {
        if lists.open.is_none() && lists.folders.is_empty() {
            return match self.like_on_top(id, add) {
                Ok(true) => (vec![Place::Likes], Ok("first in your SoundCloud likes".into())),
                Ok(false) => (Vec::new(), Ok("not in your SoundCloud likes".into())),
                Err(error) => (Vec::new(), Err(error)),
            };
        }
        let found = match self.find_lists(lists) {
            Ok(found) => found,
            Err(error) => return (Vec::new(), Err(error)),
        };
        for (list, title) in found {
            match self.change_playlist(&list, id, Change::Top) {
                Ok(true) => {
                    return (
                        vec![Place::Playlist(list)],
                        Ok(format!("first in '{title}' on SoundCloud")),
                    );
                }
                Ok(false) => {}
                Err(error) => return (Vec::new(), Err(format!("'{title}': {error}"))),
            }
        }
        (Vec::new(), Ok("not in a SoundCloud playlist of yours".into()))
    }
}

#[cfg(test)]
mod tests;
