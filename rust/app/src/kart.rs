//! Native session relay shared by Kart Bros and Bike Bros.

mod wire;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::ws::{Message, WebSocket};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior};

use crate::transport::RateLimiter;
use wire::{Fields, Frame, PacketError, Text};

const HEARTBEAT: Duration = Duration::from_secs(20);
const MAX_BUFFERED: usize = 1024 * 1024;
const MAX_PLAYERS: usize = 6;
const MAX_SPECTATORS: usize = 8;
const MAX_SESSIONS: usize = 2000;
const SESSION_CAPABILITIES: u32 = 7;
const FINISH_TIMEOUT_S: i32 = 30;
const RACE_ORDER_WAIT: Duration = Duration::from_secs(5);

pub struct Kart {
    kartbros: Arc<Mutex<Game>>,
    bikebros: Arc<Mutex<Game>>,
    heartbeat_origin: Instant,
}

impl Default for Kart {
    fn default() -> Self {
        Self {
            kartbros: Arc::default(),
            bikebros: Arc::default(),
            heartbeat_origin: Instant::now(),
        }
    }
}

impl Kart {
    fn game(&self, name: &str) -> &Arc<Mutex<Game>> {
        if name == "bikebros" {
            &self.bikebros
        } else {
            &self.kartbros
        }
    }

    pub fn stats(&self, game: &str) -> Value {
        let game = lock(self.game(game));
        let players = game
            .sessions
            .values()
            .map(|session| session.members.len())
            .sum::<usize>();
        json!({
            "connections": game.connections,
            "sessions": game.sessions.len(),
            "players": players,
        })
    }

    pub async fn serve(&self, game: &str, socket: WebSocket) {
        let rooms = self.game(game);
        let (mut sink, mut source) = socket.split();
        let (send, mut outbound) = mpsc::unbounded_channel();
        let outbox = Arc::new(Outbox {
            send,
            stop: Notify::new(),
            closed: AtomicBool::new(false),
            buffered: AtomicUsize::new(0),
            sequence: AtomicU32::new(0),
        });
        let mut peer = Peer::new(outbox.clone());
        lock(rooms).connections += 1;

        let read = async {
            let mut limiter = RateLimiter::new();
            let mut alive = true;
            let now = Instant::now();
            let elapsed = now.duration_since(self.heartbeat_origin);
            let since_last_heartbeat = Duration::new(
                elapsed.as_secs() % HEARTBEAT.as_secs(),
                elapsed.subsec_nanos(),
            );
            let mut heartbeat =
                tokio::time::interval_at(now + (HEARTBEAT - since_last_heartbeat), HEARTBEAT);
            heartbeat.set_missed_tick_behavior(MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = heartbeat.tick() => {
                        if !alive {
                            break false;
                        }
                        alive = false;
                        outbox.enqueue(Message::Ping(vec![].into()), 0);
                    }
                    message = source.next() => match message {
                        Some(Ok(Message::Binary(bytes))) => {
                            if !limiter.allow() {
                                break false;
                            }
                            if let Err(error) = lock(rooms).on_frame(rooms, &mut peer, &bytes) {
                                eprintln!("[{game}] bad_message: {error}");
                                break false;
                            }
                        }
                        Some(Ok(Message::Text(_))) => {
                            if !limiter.allow() {
                                break false;
                            }
                        }
                        Some(Ok(Message::Pong(_))) => alive = true,
                        Some(Ok(Message::Ping(_))) => {},
                        Some(Ok(Message::Close(_))) => break true,
                        Some(Err(_)) | None => break false,
                    },
                }
            }
        };
        let write = async {
            while let Some(packet) = outbound.recv().await {
                let result = sink.send(packet.message).await;
                outbox.buffered.fetch_sub(packet.bytes, Ordering::Relaxed);
                if result.is_err() {
                    break;
                }
            }
        };
        let peer_closed = tokio::select! {
            _ = outbox.stop.notified() => false,
            _ = write => false,
            result = read => result,
        };
        outbox.closed.store(true, Ordering::Relaxed);
        {
            let mut game = lock(rooms);
            game.connections -= 1;
            let _ = game.leave(&mut peer);
        }
        if peer_closed {
            // Tungstenite queues the close acknowledgment when reading a close frame.
            let _ = tokio::time::timeout(Duration::from_secs(1), sink.flush()).await;
        }
    }
}

