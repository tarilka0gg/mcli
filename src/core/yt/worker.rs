//! Everything the YouTube tab waits for, away from the screen's thread.

use super::api::{Account, Client, Kind};
use super::login::{Session, Source, Store};
use super::model::{Link, Page, YtPlaylist, YtTrack, parse_link};
use super::streams::{Stream, Streams};
use crate::core::spotify::worker::Answer;
use crate::core::types::RequestId;
use crossbeam_channel::{Receiver, Sender, TryRecvError};
use std::collections::VecDeque;
use std::path::PathBuf;

pub enum YtRequest {
    /// Whose login it is; nothing is kept yet.
    Look(Source),
    SignIn(Session),
    SignOut,
    /// A pasted link opens what it leads to.
    Search {
        request_id: RequestId,
        query: String,
        playlists: bool,
    },
    Likes {
        request_id: RequestId,
    },
    Playlists {
        request_id: RequestId,
    },
    Songs {
        request_id: RequestId,
        list: YtPlaylist,
    },
    Play {
        request_id: RequestId,
        id: String,
    },
}

pub enum YtResponse {
    Accounts(Source, Result<Vec<Account>, String>),
    SignedIn(Result<String, String>),
    Songs {
        request_id: RequestId,
        page: Answer<YtTrack>,
    },
    Playlists {
        request_id: RequestId,
        page: Answer<YtPlaylist>,
    },
    /// The pasted link was a playlist.
    Found {
        request_id: RequestId,
        list: YtPlaylist,
    },
    Stream {
        request_id: RequestId,
        result: Result<Stream, String>,
    },
}

#[derive(Clone, PartialEq, Eq)]
enum List {
    Search(String),
    SearchPlaylists(String),
    Likes,
    Playlists,
    Songs(YtPlaylist),
}

struct Job {
    request_id: RequestId,
    list: List,
    next: Option<String>,
    pages: u32,
}

/// A search answers twenty at a time.
const SEARCH_PAGES: u32 = 3;
/// Ten thousand songs: longer lists go in circles.
const LIST_PAGES: u32 = 100;

pub fn spawn(config_dir: PathBuf) -> (Sender<YtRequest>, Receiver<YtResponse>) {
    spawn_with(Client::default(), Streams::default(), Store::new(&config_dir))
}

pub fn spawn_with(
    client: Client,
    streams: Streams,
    store: Store,
) -> (Sender<YtRequest>, Receiver<YtResponse>) {
    let (req_tx, req_rx) = crossbeam_channel::unbounded();
    let (res_tx, res_rx) = crossbeam_channel::unbounded();
    std::thread::Builder::new()
        .name("youtube".into())
        .spawn(move || run(client, streams, &store, &req_rx, &res_tx))
        .expect("failed to spawn the YouTube thread");
    (req_tx, res_rx)
}

