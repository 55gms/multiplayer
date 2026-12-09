//! Shared room and actor state for the 1v1 and Smash Karts Photon servers.

use std::collections::HashSet;

use indexmap::IndexMap;

use super::referee::Referee;
use super::{BUILD_3800, uuid};
pub(super) use super::wire::table_set as set;
use super::wire::{Table, Value, Writer};

pub(super) const RESERVE_MS: u64 = 10_000;
const EMPTY_ROOM_MS: u64 = 20_000;
const MAX_ROOM_PLAYERS: usize = 24;
const MAX_ROOMS: usize = 2_000;
const MAX_PENDING_PER_IP: usize = 8;

pub(super) const PROPS_MAX_BYTES: usize = 64 * 1024;
pub(super) const CACHE_MAX_BYTES: usize = 1024 * 1024;
pub(super) const CACHE_ENTRY_MAX_BYTES: usize = 16 * 1024;

pub(super) mod flag {
    pub const CHECK_USER_ON_JOIN: u16 = 1;
    pub const DELETE_CACHE_ON_LEAVE: u16 = 2;
    pub const SUPPRESS_ROOM_EVENTS: u16 = 4;
    pub const PUBLISH_USER_ID: u16 = 8;
    pub const BROADCAST_PROPS_CHANGE_TO_ALL: u16 = 32;
}

const MAX_PLAYERS: u8 = 255;
const IS_VISIBLE: u8 = 254;
const IS_OPEN: u8 = 253;
const PLAYER_COUNT: u8 = 252;
const REMOVED: u8 = 251;
const LISTED_PROPERTIES: u8 = 250;
const MASTER_CLIENT: u8 = 248;

pub(super) fn get<'a>(table: &'a Table, key: &Value) -> Option<&'a Value> {
    table.get(&key.key()).map(|(_, value)| value)
}

pub(super) fn int(value: Option<&Value>, min: i32, max: i32) -> Option<i32> {
    value
        .and_then(Value::int)
        .filter(|n| (min..=max).contains(n))
}

pub(super) fn encoded_size(value: &Value) -> usize {
    value.encoded().len()
}

pub(super) fn table_size(table: &Table) -> usize {
    let mut length = table.len();
    let mut header_size = 2; // type and at least one varuint byte
    while length >= 128 {
        length >>= 7;
        header_size += 1;
    }

    let mut writer = Writer::new(&[]);
    for (key, value) in table.values() {
        writer.value(key);
        writer.value(value);
    }
    header_size + writer.finish().len()
}

pub(super) fn same_value(a: &Value, b: &Value) -> bool {
    a.encoded() == b.encoded()
}

fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Int(n) => Some(f64::from(*n)),
        Value::Byte(n) => Some(f64::from(*n)),
        Value::Short(n) => Some(f64::from(*n)),
        Value::Long(n) => Some(*n as f64),
        Value::Float(n) => Some(f64::from(*n)),
        Value::Double(n) => Some(*n),
        _ => None,
    }
}

fn parse_number(text: &str) -> Option<f64> {
    let text =
        text.trim_matches(|ch: char| (ch.is_whitespace() && ch != '\u{85}') || ch == '\u{feff}');
    if text.is_empty() {
        return Some(0.0);
    }
    if let Some((rest, radix)) = text.strip_prefix('0').and_then(|text| {
        let radix = match text.as_bytes().first()? {
            b'x' | b'X' => 16,
            b'o' | b'O' => 8,
            b'b' | b'B' => 2,
            _ => return None,
        };
        Some((&text[1..], radix))
    }) {
        if rest.is_empty() {
            return None;
        }
        return rest.chars().try_fold(0.0, |value, ch| {
            Some(value * f64::from(radix) + f64::from(ch.to_digit(radix)?))
        });
    }
    text.parse().ok()
}