fn lock(game: &Mutex<Game>) -> MutexGuard<'_, Game> {
    game.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct Queued {
    message: Message,
    bytes: usize,
}

struct Outbox {
    send: mpsc::UnboundedSender<Queued>,
    stop: Notify,
    closed: AtomicBool,
    buffered: AtomicUsize,
    sequence: AtomicU32,
}

impl Outbox {
    fn enqueue(&self, message: Message, bytes: usize) {
        if self.closed.load(Ordering::Relaxed) {
            return;
        }
        self.buffered.fetch_add(bytes, Ordering::Relaxed);
        if self.send.send(Queued { message, bytes }).is_err() {
            self.buffered.fetch_sub(bytes, Ordering::Relaxed);
        }
    }

    fn send(&self, frames: &[&[u8]]) -> wire::Result<()> {
        if self.closed.load(Ordering::Relaxed) {
            return Ok(());
        }
        if self.buffered.load(Ordering::Relaxed) > MAX_BUFFERED {
            self.closed.store(true, Ordering::Relaxed);
            self.stop.notify_one();
            return Ok(());
        }
        let bytes = wire::pack(frames)?;
        let length = bytes.len();
        self.enqueue(Message::Binary(bytes.into()), length);
        Ok(())
    }

    fn sequence(&self, frame: &[u8]) -> Vec<u8> {
        let sequence = self
            .sequence
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        wire::sequenced(sequence, frame)
    }

    fn send_sequenced(&self, frame: &[u8]) -> wire::Result<()> {
        self.send(&[&self.sequence(frame)])
    }
}

struct Peer {
    client_id: String,
    token: [u8; 16],
    outbox: Arc<Outbox>,
    seat: Option<Seat>,
    previous_role: Role,
    waiting: bool,
}

struct Seat {
    code: String,
    id: u8,
}

impl Peer {
    fn new(outbox: Arc<Outbox>) -> Self {
        // Same independent random values as randomUUID() and randomBytes(16).
        let mut uuid = rand::random::<u128>().to_be_bytes();
        uuid[6] = 0x40 | (uuid[6] & 0x0f);
        uuid[8] = 0x80 | (uuid[8] & 0x3f);
        let client_id = format!(
            "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            uuid[0],
            uuid[1],
            uuid[2],
            uuid[3],
            uuid[4],
            uuid[5],
            uuid[6],
            uuid[7],
            uuid[8],
            uuid[9],
            uuid[10],
            uuid[11],
            uuid[12],
            uuid[13],
            uuid[14],
            uuid[15],
        );
        Self {
            client_id,
            token: rand::random(),
            outbox,
            seat: None,
            previous_role: Role::Player,
            waiting: false,
        }
    }

    fn seat(&mut self, code: &str, id: u8, role: Role, info: PlayerInfo, waiting: bool) -> Member {
        self.seat = Some(Seat {
            code: code.into(),
            id,
        });
        Member {
            id,
            client_id: self.client_id.clone(),
            outbox: self.outbox.clone(),
            role,
            info,
            waiting,
        }
    }
}

struct PlayerInfo {
    name: Text,
    bro: Text,
    flag: Text,
    version: Text,
}

impl PlayerInfo {
    fn decode(body: &[u8]) -> wire::Result<(String, Self)> {
        let mut fields = Fields::new(body)?;
        let code = fields.text()?.unwrap_or_default().uppercase();
        let info = Self {
            name: fields.text()?.unwrap_or_default().clean(24).fallback("BRO"),
            bro: fields.text()?.unwrap_or_default().clean(40),
            flag: fields.text()?.unwrap_or_default().clean(40),
            version: fields.text()?.unwrap_or_default().clean(16),
        };
        fields.text()?; // gameId: the URL chooses the game, but the full payload is read.
        Ok((code, info))
    }

