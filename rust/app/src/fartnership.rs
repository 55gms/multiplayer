//! Server-owned Fartnership rooms and JSON websocket protocol.

mod bots;
mod course;
mod crew;
mod modes;
mod obstacles;
mod raft;
mod rooms;
mod sim;
mod world;

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use axum::extract::ws::{CloseFrame, Message, WebSocket};
use rand::Rng;
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc};

use crate::transport::RateLimiter;
use raft::{Input, Setup};
use rooms::{ClientId, Launch, Phase, Room, SimAction};
use sim::{Catalog, Match};
use world::{STEP, World};

pub const MAX_PAYLOAD: usize = 256 * 1024;
pub const MAX_BUFFERED: usize = 1024 * 1024;
const MAX_ROOMS: usize = 60;
const MAX_SOUND_CHARS: usize = 200 * 1024;
const SOUND_COOLDOWN: Duration = Duration::from_secs(2);
const HEARTBEAT: Duration = Duration::from_secs(20);
const EMOTE_COOLDOWN: Duration = Duration::from_millis(1200);
const LOOP_INTERVAL: Duration = Duration::from_millis(16);
const CODE_LETTERS: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ";

pub struct Fartnership {
    catalog: Catalog,
    state: Mutex<State>,
    next_client: AtomicU64,
    next_launch: AtomicU64,
}

#[derive(Default)]
struct State {
    rooms: HashMap<String, Room>,
    clients: HashMap<ClientId, Client>,
}

struct Client {
    socket: SocketTx,
    room: Option<String>,
    sound: Option<Sound>,
    sound_at: Option<Instant>,
    emote_at: Option<Instant>,
}

#[derive(Clone)]
struct Sound {
    id: String,
    data: Arc<str>,
}

impl Sound {
    fn message(&self) -> Value {
        json!({ "t": "sound", "id": self.id, "data": self.data.as_ref() })
    }
}

#[derive(Clone)]
struct SocketTx {
    tx: mpsc::UnboundedSender<Queued>,
    bytes: Arc<AtomicUsize>,
    overflow: Arc<Notify>,
}

struct Queued {
    text: Arc<str>,
    bytes: Arc<AtomicUsize>,
}

impl Drop for Queued {
    fn drop(&mut self) {
        self.bytes.fetch_sub(self.text.len(), Ordering::Relaxed);
    }
}

impl SocketTx {
    fn send(&self, message: Value) {
        self.text(message.to_string().into());
    }

    fn text(&self, text: Arc<str>) {
        if self.bytes.fetch_add(text.len(), Ordering::Relaxed) > MAX_BUFFERED {
            self.bytes.fetch_sub(text.len(), Ordering::Relaxed);
            self.overflow.notify_one();
            return;
        }
        let _ = self.tx.send(Queued {
            text,
            bytes: Arc::clone(&self.bytes),
        });
    }
}

fn client_label(id: ClientId) -> String {
    format!("c{id}")
}

fn space(c: char) -> bool {
    matches!(c, '\t'..='\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}'
        | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

fn string(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        Value::Array(items) => items.iter().map(string).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".into(),
        Value::Number(number) => number.as_f64().map_or_else(
            || number.to_string(),
            |n| {
                if n == 0.0 { "0".into() } else { n.to_string() }
            },
        ),
        _ => value.to_string(),
    }
}

fn number(value: &Value) -> Option<f64> {
    let text = match value {
        Value::Null => return Some(0.0),
        Value::Bool(value) => return Some(if *value { 1.0 } else { 0.0 }),
        Value::Number(value) => return value.as_f64(),
        Value::String(value) => value.clone(),
        Value::Array(_) => string(value),
        Value::Object(_) => return None,
    };
    let text = text.trim_matches(space);
    match text {
        "" => return Some(0.0),
        "Infinity" | "+Infinity" => return Some(f64::INFINITY),
        "-Infinity" => return Some(f64::NEG_INFINITY),
        _ => {}
    }
    for (a, b, radix) in [("0x", "0X", 16), ("0b", "0B", 2), ("0o", "0O", 8)] {
        if let Some(digits) = text.strip_prefix(a).or_else(|| text.strip_prefix(b)) {
            return u64::from_str_radix(digits, radix).ok().map(|n| n as f64);
        }
    }
    text.bytes()
        .all(|b| matches!(b, b'0'..=b'9' | b'+' | b'-' | b'.' | b'e' | b'E'))
        .then(|| text.parse().ok())
        .flatten()
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::String(value) => !value.is_empty(),
        Value::Number(value) => value.as_f64() != Some(0.0),
        _ => true,
    }
}

