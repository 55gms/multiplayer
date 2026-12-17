//! The shared Photon lobby and matchmaking roles.

use std::sync::LazyLock;

use indexmap::{IndexMap, IndexSet};
use regex::Regex;

use super::game::{GameMode, apply_create_options};
use super::rooms::{CreateError, RESERVE_MS, Registry, Room, SqlCondition, flag};
use super::wire::{Params, Table, Value, table_set};
use super::{event, response};

const GAME_PROPERTIES: u8 = 248;
const ROOM_NAME: u8 = 255;
const LOBBY_NAME: u8 = 213;
const JOIN_MODE: u8 = 215;
const EXPECTED_USERS: u8 = 238;
const DATA: u8 = 245;
const JOIN_RANDOM: u8 = 225;
const JOIN_GAME: u8 = 226;
const CREATE_GAME: u8 = 227;
const LEAVE_LOBBY: u8 = 228;
const JOIN_LOBBY: u8 = 229;
const FIND_FRIENDS: u8 = 222;
const LOBBY_STATS: u8 = 221;
const SERVER_SETTINGS: u8 = 218;
const NEED_ACCOUNT: i16 = -3;
const NO_MATCH: i16 = 32760;

const PARTY_RESERVE_MS: u64 = 30_000;
const CREATOR_WAIT_MS: u64 = 1500;
const RANKED_CREATOR_WAIT_MS: u64 = 12_000;

pub struct Identity<'a> {
    pub peer: u64,
    pub ip: &'a str,
    pub user: &'a str,
    pub ratings: Option<&'a serde_json::Value>,
    pub address: &'a str,
    pub game: GameMode,
    pub remote_enabled: bool,
}

#[derive(Default)]
pub struct MasterClient {
    lobby: Option<String>,
    last_expected: Option<Table>,
    pending_room: Option<(String, u64)>,
    waiting: Option<PendingSearch>,
    remote_pending: Option<Search>,
}

impl MasterClient {
    pub fn pending(&self) -> bool {
        self.waiting.is_some()
    }
}

#[derive(Default)]
pub struct Master {
    pub registry: Registry,
    lobby_peers: IndexSet<u64>,
    creators: IndexMap<u64, (String, u64)>,
    remote_searches: IndexMap<u64, String>,
    online: IndexMap<String, IndexSet<u64>>,
    user_rooms: IndexMap<String, String>,
}

pub enum Answer {
    Unhandled,
    Frames(Vec<Vec<u8>>),
    Remote,
}

impl Answer {
    fn reply(op: u8, status: i16, debug: Option<&str>, params: &Params) -> Self {
        Self::Frames(vec![response(
            3,
            op,
            status,
            debug.map(str::to_owned),
            params,
        )])
    }

    fn ok(op: u8) -> Self {
        Self::reply(op, 0, None, &Params::new())
    }
    fn error(op: u8, status: i16, debug: &str) -> Self {
        Self::reply(op, status, Some(debug), &Params::new())
    }
}

struct Search {
    params: Params,
    key: String,
    lobby: String,
    ranked_mode: Option<String>,
    sql: Vec<SqlCondition>,
    party: Vec<String>,
}

struct PendingSearch {
    search: Search,
    until: u64,
}

impl Master {
    pub fn connected(&mut self, peer: u64, user: &str) {
        if !user.is_empty() {
            self.online.entry(user.to_owned()).or_default().insert(peer);
        }
    }

    pub fn disconnected(&mut self, peer: u64, user: &str) {
        self.lobby_peers.shift_remove(&peer);
        self.creators.shift_remove(&peer);
        self.remote_searches.shift_remove(&peer);
        if let Some(peers) = self.online.get_mut(user) {
            peers.shift_remove(&peer);
            if peers.is_empty() {
                self.online.shift_remove(user);
            }
        }
    }

    pub fn entered(&mut self, user: String, room: String) {
        if !user.is_empty() {
            self.user_rooms.insert(user, room);
        }
    }

    pub fn left(&mut self, user: &str, room: &str) {
        if self.user_rooms.get(user).is_some_and(|name| name == room) {
            self.user_rooms.shift_remove(user);
        }
    }