    fn write_appearance(&self, frame: &mut Frame) {
        frame
            .text(Some(&self.name))
            .text(Some(&self.bro))
            .text(Some(&self.flag));
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
enum Role {
    Player = 0,
    Spectator = 1,
}

impl TryFrom<u8> for Role {
    type Error = ();

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Player),
            1 => Ok(Self::Spectator),
            _ => Err(()),
        }
    }
}

struct Member {
    id: u8,
    client_id: String,
    outbox: Arc<Outbox>,
    role: Role,
    info: PlayerInfo,
    waiting: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TimerStage {
    Finish,
    Order,
}

struct RaceTimer {
    ticket: Arc<()>,
    stage: TimerStage,
    task: JoinHandle<()>,
}

impl Drop for RaceTimer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Session {
    code: String,
    members: Vec<Member>,
    host_id: u8,
    host_epoch: u32,
    race_active: bool,
    racers: Vec<u8>,
    finished: Vec<u8>,
    timer: Option<RaceTimer>,
    rematch_ready: HashSet<u8>,
}

impl Session {
    fn new(code: String, host: Member) -> Self {
        Self {
            code,
            members: vec![host],
            host_id: 0,
            host_epoch: 1,
            race_active: false,
            racers: Vec::new(),
            finished: Vec::new(),
            timer: None,
            rematch_ready: HashSet::new(),
        }
    }

    fn member(&self, id: u8) -> Option<&Member> {
        self.members.iter().find(|member| member.id == id)
    }

    fn count(&self, role: Role) -> usize {
        self.members
            .iter()
            .filter(|member| member.role == role)
            .count()
    }

    fn broadcast(&self, frame: &[u8], except: Option<u8>) -> wire::Result<()> {
        for member in &self.members {
            if except != Some(member.id) {
                member.outbox.send_sequenced(frame)?;
            }
        }
        Ok(())
    }

    fn welcome(&self, peer: &Peer) -> wire::Result<()> {
        // Byte followed by padding aligns the two uints in the unmanaged struct.
        let mut host = Frame::server("session_host_state");
        host.byte(self.host_id)
            .raw(&[0; 3])
            .uint(self.host_epoch)
            .uint(SESSION_CAPABILITIES);
        let mut token = Frame::server("session_resume_token");
        token.byte(1).bytes(&peer.token);
        peer.outbox.send(&[
            &peer.outbox.sequence(&host.finish()),
            &peer.outbox.sequence(&token.finish()),
        ])
    }

    fn roles(&self, role: Role) -> Vec<u8> {
        let spectators: Vec<_> = self
            .members
            .iter()
            .filter(|member| member.role == Role::Spectator)
            .map(|member| member.id)
            .collect();
        roles_frame(&spectators, role)
    }

    fn created(&self, host: &Peer) -> wire::Result<()> {
        self.welcome(host)?;
        let mut frame = Frame::server("session_created");
        frame
            .byte(3)
            .string(&self.code)
            .string(&host.client_id)
            .byte(0);
        host.outbox.send(&[
            &frame.finish(),
            &host.outbox.sequence(&roles_frame(&[], host.previous_role)),
        ])
    }

