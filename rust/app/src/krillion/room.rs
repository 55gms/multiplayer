use std::{
    collections::{HashSet, VecDeque},
    sync::Arc,
};

use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use rand::{Rng, RngCore};
use serde_json::{Value, json};

use super::{
    PartyError, PartyResult, SocketTx,
    accounts::Account,
    now,
    pool::{Pool, Prompt, TIER_SCORE, base36, collapse_space, is_word_character},
    utf16_slice,
};

const MIN_PLAYERS: usize = 2;
const MAX_PLAYERS: usize = 16;
const HOLD_MS: u64 = 120_000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Lobby,
    Countdown,
    Round,
    Over,
}

impl Phase {
    fn as_str(self) -> &'static str {
        match self {
            Self::Lobby => "lobby",
            Self::Countdown => "countdown",
            Self::Round => "round",
            Self::Over => "over",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Queue {
    Duel,
    Trio,
    Party,
    Crowd,
}

impl Queue {
    pub fn parse(value: &str) -> Self {
        match value {
            "duel" => Self::Duel,
            "trio" => Self::Trio,
            "crowd" => Self::Crowd,
            _ => Self::Party,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Duel => "duel",
            Self::Trio => "trio",
            Self::Party => "party",
            Self::Crowd => "crowd",
        }
    }

    fn table(self) -> (usize, usize, u64) {
        match self {
            Self::Duel => (2, 2, 0),
            Self::Trio => (3, 3, 0),
            Self::Party => (4, 6, 15_000),
            Self::Crowd => (8, 10, 20_000),
        }
    }
}

#[derive(Clone)]
struct Settings {
    lives: usize,
    max_lives: usize,
    meter_target: usize,
    min_turn_ms: u64,
    max_players: usize,
    private: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            lives: 2,
            max_lives: 5,
            meter_target: 600,
            min_turn_ms: 8000,
            max_players: 6,
            private: false,
        }
    }
}

impl Settings {
    fn value(&self, max_players: usize) -> Value {
        json!({
            "lives": self.lives, "maxLives": self.max_lives, "meterTarget": self.meter_target,
            "minTurnMs": self.min_turn_ms, "fuseMinMs": 10000, "fuseMaxMs": 30000,
            "maxPlayers": max_players, "isPrivate": self.private,
        })
    }
}

pub fn normalize_name(value: &Value) -> Option<String> {
    let name = collapse_space(value.as_str()?);
    let units: Vec<_> = name.encode_utf16().take(16).collect();
    let name = String::from_utf16(&units).ok()?;
    (units.len() >= 2
        && name
            .chars()
            .all(|c| matches!(c, ' ' | '_' | '.' | '\'' | '-') || is_word_character(c)))
    .then_some(name)
}

