//! Shared game-server operations for 1v1 and Smash Karts.

use axum::body::Bytes;

use super::referee::{self, MatchMeta};
use super::rooms::{self, Actor, CacheEntry, Registry, Room, flag};
use super::wire::{Params, RawParams, Reader, Table, Value, Writer};

const CREATOR_WAIT_MS: u64 = 5_000;
const CREATE_IF_NOT_EXISTS: i32 = 1;

mod op {
    pub const CREATE_GAME: u8 = 227;
    pub const JOIN_GAME: u8 = 226;
    pub const LEAVE: u8 = 254;
    pub const RAISE_EVENT: u8 = 253;
    pub const SET_PROPERTIES: u8 = 252;
    pub const GET_PROPERTIES: u8 = 251;
    pub const CHANGE_GROUPS: u8 = 248;
}

mod param {
    pub const ROOM_NAME: u8 = 255;
    pub const ACTOR_NR: u8 = 254;
    pub const TARGET_ACTOR_NR: u8 = 253;
    pub const ACTOR_LIST: u8 = 252;
    pub const PROPERTIES: u8 = 251;
    pub const BROADCAST: u8 = 250;
    pub const PLAYER_PROPERTIES: u8 = 249;
    pub const GAME_PROPERTIES: u8 = 248;
    pub const CACHE: u8 = 247;
    pub const RECEIVER_GROUP: u8 = 246;
    pub const DATA: u8 = 245;
    pub const CODE: u8 = 244;
    pub const CLEANUP_CACHE_ON_LEAVE: u8 = 241;
    pub const GROUP: u8 = 240;
    pub const REMOVE: u8 = 239;
    pub const ADD: u8 = 238;
    pub const EXPECTED_VALUES: u8 = 231;
    pub const JOIN_MODE: u8 = 215;
    pub const LOBBY_NAME: u8 = 213;
    pub const LOBBY_TYPE: u8 = 212;
    pub const MASTER_CLIENT_ID: u8 = 203;
    pub const ROOM_OPTION_FLAGS: u8 = 191;
}

mod status {
    pub const OK: i16 = 0;
    pub const INVALID_OPERATION: i16 = -2;
    pub const WRONG_STATE: i16 = -3;
    pub const GAME_ID_ALREADY_EXISTS: i16 = 32_766;
    pub const GAME_FULL: i16 = 32_765;
    pub const GAME_CLOSED: i16 = 32_764;
    pub const SERVER_FULL: i16 = 32_762;
    pub const GAME_DOES_NOT_EXIST: i16 = 32_758;
}

mod event_code {
    pub const JOIN: u8 = 255;
    pub const LEAVE: u8 = 254;
    pub const PROPERTIES_CHANGED: u8 = 253;
}

mod cache {
    pub const ADD: u8 = 4;
    pub const ADD_GLOBAL: u8 = 5;
    pub const REMOVE: u8 = 6;
    pub const REMOVE_FOR_ACTORS_LEFT: u8 = 7;
}

const PLAYER_NAME: u8 = 255;
const USER_ID: u8 = 253;
const RECEIVER_OTHERS: u8 = 0;
const RECEIVER_MASTER_CLIENT: u8 = 2;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum GameMode {
    OneVOne,
    SmashKarts,
}

#[derive(Default)]
pub struct GameClient {
    pub peer_id: u64,
    pub user_id: String,
    pub name: Option<String>,
    pub account_uuid: Option<String>,
    // The game build (photon.rs build_of): 3.800 and 4.46 never share a room.
    pub build: &'static str,
    membership: Option<Membership>,
    waiting: Option<Waiting>,
}

struct Membership {
    room: String,
    actor_nr: i32,
}

struct Waiting {
    params: Params,
    started: u64,
    room_serial: u64,
}

impl GameClient {
    pub fn new(peer_id: u64) -> Self {
        Self {
            peer_id,
            build: super::BUILD_3800,
            ..Self::default()
        }
    }

    pub fn pending(&self) -> bool {
        self.waiting.is_some()
    }

    pub fn refresh_actor_identity(&self, registry: &mut Registry) {
        let Some(membership) = &self.membership else {
            return;
        };
        if let Some(actor) = registry
            .get_mut(&membership.room)
            .and_then(|room| room.actors.get_mut(&membership.actor_nr))
        {
            actor.name.clone_from(&self.name);
            actor.account_uuid.clone_from(&self.account_uuid);
        }
    }
}