    fn joined(&self, peer: &Peer, member: &Member) -> wire::Result<()> {
        self.welcome(peer)?;
        let mut frame = Frame::server("session_joined");
        frame
            .byte(11)
            .string(&self.code)
            .string(&peer.client_id)
            .byte(member.id)
            .int(self.members.len() as i32)
            .int(self.members.len() as i32);
        let mut players: Vec<_> = self.members.iter().collect();
        players.sort_by_key(|player| player.id);
        for player in players {
            frame.byte(5).byte(player.id);
            player.info.write_appearance(&mut frame);
            frame.flag(player.waiting);
        }
        frame
            .flag(self.race_active)
            .flag(false)
            .flag(member.waiting)
            .text(None)
            .text(None)
            .int(0);
        peer.outbox.send(&[
            &frame.finish(),
            &peer.outbox.sequence(&self.roles(member.role)),
        ])?;

        let mut joined = Frame::server("client_joined");
        joined
            .byte(9)
            .string(&peer.client_id)
            .string(&self.code)
            .int(self.members.len() as i32)
            .byte(member.id);
        member.info.write_appearance(&mut joined);
        joined.text(Some(&member.info.version)).flag(member.waiting);
        self.broadcast(&joined.finish(), Some(member.id))?;
        if member.role == Role::Spectator {
            self.broadcast(&role_frame(member.id, member.role), Some(member.id))?;
        }
        Ok(())
    }

    fn set_host(&mut self, id: u8, reason: u8) -> wire::Result<()> {
        if id != self.host_id {
            let previous = std::mem::replace(&mut self.host_id, id);
            self.host_epoch = self.host_epoch.wrapping_add(1);
            let mut changed = Frame::server("host_changed");
            changed
                .byte(id)
                .raw(&[0; 3])
                .uint(self.host_epoch)
                .byte(previous)
                .byte(reason)
                .raw(&[0; 2]);
            self.broadcast(&changed.finish(), None)?;
        }
        Ok(())
    }

    fn set_role(&mut self, id: u8, role: u8) -> wire::Result<()> {
        let Ok(role) = Role::try_from(role) else {
            return Ok(());
        };
        let Some(index) = self.members.iter().position(|member| member.id == id) else {
            return Ok(());
        };
        if self.members[index].role == role {
            return Ok(());
        }
        let refusal = if self.race_active {
            Some(2)
        } else if role == Role::Player && self.count(Role::Player) >= MAX_PLAYERS {
            Some(0)
        } else if role == Role::Spectator && self.count(Role::Spectator) >= MAX_SPECTATORS {
            Some(1)
        } else if role == Role::Spectator && self.count(Role::Player) <= 1 {
            Some(3)
        } else {
            None
        };
        if let Some(reason) = refusal {
            let mut frame = Frame::server("member_role_refused");
            frame.byte(reason);
            return self.members[index].outbox.send_sequenced(&frame.finish());
        }
        self.members[index].role = role;
        self.broadcast(&role_frame(id, role), None)
    }

    fn start_race(&mut self, racers: &[u8]) {
        self.timer = None;
        self.race_active = true;
        self.racers = racers
            .iter()
            .copied()
            .filter(|&id| self.member(id).is_some())
            .collect();
        self.finished.clear();
        self.rematch_ready.clear();
        for member in &mut self.members {
            member.waiting = false;
        }
    }

    fn finish_player(&mut self, rooms: &Arc<Mutex<Game>>, sender: u8, id: u8) -> wire::Result<()> {
        if (!self.race_active || !self.racers.contains(&id) || self.finished.contains(&id))
            || (sender != id && sender != self.host_id)
        {
            return Ok(());
        }
        self.finished.push(id);
        if self.all_finished() {
            self.end_race(None)?;
        } else if self.finished.len() == 1 {
            let mut frame = Frame::server("race_timeout_update");
            frame.int(FINISH_TIMEOUT_S);
            self.broadcast(&frame.finish(), None)?;
            self.arm_timer(
                rooms,
                TimerStage::Finish,
                Duration::from_secs(FINISH_TIMEOUT_S as u64),
            );
        }
        Ok(())
    }

    fn all_finished(&self) -> bool {
        self.racers
            .iter()
            .all(|id| self.finished.contains(id) || self.member(*id).is_none())
    }