fn string_slice(value: &str, max: usize) -> String {
    let mut used = 0;
    let end = value
        .char_indices()
        .find_map(|(i, c)| {
            used += c.len_utf16();
            (used > max).then_some(i)
        })
        .unwrap_or(value.len());
    value[..end].to_owned()
}

fn unsigned(value: &Value) -> Option<u32> {
    number(value)
        .filter(|n| n.fract() == 0.0 && (0.0..=f64::from(u32::MAX)).contains(n))
        .map(|n| n as u32)
}

impl State {
    fn leave(&mut self, id: ClientId) -> bool {
        let Some(code) = self
            .clients
            .get_mut(&id)
            .and_then(|client| client.room.take())
        else {
            return false;
        };
        if self
            .rooms
            .get_mut(&code)
            .is_some_and(|room| room.remove_member(id))
        {
            self.rooms.remove(&code);
        }
        true
    }

    fn unused_code(&self) -> String {
        let mut rng = rand::rng();
        loop {
            let code: String = (0..4)
                .map(|_| CODE_LETTERS[rng.random_range(0..CODE_LETTERS.len())] as char)
                .collect();
            if !self.rooms.contains_key(&code) {
                return code;
            }
        }
    }

    fn error(&self, id: ClientId, message: &str) {
        if let Some(client) = self.clients.get(&id) {
            client.socket.send(json!({ "t": "error", "msg": message }));
        }
    }

    fn welcome(&self, id: ClientId) {
        if let Some(client) = self.clients.get(&id) {
            client
                .socket
                .send(json!({ "t": "welcome", "id": client_label(id) }));
        }
    }
}

impl Fartnership {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            catalog: Catalog::default(),
            state: Mutex::new(State::default()),
            next_client: AtomicU64::new(1),
            next_launch: AtomicU64::new(1),
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn stats(&self) -> Value {
        let state = self.state();
        json!({
            "connections": state.clients.len(),
            "rooms": state.rooms.len(),
            "players": state.rooms.values().map(Room::member_count).sum::<usize>(),
            "playing": state.rooms.values().filter(|room| room.phase == Phase::Playing).count(),
        })
    }

    pub async fn serve(self: &Arc<Self>, mut socket: WebSocket) {
        let id = self.next_client.fetch_add(1, Ordering::Relaxed);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let overflow = Arc::new(Notify::new());
        {
            let mut state = self.state();
            state.clients.insert(
                id,
                Client {
                    socket: SocketTx {
                        tx,
                        bytes: Arc::new(AtomicUsize::default()),
                        overflow: Arc::clone(&overflow),
                    },
                    room: None,
                    sound: None,
                    sound_at: None,
                    emote_at: None,
                },
            );
            state.welcome(id);
        }

        let mut rate = RateLimiter::new();
        let mut heartbeat =
            tokio::time::interval_at(tokio::time::Instant::now() + HEARTBEAT, HEARTBEAT);
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut alive = true;
        loop {
            tokio::select! {
                _ = overflow.notified() => {
                    println!("{}", json!({ "event": "slow_close", "game": "fartnership", "client": client_label(id) }));
                    break;
                }
                queued = rx.recv() => {
                    let Some(queued) = queued else { break };
                    if !send(&mut socket, Message::Text(queued.text.as_ref().into())).await { break; }
                }
                _ = heartbeat.tick() => {
                    if !alive { break; }
                    alive = false;
                    if !send(&mut socket, Message::Ping(Default::default())).await { break; }
                }
                inbound = socket.recv() => match inbound {
                    Some(Ok(Message::Text(text))) => {
                        alive = true;
                        if !rate.allow() {
                            rate_close(&mut socket, id).await;
                            break;
                        }
                        if let Ok(message) = serde_json::from_str::<Value>(text.as_str())
                            && let Some(launch) = self.handle(id, message) {
                            self.launch(launch).await;
                        }
                    }
                    Some(Ok(Message::Binary(_))) => {
                        alive = true;
                        if !rate.allow() {
                            rate_close(&mut socket, id).await;
                            break;
                        }
                    }
                    Some(Ok(Message::Pong(_))) => alive = true,
                    Some(Ok(Message::Ping(_))) => {}
                    Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                }
            }
        }
        let mut state = self.state();
        state.leave(id);
        state.clients.remove(&id);
    }

