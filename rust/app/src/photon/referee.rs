//! Decide 1v1.lol results from the relayed Photon traffic and report them to 55GMS.

use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex, MutexGuard, OnceLock},
    time::Duration,
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use indexmap::IndexSet;
use reqwest::StatusCode;
use serde_json::{Value as Json, json};
use tokio::sync::Notify;

use super::{
    unix_millis,
    wire::{Error, Params, Reader, Table, Value, table_set},
};

const RPC_EVENT: u8 = 200;
// Per-match caps on the challenge counters (55GMS caps them again).
const MAX_BUILDS: u32 = 5000;
const MAX_SECONDS: u64 = 3600;

/// RPC indices of one game build (docs/1v1-match-events.md): the hit
/// (shooter -> victim's view), the death ([dead, killer] from the dead
/// player), the shot and a building placed.
struct Rpcs {
    take_hit: i64,
    died: i64,
    shot: i64,
    build: i64,
    // Modes whose winner can be read; the rest give nothing.
    readable: &'static [&'static str],
}

const RPCS_3800: Rpcs = Rpcs {
    take_hit: 7,
    died: 24,
    shot: 17,
    build: 34,
    readable: &["1v1", "1v1_Competitive"],
};
const RPCS_446: Rpcs = Rpcs {
    take_hit: 28,
    died: 21,
    shot: 11,
    build: 6,
    readable: &["1v1_Competitive"],
};

fn rpcs(build: &str) -> &'static Rpcs {
    if build == super::BUILD_446 { &RPCS_446 } else { &RPCS_3800 }
}
const HIT_WINDOW_MS: u64 = 15_000;
const SHOT_BEFORE_HIT_MS: u64 = 2_000;
const MAX_HITS_PER_SECOND: u32 = 15;
const ROUND_MS: u64 = 170_000;
const QUEUE_MAX: usize = 500;

#[derive(Clone, Copy)]
pub(super) struct MatchMeta<'a> {
    pub name: &'a str,
    pub created: u64,
    pub mode: Option<&'a str>,
    pub rated: bool,
    pub build: &'a str,
}

struct HitRate {
    since: u64,
    count: u32,
}

struct Death {
    dead: i32,
    killer: Option<i64>,
    backed: bool,
}

#[derive(Default)]
pub(super) struct Referee {
    started_at: Option<u64>,
    over: bool,
    posted: bool,
    void: Option<String>,
    players: HashMap<i32, Option<String>>,
    hits: HashMap<(i32, i64), u64>,
    shots: HashMap<i32, u64>,
    rate: HashMap<i32, HitRate>,
    deaths: Vec<Death>,
    left: IndexSet<i32>,
    builds: HashMap<i32, u32>,
    left_at: HashMap<i32, u64>,
}

fn now() -> u64 {
    unix_millis() as u64
}

fn integer(value: &Value) -> Option<i64> {
    if let Some(number) = value.int() {
        return Some(i64::from(number));
    }
    let number = match value {
        Value::Long(number) => *number as f64,
        Value::Float(number) => f64::from(*number),
        Value::Double(number) => *number,
        _ => return None,
    };
    (number.is_finite()
        && number.fract() == 0.0
        && number >= i64::MIN as f64
        && number < i64::MAX as f64)
        .then_some(number as i64)
}

fn byte_keyed(table: &Table, index: u8) -> Option<&Value> {
    table.values().find_map(|(key, value)| {
        let matches = match *key {
            Value::Byte(key) => key == index,
            Value::Int(key) => key == i32::from(index),
            _ => false,
        };
        matches.then_some(value)
    })
}

fn mode_from(props: &Table) -> Option<&str> {
    props.get("s:C0").and_then(|(_, mode)| mode.text())
}

impl Referee {
    pub(super) fn on_join(&mut self, actor: i32, uuid: Option<&str>) {
        self.players.insert(
            actor,
            uuid.filter(|uuid| !uuid.is_empty()).map(str::to_owned),
        );
    }