pub enum GameOutput {
    Send { peer_id: u64, bytes: Bytes },
    Close { peer_id: u64 },
    Entered { user_id: String, room: String },
    Left { user_id: String, room: String },
}

fn send(outputs: &mut Vec<GameOutput>, peer_id: u64, bytes: Bytes) {
    outputs.push(GameOutput::Send { peer_id, bytes });
}

pub fn response(op: u8, status: i16, params: &Params, debug: Option<&str>) -> Bytes {
    let [low, high] = status.to_le_bytes();
    let mut writer = Writer::new(&[0xf3, 3, op, low, high]);
    let debug = debug.map_or(Value::Null, |text| Value::String(text.to_owned()));
    writer.value(&debug);
    writer.params(params);
    writer.finish().into()
}

pub fn event(code: u8, params: &Params, raw: &RawParams) -> Bytes {
    let mut writer = Writer::new(&[0xf3, 4, code]);
    writer.params_and_raw(params, raw);
    writer.finish().into()
}

fn reply(outputs: &mut Vec<GameOutput>, peer_id: u64, op: u8, code: i16, debug: Option<&str>) {
    send(outputs, peer_id, response(op, code, &Params::new(), debug));
}

fn room_name(params: &Params) -> Option<&str> {
    params.get(&param::ROOM_NAME).and_then(Value::text)
}

fn byte_param(params: &Params, key: u8) -> Option<u8> {
    params
        .get(&key)
        .and_then(Value::int)
        .and_then(|value| u8::try_from(value).ok())
}

fn byte_table_key(key: u8) -> Value {
    Value::Byte(key)
}

fn set_name(props: &mut Table, name: Option<&str>) {
    let Some(name) = name.filter(|name| !name.is_empty()) else {
        return;
    };
    let key = byte_table_key(PLAYER_NAME);
    let current = rooms::get(props, &key).and_then(Value::text);
    if current.is_none_or(str::is_empty) {
        rooms::set(props, key, Value::String(name.to_owned()));
    }
}

fn player_props(room: &Room, actor: &Actor) -> Value {
    let mut props = actor.props.clone();
    if room.flags & flag::PUBLISH_USER_ID != 0 {
        rooms::set(
            &mut props,
            byte_table_key(USER_ID),
            Value::String(actor.user_id.clone()),
        );
    }
    Value::Table(props)
}

pub fn apply_create_options(room: &mut Room, mode: GameMode, params: &Params) {
    if let Some(properties) = params.get(&param::GAME_PROPERTIES).and_then(Value::table) {
        room.apply_props(properties);
    }
    if let Some(flags) = params
        .get(&param::ROOM_OPTION_FLAGS)
        .and_then(Value::int)
        .and_then(|flags| u16::try_from(flags).ok())
    {
        room.flags = flags;
    } else if mode == GameMode::OneVOne
        && matches!(
            params.get(&param::CLEANUP_CACHE_ON_LEAVE),
            Some(Value::Bool(false))
        )
    {
        room.flags &= !flag::DELETE_CACHE_ON_LEAVE;
    }
    if let Some(lobby) = params.get(&param::LOBBY_NAME).and_then(Value::text) {
        let units: Vec<_> = lobby.encode_utf16().take(64).collect();
        room.lobby_name = String::from_utf16_lossy(&units);
    }
    if let Some(lobby_type) = byte_param(params, param::LOBBY_TYPE) {
        room.lobby_type = lobby_type;
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "The network dispatcher supplies room state, opcode, raw parameters, clock, and output sink"
)]
pub fn handle(
    registry: &mut Registry,
    client: &mut GameClient,
    mode: GameMode,
    op: u8,
    params: Params,
    raw: &RawParams,
    now: u64,
    outputs: &mut Vec<GameOutput>,
) -> bool {
    match op {
        op::CREATE_GAME | op::JOIN_GAME => enter(registry, client, mode, op, params, now, outputs),
        op::LEAVE => leave(registry, client, mode, Some(op), outputs),
        op::RAISE_EVENT => {
            let accepted = raise_event(registry, client, mode, &params, raw, outputs);
            if !accepted {
                outputs.push(GameOutput::Close {
                    peer_id: client.peer_id,
                });
                disconnect(registry, client, mode, outputs);
            }
        }
        op::SET_PROPERTIES => set_properties(registry, client, mode, op, params, outputs),
        op::GET_PROPERTIES => get_properties(registry, client, op, outputs),
        op::CHANGE_GROUPS => change_groups(registry, client, op, &params, outputs),
        _ => return false,
    }
    true
}

