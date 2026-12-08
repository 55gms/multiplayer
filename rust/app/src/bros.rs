//! Lockstep WebSocket server for the seven Blue Wizard Bros games.

mod room;
mod wire;

use std::collections::{BTreeMap, HashMap};
use std::sync::{
    Arc, Mutex, MutexGuard,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, MissedTickBehavior, interval_at, sleep_until, timeout};

use crate::transport::{MAX_BUFFERED_BYTES, RateLimiter};

use room::{Mode, Player, Room};
use wire::{Join, Reader};

const HEARTBEAT: Duration = Duration::from_secs(20);
const FRAMES_PER_SECOND: f64 = 60.0;
const MAX_CATCH_UP: u64 = 4;

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum Game {
    Basket,
    Soccer,
    Baseball,
    Football,
    Hockey,
    Wrestle,
    Fight,
}

impl Game {
    fn from_name(name: &str) -> Option<Self> {
        match name {
            "basketbros" => Some(Self::Basket),
            "soccerbros" => Some(Self::Soccer),
            "baseballbros" => Some(Self::Baseball),
            "footballbros" => Some(Self::Football),
            "hockeybros" => Some(Self::Hockey),
            "wrestlebros" => Some(Self::Wrestle),
            "fightbros" => Some(Self::Fight),
            _ => None,
        }
    }

    fn mode(self) -> Mode {
        match self {
            Self::Basket | Self::Soccer | Self::Baseball | Self::Wrestle => Mode::Duel,
            Self::Football | Self::Hockey => Mode::Teams,
            Self::Fight => Mode::Fight,
        }
    }
}

struct Output {
    sender: mpsc::UnboundedSender<Bytes>,
    terminate: watch::Sender<bool>,
    queued: Arc<AtomicUsize>,
}

impl Output {
    fn send(&self, bytes: Bytes) {
        if *self.terminate.borrow() {
            return;
        }
        if self.queued.load(Ordering::Relaxed) > MAX_BUFFERED_BYTES {
            let _ = self.terminate.send(true);
            return;
        }
        let len = bytes.len();
        self.queued.fetch_add(len, Ordering::Relaxed);
        if self.sender.send(bytes).is_err() {
            self.queued.fetch_sub(len, Ordering::Relaxed);
        }
    }
}

type MatchKey = (Game, i32);

struct RoomEntry {
    room: Room,
    key: MatchKey,
    reported_playing: bool,
}

struct Server {
    rooms: BTreeMap<u64, RoomEntry>,
    open: HashMap<MatchKey, Vec<u64>>,
    connections: [usize; 7],
    next_id: u64,
    next_client_id: i32,
    active: usize,
    clock_generation: u64,
}

impl Server {
    fn listing(&mut self, key: MatchKey, id: u64, open: bool) {
        if open {
            let room_ids = self.open.entry(key).or_default();
            if !room_ids.contains(&id) {
                room_ids.push(id);
            }
        } else if let Some(room_ids) = self.open.get_mut(&key) {
            room_ids.retain(|other| *other != id);
            if room_ids.is_empty() {
                self.open.remove(&key);
            }
        }
    }

    fn update_listing(&mut self, id: u64, started: bool) -> Option<u64> {
        let entry = self.rooms.get_mut(&id)?;
        let key = entry.key;
        if started {
            // The original lobby count only registers a start if the room key
            // is still listed. A full room can play without entering that count.
            entry.reported_playing = key.0.mode() == Mode::Duel || self.open.contains_key(&key);
        }
        let open = entry.room.open();
        self.listing(key, id, open);
        if started {
            self.active += 1;
            if self.active == 1 {
                self.clock_generation += 1;
                return Some(self.clock_generation);
            }
        }
        None
    }

    fn join(&mut self, game: Game, id: u64, join: Join, output: Output) -> (u64, Option<u64>) {
        let key = (game, join.key);
        let room_id = self
            .open
            .get(&key)
            .and_then(|rooms| rooms.first())
            .copied()
            .unwrap_or(id);
        let entry = self.rooms.entry(room_id).or_insert_with(|| RoomEntry {
            room: Room::new(game.mode()),
            key,
            reported_playing: false,
        });
        let client_id = self.next_client_id;
        if game.mode() != Mode::Duel {
            self.next_client_id = self.next_client_id.wrapping_add(1);
        }
        entry.room.add(Player::new(id, client_id, join, output));
        let started = entry.room.started;
        (room_id, self.update_listing(room_id, started))
    }

    fn disconnect(&mut self, game: Game, id: u64, room_id: Option<u64>) {
        self.connections[game as usize] -= 1;
        let Some(room_id) = room_id else { return };
        let Some(entry) = self.rooms.get_mut(&room_id) else {
            return;
        };
        entry.room.remove(id);
        let (empty, open, started, key) = (
            entry.room.empty(),
            entry.room.open(),
            entry.room.started,
            entry.key,
        );
        self.listing(key, room_id, !empty && open);
        if empty {
            self.rooms.remove(&room_id);
            if started {
                self.active -= 1;
            }
        }
    }
}

fn lock(server: &Mutex<Server>) -> MutexGuard<'_, Server> {
    server.lock().unwrap_or_else(|error| error.into_inner())
}

struct Session {
    server: Arc<Mutex<Server>>,
    game: Game,
    id: u64,
    room_id: Option<u64>,
}

impl Drop for Session {
    fn drop(&mut self) {
        lock(&self.server).disconnect(self.game, self.id, self.room_id);
    }
}

pub struct Bros {
    server: Arc<Mutex<Server>>,
    started: Instant,
}

