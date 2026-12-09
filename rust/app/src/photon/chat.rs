//! Photon Chat for 1v1.lol 4.46, at /api/mp/1v1/chat: the part the game uses
//! for friends (games/1v1/chat.js in the Node server). A player sets an
//! online status, lists the friends it wants to hear about, and sends
//! private messages: party invites, and the friend request, accept, reject
//! and remove notices (the requests themselves go through 55GMS). Friends are
//! 55GMS's: a status reaches only accepted friends who asked for it, and a
//! private message goes only to a friend or someone with a pending request
//! either way, as 55GMS said within the last minute (so a reject or remove
//! notice still arrives just after the request is gone). Public channels are
//! not kept.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use axum::body::Bytes;
use indexmap::{IndexMap, IndexSet};
use serde_json::json;
use tokio::time::Instant;

use super::game::{self, GameMode};
use super::wire::{Params, RawParams, Value};
use super::{Account, BUILD_446, Gms, Peer, Photon, address, response, uuid};

const SEND_PRIVATE: u8 = 3;
const UPDATE_STATUS: u8 = 5;
const ADD_FRIENDS: u8 = 6;
const REMOVE_FRIENDS: u8 = 7;

const MESSAGE: u8 = 3;
const SENDER: u8 = 5;
const MSG_ID: u8 = 8;
const STATUS: u8 = 10;
const FRIENDS: u8 = 11;
const SKIP_MESSAGE: u8 = 12;
const USER_ID: u8 = 225;

const EVENT_PRIVATE_MESSAGE: u8 = 2;
const EVENT_STATUS_UPDATE: u8 = 4;
const OFFLINE: i32 = 0;
const MAX_FRIENDS: usize = 500;
const MAX_MESSAGE_BYTES: usize = 4096;
pub(super) const MAX_JOBS: usize = 32;
const FRIENDS_CACHE: Duration = Duration::from_secs(60);

/// An account's 55GMS friends: `friends` accepted, `related` those plus
/// pending requests either way.
#[derive(Clone, Default)]
pub(super) struct Friends {
    friends: HashSet<String>,
    related: HashSet<String>,
}

#[derive(Default)]
pub(super) struct Chat {
    // uuid -> peers that set a status
    online: HashMap<String, IndexSet<u64>>,
    // uuid -> (status, raw status message)
    status: HashMap<String, (i32, Option<Vec<u8>>)>,
    // peer -> the friends it listed
    watching: HashMap<u64, HashSet<String>>,
    next_msg: i32,
}

/// A chat operation that needs the player's friends first.
pub(super) struct ChatJob {
    op: u8,
    uuid: String,
    friends: Vec<String>,
    target: Option<String>,
    message: Option<Vec<u8>>,
}

fn status_event(sender: &str, status: &(i32, Option<Vec<u8>>)) -> Bytes {
    let params = Params::from([
        (SENDER, Value::String(sender.to_owned())),
        (STATUS, Value::Int(status.0)),
    ]);
    let mut raw = RawParams::new();
    if let Some(message) = &status.1 {
        raw.insert(MESSAGE, message.clone());
    }
    game::event(EVENT_STATUS_UPDATE, &params, &raw)
}

fn strings(value: Option<&Value>) -> Vec<String> {
    let list: Vec<String> = match value {
        Some(Value::Strings(list)) => list.clone(),
        Some(Value::Objects(list)) => list
            .iter()
            .filter_map(|value| value.text().map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    };
    list.into_iter().take(MAX_FRIENDS).collect()
}

/// The game's friend ID field drops dashes, so a typed friend's id can come
/// without them (as 55GMS accepts it); they are put back.
fn dashed(id: &str) -> String {
    if id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        let id = id.to_ascii_lowercase();
        format!("{}-{}-{}-{}-{}", &id[..8], &id[8..12], &id[12..16], &id[16..20], &id[20..])
    } else {
        id.to_owned()
    }
}

impl Photon {
    fn chat(&self) -> MutexGuard<'_, Chat> {
        self.chat.lock().unwrap_or_else(|err| err.into_inner())
    }

    fn send_to(&self, sends: Vec<(u64, Bytes)>) {
        if sends.is_empty() {
            return;
        }
        let server = self.server(GameMode::OneVOne);
        for (peer, bytes) in sends {
            if let Some(output) = server.peers.get(&peer) {
                output.send(bytes);
            }
        }
    }

    /// `uuid`'s current status (offline when unset) to every peer that
    /// listed it.
    fn tell_watchers(&self, chat: &Chat, uuid: &str) -> Vec<(u64, Bytes)> {
        let status = chat.status.get(uuid).cloned().unwrap_or((OFFLINE, None));
        let bytes = status_event(uuid, &status);
        chat.watching
            .iter()
            .filter(|(_, watched)| watched.contains(uuid))
            .map(|(peer, _)| (*peer, bytes.clone()))
            .collect()
    }

    /// A chat connection closed.
    pub(super) fn chat_closed(&self, peer: u64, uuid: Option<&str>) {
        let sends = {
            let mut chat = self.chat();
            chat.watching.remove(&peer);
            let Some(uuid) = uuid else { return };
            let Some(peers) = chat.online.get_mut(uuid) else {
                return;
            };
            peers.shift_remove(&peer);
            if !peers.is_empty() {
                return;
            }
            chat.online.remove(uuid);
            chat.status.remove(uuid);
            self.tell_watchers(&chat, uuid)
        };
        self.send_to(sends);
    }
}