    fn handle(&self, id: ClientId, message: Value) -> Option<Launch> {
        let action = message["t"].as_str()?;
        let mut state = self.state();
        match action {
            "hello" => state.welcome(id),
            "ping" => {
                let timestamp = number(&message["c"])
                    .filter(|c| !c.is_nan())
                    .unwrap_or_default();
                let time = if timestamp.fract() == 0.0
                    && timestamp >= i64::MIN as f64
                    && timestamp < i64::MAX as f64
                {
                    json!(timestamp as i64)
                } else {
                    json!(timestamp)
                };
                state
                    .clients
                    .get(&id)?
                    .socket
                    .send(json!({ "t": "pong", "c": time }));
            }
            "create" => {
                state.leave(id);
                if state.rooms.len() >= MAX_ROOMS {
                    state.error(id, "Every room is taken right now. Try again in a minute.");
                    return None;
                }
                let code = state.unused_code();
                let mut room = Room::new(code.clone(), id);
                let client = state.clients.get_mut(&id)?;
                match room.add_member(
                    id,
                    client.socket.clone(),
                    client.sound.clone(),
                    &message["players"],
                    &self.catalog,
                ) {
                    Ok(()) => {
                        client.room = Some(code.clone());
                        state.rooms.insert(code, room);
                    }
                    Err(error) => state.error(id, error),
                }
            }
            "join" => {
                let code = string(&message["code"]).trim_matches(space).to_uppercase();
                if !state.rooms.contains_key(&code) {
                    state.error(id, "No room with that code. Check the letters?");
                    return None;
                }
                if state.clients.get(&id)?.room.as_deref() == Some(&code) {
                    return None;
                }
                state.leave(id);
                let State { rooms, clients } = &mut *state;
                let room = rooms.get_mut(&code)?;
                let client = clients.get_mut(&id)?;
                match room.add_member(
                    id,
                    client.socket.clone(),
                    client.sound.clone(),
                    &message["players"],
                    &self.catalog,
                ) {
                    Ok(()) => client.room = Some(code),
                    Err(error) => state.error(id, error),
                }
            }
            "leave" => {
                if state.leave(id) {
                    state.clients.get(&id)?.socket.send(json!({ "t": "left" }));
                }
            }
            "sound" => {
                let audio_id = string_slice(message["id"].as_str().unwrap_or_default(), 80);
                let data = message["data"].as_str().unwrap_or_default();
                if audio_id.is_empty()
                    || data.is_empty()
                    || data.len() > MAX_SOUND_CHARS
                    || !data
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
                {
                    return None;
                }
                let client = state.clients.get_mut(&id)?;
                let now = Instant::now();
                if client
                    .sound_at
                    .is_some_and(|at| now.duration_since(at) < SOUND_COOLDOWN)
                {
                    return None;
                }
                let sound = Sound {
                    id: audio_id,
                    data: data.into(),
                };
                client.sound_at = Some(now);
                client.sound = Some(sound.clone());
                if let Some(code) = client.room.clone()
                    && let Some(room) = state.rooms.get_mut(&code)
                {
                    room.sound(id, &sound);
                }
            }
            _ => {
                let State { rooms, clients } = &mut *state;
                let client = clients.get_mut(&id)?;
                let room = rooms.get_mut(client.room.as_deref()?)?;
                let catalog = &self.catalog;
                match action {
                    "config" => room.configure(id, &message["config"], catalog),
                    "bots" => room.set_bots(id, &message["count"], catalog),
                    "start" => {
                        return room.prepare(
                            id,
                            catalog,
                            self.next_launch.fetch_add(1, Ordering::Relaxed),
                        );
                    }
                    "in" => room.input(id, &message["p"]),
                    "respawn" => room.respawn(id),
                    "emote" => {
                        let now = Instant::now();
                        if let Some((pid, index)) =
                            unsigned(&message["pid"]).zip(unsigned(&message["k"]))
                            && client
                                .emote_at
                                .is_none_or(|at| now.duration_since(at) >= EMOTE_COOLDOWN)
                            && room.emote(id, pid, index as usize, catalog)
                        {
                            client.emote_at = Some(now);
                        }
                    }
                    "vote" => {
                        if let Some(target) = unsigned(&message["target"]) {
                            room.vote(id, target);
                        }
                    }
                    "lobby" => room.back_to_lobby(id),
                    _ => {}
                }
            }
        }
        None
    }