fn waiting_for_creator(room: &Room, user_id: &str) -> bool {
    room.actors.is_empty()
        && room.creator_user_id.as_deref().is_some_and(|creator| {
            !creator.is_empty() && creator != user_id && room.reservations.contains_key(creator)
        })
}

fn enter(
    registry: &mut Registry,
    client: &mut GameClient,
    mode: GameMode,
    op: u8,
    params: Params,
    now: u64,
    outputs: &mut Vec<GameOutput>,
) {
    if client.membership.is_some() || client.pending() {
        reply(
            outputs,
            client.peer_id,
            op,
            status::WRONG_STATE,
            Some("Already in a room"),
        );
        return;
    }
    let room = room_name(&params).and_then(|name| registry.get(name));
    if op == op::JOIN_GAME
        && let Some(room) = room.filter(|room| waiting_for_creator(room, &client.user_id))
    {
        client.waiting = Some(Waiting {
            params,
            started: now,
            room_serial: room.serial,
        });
        return;
    }
    enter_now(registry, client, mode, op, &params, now, outputs);
}

/// Called every 50 ms by the game connection while it is awaiting actor one.
pub fn poll_pending(
    registry: &mut Registry,
    client: &mut GameClient,
    mode: GameMode,
    now: u64,
    outputs: &mut Vec<GameOutput>,
) {
    let Some(waiting) = client.waiting.as_ref() else {
        return;
    };
    let room = room_name(&waiting.params).and_then(|name| registry.get(name));
    let still_waiting = room
        .filter(|room| room.serial == waiting.room_serial)
        .is_none_or(|room| waiting_for_creator(room, &client.user_id));
    if now.saturating_sub(waiting.started) <= CREATOR_WAIT_MS && still_waiting {
        return;
    }
    if let Some(waiting) = client.waiting.take() {
        enter_now(
            registry,
            client,
            mode,
            op::JOIN_GAME,
            &waiting.params,
            now,
            outputs,
        );
    }
}

fn admit<'a>(
    registry: &'a mut Registry,
    client: &GameClient,
    mode: GameMode,
    op: u8,
    params: &Params,
    now: u64,
) -> Result<&'a mut Room, (i16, &'static str)> {
    let name = room_name(params);
    let room = name.and_then(|name| registry.get(name));
    if room.is_some_and(|room| room.build != client.build) {
        return Err((status::GAME_DOES_NOT_EXIST, "Game does not exist"));
    }
    if mode == GameMode::OneVOne
        && room.is_some_and(|room| {
            room.ranked
                && !(client.account_uuid.is_some()
                    && room.reservations.contains_key(&client.user_id))
                && !room
                    .actors
                    .values()
                    .any(|actor| actor.user_id == client.user_id)
        })
    {
        return Err((status::GAME_CLOSED, "Ranked match"));
    }

    let create = op == op::CREATE_GAME;
    if create && room.is_some_and(|room| !room.actors.is_empty()) {
        return Err((
            status::GAME_ID_ALREADY_EXISTS,
            "A game with this name exists",
        ));
    }
    let existing = room.is_some();
    let room = if let Some(name) = name.filter(|_| existing) {
        registry.get_mut(name)
    } else if create
        || params.get(&param::JOIN_MODE).and_then(Value::int) == Some(CREATE_IF_NOT_EXISTS)
    {
        match registry.create(name, now) {
            Ok(room) => {
                room.build = client.build;
                Some(room)
            }
            Err(_) if create => return Err((status::SERVER_FULL, "Server full")),
            Err(_) => None,
        }
    } else {
        None
    };
    let room = room.ok_or((status::GAME_DOES_NOT_EXIST, "Game does not exist"))?;
    if create || !existing {
        apply_create_options(room, mode, params);
    }
    if !create {
        let reserved = room.reservations.contains_key(&client.user_id);
        if !room.is_open && !reserved {
            return Err((status::GAME_CLOSED, "Game closed"));
        }
        if !room.has_space_for(&client.user_id, now) {
            return Err((status::GAME_FULL, "Game full"));
        }
    }
    Ok(room)
}

