use std::collections::HashSet;
use std::time::{Duration, Instant};

use indexmap::{IndexMap, IndexSet};
use tokio::sync::{mpsc, watch};

use super::accounts::{AccountUpdate, Accounts};
use super::bots::{Bot, bot_name};
use super::rules::{Mode, Round, Rules};
use super::session::{Client, Job, JobResult, MSG_SQUAD, MSG_SQUAD_JOINED, random_bot_skins};
use super::stream::{ClientMessageKind, varint};
use super::terrain::FLAG_MAZE;
use super::view::{SquadMember, SquadView, ViewInput, ranked};
use super::world::{Death, INPUT_ATTACK, INPUT_DEFEND, Input, World};

const MAX_PLAYERS: usize = 20;
const TARGET_DIGGERS: usize = 12;
const MIN_BOTS: usize = 4;
const EMPTY_LOBBY: Duration = Duration::from_secs(120);
const SQUAD_SIZE: usize = 4;
const SQUAD_ALPHABET: &[u8] = b"abcdefghijkmnpqrstuvwxyz23456789";

type ClientId = u64;
type LobbyId = u64;

pub struct Context<'a> {
    pub accounts: &'a Accounts,
    pub run: &'a str,
    pub radius_tiles: f64,
    pub time_scale: f64,
}

struct Lobby {
    world: World,
    bots: Vec<Bot>,
    rules: Rules,
    clients: IndexSet<ClientId>,
    last_player: Instant,
}

impl Lobby {
    fn new(mode: Mode, context: &Context<'_>) -> Self {
        let seed = rand::random_range(0..=i32::MAX as u32);
        let flags = if mode == Mode::Maze { FLAG_MAZE } else { 0 };
        let mut world = World::new(seed, flags, context.radius_tiles);
        let rules = Rules::new(mode, &mut world, context.time_scale);
        let mut lobby = Self {
            world,
            bots: Vec::new(),
            rules,
            clients: IndexSet::new(),
            last_player: Instant::now(),
        };
        lobby.fill_bots(false);
        lobby
    }

    fn fill_bots(&mut self, force: bool) {
        if !force && !self.rules.want_bots() {
            return;
        }
        let humans = self.world.diggers.values().filter(|d| !d.bot).count();
        let target = TARGET_DIGGERS.saturating_sub(humans).max(MIN_BOTS);
        let mode = self.rules.mode;
        let mut taken: HashSet<_> = self
            .world
            .diggers
            .values()
            .map(|digger| digger.name.clone())
            .collect();
        while self.bots.len() < target {
            let name = bot_name(&taken).to_owned();
            taken.insert(name.clone());
            let id = self.world.add(name, true, None, |digger, diggers| {
                mode.assign_role(digger, diggers)
            });
            if let Some(digger) = self.world.diggers.get_mut(&id) {
                digger.score = if mode == Mode::Royale {
                    0.0
                } else {
                    (rand::random::<f64>().powi(2) * 6000.0).floor()
                };
                digger.skins = random_bot_skins();
            }
            self.bots.push(Bot::new(id));
        }
        if self.bots.len() > target {
            let mut smallest: Vec<_> = self
                .bots
                .iter()
                .filter_map(|bot| {
                    self.world
                        .diggers
                        .get(&bot.digger_id)
                        .map(|digger| (bot.digger_id, digger.score))
                })
                .collect();
            smallest.sort_by(|(_, a), (_, b)| a.total_cmp(b));
            let excess = self.bots.len() - target;
            let removed: HashSet<_> = smallest
                .into_iter()
                .take(excess)
                .map(|(id, _)| id)
                .collect();
            for id in &removed {
                self.world.remove(*id);
            }
            self.bots.retain(|bot| !removed.contains(&bot.digger_id));
        }
    }

    fn spawn(&mut self, client: &mut Client) {
        let name = if client.nickname.is_empty() {
            "Unnamed".into()
        } else {
            client.nickname.clone()
        };
        let id = self
            .world
            .add(name, false, client.squad, |digger, diggers| {
                self.rules.mode.assign_role(digger, diggers);
                digger.skins = client.skins;
            });
        client.wants_play = false;
        client.digger = Some(id);
        client.dead = None;
    }