fn range_number(value: &Value) -> Option<f64> {
    if let Some(number) = number(value) {
        return Some(number);
    }
    // SQL range comparisons use JavaScript's Number coercion.
    match value {
        Value::Bool(flag) => Some(f64::from(u8::from(*flag))),
        Value::Null => Some(0.0),
        Value::String(text) => parse_number(text),
        Value::Objects(items) => match items.as_slice() {
            [] | [Value::Null] => Some(0.0),
            [
                item @ (Value::String(_)
                | Value::Objects(_)
                | Value::Strings(_)
                | Value::Bytes(_)
                | Value::Ints(_)
                | Value::Int(_)),
            ] => range_number(item),
            _ => None,
        },
        Value::Strings(items) => match items.as_slice() {
            [] => Some(0.0),
            [text] => parse_number(text),
            _ => None,
        },
        Value::Bytes(items) => match items.as_slice() {
            [] => Some(0.0),
            [byte] => Some(f64::from(*byte)),
            _ => None,
        },
        Value::Ints(items) => match items.as_slice() {
            [] => Some(0.0),
            [number] => Some(f64::from(*number)),
            _ => None,
        },
        _ => None,
    }
}

pub(super) enum SqlCondition {
    Equal(String, Value),
    AtMost(String, f64),
    AtLeast(String, f64),
}

impl SqlCondition {
    fn matches(&self, room: &Room) -> bool {
        let key = match self {
            Self::Equal(key, _) | Self::AtMost(key, _) | Self::AtLeast(key, _) => key,
        };
        let Some(value) = room.props.get(&format!("s:{key}")).map(|(_, value)| value) else {
            // The creator can set range bounds once it arrives from the master.
            return !matches!(self, Self::Equal(_, _)) && room.actors.is_empty();
        };
        match self {
            Self::Equal(_, want) => same_value(value, want),
            Self::AtMost(_, want) => {
                range_number(value).is_some_and(|n| n.is_finite() && n <= *want)
            }
            Self::AtLeast(_, want) => {
                range_number(value).is_some_and(|n| n.is_finite() && n >= *want)
            }
        }
    }
}

pub(super) struct Actor {
    pub(super) peer_id: u64,
    pub(super) user_id: String,
    pub(super) name: Option<String>,
    pub(super) account_uuid: Option<String>,
    pub(super) props: Table,
    pub(super) prop_bytes: usize,
    pub(super) groups: HashSet<u8>,
    pub(super) all_groups: bool,
}

impl Actor {
    pub(super) fn new(peer_id: u64, user_id: String, name: Option<String>, props: Table) -> Self {
        let prop_bytes = table_size(&props);
        Self {
            peer_id,
            user_id,
            name,
            account_uuid: None,
            props,
            prop_bytes,
            groups: HashSet::new(),
            all_groups: false,
        }
    }
}

pub(super) struct CacheEntry {
    pub(super) actor_nr: i32,
    pub(super) code: u8,
    pub(super) data: Option<Vec<u8>>,
    pub(super) value: Option<Value>,
    pub(super) global: bool,
    pub(super) bytes: Option<Vec<u8>>,
}

pub(super) struct Room {
    pub(super) serial: u64,
    pub(super) name: String,
    pub(super) props: Table,
    pub(super) max_players: u8,
    pub(super) is_open: bool,
    pub(super) is_visible: bool,
    pub(super) listed: Option<Vec<String>>,
    listed_as_string_array: bool,
    pub(super) flags: u16,
    pub(super) lobby_name: String,
    pub(super) lobby_type: u8,
    pub(super) actors: IndexMap<i32, Actor>,
    pub(super) next_actor_nr: i32,
    pub(super) master_actor_nr: i32,
    pub(super) cache: Vec<CacheEntry>,
    pub(super) cache_bytes: usize,
    pub(super) prop_bytes: usize,
    pub(super) creator_ip: Option<String>,
    pub(super) reservations: IndexMap<String, u64>,
    pub(super) created: u64,
    pub(super) creator_user_id: Option<String>,
    pub(super) ranked: bool,
    pub(super) mode: Option<String>,
    pub(super) creator_rating: f64,
    pub(super) referee: Referee,
    // The game build of the player who made it (photon.rs build_of): 3.800
    // and 4.46 never share a room.
    pub(super) build: &'static str,
}

