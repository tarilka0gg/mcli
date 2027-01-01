//! Everything the music server's tab waits for, away from the screen's thread.

use super::api::{Client, Place};
use super::login::{Login, Store};
use super::model::SubRow;
use crate::core::spotify::worker::Answer;
use crate::core::types::RequestId;
use crossbeam_channel::{Receiver, Sender, TryRecvError};
use std::collections::VecDeque;
use std::path::PathBuf;

pub enum SubRequest {
    SignIn { server: String, user: String, password: String },
    SignOut,
    List { request_id: RequestId, place: Place },
    /// For the server's own history: what plays, or from when it has played.
    Played { song: String, at: Option<u64> },
}

pub enum SubResponse {
    SignedIn(Result<Login, String>),
    Rows { request_id: RequestId, page: Answer<SubRow> },
}

struct Job {
    request_id: RequestId,
    place: Place,
    from: usize,
    /// The first row before: a server that always gives the same page would
    /// never come to an end.
    seen: Option<SubRow>,
}

pub fn spawn(config_dir: PathBuf) -> (Sender<SubRequest>, Receiver<SubResponse>) {
    let (req_tx, req_rx) = crossbeam_channel::unbounded();
    let (res_tx, res_rx) = crossbeam_channel::unbounded();
    std::thread::Builder::new()
        .name("subsonic".into())
        .spawn(move || run(&Store::new(&config_dir), &req_rx, &res_tx))
        .expect("failed to spawn the music server's thread");
    (req_tx, res_rx)
}

fn run(store: &Store, requests: &Receiver<SubRequest>, out: &Sender<SubResponse>) {
    let client = Client::default();
    let mut login = store.load();
    let mut jobs: VecDeque<Job> = VecDeque::new();
    loop {
        // New requests first, then one page of the lists that are loading.
        let request = if jobs.is_empty() {
            requests.recv().map_err(|_| TryRecvError::Disconnected)
        } else {
            requests.try_recv()
        };
        match request {
            Err(TryRecvError::Disconnected) => return,
            Err(TryRecvError::Empty) => {
                let job = jobs.pop_front().expect("only asked while there is one");
                let Some(login) = &login else { continue };
                jobs.extend(load_page(&client, login, job, out));
            }
            Ok(SubRequest::SignIn { server, user, password }) => {
                let result = client.sign_in(&server, &user, &password).and_then(|new| {
                    store.save(&new).map_err(|error| format!("Could not keep the login: {error}"))?;
                    Ok(new)
                });
                if let Ok(new) = &result {
                    jobs.clear();
                    login = Some(new.clone());
                }
                let _ = out.send(SubResponse::SignedIn(result));
            }
            Ok(SubRequest::SignOut) => {
                jobs.clear();
                login = None;
                store.clear();
            }
            Ok(SubRequest::List { request_id, place }) => {
                // a newer search replaces the one before
                let search = |place: &Place| matches!(place, Place::Search(_));
                jobs.retain(|old| old.place != place && !(search(&old.place) && search(&place)));
                jobs.push_back(Job { request_id, place, from: 0, seen: None });
            }
            Ok(SubRequest::Played { song, at }) => {
                if let Some(login) = &login {
                    client.scrobble(login, &song, at);
                }
            }
        }
    }
}

/// One page; the job again if there is more to load.
fn load_page(client: &Client, login: &Login, job: Job, out: &Sender<SubResponse>) -> Option<Job> {
    let first = job.from == 0;
    let (result, next) = match client.page(login, &job.place, job.from) {
        Ok(page) if !first && page.rows.first() == job.seen.as_ref() => (Ok(Vec::new()), None),
        Ok(page) => (Ok(page.rows), page.next),
        Err(message) => (Err(message), None),
    };
    let seen = result.as_ref().ok().and_then(|rows| rows.first().cloned());
    let page = Answer { first, last: next.is_none(), result };
    let request_id = job.request_id;
    let _ = out.send(SubResponse::Rows { request_id, page });
    next.map(|from| Job { from, seen, ..job })
}