    fn end_race(&mut self, order: Option<&[u8]>) -> wire::Result<()> {
        if !self.race_active {
            return Ok(());
        }
        self.timer = None;
        self.race_active = false;
        let mut finish_order = Vec::new();
        for &id in order.unwrap_or(&self.finished) {
            if self.racers.contains(&id) && !finish_order.contains(&id) {
                finish_order.push(id);
            }
        }
        for &id in &self.racers {
            if !finish_order.contains(&id) && self.member(id).is_some() {
                finish_order.push(id);
            }
        }
        let disconnected: Vec<_> = self
            .racers
            .iter()
            .copied()
            .filter(|id| self.member(*id).is_none())
            .collect();
        let mut frame = Frame::server("race_finished");
        frame.byte(2).bytes(&finish_order).bytes(&disconnected);
        self.broadcast(&frame.finish(), None)?;
        for member in &mut self.members {
            member.waiting = false;
        }
        Ok(())
    }

    fn ask_race_order(&mut self, rooms: &Arc<Mutex<Game>>) -> wire::Result<()> {
        if !self.race_active {
            return Ok(());
        }
        let Some(host) = self.member(self.host_id) else {
            return self.end_race(None);
        };
        let mut frame = Frame::server("request_race_order");
        frame.byte(1).string(&self.code);
        host.outbox.send_sequenced(&frame.finish())?;
        self.arm_timer(rooms, TimerStage::Order, RACE_ORDER_WAIT);
        Ok(())
    }

    fn arm_timer(&mut self, rooms: &Arc<Mutex<Game>>, stage: TimerStage, delay: Duration) {
        let ticket = Arc::new(());
        let task = tokio::spawn(race_timer(
            Arc::downgrade(rooms),
            self.code.clone(),
            Arc::clone(&ticket),
            stage,
            Instant::now() + delay,
        ));
        self.timer = Some(RaceTimer {
            ticket,
            stage,
            task,
        });
    }

    fn rematch_status(&self) -> wire::Result<()> {
        let ready: Vec<_> = self
            .members
            .iter()
            .filter(|m| m.role == Role::Player && self.rematch_ready.contains(&m.id))
            .map(|m| m.id)
            .collect();
        let count = self.count(Role::Player);
        let mut frame = Frame::server("rematch_status_update");
        frame
            .byte(4)
            .int(count as i32)
            .bytes(&ready)
            .flag(ready.len() == count)
            .int((count - ready.len()) as i32);
        self.broadcast(&frame.finish(), None)
    }
}

async fn race_timer(
    rooms: Weak<Mutex<Game>>,
    code: String,
    ticket: Arc<()>,
    stage: TimerStage,
    deadline: Instant,
) {
    tokio::time::sleep_until(deadline).await;
    let Some(rooms) = rooms.upgrade() else {
        return;
    };
    let mut game = lock(&rooms);
    let Some(session) = game.sessions.get_mut(&code) else {
        return;
    };
    if !session
        .timer
        .as_ref()
        .is_some_and(|timer| Arc::ptr_eq(&timer.ticket, &ticket))
    {
        return;
    }
    session.timer = None;
    let _ = match stage {
        TimerStage::Finish => session.ask_race_order(&rooms),
        TimerStage::Order => session.end_race(None),
    };
}

fn role_frame(id: u8, role: Role) -> Vec<u8> {
    let mut update = Frame::server("member_role");
    update.byte(id).byte(role as u8);
    update.finish()
}

fn roles_frame(spectators: &[u8], role: Role) -> Vec<u8> {
    let mut frame = Frame::server("session_roles");
    frame.byte(2).bytes(spectators).byte(role as u8);
    frame.finish()
}

#[derive(Default)]
struct Game {
    sessions: HashMap<String, Session>,
    connections: usize,
}

impl Game {
    fn create_session(&mut self, peer: &mut Peer, body: &[u8]) -> wire::Result<()> {
        let (code, info) = PlayerInfo::decode(body)?;
        if peer.seat.is_some() {
            return Ok(());
        }
        if !(4..=16).contains(&code.len())
            || !code
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
            || self.sessions.contains_key(&code)
            || self.sessions.len() >= MAX_SESSIONS
        {
            let mut frame = Frame::server("error");
            frame
                .byte(1)
                .string("Couldn't create the lobby. Try again!");
            return peer.outbox.send(&[&frame.finish()]);
        }
        let member = peer.seat(&code, 0, peer.previous_role, info, peer.waiting);
        let session = Session::new(code.clone(), member);
        let result = session.created(peer);
        self.sessions.insert(code, session);
        result
    }