impl Room {
    fn new(name: String, now: u64, serial: u64) -> Self {
        Self {
            serial,
            name,
            props: Table::new(),
            max_players: 0,
            is_open: true,
            is_visible: true,
            listed: None,
            listed_as_string_array: false,
            flags: flag::DELETE_CACHE_ON_LEAVE,
            lobby_name: String::new(),
            lobby_type: 0,
            actors: IndexMap::new(),
            next_actor_nr: 1,
            master_actor_nr: 0,
            cache: Vec::new(),
            cache_bytes: 0,
            prop_bytes: 0,
            creator_ip: None,
            reservations: IndexMap::new(),
            created: now,
            creator_user_id: None,
            ranked: false,
            mode: None,
            creator_rating: 0.0,
            referee: Referee::default(),
            build: BUILD_3800,
        }
    }

    pub(super) fn cap(&self) -> usize {
        match self.max_players {
            0 => MAX_ROOM_PLAYERS,
            limit => usize::from(limit).min(MAX_ROOM_PLAYERS),
        }
    }

    pub(super) fn live_reservations(&mut self, except_user_id: Option<&str>, now: u64) -> usize {
        self.reservations.retain(|_, expiry| *expiry >= now);
        self.reservations
            .keys()
            .filter(|user| Some(user.as_str()) != except_user_id)
            .count()
    }

    pub(super) fn has_space_for(&mut self, user_id: &str, now: u64) -> bool {
        self.actors.len() + self.live_reservations(Some(user_id), now) < self.cap()
    }

    pub(super) fn reserve(&mut self, user_id: &str, now: u64, ttl_ms: u64) {
        if !user_id.is_empty() {
            let expiry = self.reservations.entry(user_id.to_owned()).or_default();
            *expiry = (*expiry).max(now.saturating_add(ttl_ms));
        }
    }

    pub(super) fn has_space_for_all(&self, user_ids: &[String], now: u64) -> bool {
        let other_reservations = self
            .reservations
            .iter()
            .filter(|(user, expiry)| **expiry >= now && !user_ids.contains(user))
            .count();
        self.actors.len() + other_reservations + user_ids.len() <= self.cap()
    }

    fn listed_value(&self) -> Option<Value> {
        let listed = self.listed.as_ref()?;
        Some(if self.listed_as_string_array {
            Value::Strings(listed.clone())
        } else {
            Value::Objects(listed.iter().cloned().map(Value::String).collect())
        })
    }

    pub(super) fn apply_props(&mut self, table: &Table) {
        for (key, value) in table.values() {
            match key {
                Value::Byte(MAX_PLAYERS) => {
                    if let Some(max) = int(Some(value), 0, 255) {
                        self.max_players = max as u8;
                    }
                }
                Value::Byte(IS_OPEN) => self.is_open = *value != Value::Bool(false),
                Value::Byte(IS_VISIBLE) => self.is_visible = *value != Value::Bool(false),
                Value::Byte(LISTED_PROPERTIES) => {
                    self.listed_as_string_array = matches!(value, Value::Strings(_));
                    self.listed = match value {
                        Value::Strings(strings) => Some(strings.clone()),
                        Value::Objects(items) => Some(
                            items
                                .iter()
                                .filter_map(Value::text)
                                .map(str::to_owned)
                                .collect(),
                        ),
                        _ => None,
                    };
                }
                Value::Byte(MASTER_CLIENT) => {
                    if let Some(actor) = int(Some(value), 1, i32::MAX)
                        && self.actors.contains_key(&actor)
                    {
                        self.master_actor_nr = actor;
                    }
                }
                Value::Byte(PLAYER_COUNT | REMOVED) => {}
                _ => {
                    if *value == Value::Null {
                        self.props.shift_remove(&key.key());
                    } else {
                        set(&mut self.props, key.clone(), value.clone());
                    }
                }
            }
        }
        self.prop_bytes =
            table_size(&self.props) + self.listed_value().as_ref().map_or(0, encoded_size);
    }