    pub(super) fn on_event(
        &mut self,
        room_name: &str,
        build: &str,
        actor: i32,
        code: u8,
        data: Option<&Value>,
    ) {
        if code != RPC_EVENT || self.started_at.is_none() || self.over {
            return;
        }
        let Some(table) = data.and_then(Value::table) else {
            return;
        };
        let time = now();
        let rpc = rpcs(build);
        match byte_keyed(table, 5).and_then(integer) {
            Some(index) if index == rpc.shot => {
                self.shots.insert(actor, time);
            }
            Some(index) if index == rpc.build => {
                let count = self.builds.entry(actor).or_default();
                *count = (*count + 1).min(MAX_BUILDS);
            }
            Some(index) if index == rpc.take_hit => {
                let Some(view) = byte_keyed(table, 0).and_then(integer) else {
                    return;
                };
                let victim = view.div_euclid(1000);
                if victim == 0 || victim == i64::from(actor) {
                    return;
                }
                let rate = self.rate.entry(actor).or_insert(HitRate {
                    since: time,
                    count: 0,
                });
                if time.saturating_sub(rate.since) < 1000 {
                    rate.count += 1;
                } else {
                    *rate = HitRate {
                        since: time,
                        count: 1,
                    };
                }
                if rate.count > MAX_HITS_PER_SECOND && self.void.is_none() {
                    let reason = format!("hit_rate:{actor}");
                    log(
                        "referee_void",
                        json!({ "room": room_name, "reason": reason }),
                    );
                    self.void = Some(reason);
                }
                if self
                    .shots
                    .get(&actor)
                    .is_some_and(|since| time.saturating_sub(*since) <= SHOT_BEFORE_HIT_MS)
                {
                    self.hits.insert((actor, victim), time);
                }
            }
            Some(index) if index == rpc.died => {
                let Some(Value::Objects(args)) = byte_keyed(table, 4) else {
                    return;
                };
                let [dead, killer, ..] = args.as_slice() else {
                    return;
                };
                let dead = integer(dead);
                let killer = integer(killer);
                if dead != Some(i64::from(actor)) {
                    log(
                        "referee_ignored",
                        json!({ "room": room_name, "from": actor, "dead": dead, "killer": killer }),
                    );
                    return;
                }
                let backed = killer
                    .and_then(|killer| i32::try_from(killer).ok())
                    .filter(|killer| *killer != actor)
                    .and_then(|killer| self.hits.get(&(killer, i64::from(actor))))
                    .is_some_and(|since| time.saturating_sub(*since) <= HIT_WINDOW_MS);
                self.deaths.push(Death {
                    dead: actor,
                    killer,
                    backed,
                });
                log(
                    "referee_death",
                    json!({ "room": room_name, "dead": actor, "killer": killer, "backed": backed }),
                );
            }
            _ => {}
        }
    }

    pub(super) fn on_room_props<'a>(
        &mut self,
        meta: MatchMeta<'_>,
        props: &Value,
        actors: impl IntoIterator<Item = (i32, Option<&'a str>)>,
    ) -> Option<Json> {
        let table = props.table()?;
        if self.started_at.is_none()
            && table
                .get("s:gameStarted")
                .is_some_and(|(_, flag)| *flag == Value::Bool(true))
        {
            self.started_at = Some(now());
            for (actor, uuid) in actors {
                self.on_join(actor, uuid);
            }
        }
        if self.started_at.is_some()
            && !self.over
            && table
                .get("s:gameOver")
                .is_some_and(|(_, flag)| *flag == Value::Bool(true))
        {
            self.over = true;
            return self.decide(meta, "game_over");
        }
        None
    }

    pub(super) fn on_leave(&mut self, meta: MatchMeta<'_>, actor: i32) -> Option<Json> {
        if self.started_at.is_none() || self.over || self.posted {
            return None;
        }
        self.left.insert(actor);
        self.left_at.insert(actor, now());
        self.decide(meta, "left")
    }