    fn join_session(&mut self, peer: &mut Peer, body: &[u8]) -> wire::Result<()> {
        let (code, info) = PlayerInfo::decode(body)?;
        if peer.seat.is_some() {
            return Ok(());
        }
        let Some(session) = self.sessions.get_mut(&code) else {
            return peer.outbox.send(&[&Frame::empty("invalid_session")]);
        };
        let role = if session.count(Role::Player) < MAX_PLAYERS {
            Role::Player
        } else if session.count(Role::Spectator) < MAX_SPECTATORS {
            Role::Spectator
        } else {
            return peer.outbox.send(&[&Frame::empty("session_full")]);
        };
        let Some(id) = (0..255).find(|&id| session.member(id).is_none()) else {
            return peer.outbox.send(&[&Frame::empty("session_full")]);
        };
        let member = peer.seat(&code, id, role, info, session.race_active);
        session.members.push(member);
        // The newest member has just been appended at the end of join order.
        session.joined(peer, &session.members[session.members.len() - 1])
    }

    fn leave(&mut self, peer: &mut Peer) -> wire::Result<()> {
        let Some(seat) = peer.seat.take() else {
            return Ok(());
        };
        let Some(session) = self.sessions.get_mut(&seat.code) else {
            return Ok(());
        };
        let Some(index) = session
            .members
            .iter()
            .position(|member| member.id == seat.id && Arc::ptr_eq(&member.outbox, &peer.outbox))
        else {
            return Ok(());
        };
        let member = session.members.remove(index);
        peer.previous_role = member.role;
        peer.waiting = member.waiting;
        if session.members.is_empty() {
            self.sessions.remove(&seat.code);
            return Ok(());
        }
        let mut frame = Frame::server("client_disconnected");
        frame
            .byte(5)
            .string(&member.client_id)
            .string(&seat.code)
            .int(session.members.len() as i32)
            .byte(member.id)
            .flag(member.waiting);
        session.broadcast(&frame.finish(), None)?;
        if session.host_id == seat.id
            && let Some(host) = session.members.iter().min_by_key(|m| (m.role, m.id))
        {
            session.set_host(host.id, 0)?;
        }
        if session.race_active && session.all_finished() {
            session.end_race(None)?;
        }
        if session.rematch_ready.remove(&seat.id) {
            session.rematch_status()?;
        }
        Ok(())
    }