    fn end_life(&mut self, client: &mut Client, context: &Context<'_>) {
        if let Some(id) = client.digger.take()
            && let Some(digger) = self.world.remove(id)
        {
            client.end_life(&digger, context.accounts, context.run);
        }
    }

    fn death(
        &mut self,
        event: Death,
        clients: &mut IndexMap<ClientId, Client>,
        context: &Context<'_>,
    ) {
        let tick = self.world.tick;
        if event.digger.bot {
            self.bots.retain(|bot| bot.digger_id != event.digger.id);
        }
        for id in &self.clients {
            let Some(client) = clients.get_mut(id) else {
                continue;
            };
            if client.digger == Some(event.digger.id) {
                let indexes =
                    client
                        .achievements
                        .on_death(&event.digger, event.killer.as_ref(), tick);
                client.unlock(indexes, context.accounts);
                client.end_life(&event.digger, context.accounts, context.run);
                client.digger = None;
                client.dead = Some((event.digger.clone(), tick));
            } else if let Some(killer) = event
                .killer
                .as_ref()
                .filter(|killer| client.digger == Some(killer.id))
            {
                let indexes = client.achievements.on_kill(killer, &event.digger);
                client.unlock(indexes, context.accounts);
            }
        }
    }

    fn begin_countdown(&mut self, clients: &mut IndexMap<ClientId, Client>) {
        self.fill_bots(true);
        let waiting: Vec<_> = self
            .clients
            .iter()
            .copied()
            .filter(|id| clients.get(id).is_some_and(|client| client.wants_play))
            .collect();
        for id in waiting {
            if let Some(client) = clients.get_mut(&id) {
                self.spawn(client);
            }
        }
    }

    fn step(
        &mut self,
        clients: &mut IndexMap<ClientId, Client>,
        squads: &IndexMap<u32, Squad>,
        context: &Context<'_>,
    ) -> bool {
        if !self.clients.is_empty() {
            self.last_player = Instant::now();
        } else if self.last_player.elapsed() > EMPTY_LOBBY {
            return false;
        }
        for bot in &mut self.bots {
            bot.think(&mut self.world);
        }
        let deaths = self.world.step(|a, b| self.rules.touch(a, b));
        for event in deaths {
            self.death(event, clients, context);
        }
        let humans = self
            .clients
            .iter()
            .any(|id| clients.get(id).is_some_and(|client| client.started));
        match self.rules.advance(&mut self.world, humans) {
            Round::Idle => {}
            Round::Countdown => self.begin_countdown(clients),
            Round::New { countdown } => {
                for id in self.clients.clone() {
                    if let Some(client) = clients.get_mut(&id)
                        && client.digger.is_some()
                    {
                        client.wants_play = true;
                        self.end_life(client, context);
                        client.dead = None;
                    }
                }
                self.world.diggers.clear();
                self.bots.clear();
                self.world.arena.chunks.clear();
                self.world.arena.radius = self.world.arena.base_radius;
                if countdown {
                    self.begin_countdown(clients);
                }
            }
            Round::Winners(winners) => {
                for id in &self.clients {
                    let Some(client) = clients.get_mut(id) else {
                        continue;
                    };
                    let Some(digger) = client
                        .digger
                        .filter(|digger| winners.contains(digger))
                        .and_then(|id| self.world.diggers.get_mut(&id))
                    else {
                        continue;
                    };
                    let indexes = client.achievements.on_win(digger, self.rules.mode.name());
                    client.unlock(indexes, context.accounts);
                }
            }
        }
        if self.world.tick.is_multiple_of(20) {
            self.fill_bots(false);
        }
        self.render(clients, squads, context);
        true
    }

