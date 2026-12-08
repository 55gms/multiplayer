//! Fartnership room state, lobby settings, and ownership of local and AI seats.

use std::{collections::VecDeque, sync::Arc};

use indexmap::IndexMap;
use rand::Rng;
use serde_json::{Value, json};
use tokio::sync::Notify;

use super::sim::Catalog;
use super::{SocketTx, Sound, number, string_slice, truthy};

pub(super) type ClientId = u64;
pub(super) type PlayerId = u32;
const DEFAULT_COURSE: &str = "lagoon";
const BOT_NAMES: &[&str] = &["Rumbly", "Gusty", "Puffy", "Tooty"];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Phase {
    Lobby,
    Starting,
    Playing,
    Results,
}

impl Phase {
    fn label(self) -> &'static str {
        match self {
            Self::Lobby | Self::Starting => "lobby",
            Self::Playing => "playing",
            Self::Results => "results",
        }
    }
}

#[derive(Clone)]
struct Config {
    mode: String,
    course: String,
    chill: bool,
    team_size: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            mode: "coop".to_owned(),
            course: DEFAULT_COURSE.to_owned(),
            chill: false,
            team_size: 1,
        }
    }
}

impl Config {
    fn view(&self) -> Value {
        json!({ "mode": self.mode, "courseId": self.course, "chill": self.chill, "teamSize": self.team_size })
    }
}