fn enter_now(
    registry: &mut Registry,
    client: &mut GameClient,
    mode: GameMode,
    op: u8,
    params: &Params,
    now: u64,
    outputs: &mut Vec<GameOutput>,
) {
    let room = match admit(registry, client, mode, op, params, now) {
        Ok(room) => room,
        Err((status, debug)) => {
            reply(outputs, client.peer_id, op, status, Some(debug));
            return;
        }
    };
    let mut join_props = params
        .get(&param::PLAYER_PROPERTIES)
        .and_then(Value::table)
        .cloned()
        .unwrap_or_default();
    if mode == GameMode::OneVOne {
        set_name(&mut join_props, client.name.as_deref());
    }
    if rooms::table_size(&join_props) + room.prop_bytes + room.actor_prop_bytes()
        > rooms::PROPS_MAX_BYTES
    {
        reply(
            outputs,
            client.peer_id,
            op,
            status::INVALID_OPERATION,
            Some("Player properties too large"),
        );
        return;
    }
    let nr = room.next_actor_nr;
    room.next_actor_nr = room.next_actor_nr.wrapping_add(1);
    let mut actor = Actor::new(
        client.peer_id,
        client.user_id.clone(),
        client.name.clone(),
        join_props,
    );
    actor.account_uuid.clone_from(&client.account_uuid);
    let joiner_props = player_props(room, &actor);
    room.reservations.shift_remove(&client.user_id);
    room.actors.insert(nr, actor);
    if !room.actors.contains_key(&room.master_actor_nr) {
        room.master_actor_nr = nr;
    }
    client.membership = Some(Membership {
        room: room.name.clone(),
        actor_nr: nr,
    });

    let actor_list = Value::Ints(room.actors.keys().copied().collect());
    let mut others = Table::new();
    for (&other_nr, other) in &room.actors {
        if other_nr != nr {
            rooms::set(&mut others, Value::Int(other_nr), player_props(room, other));
        }
    }
    let reply_params = Params::from([
        (param::ACTOR_NR, Value::Int(nr)),
        (param::ACTOR_LIST, actor_list.clone()),
        (param::PLAYER_PROPERTIES, Value::Table(others)),
        (param::GAME_PROPERTIES, Value::Table(room.game_properties())),
        (param::ROOM_OPTION_FLAGS, Value::Int(i32::from(room.flags))),
    ]);
    send(
        outputs,
        client.peer_id,
        response(op, status::OK, &reply_params, None),
    );
    if !client.user_id.is_empty() {
        outputs.push(GameOutput::Entered {
            user_id: client.user_id.clone(),
            room: room.name.clone(),
        });
    }
    if mode == GameMode::OneVOne {
        room.referee.on_join(nr, client.account_uuid.as_deref());
    }

    if room.flags & flag::SUPPRESS_ROOM_EVENTS == 0 {
        let join = Params::from([
            (param::ACTOR_NR, Value::Int(nr)),
            (param::ACTOR_LIST, actor_list),
            (param::PLAYER_PROPERTIES, joiner_props),
        ]);
        let bytes = event(event_code::JOIN, &join, &RawParams::new());
        for actor in room.actors.values() {
            send(outputs, actor.peer_id, bytes.clone());
        }
    }
    for entry in &mut room.cache {
        let bytes = entry.bytes.get_or_insert_with(|| {
            raised_event(entry.code, entry.actor_nr, entry.data.as_ref()).to_vec()
        });
        send(outputs, client.peer_id, Bytes::copy_from_slice(bytes));
    }
}

fn match_meta<'a>(
    name: &'a str,
    created: u64,
    props: &'a Table,
    rated: bool,
    build: &'a str,
) -> MatchMeta<'a> {
    let mode = rooms::get(props, &Value::String("C0".into())).and_then(Value::text);
    MatchMeta {
        name,
        created,
        mode,
        rated,
        build,
    }
}

pub fn disconnect(
    registry: &mut Registry,
    client: &mut GameClient,
    mode: GameMode,
    outputs: &mut Vec<GameOutput>,
) {
    client.waiting = None;
    leave(registry, client, mode, None, outputs);
}