fn run(
    mut client: Client,
    mut streams: Streams,
    store: &Store,
    requests: &Receiver<YtRequest>,
    out: &Sender<YtResponse>,
) {
    client.use_login(store.load().as_ref());
    let mut jobs: VecDeque<Job> = VecDeque::new();
    loop {
        // New requests first, then one page of the lists that are loading.
        let request = if jobs.is_empty() {
            requests.recv().map_err(|_| TryRecvError::Disconnected)
        } else {
            requests.try_recv()
        };
        let (request_id, list) = match request {
            Err(TryRecvError::Disconnected) => return,
            Err(TryRecvError::Empty) => {
                let job = jobs.pop_front().expect("only asked while there is one");
                jobs.extend(load_page(&mut client, job, out));
                continue;
            }
            Ok(YtRequest::Look(source)) => {
                let accounts = client.accounts(&source);
                let _ = out.send(YtResponse::Accounts(source, accounts));
                continue;
            }
            Ok(YtRequest::SignIn(session)) => {
                client.use_login(Some(&session));
                let saved = store.save(&session).map(|()| session.name);
                let saved = saved.map_err(|error| format!("Could not keep the login: {error}"));
                let _ = out.send(YtResponse::SignedIn(saved));
                continue;
            }
            Ok(YtRequest::SignOut) => {
                jobs.clear();
                client.use_login(None);
                store.clear();
                continue;
            }
            Ok(YtRequest::Play { request_id, id }) => {
                let result = streams.open(&id);
                let _ = out.send(YtResponse::Stream { request_id, result });
                continue;
            }
            Ok(YtRequest::Likes { request_id }) => (request_id, List::Likes),
            Ok(YtRequest::Playlists { request_id }) => (request_id, List::Playlists),
            Ok(YtRequest::Songs { request_id, list }) => (request_id, List::Songs(list)),
            Ok(YtRequest::Search { request_id, query, playlists }) => match parse_link(&query) {
                Some(Link::Track(id)) => {
                    let page = whole(streams.open(&id).map(|stream| vec![linked(id, stream)]));
                    let _ = out.send(YtResponse::Songs { request_id, page });
                    continue;
                }
                Some(Link::Playlist(id)) => {
                    let list = YtPlaylist {
                        id,
                        title: "Playlist from the link".into(),
                        info: String::new(),
                    };
                    let _ = out.send(YtResponse::Found { request_id, list: list.clone() });
                    (request_id, List::Songs(list))
                }
                None if playlists => (request_id, List::SearchPlaylists(query)),
                None => (request_id, List::Search(query)),
            },
        };
        // a newer search replaces the one before
        jobs.retain(|old| std::mem::discriminant(&old.list) != std::mem::discriminant(&list));
        jobs.push_back(Job { request_id, list, next: None, pages: 0 });
    }
}

fn linked(id: String, stream: Stream) -> YtTrack {
    YtTrack {
        cover_url: Some(format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg")),
        id,
        title: stream.title,
        artist: stream.channel,
        album: String::new(),
        duration_ms: stream.duration_ms,
        explicit: false,
        official: false,
    }
}

fn whole<T>(result: Result<Vec<T>, String>) -> Answer<T> {
    Answer { first: true, last: true, result }
}

/// One page; the job again if there is more to load.
fn load_page(client: &mut Client, job: Job, out: &Sender<YtResponse>) -> Option<Job> {
    let request_id = job.request_id;
    if matches!(job.list, List::Playlists | List::SearchPlaylists(_)) {
        let page = match (&job.next, &job.list) {
            (Some(next), List::Playlists) => client.more(None, next, YtPlaylist::parse),
            (Some(next), _) => client.more(Some(Kind::Playlists), next, YtPlaylist::parse),
            (None, List::SearchPlaylists(query)) => {
                client.search(Kind::Playlists, query, YtPlaylist::parse)
            }
            (None, _) => client.playlists(),
        };
        let (page, job) = settle(page, job);
        let _ = out.send(YtResponse::Playlists { request_id, page });
        return job;
    }
    let page = match (&job.next, &job.list) {
        (Some(next), List::Search(_)) => client.more(Some(Kind::Songs), next, YtTrack::parse),
        (Some(next), _) => client.more(None, next, YtTrack::parse),
        (None, List::Search(query)) => client.search(Kind::Songs, query, YtTrack::parse),
        (None, List::Songs(list)) => client.browse(&list.id, YtTrack::parse),
        (None, _) => client.likes(),
    };
    let (page, job) = settle(page, job);
    let _ = out.send(YtResponse::Songs { request_id, page });
    job
}

/// What to show, and what to load after it.
fn settle<T>(page: Result<Page<T>, String>, mut job: Job) -> (Answer<T>, Option<Job>) {
    let first = job.pages == 0;
    job.pages += 1;
    let search = matches!(job.list, List::Search(_) | List::SearchPlaylists(_));
    let most = if search { SEARCH_PAGES } else { LIST_PAGES };
    let (result, next) = match page {
        Ok(page) => {
            let next = page.next.filter(|next| job.pages < most && job.next.as_ref() != Some(next));
            (Ok(page.items), next)
        }
        Err(message) => (Err(message), None),
    };
    let answer = Answer { first, last: next.is_none(), result };
    let job = next.is_some().then_some(Job { next, ..job });
    (answer, job)
}