    pub(super) fn props_fit(&self, table: &Table) -> bool {
        let mut trial = Self::new(String::new(), 0, 0);
        trial.props = self.props.clone();
        trial.apply_props(table);
        trial.prop_bytes + self.actor_prop_bytes() <= PROPS_MAX_BYTES
    }

    pub(super) fn actor_prop_bytes(&self) -> usize {
        self.actors.values().map(|actor| actor.prop_bytes).sum()
    }

    pub(super) fn game_properties(&self) -> Table {
        let mut out = self.props.clone();
        set(
            &mut out,
            Value::Byte(MAX_PLAYERS),
            Value::Byte(self.max_players),
        );
        set(&mut out, Value::Byte(IS_OPEN), Value::Bool(self.is_open));
        set(
            &mut out,
            Value::Byte(IS_VISIBLE),
            Value::Bool(self.is_visible),
        );
        set(
            &mut out,
            Value::Byte(PLAYER_COUNT),
            Value::Byte(self.actors.len() as u8),
        );
        if let Some(listed) = self.listed_value() {
            set(&mut out, Value::Byte(LISTED_PROPERTIES), listed);
        }
        if self.master_actor_nr != 0 {
            set(
                &mut out,
                Value::Byte(MASTER_CLIENT),
                Value::Int(self.master_actor_nr),
            );
        }
        out
    }

    pub(super) fn lobby_properties(&self) -> Table {
        let mut out = Table::new();
        set(
            &mut out,
            Value::Byte(MAX_PLAYERS),
            Value::Byte(self.max_players),
        );
        set(&mut out, Value::Byte(IS_OPEN), Value::Bool(self.is_open));
        set(
            &mut out,
            Value::Byte(PLAYER_COUNT),
            Value::Byte(self.actors.len() as u8),
        );
        if let Some(listed) = &self.listed {
            for item in listed {
                let key = Value::String(item.clone());
                if let Some(value) = get(&self.props, &key) {
                    set(&mut out, key, value.clone());
                }
            }
        }
        out
    }

    pub(super) fn room_value(&self, key: &Value) -> Option<Value> {
        match key {
            Value::Byte(MASTER_CLIENT) => Some(Value::Int(self.master_actor_nr)),
            Value::Byte(IS_OPEN) => Some(Value::Bool(self.is_open)),
            Value::Byte(IS_VISIBLE) => Some(Value::Bool(self.is_visible)),
            Value::Byte(MAX_PLAYERS) => Some(Value::Byte(self.max_players)),
            _ => get(&self.props, key).cloned(),
        }
    }

    pub(super) fn matches(&self, expected: Option<&Table>) -> bool {
        expected.is_none_or(|table| {
            table.values().all(|(key, want)| match key {
                Value::Byte(MAX_PLAYERS) => {
                    let want = number(want).unwrap_or(0.0);
                    want == 0.0 || want == f64::from(self.max_players)
                }
                Value::Byte(IS_OPEN | IS_VISIBLE) => true,
                _ => get(&self.props, key).is_some_and(|value| same_value(value, want)),
            })
        })
    }