    fn decide(&mut self, meta: MatchMeta<'_>, reason: &str) -> Option<Json> {
        if self.posted {
            return None;
        }
        let mode = meta
            .mode
            .filter(|mode| rpcs(meta.build).readable.contains(mode))?;
        let mut actors: Vec<_> = self.players.keys().copied().collect();
        actors.sort_unstable();
        let &[a, b] = actors.as_slice() else {
            return None;
        };
        self.posted = true;
        let loser = self.deaths.first().map(|death| death.dead).or_else(|| {
            (reason == "left")
                .then(|| self.left.first().copied())
                .flatten()
        });
        let early = loser.is_none() && now().saturating_sub(self.started_at?) < ROUND_MS;
        if let Some(reason_void) = self.void.as_deref().or(early.then_some("early_over")) {
            log(
                "referee_result",
                json!({
                    "room": meta.name, "reason": reason, "mode": mode, "winner": null,
                    "void": reason_void, "posted": false,
                }),
            );
            return None;
        }
        let winner = loser.map(|loser| usize::from(loser == a));
        let teams: Vec<_> = [a, b]
            .into_iter()
            .map(|actor| {
                self.players[&actor]
                    .as_ref()
                    .into_iter()
                    .collect::<Vec<_>>()
            })
            .collect();
        let time = now();
        let started = self.started_at.unwrap_or(time);
        let players: Vec<_> = [a, b].into_iter().filter_map(|actor| {
            let uuid = self.players[&actor].as_deref()?;
            let kills = self.deaths.iter().filter(|death| death.backed && death.killer == Some(i64::from(actor))).count();
            let deaths = self.deaths.iter().filter(|death| death.dead == actor).count();
            // Challenge counters: buildings placed and whole seconds played.
            let ended = self.left_at.get(&actor).copied().unwrap_or(time);
            let counters = json!({
                "Build": self.builds.get(&actor).copied().unwrap_or(0),
                "SpendSecondsInMatch": (ended.saturating_sub(started) / 1000).min(MAX_SECONDS),
            });
            Some(json!({ "uuid": uuid, "kills": kills, "deaths": deaths, "left": self.left.contains(&actor) && loser == Some(actor), "counters": counters }))
        }).collect();
        log(
            "referee_result",
            json!({
                "room": meta.name, "reason": reason, "mode": mode, "winner": winner, "accounts": players.len(),
            }),
        );
        if players.is_empty() {
            return None;
        }
        Some(json!({
            "matchId": format!("{}:{}", meta.name, meta.created),
            "mode": mode, "rated": meta.rated, "teams": teams, "winner": winner, "players": players,
        }))
    }
}

const MSG_OPERATION: u8 = 2;
const MSG_RESPONSE: u8 = 3;
const MSG_EVENT: u8 = 4;
const OP_JOIN_RANDOM: u8 = 225;
const OP_JOIN: u8 = 226;
const OP_CREATE: u8 = 227;
const OP_PROPERTIES: u8 = 252;
const OP_RAISE: u8 = 253;
const OP_LEAVE: u8 = 254;
const ROOM_NAME: u8 = 255;
const ACTOR_NR: u8 = 254;
const TARGET_ACTOR_NR: u8 = 253;
const PROPERTIES: u8 = 251;
const PLAYER_PROPERTIES: u8 = 249;
const GAME_PROPERTIES: u8 = 248;
const EVENT_DATA: u8 = 245;
const EVENT_CODE: u8 = 244;
const EVENT_JOIN: u8 = 255;
const EVENT_LEAVE: u8 = 254;
const EVENT_PROPERTIES: u8 = 253;

fn nr(params: &Params, key: u8) -> Option<i32> {
    params
        .get(&key)
        .and_then(integer)
        .and_then(|nr| i32::try_from(nr).ok())
        .filter(|nr| *nr != 0)
}

struct RemoteRoom {
    name: String,
    build: &'static str,
    created: u64,
    own: i32,
    props: Table,
    actors: IndexSet<i32>,
    referee: Referee,
}

impl RemoteRoom {
    fn leave(&mut self, actor: i32) {
        if self.actors.shift_remove(&actor)
            && let Some(result) = self.referee.on_leave(
                MatchMeta {
                    name: &self.name,
                    created: self.created,
                    mode: mode_from(&self.props),
                    rated: false,
                    build: self.build,
                },
                actor,
            )
        {
            post_match(result);
        }
    }

    fn room_props(&mut self, props: Option<&Value>, sender: Option<i32>, uuid: &str) {
        let Some(Value::Table(changes)) = props else {
            return;
        };
        for (key, value) in changes.values() {
            if let Value::String(_) = key {
                if *value == Value::Null {
                    self.props.shift_remove(&key.key());
                } else {
                    table_set(&mut self.props, key.clone(), value.clone());
                }
            }
        }
        self.actors.insert(sender.unwrap_or(self.own));
        if let Some(result) = self.referee.on_room_props(
            MatchMeta {
                name: &self.name,
                created: self.created,
                mode: mode_from(&self.props),
                rated: false,
                build: self.build,
            },
            props.unwrap_or(&Value::Null),
            self.actors
                .iter()
                .copied()
                .map(|actor| (actor, (actor == self.own).then_some(uuid))),
        ) {
            post_match(result);
        }
    }
}