    fn render(
        &mut self,
        clients: &mut IndexMap<ClientId, Client>,
        squads: &IndexMap<u32, Squad>,
        context: &Context<'_>,
    ) {
        let rank = ranked(&self.world);
        let leader = if rank.len() > 1 {
            rank.first().map(|digger| digger.id)
        } else {
            None
        };
        drop(rank);
        for id in &self.clients {
            let Some(client) = clients.get_mut(id) else {
                continue;
            };
            if !client.started {
                continue;
            }
            if let Some(digger) = client.digger.and_then(|id| self.world.diggers.get_mut(&id)) {
                let indexes =
                    client
                        .achievements
                        .tick(digger, self.world.tick, Some(digger.id) == leader);
                client.unlock(indexes, context.accounts);
            }
        }

        let rank = ranked(&self.world);
        for id in &self.clients {
            let Some(client) = clients.get(id).filter(|client| client.started) else {
                continue;
            };
            let squad = client.squad.and_then(|id| squads.get(&id));
            let lobby = client.lobby;
            let member_data = squad.map(|squad| {
                squad
                    .members
                    .iter()
                    .filter_map(|id| clients.get(id))
                    .map(|member| {
                        (
                            member.digger.filter(|_| member.lobby == lobby),
                            member.skins[0],
                            member.nickname.clone(),
                        )
                    })
                    .collect::<Vec<_>>()
            });
            let (Some(client), members) = (
                clients.get_mut(id),
                member_data.as_deref().unwrap_or_default(),
            ) else {
                continue;
            };
            let squad = squad.map(|squad| SquadView {
                code: &squad.code,
                public: squad.public,
                members: std::array::from_fn(|index| {
                    let (id, face, nickname) = members.get(index)?;
                    Some(SquadMember {
                        digger: id.and_then(|id| self.world.diggers.get(&id)),
                        face: *face,
                        nickname,
                    })
                }),
            });
            let me = client
                .digger
                .and_then(|id| self.world.diggers.get(&id))
                .or_else(|| client.dead.as_ref().map(|(digger, _)| digger));
            let account = client.account.as_ref();
            let progress = client.achievements.progress(me);
            let out = client.view.render(
                &self.world,
                ViewInput {
                    me,
                    dead_at: client.dead.as_ref().map_or(0, |(_, tick)| *tick),
                    ack: client.ack,
                    ranked: &rank,
                    arena: self.rules.view(&self.world, me),
                    squad,
                    achievement_progress: &progress,
                    items: account.map_or(&[], |account| &account.items),
                    gold: account.map_or(0.0, |account| account.gold),
                },
                |digger| self.rules.mode.color(digger),
            );
            client.send(1, &out.snapshot);
            client.send_messages(out.hurt);
            if out.forget_digger {
                client.dead = None;
            }
        }
    }
}

struct Squad {
    code: String,
    mode: Mode,
    public: bool,
    members: IndexSet<ClientId>,
}

#[derive(Default)]
pub struct State {
    lobbies: IndexMap<LobbyId, Lobby>,
    clients: IndexMap<ClientId, Client>,
    squads: IndexMap<u32, Squad>,
    next_lobby: LobbyId,
    next_client: ClientId,
    next_squad: u32,
}

impl State {
    fn lobby_for(&mut self, mode: Mode, context: &Context<'_>) -> LobbyId {
        if let Some((&id, _)) = self.lobbies.iter().find(|(_, lobby)| {
            lobby.rules.mode == mode && lobby.clients.len() < MAX_PLAYERS && lobby.rules.can_spawn()
        }) {
            return id;
        }
        self.next_lobby += 1;
        self.lobbies
            .insert(self.next_lobby, Lobby::new(mode, context));
        self.next_lobby
    }

    pub fn connect(
        &mut self,
        mode: Mode,
        context: &Context<'_>,
        outgoing: mpsc::Sender<Vec<u8>>,
        stopped: watch::Sender<bool>,
        updates: mpsc::UnboundedSender<AccountUpdate>,
    ) -> ClientId {
        let lobby = self.lobby_for(mode, context);
        self.next_client += 1;
        let id = self.next_client;
        self.clients
            .insert(id, Client::new(lobby, outgoing, stopped, updates));
        self.lobbies[&lobby].clients.insert(id);
        id
    }

    pub fn disconnect(&mut self, id: ClientId, context: &Context<'_>) {
        let Some(mut client) = self.clients.shift_remove(&id) else {
            return;
        };
        self.remove_squad(id, client.squad);
        if let Some(lobby) = self.lobbies.get_mut(&client.lobby) {
            lobby.clients.shift_remove(&id);
            lobby.end_life(&mut client, context);
            lobby.fill_bots(false);
        }
    }

    pub fn step(&mut self, context: &Context<'_>) {
        self.lobbies
            .retain(|_, lobby| lobby.step(&mut self.clients, &self.squads, context));
    }