fn clean_name(value: &Value) -> String {
    let input = super::string(value);
    let name: String = input
        .chars()
        .filter(|c| {
            !matches!(c, '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}' | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .collect();
    let name = string_slice(name.trim_matches(super::space), 16);
    if name.is_empty() {
        "Player".into()
    } else {
        name
    }
}

struct Player {
    id: PlayerId,
    name: String,
    animal: String,
    tint: u8,
    fart: Option<String>,
    outfit: String,
    bot: bool,
    auto: bool,
    owner: Option<ClientId>,
}

impl Player {
    fn human(id: PlayerId, owner: ClientId, catalog: &Catalog, raw: &Value) -> Self {
        let animal = raw["animal"]
            .as_str()
            .filter(|animal| catalog.animals.iter().any(|item| item == animal))
            .or_else(|| catalog.animals.first().map(String::as_str))
            .unwrap_or_default();
        let outfit = raw["outfit"]
            .as_str()
            .filter(|outfit| catalog.outfits.iter().any(|item| item == outfit))
            .unwrap_or("none");
        let tint = number(&raw["tint"])
            .filter(|tint| tint.fract() == 0.0 && (0.0..=2.0).contains(tint))
            .unwrap_or(0.0) as u8;
        let fart = raw["fart"]
            .as_str()
            .filter(|fart| fart.encode_utf16().count() <= 80)
            .map(str::to_owned);
        Self {
            id,
            name: clean_name(&raw["name"]),
            animal: animal.into(),
            tint,
            fart,
            outfit: outfit.into(),
            bot: false,
            auto: false,
            owner: Some(owner),
        }
    }

    fn view(&self) -> Value {
        json!({
            "id": self.id, "name": self.name, "animal": self.animal, "tint": self.tint,
            "fart": self.fart, "outfit": self.outfit, "bot": self.bot,
        })
    }
}

struct Member {
    socket: SocketTx,
    pids: Vec<PlayerId>,
    sound: Option<Sound>,
}

#[derive(Clone, Copy)]
pub(super) struct Input {
    pub movement: f64,
    pub fart: bool,
}

pub(super) enum SimAction {
    Inputs(IndexMap<PlayerId, Input>),
    Bots(Vec<PlayerId>),
    Respawn(Vec<PlayerId>),
}

pub(super) struct Session {
    pub key: String,
    pub cancelled: Arc<Notify>,
    pub commands: VecDeque<SimAction>,
}

impl Session {
    fn drop_worker(&self) {
        self.cancelled.notify_one();
    }

    fn add_control(&mut self, action: SimAction) {
        // Control commands are drained before the next simulation frame.
        self.commands.push_back(action);
    }

    fn add_inputs(&mut self, inputs: impl Iterator<Item = (PlayerId, Input)>) {
        if !matches!(self.commands.back(), Some(SimAction::Inputs(_))) {
            self.commands.push_back(SimAction::Inputs(IndexMap::new()));
        }
        if let Some(SimAction::Inputs(table)) = self.commands.back_mut() {
            table.extend(inputs);
        }
    }
}

pub(super) struct Launch {
    pub code: String,
    pub key: String,
    pub host: ClientId,
    pub setup: Value,
    pub cancelled: Arc<Notify>,
}

pub(super) struct Room {
    pub code: String,
    host: ClientId,
    pub phase: Phase,
    config: Config,
    race_course: String,
    players: Vec<Player>,
    members: IndexMap<ClientId, Member>,
    next_pid: PlayerId,
    pub session: Option<Session>,
    votes: IndexMap<ClientId, PlayerId>,
}

fn capacity(mode: &str) -> usize {
    if mode == "coop" { 4 } else { 8 }
}

impl Room {
    pub fn new(code: String, host: ClientId) -> Self {
        Self {
            code,
            host,
            phase: Phase::Lobby,
            config: Config::default(),
            race_course: DEFAULT_COURSE.into(),
            players: Vec::new(),
            members: IndexMap::new(),
            next_pid: 1,
            session: None,
            votes: IndexMap::new(),
        }
    }

    pub fn member_count(&self) -> usize {
        self.members.len()
    }

    fn view(&self) -> Value {
        let view: Vec<_> = self.players.iter().map(Player::view).collect();
        json!({
            "code": self.code, "host": super::client_label(self.host), "phase": self.phase.label(),
            "config": self.config.view(), "players": view,
        })
    }

    pub fn broadcast(&self, message: Value, except: Option<ClientId>) {
        let text: Arc<str> = message.to_string().into();
        for (&id, member) in &self.members {
            if Some(id) != except {
                member.socket.text(Arc::clone(&text));
            }
        }
    }

    fn send_room(&self) {
        let view = self.view();
        for member in self.members.values() {
            member
                .socket
                .send(json!({ "t": "room", "room": view, "you": member.pids }));
        }
    }

    fn humans(&self) -> usize {
        self.players.iter().filter(|p| !p.bot).count()
    }
    fn bots(&self) -> usize {
        self.players.len() - self.humans()
    }

    fn remove_last_bot(&mut self) -> bool {
        if let Some(i) = self.players.iter().rposition(|p| p.bot) {
            self.players.remove(i);
            true
        } else {
            false
        }
    }

    pub fn add_member(
        &mut self,
        client: ClientId,
        socket: SocketTx,
        sound: Option<Sound>,
        specs: &Value,
        catalog: &Catalog,
    ) -> Result<(), &'static str> {
        if self.phase != Phase::Lobby {
            return Err("That game has already started. Try again when it's back in the room.");
        }
        let list = specs
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_else(|| std::slice::from_ref(specs));
        let list = &list[..list.len().min(4)];
        if list.is_empty() {
            return Err("Nobody to add.");
        }
        let cap = capacity(&self.config.mode);
        while self.players.len() + list.len() > cap && self.remove_last_bot() {}
        if self.players.len() + list.len() > cap {
            return Err("That room is full.");
        }

        let mut pids = Vec::new();
        for raw in list {
            let id = self.next_pid;
            self.next_pid += 1;
            let player = Player::human(id, client, catalog, raw);
            let before_bots = self
                .players
                .iter()
                .position(|p| p.bot)
                .unwrap_or(self.players.len());
            self.players.insert(before_bots, player);
            pids.push(id);
        }
        for other in self.members.values() {
            if let Some(sound) = &other.sound {
                socket.send(sound.message());
            }
        }
        self.members.insert(
            client,
            Member {
                socket,
                pids,
                sound,
            },
        );
        self.send_room();
        Ok(())
    }

    pub fn remove_member(&mut self, client: ClientId) -> bool {
        let Some(member) = self.members.shift_remove(&client) else {
            return false;
        };
        self.votes.shift_remove(&client);
        if self.phase == Phase::Lobby {
            self.players.retain(|p| p.owner != Some(client));
        } else {
            for p in &mut self.players {
                if p.owner == Some(client) {
                    p.owner = None;
                }
            }
            if let Some(session) = &mut self.session {
                session.add_control(SimAction::Bots(member.pids));
            }
        }
        if self.members.is_empty() {
            self.stop_loop();
            return true;
        }
        if self.host == client
            && let Some(host) = self.members.keys().next()
        {
            self.host = *host;
        }
        self.send_room();
        if !self.votes.is_empty() || self.phase == Phase::Results {
            self.send_votes();
        }
        false
    }

    pub fn configure(&mut self, client: ClientId, patch: &Value, catalog: &Catalog) {
        if self.host != client
            || self.phase != Phase::Lobby
            || !(patch.is_object() || patch.is_array())
        {
            return;
        }
        let mut next = self.config.clone();
        if let Some(mode) = patch["mode"]
            .as_str()
            .filter(|mode| catalog.modes.contains_key(*mode))
        {
            next.mode = mode.into();
        }
        if let Some(course) = patch["courseId"]
            .as_str()
            .filter(|course| catalog.race_courses.iter().any(|id| id == course))
        {
            self.race_course = course.into();
        }
        if let Some(chill) = patch["chill"].as_bool() {
            next.chill = chill;
        }
        if let Some(size) =
            number(&patch["teamSize"]).filter(|size| matches!(*size, 1.0 | 2.0 | 4.0))
        {
            next.team_size = size as usize;
        }
        next.course = catalog
            .modes
            .get(&next.mode)
            .filter(|mode| mode.party)
            .and_then(|mode| mode.arena.clone())
            .unwrap_or_else(|| self.race_course.clone());
        let cap = capacity(&next.mode);
        if self.players.len() > cap {
            if self.humans() > cap {
                self.error(client, &format!("Co-op is {cap} players at most."));
                return;
            }
            while self.players.len() > cap && self.remove_last_bot() {}
        }
        self.config = next;
        self.send_room();
    }

    pub fn set_bots(&mut self, client: ClientId, count: &Value, catalog: &Catalog) {
        if self.host != client || self.phase != Phase::Lobby {
            return;
        }
        let want = number(count)
            .filter(|n| !n.is_nan())
            .unwrap_or_default()
            .clamp(
                0.0,
                capacity(&self.config.mode).saturating_sub(self.humans()) as f64,
            );
        let mut bots = self.bots();
        while bots as f64 > want && self.remove_last_bot() {
            bots -= 1;
        }
        while (bots as f64) < want {
            let bot = self.make_bot(catalog, bots, false);
            self.players.push(bot);
            bots += 1;
        }
        self.send_room();
    }

    fn make_bot(&mut self, catalog: &Catalog, index: usize, auto: bool) -> Player {
        let id = self.next_pid;
        self.next_pid += 1;
        let animal = catalog
            .animals
            .get((id as usize + 1) % catalog.animals.len().max(1))
            .cloned()
            .unwrap_or_default();
        let outfit = catalog
            .outfits
            .get(id as usize % catalog.outfits.len().max(1))
            .cloned()
            .unwrap_or_else(|| "none".into());
        Player {
            id,
            name: format!("Bot {}", BOT_NAMES[index % BOT_NAMES.len()]),
            animal,
            tint: 2,
            fart: None,
            outfit,
            bot: true,
            auto,
            owner: None,
        }
    }

    pub fn prepare(&mut self, client: ClientId, catalog: &Catalog, serial: u64) -> Option<Launch> {
        if self.host != client || self.phase != Phase::Lobby {
            return None;
        }
        let mut teams = if self.config.mode == "coop" {
            vec![self.players.iter().map(Player::view).collect::<Vec<_>>()]
        } else {
            self.players
                .chunks(self.config.team_size)
                .map(|chunk| chunk.iter().map(Player::view).collect())
                .collect()
        };
        if let Some(mode) = catalog
            .modes
            .get(&self.config.mode)
            .filter(|mode| mode.party)
        {
            let mut added = 0;
            while teams.len() < mode.min_rafts.max(2) {
                let bot = self.make_bot(catalog, self.bots() + added, true);
                teams.push(vec![bot.view()]);
                self.players.push(bot);
                added += 1;
            }
        } else if self.config.mode == "race" && teams.len() < 2 {
            self.error(
                client,
                "A race needs two rafts. Add a bot or invite a friend.",
            );
            return None;
        }
        let setup = json!({
            "courseId": self.config.course, "mode": self.config.mode, "chill": self.config.chill, "teams": teams,
        });
        let key = format!("{}:{serial}", self.code);
        let cancelled = Arc::new(Notify::new());
        self.phase = Phase::Starting;
        self.session = Some(Session {
            key: key.clone(),
            cancelled: Arc::clone(&cancelled),
            commands: VecDeque::new(),
        });
        Some(Launch {
            code: self.code.clone(),
            key,
            host: client,
            setup,
            cancelled,
        })
    }

    pub fn matches(&self, key: &str) -> bool {
        self.session.as_ref().is_some_and(|s| s.key == key)
    }

    pub fn launched(&mut self, launch: &Launch, success: bool) -> bool {
        if self.phase != Phase::Starting || !self.matches(&launch.key) {
            return false;
        }
        if !success {
            self.phase = Phase::Lobby;
            self.stop_loop();
            self.error(launch.host, "That course could not be loaded.");
            return false;
        }
        self.phase = Phase::Playing;
        self.votes.clear();
        self.send_room();
        self.broadcast(json!({ "t": "start", "setup": launch.setup }), None);
        true
    }

    fn error(&self, client: ClientId, msg: &str) {
        if let Some(member) = self.members.get(&client) {
            member.socket.send(json!({ "t": "error", "msg": msg }));
        }
    }

    pub fn input(&mut self, id: ClientId, list: &Value) {
        if self.phase != Phase::Playing {
            return;
        }
        let (Some(session), Some(member), Some(list)) =
            (&mut self.session, self.members.get(&id), list.as_array())
        else {
            return;
        };
        let inputs = member
            .pids
            .iter()
            .copied()
            .zip(list)
            .filter_map(|(pid, entry)| {
                let values = entry.as_array()?;
                let movement = values
                    .first()
                    .and_then(number)
                    .filter(|move_value| move_value.is_finite())
                    .map(|value| (value.clamp(-1.0, 1.0) * 100.0 + 0.5).floor() / 100.0)
                    .unwrap_or(0.0);
                let fart = values.get(1).is_some_and(truthy);
                Some((pid, Input { movement, fart }))
            });
        session.add_inputs(inputs);
    }

    pub fn respawn(&mut self, client: ClientId) {
        if self.phase == Phase::Playing
            && let Some(member) = self.members.get(&client)
            && let Some(session) = &mut self.session
        {
            session.add_control(SimAction::Respawn(member.pids.clone()));
        }
    }

    pub fn emote(&self, client: ClientId, pid: PlayerId, index: usize, catalog: &Catalog) -> bool {
        if matches!(self.phase, Phase::Lobby | Phase::Starting) {
            return false;
        }
        if !self
            .members
            .get(&client)
            .is_some_and(|member| member.pids.contains(&pid))
        {
            return false;
        }
        let Some(emote) = catalog.emotes.get(index) else {
            return false;
        };
        let others: Vec<_> = self.players.iter().filter(|p| p.id != pid).collect();
        let name = if others.is_empty() {
            "them"
        } else {
            others[rand::rng().random_range(0..others.len())]
                .name
                .as_str()
        };
        self.broadcast(json!({ "t": "emote", "pid": pid, "k": index, "text": emote.replacen("{name}", name, 1) }), None);
        true
    }

    pub fn vote(&mut self, client: ClientId, target: PlayerId) {
        if self.phase != Phase::Results || !self.players.iter().any(|p| p.id == target) {
            return;
        }
        self.votes.insert(client, target);
        self.send_votes();
    }

    fn send_votes(&self) {
        let mut tally = std::collections::BTreeMap::<PlayerId, u32>::new();
        for &pid in self.votes.values() {
            *tally.entry(pid).or_default() += 1;
        }
        self.broadcast(json!({ "t": "votes", "tally": tally }), None);
    }

    pub fn back_to_lobby(&mut self, client: ClientId) {
        if self.host == client && self.phase != Phase::Lobby {
            self.return_to_lobby();
        }
    }

    fn return_to_lobby(&mut self) {
        self.stop_loop();
        self.phase = Phase::Lobby;
        self.votes.clear();
        self.players
            .retain(|p| if p.bot { !p.auto } else { p.owner.is_some() });
        while self.players.len() > capacity(&self.config.mode) && self.remove_last_bot() {}
        self.send_room();
    }

    pub fn stop_loop(&mut self) {
        if let Some(session) = self.session.take() {
            session.drop_worker();
        }
    }

    pub fn broken(&mut self) {
        self.return_to_lobby();
        self.broadcast(
            json!({ "t": "error", "msg": "The game hit a snag. Back to the room!" }),
            None,
        );
    }

    pub fn frames(&mut self, frames: &[Value]) {
        for frame in frames {
            if frame["t"].as_str() == Some("results") {
                self.phase = Phase::Results;
                self.broadcast(frame.clone(), None);
                self.send_votes();
            } else {
                self.broadcast(frame.clone(), None);
            }
        }
    }

    pub fn sound(&mut self, client: ClientId, sound: &Sound) {
        if let Some(member) = self.members.get_mut(&client) {
            member.sound = Some(sound.clone());
        }
        self.broadcast(sound.message(), Some(client));
    }
}