/// An observer on a remote relay's own messages and its upstream messages.
pub(super) struct RemoteReferee {
    uuid: String,
    build: &'static str,
    room: Option<RemoteRoom>,
    asked: Option<String>,
}

impl RemoteReferee {
    pub(super) fn new(uuid: Option<&str>, build: &'static str) -> Option<Self> {
        let uuid = uuid.filter(|uuid| !uuid.is_empty())?;
        if !accounts_enabled() {
            return None;
        }
        Some(Self {
            uuid: uuid.to_owned(),
            build,
            room: None,
            asked: None,
        })
    }

    pub(super) fn out(&mut self, bytes: &[u8]) {
        if let Err(error) = self.observe_out(bytes) {
            log(
                "remote_referee_error",
                json!({ "error": error.to_string() }),
            );
        }
    }

    pub(super) fn inbound(&mut self, bytes: &[u8]) {
        if let Err(error) = self.observe_inbound(bytes) {
            log(
                "remote_referee_error",
                json!({ "error": error.to_string() }),
            );
        }
    }

    pub(super) fn end(&mut self) {
        if let Some(room) = &mut self.room {
            room.leave(room.own);
        }
    }

    fn joined(&mut self, params: Params) {
        let Some(own) = nr(&params, ACTOR_NR) else {
            return;
        };
        self.end();
        let name = match params.get(&ROOM_NAME) {
            Some(Value::Null) | None => self.asked.as_deref(),
            Some(value) => value.text(),
        };
        let name = name.filter(|name| !name.is_empty()).map_or_else(
            || URL_SAFE_NO_PAD.encode(rand::random::<[u8; 9]>()),
            |name| String::from_utf16_lossy(&name.encode_utf16().take(64).collect::<Vec<_>>()),
        );
        let mut actors = IndexSet::from([own]);
        if let Some(table) = params.get(&PLAYER_PROPERTIES).and_then(Value::table) {
            actors.extend(
                table
                    .values()
                    .filter_map(|(key, _)| integer(key))
                    .filter_map(|nr| i32::try_from(nr).ok())
                    .filter(|nr| *nr > 0),
            );
        }
        let mut room = RemoteRoom {
            name: format!("remote:{name}"),
            build: self.build,
            created: now(),
            own,
            props: Table::new(),
            actors,
            referee: Referee::default(),
        };
        room.room_props(params.get(&GAME_PROPERTIES), Some(own), &self.uuid);
        self.room = Some(room);
    }