    async fn launch(self: &Arc<Self>, launch: Launch) {
        let setup = Setup::from_json(&launch.setup);
        let game = tokio::task::spawn_blocking(move || setup.and_then(World::new).map(Match::new))
            .await
            .ok()
            .flatten();
        let active = self
            .state()
            .rooms
            .get_mut(&launch.code)
            .is_some_and(|room| room.launched(&launch, game.is_some()));
        if active && let Some(game) = game {
            tokio::spawn(Arc::clone(self).run(launch, game));
        }
    }

    async fn run(self: Arc<Self>, launch: Launch, mut game: Match) {
        let mut timer =
            tokio::time::interval_at(tokio::time::Instant::now() + LOOP_INTERVAL, LOOP_INTERVAL);
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut last = Instant::now();
        let mut accumulated = 0.0;
        loop {
            tokio::select! {
                _ = launch.cancelled.notified() => break,
                _ = timer.tick() => {}
            }
            let commands = self
                .state()
                .rooms
                .get_mut(&launch.code)
                .and_then(|room| room.session.as_mut())
                .filter(|session| session.key == launch.key)
                .map(|session| std::mem::take(&mut session.commands));
            let Some(commands) = commands else {
                break;
            };
            for command in commands {
                match command {
                    SimAction::Inputs(inputs) => {
                        for (pid, input) in inputs {
                            game.world.set_input(
                                pid,
                                Input {
                                    movement: input.movement,
                                    fart: input.fart,
                                },
                            );
                        }
                    }
                    SimAction::Bots(pids) => {
                        for raft in &mut game.world.rafts {
                            for character in &mut raft.chars {
                                if pids.contains(&character.pid) {
                                    character.spec.bot = true;
                                }
                            }
                        }
                    }
                    SimAction::Respawn(pids) => {
                        if let Some(index) = game.world.rafts.iter().position(|raft| {
                            raft.chars
                                .iter()
                                .any(|character| pids.contains(&character.pid))
                        }) {
                            game.world.force_respawn(index);
                        }
                    }
                }
            }
            let now = Instant::now();
            accumulated += now.duration_since(last).as_secs_f64().min(0.25);
            last = now;
            let steps = (accumulated / STEP).floor() as usize;
            if steps == 0 {
                continue;
            }
            accumulated -= steps as f64 * STEP;
            let result = tokio::task::block_in_place(|| {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| game.tick(steps)))
            });
            let mut state = self.state();
            let Some(room) = state
                .rooms
                .get_mut(&launch.code)
                .filter(|room| room.matches(&launch.key))
            else {
                break;
            };
            match result {
                Ok((frames, stopped)) => {
                    room.frames(&frames);
                    if stopped {
                        room.stop_loop();
                        break;
                    }
                }
                Err(_) => {
                    room.broken();
                    break;
                }
            }
        }
    }
}

async fn send(socket: &mut WebSocket, message: Message) -> bool {
    matches!(
        tokio::time::timeout(HEARTBEAT, socket.send(message)).await,
        Ok(Ok(()))
    )
}

async fn rate_close(socket: &mut WebSocket, id: ClientId) {
    println!(
        "{}",
        json!({ "event": "rate_close", "game": "fartnership", "client": client_label(id) })
    );
    send(
        socket,
        Message::Close(Some(CloseFrame {
            code: 1008,
            reason: "rate".into(),
        })),
    )
    .await;
}