    fn matches_search(
        &mut self,
        expected: Option<&Table>,
        user_id: &str,
        lobby_name: &str,
        sql: &[SqlCondition],
        now: u64,
        build: &str,
    ) -> bool {
        self.build == build
            && self.lobby_name == lobby_name
            && (!self.actors.is_empty() || self.live_reservations(None, now) != 0)
            && self.has_space_for(user_id, now)
            && self.matches(expected)
            && sql.iter().all(|condition| condition.matches(self))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CreateError {
    Full,
    Taken,
}

#[derive(Default)]
pub(super) struct Registry {
    rooms: IndexMap<String, Room>,
    next_serial: u64,
}

impl Registry {
    pub(super) fn count(&self) -> usize {
        self.rooms.len()
    }

    pub(super) fn players(&self) -> usize {
        self.rooms.values().map(|room| room.actors.len()).sum()
    }

    pub(super) fn get(&self, name: &str) -> Option<&Room> {
        self.rooms.get(name)
    }

    pub(super) fn get_mut(&mut self, name: &str) -> Option<&mut Room> {
        self.rooms.get_mut(name)
    }

    pub(super) fn create(
        &mut self,
        name: Option<&str>,
        now: u64,
    ) -> Result<&mut Room, CreateError> {
        if self.rooms.len() >= MAX_ROOMS {
            return Err(CreateError::Full);
        }
        let name = name
            .filter(|name| !name.is_empty())
            .map_or_else(uuid, |name| {
                // Photon strings are UTF-8 on the wire. Preserve TextEncoder's
                // replacement character if the JS room-name limit splits a pair.
                String::from_utf16_lossy(&name.encode_utf16().take(128).collect::<Vec<_>>())
            });
        match self.rooms.entry(name.clone()) {
            indexmap::map::Entry::Occupied(_) => Err(CreateError::Taken),
            indexmap::map::Entry::Vacant(entry) => {
                self.next_serial = self.next_serial.wrapping_add(1);
                Ok(entry.insert(Room::new(name, now, self.next_serial)))
            }
        }
    }

    pub(super) fn pending_for(&self, ip: &str) -> usize {
        self.rooms
            .values()
            .filter(|room| room.creator_ip.as_deref() == Some(ip) && room.actors.is_empty())
            .count()
    }

    pub(super) fn pending_allowed(&self, ip: &str) -> bool {
        self.pending_for(ip) < MAX_PENDING_PER_IP
    }

    pub(super) fn remove(&mut self, name: &str) -> Option<Room> {
        self.rooms.shift_remove(name)
    }

    pub(super) fn visible_rooms<'a>(
        &'a self,
        lobby_name: &'a str,
        build: &'a str,
    ) -> impl Iterator<Item = &'a Room> {
        self.rooms.values().filter(move |room| {
            room.build == build
                && room.is_visible
                && !room.actors.is_empty()
                && room.lobby_name == lobby_name
        })
    }

    pub(super) fn sweep(&mut self, now: u64) {
        self.rooms.retain(|_, room| {
            !room.actors.is_empty()
                || room.live_reservations(None, now) != 0
                || now.saturating_sub(room.created) <= EMPTY_ROOM_MS
        });
    }

    pub(super) fn find_random(
        &mut self,
        expected: Option<&Table>,
        user_id: &str,
        lobby_name: &str,
        sql: &[SqlCondition],
        now: u64,
        build: &str,
        mut accept: impl FnMut(&Room) -> bool,
    ) -> Option<&mut Room> {
        self.rooms.values_mut().find_map(|room| {
            (room.is_open
                && room.is_visible
                && accept(room)
                && room.matches_search(expected, user_id, lobby_name, sql, now, build))
            .then_some(room)
        })
    }

    pub(super) fn closest_ranked(
        &mut self,
        expected: Option<&Table>,
        user_id: &str,
        lobby_name: &str,
        sql: &[SqlCondition],
        now: u64,
        rating: f64,
        build: &str,
    ) -> Option<&mut Room> {
        let mut best: Option<(usize, f64)> = None;
        for (index, room) in self.rooms.values_mut().enumerate() {
            if room.ranked
                && room.is_open
                && room.is_visible
                && room.matches_search(expected, user_id, lobby_name, sql, now, build)
            {
                let distance = (room.creator_rating - rating).abs();
                if best.is_none_or(|(_, closest)| distance < closest) {
                    best = Some((index, distance));
                }
            }
        }
        let (index, _) = best?;
        self.rooms.get_index_mut(index).map(|(_, room)| room)
    }

    pub(super) fn in_ranked_room(&self, user_id: &str, now: u64) -> bool {
        self.rooms.values().any(|room| {
            room.ranked
                && (room.reservations.get(user_id).copied().unwrap_or(0) >= now
                    || room.actors.values().any(|actor| actor.user_id == user_id))
        })
    }
}