    fn observe_out(&mut self, bytes: &[u8]) -> Result<(), Error> {
        let [0xf3, MSG_OPERATION, op, data @ ..] = bytes else {
            return Ok(());
        };
        if matches!(*op, OP_JOIN | OP_CREATE) {
            let params = Reader::new(data).params()?;
            self.asked = params
                .get(&ROOM_NAME)
                .and_then(Value::text)
                .map(str::to_owned);
            return Ok(());
        }
        let Some(room) = &mut self.room else {
            return Ok(());
        };
        match *op {
            OP_LEAVE => room.leave(room.own),
            OP_RAISE => {
                let params = Reader::new(data).params()?;
                if params.get(&EVENT_CODE).and_then(integer) == Some(i64::from(RPC_EVENT)) {
                    room.actors.insert(room.own);
                    room.referee
                        .on_event(&room.name, room.build, room.own, RPC_EVENT, params.get(&EVENT_DATA));
                }
            }
            OP_PROPERTIES => {
                let params = Reader::new(data).params()?;
                if nr(&params, ACTOR_NR).is_none() {
                    room.room_props(params.get(&PROPERTIES), Some(room.own), &self.uuid);
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn observe_inbound(&mut self, bytes: &[u8]) -> Result<(), Error> {
        let [0xf3, kind, code, data @ ..] = bytes else {
            return Ok(());
        };
        if *kind == MSG_RESPONSE {
            if matches!(*code, OP_JOIN | OP_CREATE | OP_JOIN_RANDOM)
                && let [0, 0, response @ ..] = data
                && !response.is_empty()
            {
                let mut reader = Reader::new(response);
                reader.read_value()?;
                self.joined(reader.params()?);
            }
            return Ok(());
        }
        if *kind != MSG_EVENT
            || !matches!(
                *code,
                RPC_EVENT | EVENT_JOIN | EVENT_LEAVE | EVENT_PROPERTIES
            )
        {
            return Ok(());
        }
        let Some(room) = &mut self.room else {
            return Ok(());
        };
        let params = Reader::new(data).params()?;
        let sender = nr(&params, ACTOR_NR);
        if *code == EVENT_PROPERTIES {
            if nr(&params, TARGET_ACTOR_NR).is_none() {
                room.room_props(params.get(&PROPERTIES), sender, &self.uuid);
            }
        } else if let Some(sender) = sender.filter(|sender| *sender != room.own) {
            match *code {
                RPC_EVENT if room.actors.contains(&sender) => {
                    room.referee
                        .on_event(&room.name, room.build, sender, RPC_EVENT, params.get(&EVENT_DATA));
                }
                EVENT_JOIN => {
                    room.actors.insert(sender);
                }
                EVENT_LEAVE => room.leave(sender),
                _ => {}
            }
        }
        Ok(())
    }
}

static MATCHES: OnceLock<Option<Arc<MatchQueue>>> = OnceLock::new();

fn accounts_enabled() -> bool {
    std::env::var("MP_SHARED_SECRET").is_ok_and(|secret| secret.encode_utf16().count() >= 16)
}

#[derive(Default)]
struct QueueState {
    waiting: VecDeque<Json>,
    sending: bool,
}

struct MatchQueue {
    client: reqwest::Client,
    url: String,
    secret: String,
    state: Mutex<QueueState>,
    ready: Notify,
}

pub(super) fn post_match(result: Json) {
    if let Some(queue) = MATCHES.get_or_init(MatchQueue::start) {
        queue.push(result);
    }
}

pub(super) fn queue_size() -> usize {
    MATCHES.get().and_then(Option::as_ref).map_or(0, |queue| {
        let state = queue.state();
        state.waiting.len() + usize::from(state.sending)
    })
}

impl MatchQueue {
    fn start() -> Option<Arc<Self>> {
        if !accounts_enabled() {
            return None;
        }
        let secret = std::env::var("MP_SHARED_SECRET").ok()?;
        let base = std::env::var("GMS_INTERNAL_URL")
            .ok()
            .filter(|url| !url.is_empty())
            .unwrap_or_else(|| "http://127.0.0.1:8080".into());
        let queue = Arc::new(Self {
            client: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(10))
                .build()
                .ok()?,
            url: format!("{}/api/1v1/internal/match", base.trim_end_matches('/')),
            secret,
            state: Mutex::new(QueueState::default()),
            ready: Notify::new(),
        });
        tokio::spawn(Arc::clone(&queue).flush());
        Some(queue)
    }

    fn state(&self) -> MutexGuard<'_, QueueState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn push(&self, result: Json) {
        let mut state = self.state();
        if state.waiting.len() + usize::from(state.sending) >= QUEUE_MAX
            && let Some(dropped) = state.waiting.pop_front()
        {
            log(
                "match_dropped",
                json!({ "matchId": dropped["matchId"], "reason": "queue_full" }),
            );
        }
        state.waiting.push_back(result);
        self.ready.notify_one();
    }

    async fn flush(self: Arc<Self>) {
        loop {
            let result = {
                let mut state = self.state();
                let result = state.waiting.pop_front();
                state.sending = result.is_some();
                result
            };
            let Some(result) = result else {
                self.ready.notified().await;
                continue;
            };
            let mut backoff = 1000;
            loop {
                let response = self
                    .client
                    .post(&self.url)
                    .header("x-mp-secret", &self.secret)
                    .json(&result)
                    .send()
                    .await;
                let error = match response {
                    Ok(response) => {
                        let status = response.status();
                        if !status.is_server_error() && status != StatusCode::FORBIDDEN {
                            let body: Json = response.json().await.unwrap_or_default();
                            log(
                                "match_posted",
                                json!({
                                    "matchId": result["matchId"], "status": status.as_u16(), "applied": body["applied"],
                                }),
                            );
                            break;
                        }
                        format!("HTTP {}", status.as_u16())
                    }
                    Err(error) => error.to_string(),
                };
                log(
                    "match_post_failed",
                    json!({ "matchId": result["matchId"], "error": error, "retryMs": backoff }),
                );
                tokio::time::sleep(Duration::from_millis(backoff)).await;
                backoff = (backoff * 2).min(60_000);
            }
            self.state().sending = false;
        }
    }
}

fn log(event: &str, mut fields: Json) {
    fields["event"] = event.into();
    println!("{fields}");
}