    fn server_message(
        &mut self,
        rooms: &Arc<Mutex<Self>>,
        peer: &mut Peer,
        frame: &[u8],
    ) -> wire::Result<()> {
        let id = wire::message_id(frame)?;
        let body = &frame[5..];
        match id {
            wire::PING => return peer.outbox.send(&[&Frame::empty("pong")]),
            wire::PROTOCOL_HELLO | wire::CLIENT_CAPABILITIES => return Ok(()),
            wire::CREATE_SESSION => return self.create_session(peer, body),
            wire::JOIN_SESSION => return self.join_session(peer, body),
            wire::RESUME_SESSION => {
                let mut response = Frame::server("session_resume_failed");
                response.byte(2); // Room gone: dropped connections never retain a seat.
                return peer.outbox.send(&[&response.finish()]);
            }
            wire::LEAVE_SESSION => return self.leave(peer),
            _ => {}
        }
        let Some(seat) = peer.seat.as_ref() else {
            return Ok(());
        };
        let Some(session) = self.sessions.get_mut(&seat.code) else {
            return Ok(());
        };
        let is_host = seat.id == session.host_id;
        match id {
            wire::SET_MEMBER_ROLE => return session.set_role(seat.id, wire::byte(body)?),
            wire::MEMBER_AWAY_REPORT => {
                let mut away = Frame::server("member_away");
                away.byte(seat.id).flag(wire::byte(body)? != 0);
                return session.broadcast(&away.finish(), Some(seat.id));
            }
            wire::HOST_TRANSFER_REQUEST => {
                let target = wire::byte(body)?;
                if !is_host || target == seat.id || session.member(target).is_none() {
                    return peer
                        .outbox
                        .send_sequenced(&Frame::empty("host_transfer_refused"));
                }
                return session.set_host(target, 1);
            }
            wire::HOST_CLAIM => {
                if session.member(session.host_id).is_some() {
                    return peer
                        .outbox
                        .send_sequenced(&Frame::empty("host_transfer_refused"));
                }
                return session.set_host(seat.id, 2);
            }
            wire::RACE_START_ROSTER => {
                if !is_host {
                    return Ok(());
                }
                let mut fields = Fields::new(body)?;
                fields.float()?;
                session.start_race(fields.bytes()?);
                return session.broadcast(frame, None);
            }
            wire::PLAYER_FINISHED => {
                session.finish_player(rooms, seat.id, wire::finisher(body)?)?;
            }
            wire::RACE_ORDER_RESPONSE => {
                if !is_host
                    || !session
                        .timer
                        .as_ref()
                        .is_some_and(|timer| timer.stage == TimerStage::Order)
                {
                    return Ok(());
                }
                let mut fields = Fields::new(body)?;
                fields.text()?;
                return session.end_race(Some(fields.bytes()?));
            }
            wire::REMATCH_READY => {
                session.rematch_ready.insert(seat.id);
                return session.rematch_status();
            }
            wire::RACE_COUNTDOWN_START => {
                if !is_host {
                    return Ok(());
                }
                let response = countdown(body)?;
                return session.broadcast(&response, None);
            }
            _ => {}
        }
        session.broadcast(frame, Some(seat.id))
    }

    fn on_frame(
        &mut self,
        rooms: &Arc<Mutex<Self>>,
        peer: &mut Peer,
        frame: &[u8],
    ) -> wire::Result<()> {
        let is_sequenced = frame.first() == Some(&6);
        let inner = if is_sequenced {
            frame
                .get(5..)
                .filter(|frame| !frame.is_empty())
                .ok_or(PacketError::Short)?
        } else {
            frame
        };
        match inner.first() {
            Some(1) => return self.server_message(rooms, peer, inner),
            Some(0 | 3 | 4) => {}
            _ => return Ok(()),
        }
        let Some(seat) = peer.seat.as_ref() else {
            return Ok(());
        };
        let Some(session) = self.sessions.get_mut(&seat.code) else {
            return Ok(());
        };
        if inner.first() == Some(&3) && inner.len() >= 5 {
            match wire::message_id(inner)? {
                wire::PLAYER_FINISHED => {
                    session.finish_player(rooms, seat.id, wire::finisher(&inner[5..])?)?
                }
                wire::REMATCH_TRIGGERED if seat.id == session.host_id => {
                    session.rematch_ready.clear()
                }
                _ => {}
            }
        }
        let stamped = wire::relayed(seat.id, session.host_epoch, inner);
        for member in &session.members {
            if member.id != seat.id {
                if is_sequenced {
                    member.outbox.send_sequenced(&stamped)?;
                } else {
                    member.outbox.send(&[&stamped])?;
                }
            }
        }
        Ok(())
    }
}

fn countdown(body: &[u8]) -> wire::Result<Vec<u8>> {
    let mut fields = Fields::new(body)?;
    fields.skip_double()?;
    fields.skip_double()?;
    let track = fields.text()?;
    let difficulty = fields.text()?;
    let bots = fields.int()?;
    let duration = fields.float()?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as f64 / 1000.0)
        .unwrap_or_else(|error| -(error.duration().as_millis() as f64) / 1000.0);
    let mut frame = Frame::client("race_countdown_start");
    frame
        .byte(6)
        .double(now)
        .double(now + 1.0)
        .text(track.as_ref())
        .text(difficulty.as_ref())
        .int(bots)
        .float(duration);
    Ok(frame.finish())
}