    fn handoff(&mut self, id: ClientId, target: LobbyId, context: &Context<'_>) {
        let Some(client) = self.clients.get_mut(&id) else {
            return;
        };
        if client.lobby == target {
            return;
        }
        if let Some(lobby) = self.lobbies.get_mut(&client.lobby) {
            lobby.clients.shift_remove(&id);
            lobby.end_life(client, context);
            lobby.fill_bots(false);
        }
        client.lobby = target;
        client.dead = None;
        client.view.reset_camera();
        self.lobbies[&target].clients.insert(id);
    }

    fn play(&mut self, id: ClientId, context: &Context<'_>) {
        let client = &self.clients[&id];
        if client.digger.is_some() {
            return;
        }
        let lobby_id = client.lobby;
        let lobby = &self.lobbies[&lobby_id];
        let mode = lobby.rules.mode;
        let target = if lobby.rules.can_spawn() {
            lobby_id
        } else {
            self.lobby_for(mode, context)
        };
        if target != lobby_id {
            self.handoff(id, target, context);
        }
        if self.lobbies[&target].rules.can_spawn() {
            self.lobbies[&target].spawn(&mut self.clients[&id]);
        } else {
            self.clients[&id].wants_play = true;
        }
    }

    fn remove_squad(&mut self, id: ClientId, squad: Option<u32>) {
        if let Some(squad) = squad
            && let Some(entry) = self.squads.get_mut(&squad)
        {
            entry.members.shift_remove(&id);
            if entry.members.is_empty() {
                self.squads.shift_remove(&squad);
            }
        }
    }

    fn create_squad(&mut self, mode: Mode, public: bool) -> u32 {
        let code = loop {
            let candidate: String = (0..6)
                .map(|_| char::from(SQUAD_ALPHABET[rand::random_range(0..SQUAD_ALPHABET.len())]))
                .collect();
            if self.squads.values().all(|squad| squad.code != candidate) {
                break candidate;
            }
        };
        self.next_squad += 1;
        self.squads.insert(
            self.next_squad,
            Squad {
                code,
                mode,
                public,
                members: IndexSet::new(),
            },
        );
        self.next_squad
    }

    fn join_squad(&mut self, id: ClientId, squad: u32, context: &Context<'_>) {
        let previous = self.clients[&id].squad;
        if previous == Some(squad) {
            return;
        }
        self.remove_squad(id, previous);
        let client = &mut self.clients[&id];
        client.squad = Some(squad);
        if let Some(digger) = client
            .digger
            .and_then(|id| self.lobbies[&client.lobby].world.diggers.get_mut(&id))
        {
            digger.squad = Some(squad);
        }
        let members = &mut self.squads[&squad].members;
        let target = members
            .first()
            .and_then(|id| self.clients.get(id))
            .map(|mate| mate.lobby);
        members.insert(id);
        if let Some(target) = target {
            self.handoff(id, target, context);
        }
    }

    fn squad_request(
        &mut self,
        id: ClientId,
        request: u32,
        how: SquadRequest,
        context: &Context<'_>,
    ) {
        let client = &self.clients[&id];
        let last = client.squad;
        let mode = self.lobbies[&client.lobby].rules.mode;
        let requested_join = matches!(how, SquadRequest::Join(_));
        let result = if !mode.allows_squads() {
            Err("Squads not allowed in this game mode")
        } else {
            match how {
                SquadRequest::Join(code) => {
                    let entry = self
                        .squads
                        .iter()
                        .find(|(_, squad)| squad.mode == mode && squad.code == code.to_lowercase());
                    match entry {
                        None => Err("Squad doesn't exist"),
                        Some((&squad_id, squad))
                            if Some(squad_id) != last && squad.members.len() >= SQUAD_SIZE =>
                        {
                            Err("Squad is full")
                        }
                        Some((&squad_id, _)) => Ok(squad_id),
                    }
                }
                SquadRequest::New => Ok(self.create_squad(mode, false)),
                SquadRequest::Find if last.is_none() => Ok(self.create_squad(mode, false)),
                SquadRequest::Find => Ok(self
                    .squads
                    .iter()
                    .find_map(|(&id, squad)| {
                        (Some(id) != last
                            && squad.mode == mode
                            && squad.public
                            && squad.members.len() < SQUAD_SIZE)
                            .then_some(id)
                    })
                    .unwrap_or_else(|| self.create_squad(mode, true))),
            }
        };
        match result {
            Ok(squad) => self.join_squad(id, squad, context),
            Err(reason) => {
                let mut bytes = varint(request);
                bytes.extend_from_slice(reason.as_bytes());
                bytes.push(0);
                let kind = if requested_join {
                    MSG_SQUAD_JOINED
                } else {
                    MSG_SQUAD
                };
                self.clients[&id].send_messages([(kind, bytes)]);
            }
        }
    }