pub fn clean_text(value: &Value, max: usize) -> String {
    let filtered: String = value
        .as_str()
        .unwrap_or_default()
        .chars()
        .filter(|c| {
            !matches!(c, '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}' | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .collect();
    utf16_slice(&collapse_space(&filtered), max)
}

fn secret<const LEN: usize>() -> String {
    let mut bytes = [0u8; LEN];
    rand::rng().fill_bytes(&mut bytes);
    BASE64_URL_SAFE_NO_PAD.encode(bytes)
}

#[derive(Default)]
struct Standing {
    lives: usize,
    meter: usize,
    alive: bool,
    answers: usize,
    pops: usize,
    best: Option<usize>,
    best_name: Option<&'static str>,
    typing: Option<String>,
    last_answer: Option<Value>,
    place: Option<usize>,
}

pub struct Player {
    pub id: String,
    pub key: String,
    pub account: Option<Account>,
    pub connected: bool,
    pub left: bool,
    pub disconnected_at: Option<u64>,
    pub sockets: Vec<SocketTx>,
    name: String,
    character: String,
    ip: String,
    seen: HashSet<String>,
    seat: u64,
    standing: Standing,
    auto_join: bool,
    ready: bool,
    observer: bool,
    chat_muted: bool,
    last_chat_at: u64,
    rating: Option<f64>,
    rating_delta: Option<f64>,
}

impl Player {
    fn view(&self, host: bool, rated: bool) -> Value {
        let s = &self.standing;
        let mut v = json!({
            "id": self.id, "name": self.name, "character": self.character, "seat": self.seat,
            "isHost": host, "connected": self.connected, "lives": s.lives, "meter": s.meter,
            "alive": s.alive, "answers": s.answers, "pops": s.pops, "best": s.best_name,
            "typing": s.typing, "lastAnswer": s.last_answer, "place": s.place,
            "autoJoin": self.auto_join, "ready": self.ready,
        });
        if self.observer {
            v["observer"] = true.into();
        }
        if self.chat_muted {
            v["chatMuted"] = true.into();
        }
        if rated && let Some(rating) = self.rating {
            v["rating"] = json!(rating);
            if let Some(delta) = self.rating_delta {
                v["ratingDelta"] = json!(delta);
            }
        }
        v
    }

    pub fn uuid(&self) -> Option<&str> {
        self.account.as_ref().map(|a| a.uuid.as_str())
    }

    fn seated(&self) -> bool {
        !self.left && !self.observer
    }

    fn ready(&self) -> bool {
        self.seated() && self.connected && self.ready
    }
}

struct Category {
    index: usize,
    prompt: Arc<Prompt>,
    threshold: usize,
    accepted: usize,
}

impl Category {
    fn view(&self) -> Value {
        json!({ "index": self.index, "text": self.prompt.text, "threshold": self.threshold, "accepted": self.accepted })
    }
}

pub struct Room {
    pub code: String,
    pub queue: Option<Queue>,
    pub rated: bool,
    pub phase: Phase,
    pub players: Vec<Player>,
    pub lobby_since: u64,
    pub touched_at: u64,
    pub last_view: Option<Value>,
    pub completed: Option<Value>,
    pub closed: bool,
    settings: Settings,
    host: Option<String>,
    holder: Option<String>,
    holder_since: Option<u64>,
    category: Option<Category>,
    used: HashSet<usize>,
    dealt: HashSet<String>,
    fuse_ends: Option<u64>,
    countdown_ends: Option<u64>,
    gather_ends: Option<u64>,
    winner: Option<String>,
    game_number: u64,
    game_id: Option<String>,
    rated_players: Vec<String>,
    chat_enabled: bool,
    events: VecDeque<Value>,
    chat: VecDeque<Value>,
    seq: u64,
    chat_id: u64,
    version: u64,
    bans: HashSet<String>,
}

impl Room {
    pub fn new(code: String, private: bool, queue: Option<Queue>, rated: bool) -> Self {
        let created_at = now();
        let mut room = Self {
            code,
            queue,
            rated,
            phase: Phase::Lobby,
            players: Vec::new(),
            lobby_since: created_at,
            touched_at: created_at,
            last_view: None,
            completed: None,
            closed: false,
            settings: Settings {
                private,
                max_players: queue.map_or(6, |q| q.table().1),
                ..Settings::default()
            },
            host: None,
            holder: None,
            holder_since: None,
            category: None,
            used: HashSet::new(),
            dealt: HashSet::new(),
            fuse_ends: None,
            countdown_ends: None,
            gather_ends: None,
            winner: None,
            game_number: 1,
            game_id: None,
            rated_players: Vec::new(),
            chat_enabled: true,
            events: VecDeque::new(),
            chat: VecDeque::new(),
            seq: 0,
            chat_id: 0,
            version: 1,
            bans: HashSet::new(),
        };
        room.event(json!({ "kind": "lobby" }));
        room.say(None, &format!("room {} opened", room.code), "");
        room
    }

    fn event(&mut self, mut event: Value) {
        self.seq += 1;
        event["seq"] = self.seq.into();
        event["at"] = now().into();
        if self.events.len() == 80 {
            self.events.pop_front();
        }
        self.events.push_back(event);
    }

    fn say(&mut self, player_id: Option<&str>, text: &str, name: &str) {
        self.chat_id += 1;
        if self.chat.len() == 60 {
            self.chat.pop_front();
        }
        self.chat.push_back(json!({ "id": self.chat_id, "at": now(), "playerId": player_id, "name": name, "text": text }));
    }

    fn changed(&mut self) {
        self.version += 1;
        self.touched_at = now();
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    pub fn by_key(&self, key: Option<&str>) -> Option<usize> {
        let key = key?;
        self.players.iter().position(|p| !p.left && p.key == key)
    }

    pub fn player(&self, id: &str) -> Option<usize> {
        self.players.iter().position(|p| p.id == id)
    }

    fn host_index(&self) -> Option<usize> {
        self.host.as_deref().and_then(|id| self.player(id))
    }

    fn holder_index(&self) -> Option<usize> {
        self.holder.as_deref().and_then(|id| self.player(id))
    }

    pub fn seated(&self) -> usize {
        self.players.iter().filter(|p| p.seated()).count()
    }

    pub fn ready(&self) -> usize {
        self.players.iter().filter(|p| p.ready()).count()
    }

    fn alive_count(&self) -> usize {
        self.players.iter().filter(|p| p.standing.alive).count()
    }

    pub fn has_room(&self) -> bool {
        self.seated() < self.settings.max_players
    }

    pub fn private(&self) -> bool {
        self.settings.private
    }

    pub fn listing(&self) -> Value {
        let mut out = json!({
            "code": self.code,
            "hostName": self.host_index().map_or("", |i| self.players[i].name.as_str()),
            "players": self.seated(),
            "maxPlayers": self.settings.max_players,
            "phase": if self.phase == Phase::Countdown { "round" } else { self.phase.as_str() },
        });
        if let Some(queue) = self.queue {
            out["queue"] = queue.as_str().into();
            out["rated"] = self.rated.into();
            out["rating"] = json!(self.average_rating() as i64);
            out["lobbySince"] = self.lobby_since.into();
        }
        out
    }

    pub fn view(&self) -> Value {
        let players: Vec<_> = self
            .players
            .iter()
            .map(|p| p.view(self.host.as_deref() == Some(&p.id), self.rated))
            .collect();
        let mut out = json!({
            "code": self.code, "version": self.version, "phase": self.phase.as_str(),
            "settings": self.settings.value(self.settings.max_players), "hostId": self.host,
            "players": players, "holderId": self.holder, "holderSince": self.holder_since,
            "category": self.category.as_ref().map(Category::view), "countdownEndsAt": self.countdown_ends,
            "winnerId": self.winner, "gameNumber": self.game_number, "gameId": self.game_id,
            "chatEnabled": self.chat_enabled, "events": self.events, "chat": self.chat, "now": now(),
        });
        if let Some(queue) = self.queue {
            out["queue"] = queue.as_str().into();
            out["rated"] = self.rated.into();
            out["gatherEndsAt"] = json!(self.gather_ends);
        }
        out
    }

    pub fn average_rating(&self) -> f64 {
        let (sum, count) = self
            .players
            .iter()
            .filter(|p| p.seated())
            .filter_map(|p| p.rating)
            .fold((0.0, 0u32), |(sum, count), rating| {
                (sum + rating, count + 1)
            });
        if count == 0 {
            1200.0
        } else {
            (sum / f64::from(count) + 0.5).floor()
        }
    }

    pub fn banned(&self, account: Option<&Account>, ip: &str) -> bool {
        self.bans.contains(&match account {
            Some(account) => format!("u:{}", account.uuid),
            None => format!("ip:{ip}"),
        })
    }

    pub fn add_player(
        &mut self,
        name: String,
        body: &Value,
        account: Option<Account>,
        ip: &str,
    ) -> PartyResult<Value> {
        if self.players.iter().filter(|p| !p.left).count() >= MAX_PLAYERS * 2
            || (!self.has_room() && self.rated)
        {
            return Err(PartyError::new(403, "This room is full."));
        }
        let observer = !self.has_room();
        let character = body["character"]
            .as_str()
            .filter(|value| {
                !value.is_empty()
                    && value.len() <= 32
                    && value
                        .bytes()
                        .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'))
            })
            .unwrap_or("krill");
        let seen = body["seen"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|value| {
                !value.is_empty()
                    && value.len() <= 7
                    && value
                        .bytes()
                        .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9'))
            })
            .rev()
            .take(300)
            .map(str::to_owned)
            .collect();
        let id = secret::<9>();
        let key = secret::<24>();
        let player = Player {
            id: id.clone(),
            key: key.clone(),
            rating: if self.rated {
                account.as_ref().map(|a| a.rating)
            } else {
                None
            },
            name: name.clone(),
            character: character.to_owned(),
            account,
            ip: ip.to_owned(),
            seen,
            seat: self
                .players
                .iter()
                .map(|p| p.seat)
                .max()
                .map_or(0, |seat| seat + 1),
            connected: false,
            sockets: Vec::new(),
            disconnected_at: Some(now()),
            standing: Standing {
                lives: if self.phase == Phase::Lobby && !observer {
                    self.settings.lives
                } else {
                    0
                },
                ..Standing::default()
            },
            auto_join: false,
            ready: !observer,
            observer,
            chat_muted: false,
            left: false,
            last_chat_at: 0,
            rating_delta: None,
        };
        self.players.push(player);
        if self.host_index().is_none_or(|i| self.players[i].left) {
            self.host = Some(id.clone());
        }
        self.event(json!({ "kind": "join", "playerId": id }));
        self.say(None, &format!("{name} joined"), "");
        self.lobby_changed();
        self.changed();
        Ok(json!({ "code": self.code, "playerId": id, "playerKey": key }))
    }

    pub fn seat(&self, index: usize) -> Value {
        let p = &self.players[index];
        json!({ "code": self.code, "playerId": p.id, "playerKey": p.key })
    }

    pub fn connect(&mut self, index: usize, socket: SocketTx) {
        let p = &mut self.players[index];
        p.sockets.push(socket);
        if !p.connected {
            p.connected = true;
            p.disconnected_at = None;
            self.lobby_changed();
            self.changed();
        }
    }

    pub fn disconnect(&mut self, player: &str, socket_id: u64) {
        let Some(index) = self.player(player) else {
            return;
        };
        let p = &mut self.players[index];
        p.sockets.retain(|socket| socket.id != socket_id);
        if p.sockets.is_empty() && p.connected {
            p.connected = false;
            p.disconnected_at = Some(now());
            if self.holder.as_deref() == Some(player) {
                p.standing.typing = None;
            }
            self.lobby_changed();
            self.changed();
        }
    }

    pub fn drop_player(&mut self, index: usize, message: Option<&str>, silent: bool) {
        if self.players[index].left {
            return;
        }
        let id = self.players[index].id.clone();
        let name = self.players[index].name.clone();
        let was_holder = self.phase == Phase::Round && self.holder.as_deref() == Some(&id);
        let out = (self.phase == Phase::Round && self.players[index].standing.alive)
            .then(|| self.alive_count());
        if let Some(place) = out {
            let s = &mut self.players[index].standing;
            s.place = Some(place);
            s.alive = false;
            s.lives = 0;
            s.typing = None;
            self.event(json!({ "kind": "out", "playerId": id, "place": place }));
        }
        let p = &mut self.players[index];
        p.left = true;
        p.connected = false;
        p.key.clear();
        for socket in p.sockets.drain(..) {
            if let Some(message) = message {
                socket.removed(message);
            } else {
                socket.left();
            }
        }
        let removed = p.standing.place.is_none() || self.phase == Phase::Lobby;
        if removed {
            self.players.remove(index);
        }
        if !silent {
            self.say(None, &format!("{name} left"), "");
        }
        if self.host.as_deref() == Some(&id) {
            self.pick_host();
        }
        if self.phase == Phase::Round {
            if self.alive_count() <= 1 {
                self.finish();
            } else if was_holder {
                let next = self.next_alive(index);
                self.hand_to(next, now());
            }
        } else if self.phase == Phase::Countdown && self.ready() < MIN_PLAYERS {
            self.return_to_lobby();
        }
        self.lobby_changed();
        self.changed();
        if !self.players.iter().any(|p| !p.left) {
            self.close();
        }
    }

    fn pick_host(&mut self) {
        let available = self.players.iter().filter(|p| p.seated());
        self.host = available
            .clone()
            .find(|p| p.ready())
            .or_else(|| available.clone().find(|p| p.connected))
            .or_else(|| available.into_iter().next())
            .map(|p| p.id.clone());
    }

    fn lobby_changed(&mut self) {
        let Some(queue) = self.queue else { return };
        if self.phase != Phase::Lobby {
            return;
        }
        let mut seats_left = self.settings.max_players.saturating_sub(self.seated());
        for p in &mut self.players {
            if p.observer && !p.left && seats_left > 0 {
                p.observer = false;
                p.ready = true;
                p.standing.lives = self.settings.lives;
                seats_left -= 1;
            }
        }
        let (min, max, gather) = queue.table();
        let n = self.ready();
        if n >= max || (n >= min && gather == 0) {
            self.start_countdown();
        } else if n >= min {
            self.gather_ends.get_or_insert_with(|| now() + gather);
        } else {
            self.gather_ends = None;
        }
    }

    fn start_countdown(&mut self) -> bool {
        if self.phase != Phase::Lobby || self.ready() < MIN_PLAYERS {
            return false;
        }
        self.phase = Phase::Countdown;
        self.gather_ends = None;
        self.countdown_ends = Some(now() + 3000);
        self.event(json!({ "kind": "countdown", "endsAt": self.countdown_ends }));
        true
    }

    fn start(&mut self, pool: &Pool, at: u64) {
        let playing: Vec<_> = self
            .players
            .iter()
            .filter(|p| p.ready())
            .map(|p| p.id.clone())
            .collect();
        let min = self.queue.map_or(MIN_PLAYERS, |q| q.table().0);
        if playing.len() < min {
            self.return_to_lobby();
            return;
        }
        for p in &mut self.players {
            let active = playing.contains(&p.id);
            p.standing = Standing {
                alive: active,
                lives: if active { self.settings.lives } else { 0 },
                ..Standing::default()
            };
            p.ready = false;
            p.rating_delta = None;
        }
        self.phase = Phase::Round;
        self.countdown_ends = None;
        self.winner = None;
        self.game_id = Some(format!(
            "party:{}:{}:{}",
            self.code,
            self.game_number,
            base36(at)
        ));
        self.dealt.clear();
        self.category = None;
        self.holder = Some(playing[rand::rng().random_range(0..playing.len())].clone());
        self.holder_since = Some(at);
        self.event(json!({ "kind": "start", "holderId": self.holder }));
        self.new_category(pool, "start", at);
        self.rated_players = if self.rated { playing } else { Vec::new() };
    }

    fn new_category(&mut self, pool: &Pool, why: &str, since: u64) {
        let Some(prompt) = pool.deal(
            self.players
                .iter()
                .filter(|p| p.standing.alive)
                .map(|p| &p.seen),
            &self.dealt,
        ) else {
            self.say(None, "no categories are available right now", "");
            self.return_to_lobby();
            return;
        };
        self.dealt.insert(prompt.key.clone());
        for p in self.players.iter_mut().filter(|p| p.standing.alive) {
            p.seen.insert(prompt.key.clone());
        }
        self.used.clear();
        let index = self
            .category
            .as_ref()
            .map_or(1, |category| category.index + 1);
        let threshold = (prompt.answers.len() / 10).clamp(6, 12);
        self.category = Some(Category {
            index,
            prompt,
            threshold,
            accepted: 0,
        });
        self.holder_since = Some(since);
        self.fuse_ends = Some(since + rand::rng().random_range(10_000..=30_000));
        self.event(
            json!({ "kind": "category", "why": why, "index": index, "holderId": self.holder }),
        );
    }

    fn hand_to(&mut self, index: Option<usize>, since: u64) {
        if let Some(holder) = self.holder_index() {
            self.players[holder].standing.typing = None;
        }
        self.holder = index.map(|i| self.players[i].id.clone());
        self.holder_since = Some(since);
    }

    fn next_alive(&self, after: usize) -> Option<usize> {
        let n = self.players.len();
        (1..=n)
            .map(|offset| (after + offset) % n)
            .find(|i| self.players[*i].standing.alive)
    }

    fn submit(&mut self, pool: &Pool, i: usize, text: &Value) -> PartyResult<Value> {
        let p = &self.players[i];
        if self.phase != Phase::Round || self.holder.as_deref() != Some(&p.id) || !p.standing.alive
        {
            return Err(PartyError::new(409, "It isn't your turn."));
        }
        if now() < self.holder_since.unwrap_or_default() {
            return Err(PartyError::new(409, "Hold on."));
        }
        let typed = clean_text(text, 60);
        if typed.is_empty() {
            return Err(PartyError::bad("Type an answer."));
        }
        let id = p.id.clone();
        let found = self
            .category
            .as_ref()
            .and_then(|category| category.prompt.find(&typed));
        let why = match &found {
            None => Some("miss"),
            Some((index, _)) if self.used.contains(index) => Some("repeat"),
            _ => None,
        };
        if let Some(why) = why {
            self.players[i].standing.typing = Some(String::new());
            self.event(json!({ "kind": "reject", "playerId": id, "text": typed, "why": why }));
            self.changed();
            return Ok(json!({ "accepted": false, "why": why }));
        }
        let (index, answer) = found.ok_or_else(|| PartyError::new(500, "Server error."))?;
        let to = self
            .next_alive(i)
            .ok_or_else(|| PartyError::new(500, "Server error."))?;
        let to_id = self.players[to].id.clone();
        self.used.insert(index);
        let s = &mut self.players[i].standing;
        s.answers += 1;
        s.meter += TIER_SCORE[answer.tier];
        if s.best.is_none_or(|best| answer.tier > best) {
            s.best = Some(answer.tier);
            s.best_name = Some(answer.tier_name());
        }
        let result = json!({ "accepted": true, "tier": answer.tier_name(), "answer": answer.text });
        s.last_answer = Some(json!({ "text": answer.text, "tier": answer.tier_name() }));
        s.typing = None;
        let spare = if s.meter >= self.settings.meter_target && s.lives < self.settings.max_lives {
            s.lives += 1;
            s.meter -= self.settings.meter_target;
            Some(s.lives)
        } else {
            None
        };
        s.meter = s.meter.min(self.settings.meter_target);
        self.event(json!({ "kind": "pass", "from": id, "to": to_id, "answer": answer.text, "tier": answer.tier_name() }));
        if let Some(lives) = spare {
            self.event(json!({ "kind": "spare", "playerId": id, "lives": lives }));
        }
        let cleared = self.category.as_mut().is_some_and(|category| {
            category.accepted += 1;
            category.accepted >= category.threshold
        });
        let at = now();
        self.hand_to(Some(to), at);
        if cleared {
            self.new_category(pool, "cleared", at + 1300);
        }
        self.changed();
        Ok(result)
    }

    fn pop(&mut self, pool: &Pool) {
        let Some(holder) = self.holder_index() else {
            self.finish();
            return;
        };
        let id = self.players[holder].id.clone();
        let place = self.alive_count();
        let s = &mut self.players[holder].standing;
        s.lives = s.lives.saturating_sub(1);
        s.pops += 1;
        s.typing = None;
        let lives = s.lives;
        if lives == 0 {
            s.place = Some(place);
            s.alive = false;
        }
        self.event(json!({ "kind": "pop", "playerId": id, "livesLeft": lives }));
        if lives == 0 {
            self.event(json!({ "kind": "out", "playerId": id, "place": place }));
        }
        if self.alive_count() <= 1 {
            self.finish();
        } else {
            let since = now() + 1500;
            self.hand_to(self.next_alive(holder), since);
            self.new_category(pool, "pop", since);
        }
    }

    fn finish(&mut self) {
        self.winner = None;
        if self.alive_count() == 1
            && let Some(winner) = self.players.iter_mut().find(|p| p.standing.alive)
        {
            winner.standing.place = Some(1);
            winner.standing.typing = None;
            self.winner = Some(winner.id.clone());
        }
        self.phase = Phase::Over;
        self.holder = None;
        self.holder_since = None;
        self.fuse_ends = None;
        self.event(json!({ "kind": "win", "playerId": self.winner }));
        if let Some(name) = self
            .winner
            .as_ref()
            .and_then(|winner| self.player(winner))
            .map(|i| &self.players[i].name)
        {
            self.say(None, &format!("{name} is the last one floating"), "");
        }
        for p in &mut self.players {
            p.ready = p.seated() && (p.auto_join || p.ready);
        }
        let players: Vec<_> = self
            .rated_players
            .iter()
            .filter_map(|id| {
                let p = &self.players[self.player(id)?];
                Some(json!({ "uuid": p.uuid()?, "place": p.standing.place? }))
            })
            .collect();
        if players.len() >= MIN_PLAYERS {
            self.completed = Some(
                json!({ "gameId": self.game_id, "queue": self.queue.map(Queue::as_str), "players": players }),
            );
        }
    }

    pub fn apply_ratings(&mut self, ratings: &Value) {
        let mut changed = false;
        for p in &mut self.players {
            let Some(account) = &mut p.account else {
                continue;
            };
            let info = &ratings[&account.uuid];
            if let Some(rating) = info["rating"].as_f64() {
                p.rating = Some(rating);
                let delta = info["delta"]
                    .as_f64()
                    .or_else(|| info["delta"].as_str().and_then(|s| s.parse().ok()))
                    .unwrap_or(0.0);
                p.rating_delta = Some((delta + 0.5).floor());
                account.rating = rating;
                changed = true;
            }
        }
        if changed && !self.closed {
            self.changed();
        }
    }

    fn return_to_lobby(&mut self) {
        self.phase = Phase::Lobby;
        self.game_number += 1;
        self.holder = None;
        self.holder_since = None;
        self.category = None;
        self.countdown_ends = None;
        self.gather_ends = None;
        self.fuse_ends = None;
        self.winner = None;
        self.lobby_since = now();
        self.players.retain(|p| !p.left);
        for p in &mut self.players {
            p.standing = Standing {
                lives: if p.ready { self.settings.lives } else { 0 },
                ..Standing::default()
            };
        }
        if self.host_index().is_none_or(|i| !self.players[i].ready)
            && let Some(p) = self.players.iter().find(|p| p.ready && !p.observer)
        {
            self.host = Some(p.id.clone());
        }
        self.event(json!({ "kind": "lobby" }));
        self.lobby_changed();
    }

    pub fn deadline(&self) -> Option<u64> {
        match self.phase {
            Phase::Countdown => self.countdown_ends,
            Phase::Round => Some(
                self.fuse_ends?
                    .max(self.holder_since? + self.settings.min_turn_ms),
            ),
            Phase::Lobby => self.gather_ends,
            Phase::Over => None,
        }
    }

    pub fn tick(&mut self, pool: &Pool, at: u64) {
        if self.closed || self.deadline().is_none_or(|deadline| at < deadline) {
            return;
        }
        match self.phase {
            Phase::Countdown => self.start(pool, at),
            Phase::Round => self.pop(pool),
            Phase::Lobby => {
                self.gather_ends = None;
                if self.queue.is_some_and(|q| self.ready() >= q.table().0) {
                    self.start_countdown();
                }
            }
            Phase::Over => return,
        }
        self.changed();
    }

    pub fn sweep(&mut self, at: u64) {
        let mut touched = false;
        let ids: Vec<_> = self.players.iter().map(|p| p.id.clone()).collect();
        for id in ids {
            if let Some(i) = self.player(&id)
                && !self.players[i].left
                && !self.players[i].connected
                && matches!(self.phase, Phase::Lobby | Phase::Over)
                && self.players[i]
                    .disconnected_at
                    .is_some_and(|since| at.saturating_sub(since) > HOLD_MS)
            {
                self.drop_player(i, None, false);
                touched = true;
            }
        }
        if self
            .host_index()
            .is_some_and(|i| !self.players[i].connected)
            && self.players.iter().any(|p| p.connected && p.seated())
        {
            self.pick_host();
            touched = true;
        }
        if touched && !self.closed {
            self.changed();
        }
        let anyone = self.players.iter().any(|p| p.connected);
        let latest = self
            .players
            .iter()
            .map(|p| p.disconnected_at.unwrap_or(at))
            .fold(self.touched_at, u64::max);
        if !self.players.iter().any(|p| !p.left)
            || (!anyone && at.saturating_sub(latest) > HOLD_MS)
            || at.saturating_sub(self.touched_at) > 30 * 60_000
        {
            self.close();
        }
    }

    fn close(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        for p in &mut self.players {
            for socket in p.sockets.drain(..) {
                socket.gone();
            }
        }
    }

    pub fn act(&mut self, pool: &Pool, i: usize, action: &Value) -> PartyResult<Value> {
        let is_host = self.host.as_deref() == Some(&self.players[i].id);
        match action["type"].as_str().unwrap_or_default() {
            "ping" => {}
            "typing" => {
                let p = &mut self.players[i];
                if self.phase == Phase::Round && self.holder.as_deref() == Some(&p.id) {
                    let text = clean_text(&action["text"], 40);
                    if p.standing.typing.as_deref() != Some(&text) {
                        p.standing.typing = Some(text);
                        self.changed();
                    }
                }
            }
            "submit" => return Ok(json!({ "submit": self.submit(pool, i, &action["text"])? })),
            "start" => {
                if !is_host {
                    return Err(PartyError::new(403, "Only the host can start the game."));
                }
                if self.queue.is_some() {
                    return Err(PartyError::new(409, "This table starts on its own."));
                }
                if self.phase != Phase::Lobby {
                    return Err(PartyError::new(409, "The game has already started."));
                }
                if !self.start_countdown() {
                    return Err(PartyError::new(409, "At least 2 players are needed."));
                }
                self.changed();
            }
            "again" => {
                if self.players[i].observer && !self.has_room() {
                    return Err(PartyError::new(403, "This room is full."));
                }
                self.players[i].observer = false;
                self.players[i].ready = true;
                if self.phase == Phase::Over {
                    self.return_to_lobby();
                } else if self.phase == Phase::Lobby {
                    self.players[i].standing.lives = self.settings.lives;
                }
                self.lobby_changed();
                self.changed();
            }
            "auto-join" => {
                let p = &mut self.players[i];
                p.auto_join = action["enabled"].as_bool() == Some(true);
                if matches!(self.phase, Phase::Lobby | Phase::Over) && !p.observer {
                    p.ready = p.auto_join;
                    if self.phase == Phase::Lobby {
                        p.standing.lives = if p.ready { self.settings.lives } else { 0 };
                    }
                }
                self.lobby_changed();
                self.changed();
            }
            "settings" => {
                if !is_host {
                    return Err(PartyError::new(
                        403,
                        "Only the host can change the settings.",
                    ));
                }
                self.change_settings(&action["settings"])?;
                self.changed();
            }
            "chat" => {
                self.chat_from(i, &action["text"])?;
                self.changed();
            }
            "chat-enabled" => {
                if !is_host {
                    return Err(PartyError::new(403, "Only the host can turn chat off."));
                }
                self.chat_enabled = action["enabled"].as_bool() != Some(false);
                self.say(
                    None,
                    if self.chat_enabled {
                        "chat is on"
                    } else {
                        "the host turned chat off"
                    },
                    "",
                );
                self.changed();
            }
            "moderate" => self.moderate(i, action)?,
            "report" => self.report(i, action),
            "leave" => self.drop_player(i, None, false),
            _ => return Err(PartyError::bad("Unknown action.")),
        }
        Ok(json!({}))
    }

    fn change_settings(&mut self, patch: &Value) -> PartyResult<()> {
        if !patch.is_object() && !patch.is_array() {
            return Err(PartyError::bad("Bad settings."));
        }
        let mut settings = self.settings.clone();
        if let Some(private) = patch.get("isPrivate") {
            settings.private = private.as_bool() == Some(true);
        }
        if [
            "lives",
            "maxLives",
            "minTurnMs",
            "meterTarget",
            "maxPlayers",
        ]
        .iter()
        .any(|key| patch.get(key).is_some())
        {
            if self.queue.is_some() {
                return Err(PartyError::new(
                    409,
                    "Quick play tables keep their settings.",
                ));
            }
            if self.phase != Phase::Lobby {
                return Err(PartyError::new(409, "Change the settings in the lobby."));
            }
        }
        if let Some(value) = patch.get("maxLives") {
            settings.max_lives = setting(value, 1, 10, 1, "Bad heart cap.")?;
            settings.lives = settings.lives.min(settings.max_lives);
        }
        if let Some(value) = patch.get("lives") {
            settings.lives = setting(value, 1, settings.max_lives, 1, "Bad lives.")?;
        }
        if let Some(value) = patch.get("minTurnMs") {
            settings.min_turn_ms = setting(value, 3000, 15_000, 1000, "Bad turn time.")? as u64;
        }
        if let Some(value) = patch.get("meterTarget") {
            settings.meter_target = setting(value, 50, 5000, 50, "Bad points per heart.")?;
        }
        if let Some(value) = patch.get("maxPlayers") {
            settings.max_players = setting(
                value,
                MIN_PLAYERS.max(self.seated()),
                MAX_PLAYERS,
                1,
                "Bad seat count.",
            )?;
        }
        self.settings = settings;
        if self.phase == Phase::Lobby {
            for p in &mut self.players {
                p.standing.lives = if p.ready && !p.observer {
                    self.settings.lives
                } else {
                    0
                };
            }
        }
        Ok(())
    }

    fn chat_from(&mut self, i: usize, text: &Value) -> PartyResult<()> {
        let p = &mut self.players[i];
        if !self.chat_enabled {
            return Err(PartyError::new(403, "The host has turned chat off."));
        }
        if p.chat_muted {
            return Err(PartyError::new(403, "The host has muted you in this room."));
        }
        let text = clean_text(text, 160);
        if text.is_empty() {
            return Err(PartyError::bad("Say something."));
        }
        let at = now();
        if at.saturating_sub(p.last_chat_at) < 600 {
            return Err(PartyError::new(429, "Slow down a little."));
        }
        p.last_chat_at = at;
        let (id, name) = (p.id.clone(), p.name.clone());
        self.say(Some(&id), &text, &name);
        Ok(())
    }

    fn moderate(&mut self, host: usize, action: &Value) -> PartyResult<()> {
        if self.host_index() != Some(host) {
            return Err(PartyError::new(403, "Only the host can do that."));
        }
        let target = action["playerId"]
            .as_str()
            .and_then(|id| self.player(id))
            .filter(|i| *i != host && !self.players[*i].left)
            .ok_or_else(|| PartyError::new(404, "That player isn't here."))?;
        let operation = action["action"].as_str().unwrap_or_default();
        match operation {
            "mute" | "unmute" => {
                self.players[target].chat_muted = operation == "mute";
                self.changed();
            }
            "remove" | "ban" => {
                let p = &self.players[target];
                let playing = (self.phase == Phase::Countdown && p.ready)
                    || (self.phase == Phase::Round && p.standing.alive);
                if self.rated && playing {
                    return Err(PartyError::new(409, "Not during a rated game."));
                }
                let message = if operation == "ban" {
                    self.bans.insert(
                        p.account
                            .as_ref()
                            .map_or_else(|| format!("ip:{}", p.ip), |a| format!("u:{}", a.uuid)),
                    );
                    "The host banned you from this room."
                } else {
                    "The host removed you from this room."
                };
                self.say(None, &format!("{} was removed", p.name), "");
                self.drop_player(target, Some(message), true);
            }
            _ => return Err(PartyError::bad("Unknown action.")),
        }
        Ok(())
    }

    fn report(&self, reporter: usize, action: &Value) {
        let reporter = &self.players[reporter];
        let target = action["playerId"]
            .as_str()
            .and_then(|id| self.player(id))
            .map(|i| &self.players[i]);
        let details = if action["note"].is_null() {
            &action["details"]
        } else {
            &action["note"]
        };
        let mut chat: Vec<_> = self
            .chat
            .iter()
            .rev()
            .filter(|line| {
                line["playerId"]
                    .as_str()
                    .is_some_and(|id| target.is_some_and(|p| p.id == id))
            })
            .take(10)
            .map(|line| &line["text"])
            .collect();
        chat.reverse();
        super::log(
            "krillion_report",
            json!({
                "room": self.code, "reporter": reporter.id, "reporterIp": reporter.ip, "target": target.map(|p| &p.id),
                "targetName": target.map(|p| &p.name), "targetIp": target.map(|p| &p.ip),
                "reason": clean_text(&action["reason"], 40), "note": clean_text(details, 500), "chat": chat,
            }),
        );
    }
}

fn setting(value: &Value, min: usize, max: usize, step: usize, error: &str) -> PartyResult<usize> {
    value
        .as_f64()
        .filter(|v| *v >= min as f64 && *v <= max as f64 && v.fract() == 0.0)
        .map(|v| v as usize)
        .filter(|v| v % step == 0)
        .ok_or_else(|| PartyError::bad(error))
}

pub fn diff_views(previous: &Value, next: &Value) -> Value {
    let mut patch =
        json!({ "base": previous["version"], "v": next["version"], "now": next["now"] });
    let mut set = serde_json::Map::new();
    if let Some(fields) = next.as_object() {
        for (key, value) in fields {
            if !matches!(
                key.as_str(),
                "players" | "events" | "chat" | "version" | "now"
            ) && previous.get(key) != Some(value)
            {
                set.insert(key.clone(), value.clone());
            }
        }
    }
    if !set.is_empty() {
        patch["set"] = Value::Object(set);
    }
    let before = previous["players"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let after = next["players"].as_array().map_or(&[][..], Vec::as_slice);
    let changed: Vec<_> = after
        .iter()
        .filter(|player| before.iter().find(|p| p["id"] == player["id"]) != Some(*player))
        .collect();
    let drop: Vec<_> = before
        .iter()
        .filter(|player| !after.iter().any(|p| p["id"] == player["id"]))
        .map(|p| &p["id"])
        .collect();
    if !changed.is_empty() {
        patch["players"] = json!(changed);
    }
    if !drop.is_empty() {
        patch["drop"] = json!(drop);
    }
    for (key, id, length) in [
        ("events", "seq", "eventsLength"),
        ("chat", "id", "chatLength"),
    ] {
        let last = previous[key]
            .as_array()
            .and_then(|values| values.last())
            .and_then(|last| last[id].as_u64())
            .unwrap_or(0);
        if let Some(values) = next[key].as_array() {
            let new: Vec<_> = values
                .iter()
                .filter(|item| item[id].as_u64().is_some_and(|id| id > last))
                .collect();
            if !new.is_empty() {
                patch[key] = json!(new);
                patch[length] = values.len().into();
            }
        }
    }
    patch
}