fn leave(
    registry: &mut Registry,
    client: &mut GameClient,
    mode: GameMode,
    response_op: Option<u8>,
    outputs: &mut Vec<GameOutput>,
) {
    if let Some(op) = response_op {
        reply(outputs, client.peer_id, op, status::OK, None);
    }
    let Some(Membership { room, actor_nr }) = client.membership.take() else {
        return;
    };
    let Some(joined) = registry.get_mut(&room) else {
        return;
    };
    if mode == GameMode::OneVOne {
        let meta = match_meta(
            &joined.name,
            joined.created,
            &joined.props,
            joined.ranked,
            joined.build,
        );
        if let Some(result) = joined.referee.on_leave(meta, actor_nr) {
            referee::post_match(result);
        }
    }
    let Some(actor) = joined.actors.shift_remove(&actor_nr) else {
        return;
    };
    if !actor.user_id.is_empty() {
        outputs.push(GameOutput::Left {
            user_id: actor.user_id,
            room: room.clone(),
        });
    }
    if joined.flags & flag::DELETE_CACHE_ON_LEAVE != 0 {
        retain_cache(joined, |entry| entry.global || entry.actor_nr != actor_nr);
    }
    if joined.actors.is_empty() {
        registry.remove(&room);
        return;
    }

    let mut params = Params::from([
        (param::ACTOR_NR, Value::Int(actor_nr)),
        (
            param::ACTOR_LIST,
            Value::Ints(joined.actors.keys().copied().collect()),
        ),
    ]);
    if joined.master_actor_nr == actor_nr
        && let Some(&new_master) = joined.actors.keys().min()
    {
        joined.master_actor_nr = new_master;
        params.insert(param::MASTER_CLIENT_ID, Value::Int(new_master));
    }
    if joined.flags & flag::SUPPRESS_ROOM_EVENTS == 0 {
        let bytes = event(event_code::LEAVE, &params, &RawParams::new());
        for actor in joined.actors.values() {
            send(outputs, actor.peer_id, bytes.clone());
        }
    }
}

fn entry_bytes(entry: &CacheEntry) -> usize {
    entry.data.as_ref().map_or(0, |data| data.len() * 2) + 64
}

fn retain_cache(room: &mut Room, test: impl FnMut(&CacheEntry) -> bool) {
    room.cache.retain(test);
    room.cache_bytes = room.cache.iter().map(entry_bytes).sum();
}

fn data_matches(entry: &CacheEntry, filter: Option<&Value>) -> bool {
    match filter {
        None | Some(Value::Null) => true,
        Some(Value::Table(filter)) => {
            let Some(data) = entry.value.as_ref().and_then(Value::table) else {
                return false;
            };
            filter.iter().all(|(key, (_, want))| {
                data.get(key)
                    .is_some_and(|(_, value)| rooms::same_value(value, want))
            })
        }
        Some(filter) => entry
            .value
            .as_ref()
            .is_some_and(|data| rooms::same_value(data, filter)),
    }
}

fn target_list(value: &Value) -> Option<Vec<i32>> {
    match value {
        Value::Ints(values) => Some(values.iter().take(64).copied().collect()),
        Value::Objects(values) => Some(values.iter().take(64).filter_map(Value::int).collect()),
        Value::Strings(_) => Some(Vec::new()),
        value => value.int().map(|actor_nr| vec![actor_nr]),
    }
}

fn raised_event(code: u8, actor_nr: i32, data: Option<&Vec<u8>>) -> Bytes {
    let extra = data.map_or_else(RawParams::new, |data| {
        RawParams::from([(param::DATA, data.clone())])
    });
    event(
        code,
        &Params::from([(param::ACTOR_NR, Value::Int(actor_nr))]),
        &extra,
    )
}