    pub fn app_stats(&mut self, peer: u64, game: GameMode) -> Vec<u8> {
        self.lobby_peers.insert(peer);
        let (rooms, players) = (self.registry.count() as i32, self.registry.players() as i32);
        let peers = self.lobby_peers.len() as i32;
        let fields = if game == GameMode::OneVOne {
            [
                (227, Value::Int(peers)),
                (246, Value::Int(players)),
                (229, Value::Int(rooms)),
            ]
        } else {
            [
                (227, Value::Int(peers)),
                (228, Value::Int(rooms)),
                (229, Value::Int(players)),
            ]
        };
        event(226, &Params::from(fields))
    }

    fn game_list(&self, lobby: &str) -> Value {
        let mut list = Table::new();
        for room in self.registry.visible_rooms(lobby) {
            table_set(
                &mut list,
                Value::String(room.name.clone()),
                Value::Table(room.lobby_properties()),
            );
        }
        Value::Table(list)
    }

    fn ranked_refusal(&self, identity: &Identity<'_>, now: u64) -> Option<&'static str> {
        if identity.ratings.is_none() {
            return Some("Sign in to 55GMS to play ranked");
        }
        self.registry
            .in_ranked_room(identity.user, now)
            .then_some("Already in a ranked match")
    }

    fn create_room(
        &mut self,
        client: &mut MasterClient,
        identity: &Identity<'_>,
        name: Option<&str>,
        now: u64,
    ) -> Result<&mut Room, CreateError> {
        if let Some((name, serial)) = client.pending_room.take()
            && self
                .registry
                .get(&name)
                .is_some_and(|room| room.serial == serial && room.actors.is_empty())
        {
            self.registry.remove(&name);
        }
        if !self.registry.pending_allowed(identity.ip) {
            return Err(CreateError::Full);
        }
        let room = self.registry.create(name, now)?;
        room.creator_ip = Some(identity.ip.to_owned());
        client.pending_room = Some((room.name.clone(), room.serial));
        Ok(room)
    }

    fn create_from_search(
        &mut self,
        client: &mut MasterClient,
        identity: &Identity<'_>,
        params: &Params,
        now: u64,
    ) -> Answer {
        let room = match self.create_room(client, identity, text(params, ROOM_NAME), now) {
            Ok(room) => room,
            Err(error) => return creation_error(JOIN_RANDOM, error),
        };
        if let Some(props) = params
            .get(&251)
            .and_then(Value::table)
            .or_else(|| params.get(&GAME_PROPERTIES).and_then(Value::table))
        {
            room.apply_props(props);
        }
        // CheckUserOnJoin | DeleteCacheOnLeave | PublishUserId | BroadcastPropsChangeToAll.
        room.flags = flag::CHECK_USER_ON_JOIN
            | flag::DELETE_CACHE_ON_LEAVE
            | flag::PUBLISH_USER_ID
            | flag::BROADCAST_PROPS_CHANGE_TO_ALL;
        room.creator_user_id = Some(identity.user.to_owned());
        send_to_room(JOIN_RANDOM, identity, room, &[], now)
    }

    fn search(&mut self, identity: &Identity<'_>, search: &Search, now: u64) -> Option<Answer> {
        let expected = search.params.get(&GAME_PROPERTIES).and_then(Value::table);
        let room = if let Some(mode) = &search.ranked_mode {
            self.registry.closest_ranked(
                expected,
                identity.user,
                &search.lobby,
                &search.sql,
                now,
                rating(identity, mode),
            )
        } else {
            let mut party = search.party.clone();
            if !party.iter().any(|member| member == identity.user) {
                party.push(identity.user.to_owned());
            }
            let one = identity.game == GameMode::OneVOne;
            self.registry.find_random(
                expected,
                identity.user,
                &search.lobby,
                &search.sql,
                now,
                |room| {
                    if one {
                        !room.ranked && room.has_space_for_all(&party, now)
                    } else {
                        room.has_space_for_all(&party, now)
                    }
                },
            )
        };
        room.map(|room| send_to_room(JOIN_RANDOM, identity, room, &search.party, now))
    }

    fn creator_pending(&mut self, peer: u64, search: &Search, now: u64) -> bool {
        self.creators
            .retain(|_, (_, at)| now.saturating_sub(*at) <= RANKED_CREATOR_WAIT_MS);
        let wait = search_wait(search);
        self.creators.iter().any(|(&other, (key, at))| {
            other != peer && key == &search.key && now.saturating_sub(*at) <= wait
        })
    }

    fn no_match(&mut self, identity: &Identity<'_>, search: Search, now: u64) -> Answer {
        self.creators.insert(identity.peer, (search.key, now));
        Answer::error(JOIN_RANDOM, NO_MATCH, "No match found")
    }

    pub fn poll(
        &mut self,
        client: &mut MasterClient,
        identity: &Identity<'_>,
        now: u64,
    ) -> Option<Answer> {
        let PendingSearch { search, until } = client.waiting.take()?;
        if let Some(found) = self.search(identity, &search, now) {
            return Some(found);
        }
        if now > until || !self.creator_pending(identity.peer, &search, now) {
            Some(self.no_match(identity, search, now))
        } else {
            client.waiting = Some(PendingSearch { search, until });
            None
        }
    }

    // A local room (or its creator) may have appeared during either login.
    // Only forward the search when it is still alone and login succeeded.
    pub fn finish_remote_login(
        &mut self,
        client: &mut MasterClient,
        identity: &Identity<'_>,
        connected: bool,
        now: u64,
    ) -> Answer {
        self.remote_searches.shift_remove(&identity.peer);
        let Some(search) = client.remote_pending.take() else {
            return Answer::Unhandled;
        };
        if identity.game == GameMode::OneVOne {
            if let Some(found) = self.search(identity, &search, now) {
                return found;
            }
            if self.creator_pending(identity.peer, &search, now) {
                client.waiting = Some(PendingSearch {
                    until: now + search_wait(&search),
                    search,
                });
                return Answer::Frames(Vec::new());
            }
            if !connected {
                return self.no_match(identity, search, now);
            }
        } else if !connected {
            return self.create_from_search(client, identity, &search.params, now);
        }
        Answer::Remote
    }

    pub fn handle(
        &mut self,
        client: &mut MasterClient,
        identity: &Identity<'_>,
        op: u8,
        params: Params,
        now: u64,
    ) -> Answer {
        let one = identity.game == GameMode::OneVOne;
        match op {
            JOIN_LOBBY if one => {
                let lobby = text(&params, LOBBY_NAME).unwrap_or_default();
                client.lobby = Some(lobby.to_owned());
                Answer::Frames(vec![
                    response(3, op, 0, None, &Params::new()),
                    event(230, &Params::from([(222, self.game_list(lobby))])),
                ])
            }
            LEAVE_LOBBY => {
                client.lobby = None;
                Answer::ok(op)
            }
            JOIN_LOBBY | LOBBY_STATS | SERVER_SETTINGS => Answer::ok(op),
            FIND_FRIENDS => {
                let ids = strings(params.get(&1))
                    .into_iter()
                    .take(64)
                    .collect::<Vec<_>>();
                let (online, rooms) = ids
                    .into_iter()
                    .map(|id| {
                        (
                            id.is_some_and(|id| self.online.contains_key(id)),
                            id.and_then(|id| self.user_rooms.get(id).cloned())
                                .unwrap_or_default(),
                        )
                    })
                    .unzip();
                Answer::reply(
                    op,
                    0,
                    None,
                    &Params::from([(1, Value::Bools(online)), (2, Value::Strings(rooms))]),
                )
            }
            JOIN_RANDOM => {
                if client.waiting.is_some() || client.remote_pending.is_some() {
                    return Answer::error(op, NEED_ACCOUNT, "Already searching");
                }
                let lobby = text(&params, LOBBY_NAME).unwrap_or_default().to_owned();
                let expected = params.get(&GAME_PROPERTIES).and_then(Value::table);
                let sql_text = text(&params, DATA).unwrap_or_default();
                let sql = if one {
                    parse_sql(sql_text).unwrap_or_default()
                } else {
                    Vec::new()
                };
                let key_parts = expected
                    .map(|table| Value::Table(table.clone()).encoded())
                    .unwrap_or_default();
                let mode = mode_of(expected, &sql);
                let ranked_mode = one
                    .then_some(mode)
                    .flatten()
                    .filter(|mode| mode.ends_with("_Competitive"));
                let key = ranked_mode.as_ref().map_or_else(
                    || format!("{lobby}|{sql_text}|{key_parts:?}"),
                    |mode| format!("ranked|{lobby}|{mode}"),
                );
                if ranked_mode.is_some()
                    && let Some(refusal) = self.ranked_refusal(identity, now)
                {
                    return Answer::error(op, NEED_ACCOUNT, refusal);
                }
                if one {
                    client.last_expected = expected.cloned();
                    client.lobby = Some(lobby.clone());
                }
                let party = if one { party(&params) } else { Vec::new() };
                let sql = if ranked_mode.is_some() {
                    sql.into_iter()
                        .filter(|c| matches!(c, SqlCondition::Equal(..)))
                        .collect()
                } else {
                    sql
                };
                let search = Search {
                    lobby,
                    ranked_mode,
                    key,
                    sql,
                    params,
                    party,
                };
                if let Some(answer) = self.search(identity, &search, now) {
                    return answer;
                }
                if one && self.creator_pending(identity.peer, &search, now) {
                    client.waiting = Some(PendingSearch {
                        until: now + search_wait(&search),
                        search,
                    });
                    return Answer::Frames(Vec::new());
                }
                if identity.remote_enabled
                    && search.ranked_mode.is_none()
                    && search.party.iter().all(|member| member == identity.user)
                {
                    if one {
                        // The second search creates here. The first rechecks
                        // local rooms when its remote login finishes.
                        if self.remote_searches.values().any(|key| key == &search.key) {
                            return self.no_match(identity, search, now);
                        }
                        self.remote_searches.insert(identity.peer, search.key.clone());
                    }
                    client.remote_pending = Some(search);
                    return Answer::Remote;
                }
                if one {
                    self.no_match(identity, search, now)
                } else {
                    self.create_from_search(client, identity, &search.params, now)
                }
            }
            CREATE_GAME => {
                self.creators.shift_remove(&identity.peer);
                let props = params
                    .get(&GAME_PROPERTIES)
                    .and_then(Value::table)
                    .or(client.last_expected.as_ref());
                let mode = mode_of(props, &[]).filter(|mode| one && mode.ends_with("_Competitive"));
                if mode.is_some()
                    && let Some(refusal) = self.ranked_refusal(identity, now)
                {
                    return Answer::error(op, NEED_ACCOUNT, refusal);
                }
                let expected = client.last_expected.clone();
                let lobby = client.lobby.clone();
                let room = match self.create_room(client, identity, text(&params, ROOM_NAME), now) {
                    Ok(room) => room,
                    Err(error) => return creation_error(op, error),
                };
                if let Some(mode) = mode {
                    room.ranked = true;
                    room.creator_rating = rating(identity, &mode);
                    room.mode = Some(mode);
                }
                if one {
                    if !params.contains_key(&GAME_PROPERTIES)
                        && let Some(expected) = &expected
                    {
                        room.apply_props(expected);
                    }
                    if !params.contains_key(&LOBBY_NAME)
                        && let Some(lobby) = lobby
                    {
                        room.lobby_name = lobby;
                    }
                }
                apply_create_options(room, identity.game, &params);
                room.creator_user_id = Some(identity.user.to_owned());
                send_to_room(
                    op,
                    identity,
                    room,
                    &if one { party(&params) } else { Vec::new() },
                    now,
                )
            }
            JOIN_GAME => {
                let name = text(&params, ROOM_NAME).unwrap_or_default();
                let room = if let Some(existing) = self.registry.get(name) {
                    if existing.ranked
                        && let Some(refusal) = self.ranked_refusal(identity, now)
                    {
                        return Answer::error(op, NEED_ACCOUNT, refusal);
                    }
                    self.registry
                        .get_mut(name)
                        .expect("room was just looked up")
                } else if params.get(&JOIN_MODE).and_then(Value::int) == Some(1) {
                    let room =
                        match self.create_room(client, identity, text(&params, ROOM_NAME), now) {
                            Ok(room) => room,
                            Err(error) => return creation_error(op, error),
                        };
                    apply_create_options(room, identity.game, &params);
                    room.creator_user_id = Some(identity.user.to_owned());
                    room
                } else {
                    return Answer::error(op, 32758, "Game does not exist");
                };
                if !room.is_open {
                    return Answer::error(op, 32764, "Game closed");
                }
                if !room.has_space_for(identity.user, now) {
                    return Answer::error(op, 32765, "Game full");
                }
                send_to_room(op, identity, room, &[], now)
            }
            _ => Answer::Unhandled,
        }
    }
}

fn creation_error(op: u8, error: CreateError) -> Answer {
    match error {
        CreateError::Taken => Answer::error(op, 32766, "A game with this name exists"),
        CreateError::Full => Answer::error(op, 32762, "Server full"),
    }
}

fn search_wait(search: &Search) -> u64 {
    if search.ranked_mode.is_some() {
        RANKED_CREATOR_WAIT_MS
    } else {
        CREATOR_WAIT_MS
    }
}

fn send_to_room(
    op: u8,
    identity: &Identity<'_>,
    room: &mut Room,
    party: &[String],
    now: u64,
) -> Answer {
    room.reserve(identity.user, now, RESERVE_MS);
    for member in party
        .iter()
        .filter(|member| member.as_str() != identity.user)
    {
        room.reserve(member, now, PARTY_RESERVE_MS);
    }
    Answer::reply(
        op,
        0,
        None,
        &Params::from([
            (ROOM_NAME, Value::String(room.name.clone())),
            (230, Value::String(identity.address.to_owned())),
        ]),
    )
}

fn text(params: &Params, field: u8) -> Option<&str> {
    params.get(&field).and_then(Value::text)
}

fn strings(value: Option<&Value>) -> Vec<Option<&str>> {
    match value {
        Some(Value::Strings(strings)) => strings.iter().map(|text| Some(text.as_str())).collect(),
        Some(Value::Objects(values)) => values.iter().map(Value::text).collect(),
        _ => Vec::new(),
    }
}

fn party(params: &Params) -> Vec<String> {
    let mut unique = IndexSet::new();
    for id in strings(params.get(&EXPECTED_USERS)).into_iter().flatten() {
        if !id.is_empty() && id.encode_utf16().count() <= 64 {
            unique.insert(id.to_owned());
            if unique.len() == 16 {
                break;
            }
        }
    }
    unique.into_iter().collect()
}

fn mode_of(expected: Option<&Table>, sql: &[SqlCondition]) -> Option<String> {
    for part in sql {
        if let SqlCondition::Equal(field, Value::String(mode)) = part
            && field == "C0"
        {
            return Some(mode.clone());
        }
    }
    expected?.get("s:C0")?.1.text().map(str::to_owned)
}

fn rating(identity: &Identity<'_>, mode: &str) -> f64 {
    identity
        .ratings
        .and_then(|ratings| ratings.get(mode))
        .and_then(serde_json::Value::as_f64)
        .unwrap_or_default()
}

fn parse_sql(sql: &str) -> Option<Vec<SqlCondition>> {
    static AND: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\s+AND\s+").expect("SQL AND pattern"));
    static EQUAL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(C[0-9])\s*=\s*(?:'((?:[^']|'')*)'|(-?[0-9]+))$")
            .expect("SQL equality pattern")
    });
    static LEFT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(-?[0-9]+(?:\.[0-9]+)?)\s*(>=|<=)\s*(C[0-9])$")
            .expect("SQL left comparison")
    });
    static RIGHT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(C[0-9])\s*(>=|<=)\s*(-?[0-9]+(?:\.[0-9]+)?)$")
            .expect("SQL right comparison")
    });
    AND.split(sql)
        .map(|part| {
            let part = part.trim();
            let part = part.strip_prefix('(').map_or(part, str::trim_start);
            let part = part.strip_suffix(')').map_or(part, str::trim_end);
            if let Some(captures) = EQUAL.captures(part) {
                let value = if let Some(text) = captures.get(2) {
                    Value::String(text.as_str().replace("''", "'"))
                } else {
                    Value::Int(captures[3].parse().ok()?)
                };
                return Some(SqlCondition::Equal(captures[1].to_ascii_uppercase(), value));
            }
            if let Some(captures) = LEFT.captures(part) {
                let (field, number) = (captures[3].to_ascii_uppercase(), captures[1].parse().ok()?);
                return Some(if &captures[2] == ">=" {
                    SqlCondition::AtMost(field, number)
                } else {
                    SqlCondition::AtLeast(field, number)
                });
            }
            let captures = RIGHT.captures(part)?;
            let (field, number) = (captures[1].to_ascii_uppercase(), captures[3].parse().ok()?);
            Some(if &captures[2] == "<=" {
                SqlCondition::AtMost(field, number)
            } else {
                SqlCondition::AtLeast(field, number)
            })
        })
        .collect()
}