impl Gms {
    /// The account's friends, kept a minute per account; `fresh` asks again.
    /// Empty when 55GMS is unreachable, so nothing is shown or delivered.
    async fn friends(&self, uuid: &str, fresh: bool) -> Friends {
        let hit = self
            .friends
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .get(uuid)
            .cloned();
        if !fresh && let Some((until, friends)) = &hit && *until > Instant::now() {
            return friends.clone();
        }
        let answer = async {
            let response = self
                .client
                .post(format!("{}/api/1v1/internal/friends", self.base))
                .header("x-mp-secret", &self.secret)
                .json(&json!({ "uuid": uuid }))
                .send()
                .await
                .ok()?;
            if response.status().as_u16() != 200 {
                return None;
            }
            response.json::<serde_json::Value>().await.ok()
        }
        .await;
        let Some(body) = answer.filter(|body| body["friends"].is_array()) else {
            return hit.map(|(_, friends)| friends).unwrap_or_default();
        };
        let list = |key: &str| -> Vec<String> {
            body[key]
                .as_array()
                .map(|list| list.iter().filter_map(|id| id.as_str().map(str::to_owned)).collect())
                .unwrap_or_default()
        };
        let friends: HashSet<String> = list("friends").into_iter().collect();
        let mut related = friends.clone();
        related.extend(list("pending"));
        let entry = Friends { friends, related };
        let mut cache = self.friends.lock().unwrap_or_else(|err| err.into_inner());
        cache.shift_remove(uuid);
        cache.insert(uuid.to_owned(), (Instant::now() + FRIENDS_CACHE, entry.clone()));
        if cache.len() > 10_000 {
            cache.shift_remove_index(0);
        }
        entry
    }
}

pub(super) type FriendsCache = Mutex<IndexMap<String, (Instant, Friends)>>;

impl Peer {
    /// Authenticate on the name server (with the chat AppId) or on /chat. A
    /// chat user id is the plain 55GMS uuid, the id the game's friend list
    /// holds; it is only ever taken from a verified account or a chat token,
    /// never from what the client asks for. Guests get a throwaway id.
    pub(super) fn authenticate_chat(
        &mut self,
        request: super::Auth,
        account: Option<Account>,
        token: Option<String>,
    ) {
        let from_token = token.and_then(|id| id.strip_prefix("chat:").map(str::to_owned));
        let user = account
            .as_ref()
            .map(|account| account.uuid.clone())
            .or(from_token)
            .unwrap_or_else(|| format!("guest:{}", uuid()));
        self.chat_uuid = (!user.starts_with("guest:")).then(|| user.clone());
        self.game.user_id = user.clone();
        self.game.build = BUILD_446;
        self.auth = account;
        self.authenticated = true;
        let mut values = Params::from([
            (225, Value::String(user.clone())),
            (
                221,
                Value::String(self.photon.issue(&format!("chat:{user}"), BUILD_446)),
            ),
        ]);
        if self.context.role == super::Role::Name {
            values.insert(
                230,
                Value::String(address(&self.context.host, self.context.game, "chat")),
            );
        }
        self.emit(response(3, request.op, 0, None, &values));
    }