/// Returns false if the caller must terminate this client for exceeding the event-cache budget.
fn raise_event(
    registry: &mut Registry,
    client: &GameClient,
    mode: GameMode,
    params: &Params,
    raw: &RawParams,
    outputs: &mut Vec<GameOutput>,
) -> bool {
    let Some(Membership { room, actor_nr }) = &client.membership else {
        return true;
    };
    let Some(room) = registry.get_mut(room) else {
        return true;
    };
    let nr = *actor_nr;
    let code = byte_param(params, param::CODE).unwrap_or(0);
    let cache = byte_param(params, param::CACHE).unwrap_or(0);
    let data = raw.get(&param::DATA);
    let targets = params.get(&param::TARGET_ACTOR_NR).and_then(target_list);
    if cache == cache::REMOVE {
        let filter = params.get(&param::DATA);
        retain_cache(room, |entry| {
            (code != 0 && entry.code != code)
                || targets
                    .as_ref()
                    .is_some_and(|targets| !targets.contains(&entry.actor_nr))
                || !data_matches(entry, filter)
        });
        return true;
    }
    if cache == cache::REMOVE_FOR_ACTORS_LEFT {
        let actors = &room.actors;
        room.cache
            .retain(|entry| entry.global || actors.contains_key(&entry.actor_nr));
        room.cache_bytes = room.cache.iter().map(entry_bytes).sum();
        return true;
    }
    if matches!(cache, cache::ADD | cache::ADD_GLOBAL) {
        let entry = CacheEntry {
            actor_nr: nr,
            code,
            data: data.cloned(),
            value: data.and_then(|data| Reader::new(data).read_value().ok()),
            global: cache == cache::ADD_GLOBAL,
            bytes: None,
        };
        let bytes = entry_bytes(&entry);
        if data.is_some_and(|data| data.len() > rooms::CACHE_ENTRY_MAX_BYTES)
            || room.cache_bytes + bytes > rooms::CACHE_MAX_BYTES
        {
            return false;
        }
        room.cache.push(entry);
        room.cache_bytes += bytes;
    }

    if mode == GameMode::OneVOne {
        room.referee
            .on_event(&room.name, room.build, nr, code, params.get(&param::DATA));
    }
    let bytes = raised_event(code, nr, data);
    let group = byte_param(params, param::GROUP).unwrap_or(0);
    let in_group = |actor: &Actor| group == 0 || actor.all_groups || actor.groups.contains(&group);
    if let Some(targets) = targets {
        for target in targets {
            if let Some(actor) = room.actors.get(&target).filter(|actor| in_group(actor)) {
                send(outputs, actor.peer_id, bytes.clone());
            }
        }
        return true;
    }
    let receivers = byte_param(params, param::RECEIVER_GROUP).unwrap_or(RECEIVER_OTHERS);
    for (actor_nr, actor) in &room.actors {
        if receivers == RECEIVER_OTHERS && *actor_nr == nr
            || receivers == RECEIVER_MASTER_CLIENT && *actor_nr != room.master_actor_nr
        {
            continue;
        }
        if in_group(actor) {
            send(outputs, actor.peer_id, bytes.clone());
        }
    }
    true
}

fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Long(number) => Some(*number as f64),
        Value::Float(number) => Some(f64::from(*number)),
        Value::Double(number) => Some(*number),
        value => value.int().map(f64::from),
    }
}

fn cas_holds(expected: Option<&Table>, current: impl Fn(&Value) -> Option<Value>) -> bool {
    expected.is_none_or(|expected| {
        expected.values().all(|(key, want)| {
            let Some(have) = current(key) else {
                return matches!(want, Value::Null);
            };
            rooms::same_value(&have, want)
                || number(&have).is_some_and(|have| number(want) == Some(have))
        })
    })
}

fn set_properties(
    registry: &mut Registry,
    client: &GameClient,
    mode: GameMode,
    op: u8,
    mut params: Params,
    outputs: &mut Vec<GameOutput>,
) {
    let Some(Membership { room, actor_nr }) = &client.membership else {
        reply(outputs, client.peer_id, op, status::WRONG_STATE, None);
        return;
    };
    let Some(room) = registry.get_mut(room) else {
        reply(outputs, client.peer_id, op, status::WRONG_STATE, None);
        return;
    };
    let Some(Value::Table(mut props)) = params.shift_remove(&param::PROPERTIES) else {
        reply(
            outputs,
            client.peer_id,
            op,
            status::INVALID_OPERATION,
            Some("Properties missing"),
        );
        return;
    };
    let expected = params.get(&param::EXPECTED_VALUES).and_then(Value::table);
    let target_nr = params
        .get(&param::ACTOR_NR)
        .and_then(Value::int)
        .filter(|&actor| actor >= 0)
        .unwrap_or_default();
    let applied = if target_nr > 0 {
        apply_actor_props(room, mode, target_nr, &mut props, expected)
    } else {
        apply_room_props(room, &props, expected)
    };
    if let Err(message) = applied {
        reply(
            outputs,
            client.peer_id,
            op,
            status::INVALID_OPERATION,
            Some(message),
        );
        return;
    }
    let props = Value::Table(props);
    if target_nr == 0 && mode == GameMode::OneVOne {
        let meta = match_meta(&room.name, room.created, &room.props, room.ranked, room.build);
        let actors = room
            .actors
            .iter()
            .map(|(&nr, actor)| (nr, actor.account_uuid.as_deref()));
        if let Some(result) = room.referee.on_room_props(meta, &props, actors) {
            referee::post_match(result);
        }
    }
    reply(outputs, client.peer_id, op, status::OK, None);

    if matches!(params.get(&param::BROADCAST), Some(Value::Bool(false))) {
        return;
    }
    let to_all = room.flags & flag::BROADCAST_PROPS_CHANGE_TO_ALL != 0
        || expected.is_some_and(|expected| !expected.is_empty());
    let params = Params::from([
        (param::TARGET_ACTOR_NR, Value::Int(target_nr)),
        (param::PROPERTIES, props),
        (param::ACTOR_NR, Value::Int(*actor_nr)),
    ]);
    let bytes = event(event_code::PROPERTIES_CHANGED, &params, &RawParams::new());
    for (nr, actor) in &room.actors {
        if to_all || nr != actor_nr {
            send(outputs, actor.peer_id, bytes.clone());
        }
    }
}