impl Default for Bros {
    fn default() -> Self {
        Self {
            started: Instant::now(),
            server: Arc::new(Mutex::new(Server {
                rooms: BTreeMap::new(),
                open: HashMap::new(),
                connections: [0; 7],
                next_id: 1,
                next_client_id: rand::random_range(200_000..300_000),
                active: 0,
                clock_generation: 0,
            })),
        }
    }
}

impl Bros {
    pub fn stats(&self, game: &str) -> Value {
        let Some(game) = Game::from_name(game) else {
            return Value::Null;
        };
        let server = lock(&self.server);
        let waiting = server
            .open
            .iter()
            .filter(|(key, _)| key.0 == game)
            .map(|(_, rooms)| rooms.len())
            .sum::<usize>();
        let matches = server
            .rooms
            .values()
            .filter(|room| room.key.0 == game && room.reported_playing)
            .count();
        let connections = server.connections[game as usize];
        if game.mode() == Mode::Duel {
            json!({ "connections": connections, "waiting": waiting, "matches": matches })
        } else {
            json!({ "connections": connections, "lobbies": waiting, "matches": matches })
        }
    }

    fn start_clock(&self, generation: Option<u64>) {
        let Some(generation) = generation else { return };
        let server = Arc::clone(&self.server);
        let epoch = Instant::now();
        tokio::spawn(async move {
            let mut frame = 0;
            loop {
                let next = Duration::from_secs_f64((frame + 1) as f64 / FRAMES_PER_SECOND);
                sleep_until(epoch + next).await;
                let due = (epoch.elapsed().as_secs_f64() * FRAMES_PER_SECOND) as u64;
                let mut state = lock(&server);
                if state.active == 0 || state.clock_generation != generation {
                    return;
                }
                let ticks = due.saturating_sub(frame).min(MAX_CATCH_UP);
                for _ in 0..ticks {
                    for entry in state.rooms.values_mut().filter(|entry| entry.room.started) {
                        entry.room.tick();
                    }
                }
                frame = due;
            }
        });
    }

    pub async fn serve(&self, game: &str, socket: WebSocket) {
        let Some(game) = Game::from_name(game) else {
            return;
        };
        let id = {
            let mut server = lock(&self.server);
            let id = server.next_id;
            server.next_id += 1;
            server.connections[game as usize] += 1;
            id
        };
        let mut session = Session {
            server: Arc::clone(&self.server),
            game,
            id,
            room_id: None,
        };

        let (mut sink, mut stream) = socket.split();
        let (sender, mut outgoing) = mpsc::unbounded_channel();
        let (terminate, mut stopped) = watch::channel(false);
        let queued = Arc::new(AtomicUsize::new(0));
        let mut output = Some(Output {
            sender,
            terminate,
            queued: Arc::clone(&queued),
        });
        let alive = AtomicBool::new(true);

        let elapsed = Instant::now().duration_since(self.started).as_millis();
        let wait = HEARTBEAT.as_millis() - elapsed % HEARTBEAT.as_millis();
        let mut heartbeat = interval_at(
            Instant::now() + Duration::from_millis(wait as u64),
            HEARTBEAT,
        );
        heartbeat.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let (ping, mut pings) = mpsc::channel(1);

        let peer_closed = tokio::select! {
            _ = stopped.changed() => false,
            _ = async {
                loop {
                    heartbeat.tick().await;
                    if !alive.swap(false, Ordering::Relaxed) {
                        break;
                    }
                    let _ = ping.try_send(());
                }
            } => false,
            peer_closed = async {
                let mut limiter = RateLimiter::new();
                while let Some(Ok(message)) = stream.next().await {
                    match message {
                        Message::Pong(_) => alive.store(true, Ordering::Relaxed),
                        Message::Close(_) => return true,
                        Message::Text(_) | Message::Binary(_) if !limiter.allow() => return false,
                        Message::Binary(bytes) => {
                            let mut reader = Reader(&bytes);
                            let Ok(kind) = reader.int() else { return false };
                            if kind == 1 {
                                let Some(out) = output.take() else { continue };
                                let mode = game.mode();
                                let Ok(mut join) = reader.join(mode != Mode::Duel) else { return false };
                                if mode == Mode::Duel {
                                    join.name.make_ascii_uppercase();
                                }
                                if join.name.is_empty() {
                                    join.name = match mode {
                                        Mode::Duel => "BRO".into(),
                                        _ => format!("BRO{}", rand::random_range(0..100_000)),
                                    };
                                }
                                let (room_id, generation) = lock(&self.server).join(game, id, join, out);
                                session.room_id = Some(room_id);
                                self.start_clock(generation);
                            } else if let Some(room_id) = session.room_id {
                                let mut server = lock(&self.server);
                                let Some(entry) = server.rooms.get_mut(&room_id) else { continue };
                                let was_started = entry.room.started;
                                if entry.room.receive(id, kind, &mut reader).is_err() {
                                    return false;
                                }
                                if !was_started && entry.room.started {
                                    let generation = server.update_listing(room_id, true);
                                    drop(server);
                                    self.start_clock(generation);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                false
            } => peer_closed,
            _ = async {
                loop {
                    let message = tokio::select! {
                        Some(()) = pings.recv() => Message::Ping(Bytes::new()),
                        Some(bytes) = outgoing.recv() => Message::Binary(bytes),
                    };
                    let len = match &message { Message::Binary(bytes) => bytes.len(), _ => 0 };
                    if sink.send(message).await.is_err() {
                        break;
                    }
                    queued.fetch_sub(len, Ordering::Relaxed);
                }
            } => false,
        };
        if peer_closed {
            // The WebSocket protocol has queued the matching close response.
            let _ = timeout(Duration::from_millis(250), sink.flush()).await;
        }
    }
}