    /// One chat operation. Those that need the player's friends come back
    /// as a job (chat_fetch, then chat_finish); the rest are answered here.
    pub(super) fn chat_op(
        &mut self,
        op: u8,
        params: &Params,
        raw: &RawParams,
        frame_len: usize,
    ) -> Option<ChatJob> {
        let uuid = self.chat_uuid.clone();
        match op {
            UPDATE_STATUS => {
                let Some(uuid) = uuid else {
                    self.emit(response(3, op, 0, None, &Params::new()));
                    return None;
                };
                let Some(code) = params.get(&STATUS).and_then(Value::int) else {
                    self.reject(op, -2, "Bad status".into());
                    return None;
                };
                let skip = params.get(&SKIP_MESSAGE) == Some(&Value::Bool(true));
                let sends = {
                    let mut chat = self.photon.chat();
                    let before = chat.status.get(&uuid).and_then(|status| status.1.clone());
                    let message = if skip {
                        before
                    } else {
                        raw.get(&MESSAGE)
                            .filter(|_| frame_len <= MAX_MESSAGE_BYTES)
                            .cloned()
                    };
                    chat.status.insert(uuid.clone(), (code, message));
                    chat.online
                        .entry(uuid.clone())
                        .or_default()
                        .insert(self.game.peer_id);
                    self.photon.tell_watchers(&chat, &uuid)
                };
                self.emit(response(3, op, 0, None, &Params::new()));
                self.photon.send_to(sends);
                None
            }
            REMOVE_FRIENDS => {
                let gone = strings(params.get(&FRIENDS));
                if let Some(watched) = self.photon.chat().watching.get_mut(&self.game.peer_id) {
                    for friend in &gone {
                        watched.remove(friend);
                    }
                }
                self.emit(response(3, op, 0, None, &Params::new()));
                None
            }
            ADD_FRIENDS => Some(ChatJob {
                op,
                uuid: uuid.unwrap_or_default(),
                friends: strings(params.get(&FRIENDS)),
                target: None,
                message: None,
            }),
            SEND_PRIVATE => {
                let target = params.get(&USER_ID).and_then(Value::text).map(dashed);
                let message = raw.get(&MESSAGE).cloned();
                if uuid.is_none() || target.is_none() || message.is_none() || frame_len > MAX_MESSAGE_BYTES {
                    self.reject(op, -3, "Not allowed".into());
                    return None;
                }
                Some(ChatJob {
                    op,
                    uuid: uuid.unwrap_or_default(),
                    friends: Vec::new(),
                    target,
                    message,
                })
            }
            _ => {
                self.reject(op, -2, format!("Operation {op} not supported"));
                None
            }
        }
    }

    /// Looks up the job's player's friends: fresh for AddFriends; cached
    /// first for a message, then fresh if the target is not there.
    pub(super) fn chat_fetch(&self, job: ChatJob) -> super::ChatFuture {
        let photon = self.photon.clone();
        Box::pin(async move {
            let Some(gms) = photon.gms.as_ref().filter(|_| !job.uuid.is_empty()) else {
                return (job, Friends::default());
            };
            let mut friends = gms.friends(&job.uuid, job.op == ADD_FRIENDS).await;
            if job.op == SEND_PRIVATE
                && let Some(target) = &job.target
                && !friends.related.contains(target)
            {
                friends = gms.friends(&job.uuid, true).await;
            }
            (job, friends)
        })
    }

    pub(super) fn chat_finish(&mut self, job: ChatJob, friends: Friends) {
        let peer = self.game.peer_id;
        match job.op {
            ADD_FRIENDS => {
                let sends: Vec<(u64, Bytes)> = {
                    let mut chat = self.photon.chat();
                    let watched = chat.watching.entry(peer).or_default();
                    let added: Vec<String> = job
                        .friends
                        .into_iter()
                        .filter(|friend| friends.friends.contains(friend) && watched.insert(friend.clone()))
                        .collect();
                    added
                        .iter()
                        .filter_map(|friend| chat.status.get(friend).map(|status| (peer, status_event(friend, status))))
                        .collect()
                };
                self.emit(response(3, job.op, 0, None, &Params::new()));
                self.photon.send_to(sends);
            }
            SEND_PRIVATE => {
                let (Some(target), Some(message)) = (job.target, job.message) else {
                    return;
                };
                if !friends.related.contains(&target) {
                    self.reject(job.op, -3, "Not a friend".into());
                    return;
                }
                let (id, peers) = {
                    let mut chat = self.photon.chat();
                    chat.next_msg = chat.next_msg.wrapping_add(1) & 0x7fff_ffff;
                    let mut peers: IndexSet<u64> = chat.online.get(&target).cloned().unwrap_or_default();
                    peers.extend(chat.online.get(&job.uuid).into_iter().flatten().copied());
                    (chat.next_msg, peers)
                };
                self.emit(response(3, job.op, 0, None, &Params::from([(MSG_ID, Value::Int(id))])));
                let params = Params::from([
                    (SENDER, Value::String(job.uuid)),
                    (USER_ID, Value::String(target)),
                    (MSG_ID, Value::Int(id)),
                ]);
                let bytes = game::event(EVENT_PRIVATE_MESSAGE, &params, &RawParams::from([(MESSAGE, message)]));
                // The sender's own clients get it too, as Photon does.
                self.photon
                    .send_to(peers.into_iter().map(|peer| (peer, bytes.clone())).collect());
            }
            _ => {}
        }
    }
}