fn apply_actor_props(
    room: &mut Room,
    mode: GameMode,
    target_nr: i32,
    props: &mut Table,
    expected: Option<&Table>,
) -> Result<(), &'static str> {
    let budget_used = room.prop_bytes + room.actor_prop_bytes();
    let target = room.actors.get_mut(&target_nr).ok_or("No such player")?;
    if !cas_holds(expected, |key| rooms::get(&target.props, key).cloned()) {
        return Err("CAS update failed");
    }
    let mut next = target.props.clone();
    for (key, (typed, value)) in props.iter() {
        if matches!(value, Value::Null) {
            next.shift_remove(key);
        } else {
            rooms::set(&mut next, typed.clone(), value.clone());
        }
    }
    if mode == GameMode::OneVOne {
        set_name(&mut next, target.name.as_deref());
        set_name(props, target.name.as_deref());
    }
    let bytes = rooms::table_size(&next);
    if budget_used - target.prop_bytes + bytes > rooms::PROPS_MAX_BYTES {
        return Err("Properties too large");
    }
    target.props = next;
    target.prop_bytes = bytes;
    Ok(())
}

fn apply_room_props(
    room: &mut Room,
    props: &Table,
    expected: Option<&Table>,
) -> Result<(), &'static str> {
    if !cas_holds(expected, |key| room.room_value(key)) {
        return Err("CAS update failed");
    }
    if !room.props_fit(props) {
        return Err("Properties too large");
    }
    room.apply_props(props);
    Ok(())
}

fn get_properties(registry: &Registry, client: &GameClient, op: u8, outputs: &mut Vec<GameOutput>) {
    let room = client
        .membership
        .as_ref()
        .and_then(|membership| registry.get(&membership.room));
    let Some(room) = room else {
        reply(outputs, client.peer_id, op, status::WRONG_STATE, None);
        return;
    };
    let mut players = Table::new();
    for (nr, actor) in &room.actors {
        rooms::set(&mut players, Value::Int(*nr), player_props(room, actor));
    }
    let params = Params::from([
        (param::GAME_PROPERTIES, Value::Table(room.game_properties())),
        (param::PLAYER_PROPERTIES, Value::Table(players)),
    ]);
    send(
        outputs,
        client.peer_id,
        response(op, status::OK, &params, None),
    );
}

fn change_groups(
    registry: &mut Registry,
    client: &GameClient,
    op: u8,
    params: &Params,
    outputs: &mut Vec<GameOutput>,
) {
    let actor = client.membership.as_ref().and_then(|membership| {
        registry
            .get_mut(&membership.room)?
            .actors
            .get_mut(&membership.actor_nr)
    });
    let Some(actor) = actor else {
        reply(outputs, client.peer_id, op, status::WRONG_STATE, None);
        return;
    };
    if let Some(Value::Bytes(remove)) = params.get(&param::REMOVE) {
        if remove.is_empty() {
            actor.groups.clear();
            actor.all_groups = false;
        } else {
            for group in remove {
                actor.groups.remove(group);
            }
        }
    }
    if let Some(Value::Bytes(add)) = params.get(&param::ADD) {
        if add.is_empty() {
            actor.all_groups = true;
        } else {
            actor.groups.extend(add.iter().copied());
        }
    }
    reply(outputs, client.peer_id, op, status::OK, None);
}