    pub fn receive(&mut self, id: ClientId, bytes: &[u8], context: &Context<'_>) -> Vec<Job> {
        use ClientMessageKind as Message;
        let Some(client) = self.clients.get_mut(&id) else {
            return Vec::new();
        };
        let mut jobs = Vec::new();
        for message in client.receive(bytes) {
            let client = &mut self.clients[&id];
            if message.seq != 0 {
                if message.seq <= client.ack {
                    continue;
                }
                client.ack = message.seq;
            }
            match message.kind {
                Message::Nickname { nickname } => {
                    let name = nickname.unwrap_or_default();
                    let units: Vec<_> = name.encode_utf16().take(20).collect();
                    client.nickname = String::from_utf16_lossy(&units)
                        .trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
                        .to_owned();
                    let world = &mut self.lobbies[&client.lobby].world;
                    if let Some(digger) = client.digger.and_then(|id| world.diggers.get_mut(&id))
                        && world.tick - digger.spawn_tick < 40
                    {
                        digger.name = if client.nickname.is_empty() {
                            "Unnamed".into()
                        } else {
                            client.nickname.clone()
                        };
                    }
                }
                Message::Play => self.play(id, context),
                Message::Login {
                    parts: [_, _, token],
                    ..
                } => jobs.push(Job::SignIn(token.unwrap_or_default())),
                Message::Buy { item: Some(item) } => jobs.extend(client.buy(&item)),
                Message::Equip { face, spinner } => {
                    client.equip(face, spinner);
                    if let Some(digger) = client
                        .digger
                        .and_then(|id| self.lobbies[&client.lobby].world.diggers.get_mut(&id))
                    {
                        digger.skins = client.skins;
                    }
                }
                Message::Squad { request } => {
                    self.squad_request(id, request, SquadRequest::Find, context)
                }
                Message::SquadNew { request } => {
                    self.squad_request(id, request, SquadRequest::New, context)
                }
                Message::SquadJoin { request, code } => self.squad_request(
                    id,
                    request,
                    SquadRequest::Join(code.unwrap_or_default()),
                    context,
                ),
                Message::SquadPublic { on } => {
                    if let Some(squad) = client.squad.and_then(|id| self.squads.get_mut(&id)) {
                        squad.public = on;
                    }
                }
                Message::Input {
                    flags,
                    angle,
                    distance,
                } => {
                    if let Some(digger) = client
                        .digger
                        .and_then(|id| self.lobbies[&client.lobby].world.diggers.get_mut(&id))
                    {
                        digger.input = Input {
                            angle: f64::from(angle),
                            throttle: (f64::from(distance) / (digger.radius() * 3.0).max(60.0))
                                .clamp(0.0, 1.0),
                            buttons: flags as u8 & (INPUT_ATTACK | INPUT_DEFEND),
                        };
                    }
                }
                _ => {}
            }
        }
        jobs
    }

    pub fn account_update(&mut self, id: ClientId, update: AccountUpdate) {
        if let Some(client) = self.clients.get_mut(&id) {
            client.account_update(update);
            if let Some(digger) = client
                .digger
                .and_then(|id| self.lobbies[&client.lobby].world.diggers.get_mut(&id))
            {
                digger.skins = client.skins;
            }
        }
    }

    pub fn account_result(&mut self, id: ClientId, result: JobResult) {
        let Some(client) = self.clients.get_mut(&id) else {
            return;
        };
        client.result(result);
        if let Some(digger) = client
            .digger
            .and_then(|id| self.lobbies[&client.lobby].world.diggers.get_mut(&id))
        {
            digger.skins = client.skins;
        }
    }
}

enum SquadRequest {
    Find,
    New,
    Join(String),
}
