mod chat;
mod game;
mod master;
mod referee;
mod remote;
mod rooms;
mod wire;

use std::future::{Future, pending};
use std::io::{ErrorKind, Write};
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use axum::extract::Request;
use axum::extract::ws::{Message, WebSocket};
use axum::http::header;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use futures_util::StreamExt;
use indexmap::IndexMap;
use ring::hmac;
use serde_json::{Value as Json, json};
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, MissedTickBehavior, interval, sleep_until, timeout};
use unicode_normalization::UnicodeNormalization;

use crate::{http_routes, transport::RateLimiter};
use game::{GameClient, GameMode, GameOutput};
use master::{Answer, Identity, Master, MasterClient};
use remote::{MasterFrame, MasterLink, MasterLogin, Remote, Ticket};
use wire::{Params, Reader, Value, Writer};

const MAGIC: u8 = 0xf3;
const GET_REGIONS: u8 = 220;
const AUTHENTICATE: u8 = 230;
const AUTHENTICATE_ONCE: u8 = 231;
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const TOKEN_LIFETIME_MS: u128 = 12 * 60 * 60 * 1000;

// The 1v1.lol builds served side by side. 4.46 sends AppVersion
// "0.287_2.42" (its chat "0.287"); anything else is 3.800. Rooms, searches
// and lists never mix builds, and the referee reads each build's own RPCs.
const BUILD_3800: &str = "3.800";
const BUILD_446: &str = "4.46";

fn build_of(version: &str) -> &'static str {
    if version.starts_with("0.287") { BUILD_446 } else { BUILD_3800 }
}

// 4.46's Photon Chat (friends, photon/chat.rs) asks the name server with this
// AppId and is sent to /chat.
const CHAT_APP_ID: &str = "a91bc262-1acd-4909-9b09-03afb98ee202";
pub const SUBPROTOCOL: &str = "GpBinaryV18";
pub const WRITE_LIMIT: usize = 1024 * 1024;

fn unix_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

fn uuid() -> String {
    let mut bytes: [u8; 16] = rand::random();
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    use std::fmt::Write;
    let mut uuid = String::with_capacity(36);
    for (index, byte) in bytes.into_iter().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            uuid.push('-');
        }
        let _ = write!(uuid, "{byte:02x}");
    }
    uuid
}

#[derive(Clone)]
struct Account {
    uuid: String,
    handle: String,
    ratings: Json,
}

struct Gms {
    base: String,
    secret: String,
    client: reqwest::Client,
    cache: Mutex<IndexMap<String, (Instant, Option<Account>)>>,
    friends: chat::FriendsCache,
}

impl Gms {
    fn from_env() -> Option<Self> {
        let secret = std::env::var("MP_SHARED_SECRET").ok()?;
        if secret.encode_utf16().count() < 16 {
            return None;
        }
        let base = std::env::var("GMS_INTERNAL_URL")
            .ok()
            .filter(|url| !url.is_empty())
            .unwrap_or_else(|| "http://127.0.0.1:8080".into());
        Some(Self {
            base: base.trim_end_matches('/').to_owned(),
            secret,
            client: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(2))
                .build()
                .ok()?,
            cache: Mutex::new(IndexMap::new()),
            friends: Mutex::new(IndexMap::new()),
        })
    }

    async fn verify(&self, token: &str) -> Option<Account> {
        if token.is_empty() || token.encode_utf16().count() > 1000 {
            return None;
        }
        if let Some((_, account)) = self
            .cache
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .get(token)
            .filter(|(until, _)| *until > Instant::now())
        {
            return account.clone();
        }
        let response = self
            .client
            .post(format!("{}/api/1v1/internal/verify", self.base))
            .header("x-mp-secret", &self.secret)
            .json(&json!({ "token": token }))
            .send()
            .await
            .ok()?;
        let status = response.status().as_u16();
        let body: Json = response.json().await.unwrap_or_default();
        let account = if status == 200 {
            body["uuid"].as_str().map(|uuid| Account {
                uuid: uuid.to_owned(),
                handle: body["handle"].as_str().unwrap_or("").to_owned(),
                ratings: body["ratings"].clone(),
            })
        } else {
            None
        };
        if matches!(status, 200 | 404) {
            let mut cache = self.cache.lock().unwrap_or_else(|err| err.into_inner());
            cache.insert(
                token.to_owned(),
                (Instant::now() + Duration::from_secs(60), account.clone()),
            );
            if cache.len() > 10_000 {
                cache.shift_remove_index(0);
            }
        }
        account
    }
}

pub struct Photon {
    key: hmac::Key,
    gms: Option<Gms>,
    remote: Remote,
    servers: [Mutex<Server>; 2],
    chat: Mutex<chat::Chat>,
    next_peer: AtomicU64,
}

impl Photon {
    pub fn from_env() -> Option<Self> {
        let key = if let Some(secret) = std::env::var("MP_TOKEN_SECRET")
            .ok()
            .filter(|secret| !secret.is_empty())
        {
            secret.into_bytes()
        } else {
            let file = std::env::var_os("MP_SECRET_FILE")
                .filter(|path| !path.is_empty())
                .unwrap_or_else(|| ".token-secret".into());
            load_secret(Path::new(&file))?
        };
        Some(Self {
            key: hmac::Key::new(hmac::HMAC_SHA256, &key),
            gms: Gms::from_env(),
            remote: Remote::from_env(),
            servers: Default::default(),
            chat: Mutex::default(),
            next_peer: AtomicU64::new(1),
        })
    }

    /// "<user b64url>.<expiry>[.446].<hmac>": the user id and the build.
    fn issue(&self, user: &str, build: &str) -> String {
        let payload = format!(
            "{}.{}{}",
            URL_SAFE_NO_PAD.encode(user),
            unix_millis() + TOKEN_LIFETIME_MS,
            if build == BUILD_446 { ".446" } else { "" }
        );
        let signature = URL_SAFE_NO_PAD.encode(hmac::sign(&self.key, payload.as_bytes()));
        format!("{payload}.{signature}")
    }

    fn read(&self, token: &str) -> Option<(String, &'static str)> {
        if token.len() > 300 {
            return None;
        }
        let (payload, signature) = token.rsplit_once('.')?;
        let (id, rest) = payload.split_once('.')?;
        let (expires, build) = match rest.split_once('.') {
            None => (rest, BUILD_3800),
            Some((expires, "446")) => (expires, BUILD_446),
            Some(_) => return None,
        };
        let signature = URL_SAFE_NO_PAD.decode(signature).ok()?;
        hmac::verify(&self.key, payload.as_bytes(), &signature).ok()?;
        if expires.parse::<u128>().ok()? <= unix_millis() {
            return None;
        }
        Some((
            String::from_utf8_lossy(&URL_SAFE_NO_PAD.decode(id).ok()?).into_owned(),
            build,
        ))
    }
}

fn load_secret(file: &Path) -> Option<Vec<u8>> {
    match std::fs::read(file) {
        Ok(secret) => (secret.len() >= 32).then_some(secret),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            match options.open(file) {
                Ok(mut output) => {
                    let secret: [u8; 32] = rand::random();
                    output.write_all(&secret).ok()?;
                    Some(secret.to_vec())
                }
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                    std::fs::read(file).ok().filter(|secret| secret.len() >= 32)
                }
                Err(_) => None,
            }
        }
        Err(_) => None,
    }
}

fn utf16_prefix(value: &str, units: usize) -> String {
    String::from_utf16_lossy(&value.encode_utf16().take(units).collect::<Vec<_>>())
}

fn player_name(raw: &str) -> Option<String> {
    let plain: String = raw
        .nfkc()
        .filter(|ch| {
            !matches!(
                ch, '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}' | '\u{200b}'..='\u{200f}'
                    | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '<' | '>'
            )
        })
        .collect();
    let clean = plain
        .split(|ch: char| ch.is_whitespace() || ch == '\u{feff}')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    (!clean.is_empty()).then(|| utf16_prefix(&clean, 16))
}

fn address(host: &str, game: GameMode, role: &str) -> String {
    let local = ["localhost", "127.0.0.1", "[::1]"].iter().any(|name| {
        host == *name
            || host
                .strip_prefix(name)
                .and_then(|port| port.strip_prefix(':'))
                .is_some_and(|port| {
                    !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit())
                })
    });
    let scheme = if local { "ws" } else { "wss" };
    let name = if game == GameMode::OneVOne {
        "1v1"
    } else {
        "smashkarts"
    };
    format!("{scheme}://{host}/api/mp/{name}/{role}")
}

fn response(kind: u8, op: u8, status: i16, debug: Option<String>, values: &Params) -> Vec<u8> {
    let [low, high] = status.to_le_bytes();
    let mut writer = Writer::new(&[MAGIC, kind, op, low, high]);
    writer.value(&debug.map_or(Value::Null, Value::String));
    writer.params(values);
    writer.finish()
}

fn event(code: u8, values: &Params) -> Vec<u8> {
    game::event(code, values, &wire::RawParams::new()).to_vec()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Name,
    Master,
    Game,
    Chat,
}

pub enum Endpoint {
    Local(Context),
    Remote(Ticket),
    Rejected,
}

pub struct Context {
    game: GameMode,
    role: Role,
    host: String,
    ip: String,
    gms: Option<String>,
    name: Option<String>,
    version: Option<String>,
    sid: Option<String>,
}

#[derive(Default)]
struct Server {
    master: Master,
    peers: IndexMap<u64, PeerOutput>,
}

impl Server {
    fn notice(&mut self, notices: Vec<GameOutput>) {
        for notice in notices {
            match notice {
                GameOutput::Send { peer_id, bytes } => {
                    if let Some(peer) = self.peers.get(&peer_id) {
                        peer.send(bytes);
                    }
                }
                GameOutput::Close { peer_id } => {
                    if let Some(peer) = self.peers.get(&peer_id) {
                        peer.stop.send_replace(true);
                    }
                }
                GameOutput::Entered { user_id, room } => self.master.entered(user_id, room),
                GameOutput::Left { user_id, room } => self.master.left(&user_id, &room),
            }
        }
    }
}

struct PeerOutput {
    tx: mpsc::UnboundedSender<Buffered>,
    written: Arc<AtomicUsize>,
    stop: watch::Sender<bool>,
}

impl PeerOutput {
    fn send(&self, bytes: Bytes) {
        if *self.stop.borrow() {
            return;
        }
        if self.written.load(Ordering::Relaxed) > WRITE_LIMIT {
            self.stop.send_replace(true);
            return;
        }
        self.written.fetch_add(bytes.len(), Ordering::Relaxed);
        let _ = self.tx.send(Buffered {
            bytes,
            written: self.written.clone(),
        });
    }
}

struct Buffered {
    bytes: Bytes,
    written: Arc<AtomicUsize>,
}

impl Drop for Buffered {
    fn drop(&mut self) {
        self.written.fetch_sub(self.bytes.len(), Ordering::Relaxed);
    }
}

struct Peer {
    photon: Arc<Photon>,
    context: Context,
    game: GameClient,
    master: MasterClient,
    auth: Option<Account>,
    authenticated: bool,
    // The plain 55GMS uuid on a chat connection (photon/chat.rs).
    chat_uuid: Option<String>,
    app_id: Option<String>,
    app_version: Option<String>,
    game_address: String,
    remote_address: String,
}

impl Drop for Peer {
    fn drop(&mut self) {
        if self.context.role == Role::Chat {
            self.photon
                .chat_closed(self.game.peer_id, self.chat_uuid.as_deref());
        }
        let mut server = self.photon.server(self.context.game);
        server.peers.shift_remove(&self.game.peer_id);
        let mut notices = Vec::new();
        game::disconnect(
            &mut server.master.registry,
            &mut self.game,
            self.context.game,
            &mut notices,
        );
        server.notice(notices);
        server
            .master
            .disconnected(self.game.peer_id, &self.game.user_id);
    }
}

impl Photon {
    fn server(&self, game: GameMode) -> MutexGuard<'_, Server> {
        self.servers[usize::from(game == GameMode::SmashKarts)]
            .lock()
            .unwrap_or_else(|err| err.into_inner())
    }

    pub fn start_sweep(self: &Arc<Self>) {
        let photon = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut ticks = interval(Duration::from_secs(5));
            ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
            loop {
                ticks.tick().await;
                let Some(photon) = photon.upgrade() else {
                    break;
                };
                for game in [GameMode::OneVOne, GameMode::SmashKarts] {
                    photon
                        .server(game)
                        .master
                        .registry
                        .sweep(unix_millis() as u64);
                }
            }
        });
    }

    pub fn stats(&self, game: &str) -> Json {
        let mode = if game == "1v1" {
            GameMode::OneVOne
        } else {
            GameMode::SmashKarts
        };
        let server = self.server(mode);
        let mut stats = json!({
            "peers": server.peers.len(), "rooms": server.master.registry.count(),
            "players": server.master.registry.players()
        });
        if mode == GameMode::OneVOne {
            stats["resultsQueued"] = json!(referee::queue_size());
        }
        stats
    }

    pub fn endpoint(&self, game: &str, path: &str, ip: &str, req: &Request) -> Option<Endpoint> {
        let game = match game {
            "1v1" => GameMode::OneVOne,
            "smashkarts" => GameMode::SmashKarts,
            _ => return None,
        };
        let mut parts = path.split('/');
        let role = match parts.next()? {
            "ns" => Role::Name,
            "master" => Role::Master,
            "game" => Role::Game,
            "chat" if game == GameMode::OneVOne => Role::Chat,
            "remote" => {
                let ticket = if game == GameMode::OneVOne {
                    http_routes::query(req.uri(), "ticket")
                } else {
                    parts.next().map(str::to_owned)
                };
                return Some(
                    ticket
                        .as_deref()
                        .and_then(|id| self.remote.ticket(game, id))
                        .map_or(Endpoint::Rejected, Endpoint::Remote),
                );
            }
            _ => return None,
        };
        let headers = req.headers();
        let host = headers
            .get("x-forwarded-host")
            .filter(|value| !value.is_empty())
            .or_else(|| headers.get(header::HOST))
            .and_then(|value| value.to_str().ok())
            .filter(|host| !host.is_empty())
            .unwrap_or("localhost")
            .split(',')
            .next()
            .unwrap_or_default()
            .trim()
            .to_owned();
        Some(Endpoint::Local(Context {
            game,
            role,
            host,
            ip: ip.to_owned(),
            gms: http_routes::query(req.uri(), "gms"),
            name: http_routes::query(req.uri(), "name"),
            version: http_routes::query(req.uri(), "libversion"),
            sid: http_routes::query(req.uri(), "sid"),
        }))
    }

    pub async fn serve(self: Arc<Self>, endpoint: Endpoint, socket: WebSocket) {
        match endpoint {
            Endpoint::Local(context) => self.serve_local(context, socket).await,
            Endpoint::Remote(ticket) => self.remote.relay(socket, ticket).await,
            Endpoint::Rejected => {}
        }
    }

    async fn serve_local(self: Arc<Self>, context: Context, mut socket: WebSocket) {
        let (tx, mut outbound) = mpsc::unbounded_channel();
        let (stop, mut stopped) = watch::channel(false);
        let id = self.next_peer.fetch_add(1, Ordering::Relaxed);
        self.server(context.game).peers.insert(
            id,
            PeerOutput {
                tx,
                stop,
                written: Arc::default(),
            },
        );
        let mut peer = Peer {
            photon: self.clone(),
            game: GameClient::new(id),
            master: MasterClient::default(),
            auth: None,
            authenticated: false,
            chat_uuid: None,
            app_id: None,
            app_version: None,
            game_address: address(&context.host, context.game, "game"),
            remote_address: address(&context.host, context.game, "remote"),
            context,
        };
        peer.emit(vec![MAGIC, 1, 0]);
        let mut limiter = RateLimiter::new();
        let mut auth: Option<AuthFuture> = None;
        let mut remote_login: Option<RemoteFuture> = None;
        let mut remote: Option<MasterLink> = None;
        let mut chat_job: Option<ChatFuture> = None;
        let mut chat_queue = std::collections::VecDeque::new();
        let mut idle = Instant::now() + IDLE_TIMEOUT;
        let mut poll = interval(Duration::from_millis(50));
        poll.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut heartbeat = interval(Duration::from_secs(5));
        heartbeat.set_missed_tick_behavior(MissedTickBehavior::Skip);
        heartbeat.tick().await;
        loop {
            if chat_job.is_none()
                && let Some(job) = chat_queue.pop_front()
            {
                chat_job = Some(peer.chat_fetch(job));
            }
            tokio::select! {
                _ = stopped.changed() => break,
                _ = sleep_until(idle) => break,
                Some(frame) = outbound.recv() => {
                    if !timeout(IO_TIMEOUT, socket.send(Message::Binary(frame.bytes.clone()))).await.is_ok_and(|result| result.is_ok()) { return; }
                }
                _ = poll.tick(), if peer.master.pending() || peer.game.pending() => peer.poll(),
                _ = heartbeat.tick(), if remote.is_some() => {
                    let master = remote.as_mut().expect("remote branch");
                    if !remote::send_upstream(&mut master.socket, remote::ping(server_time())).await { break; }
                }
                (request, account) = resolve(&mut auth) => {
                    auth = None;
                    peer.authenticate(request, account);
                }
                (job, friends) = resolve(&mut chat_job) => {
                    chat_job = None;
                    peer.chat_finish(job, friends);
                }
                (initial, result) = resolve(&mut remote_login) => {
                    remote_login = None;
                    if let Some(mut master) = result {
                        if !remote::send_upstream(&mut master.socket, initial).await { break; }
                        remote = Some(master);
                    } else {
                        peer.remote_failed();
                    }
                }
                frame = next_master_frame(&mut remote) => {
                    use tokio_tungstenite::tungstenite::Message as Upstream;
                    let bytes = match frame {
                        Some(Ok(Upstream::Binary(bytes))) => bytes.to_vec(),
                        Some(Ok(Upstream::Text(text))) => text.as_bytes().to_vec(),
                        Some(Ok(Upstream::Close(_)) | Err(_)) | None => break,
                        _ => continue,
                    };
                    let result = self.remote.master_frame(peer.context.game, remote.as_mut().expect("remote frame"), bytes,
                        &peer.remote_address, peer.game.account_uuid.as_deref());
                    match result {
                        MasterFrame::Forward(frame) => peer.emit(frame),
                        MasterFrame::Ignore => {},
                        MasterFrame::Close => break,
                    }
                }
                result = socket.recv() => {
                    let frame = match result {
                        Some(Ok(Message::Binary(frame))) => frame,
                        Some(Ok(Message::Text(_))) => break,
                        Some(Ok(Message::Close(_)) | Err(_)) | None => return,
                        _ => continue,
                    };
                    idle = Instant::now() + IDLE_TIMEOUT;
                    if !limiter.allow() { break; }
                    let [MAGIC, kind @ (2 | 6), op, payload @ ..] = frame.as_ref() else { break; };
                    let Ok(params) = Reader::new(payload).params() else { break; };
                    if *kind == 6 {
                        if *op != 1 { break; }
                        let time = params.get(&1).filter(|value| **value != Value::Null).cloned().unwrap_or(Value::Int(0));
                        peer.emit(response(7, 1, 0, None, &Params::from([(1, time), (2, Value::Int(server_time()))])));
                        continue;
                    }
                    let Ok(raw) = Reader::new(payload).raw_params() else { break; };
                    if let Some(master) = &mut remote {
                        if !remote::send_upstream(&mut master.socket, frame.to_vec()).await { break; }
                    } else if matches!(*op, AUTHENTICATE | AUTHENTICATE_ONCE) {
                        if peer.authenticated || auth.is_some() {
                            peer.reject(*op, -3, "Already authenticated".into());
                            continue;
                        }
                        let request = Auth { op: *op, params, frame };
                        if peer.context.game == GameMode::OneVOne {
                            if peer.context.role == Role::Master { peer.app_stats(); }
                            auth = Some(peer.verify(request));
                        } else {
                            peer.authenticate(request, None);
                            if peer.context.role == Role::Master { peer.app_stats(); }
                        }
                    } else if peer.context.role == Role::Chat {
                        if !peer.authenticated {
                            peer.reject(*op, -3, "Not authenticated".into());
                        } else if let Some(job) = peer.chat_op(*op, &params, &raw, frame.len()) {
                            if chat_queue.len() >= chat::MAX_JOBS { break; }
                            chat_queue.push_back(job);
                        }
                    } else {
                        match peer.handle(*op, params, &raw) {
                            Answer::Frames(frames) => for frame in frames { peer.emit(frame); },
                            Answer::Unhandled => peer.reject(*op, -2, format!("Operation {op} not supported")),
                            Answer::Remote => remote_login = Some(peer.launch_remote(frame.to_vec())),
                        }
                    }
                }
            }
        }
        let _ = timeout(
            Duration::from_millis(250),
            socket.send(Message::Close(None)),
        )
        .await;
    }
}

const IO_TIMEOUT: Duration = Duration::from_secs(10);

struct Auth {
    op: u8,
    params: Params,
    frame: Bytes,
}
type AuthFuture = Pin<Box<dyn Future<Output = (Auth, Option<Account>)> + Send>>;
type RemoteFuture = Pin<Box<dyn Future<Output = (Vec<u8>, Option<MasterLink>)> + Send>>;
type ChatFuture = Pin<Box<dyn Future<Output = (chat::ChatJob, chat::Friends)> + Send>>;

async fn resolve<T>(future: &mut Option<Pin<Box<dyn Future<Output = T> + Send>>>) -> T {
    match future {
        Some(future) => future.await,
        None => pending().await,
    }
}

async fn next_master_frame(
    remote: &mut Option<MasterLink>,
) -> Option<Result<tokio_tungstenite::tungstenite::Message, tokio_tungstenite::tungstenite::Error>>
{
    match remote {
        Some(remote) => remote.socket.next().await,
        None => pending().await,
    }
}

fn server_time() -> i32 {
    (unix_millis() % (1 << 31)) as i32
}

impl Peer {
    fn emit(&self, frame: impl Into<Bytes>) {
        if let Some(output) = self
            .photon
            .server(self.context.game)
            .peers
            .get(&self.game.peer_id)
        {
            output.send(frame.into());
        }
    }

    fn reject(&self, op: u8, status: i16, reason: String) {
        self.emit(response(3, op, status, Some(reason), &Params::new()));
    }

    fn app_stats(&self) {
        let mut server = self.photon.server(self.context.game);
        let frame = server
            .master
            .app_stats(self.game.peer_id, self.context.game);
        if let Some(output) = server.peers.get(&self.game.peer_id) {
            output.send(frame.into());
        }
    }

    fn verify(&mut self, request: Auth) -> AuthFuture {
        if self.context.role == Role::Master {
            if let Some(app) = request.params.get(&224).and_then(Value::text) {
                self.app_id = Some(utf16_prefix(app, 64));
            }
            if let Some(version) = request.params.get(&220).and_then(Value::text) {
                self.app_version = Some(utf16_prefix(version, 64));
            }
        }
        let photon = self.photon.clone();
        let token = self.context.gms.clone();
        Box::pin(async move {
            let account = if let (Some(gms), Some(token)) = (&photon.gms, token) {
                gms.verify(&token).await
            } else {
                None
            };
            (request, account)
        })
    }

    fn authenticate(&mut self, request: Auth, account: Option<Account>) {
        let one = self.context.game == GameMode::OneVOne;
        let token = request
            .params
            .get(&221)
            .and_then(Value::text)
            .and_then(|token| self.photon.read(token));
        if one
            && (self.context.role == Role::Chat
                || request.params.get(&224).and_then(Value::text) == Some(CHAT_APP_ID))
        {
            // Only a chat token (4.46-marked) names a chat user: an older
            // token for a "chat:" id asked for before such ids were
            // reserved does not.
            let chat_token = token
                .filter(|(_, build)| *build == BUILD_446)
                .map(|(id, _)| id);
            return self.authenticate_chat(request, account, chat_token);
        }
        let context = &self.context;
        // The name server and master are told the AppVersion; the game
        // server only gets the token.
        let build = request
            .params
            .get(&220)
            .and_then(Value::text)
            .map(build_of)
            .or(token.as_ref().map(|(_, build)| *build))
            .unwrap_or(BUILD_3800);
        self.game.build = build;
        // Nobody else can take an account's ("gms:") or chat ("chat:") id.
        let reserved = |id: &str| id.starts_with("gms:") || id.starts_with("chat:");
        let known = token.map(|(id, _)| id).filter(|id| !one || !reserved(id));
        let asked = request
            .params
            .get(&225)
            .and_then(Value::text)
            .and_then(|id| {
                if one {
                    (!id.is_empty() && !reserved(id)).then(|| utf16_prefix(id, 64))
                } else {
                    let raw = id.strip_prefix("fb:").unwrap_or(id);
                    (!raw.is_empty()
                        && raw.len() <= 128
                        && raw.bytes().all(|byte| {
                            byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
                        }))
                    .then(|| format!("fb:{raw}"))
                }
            });
        let user = account
            .as_ref()
            .map(|account| format!("gms:{}", account.uuid))
            .or(known)
            .or(asked)
            .unwrap_or_else(uuid);
        let name = one
            .then(|| {
                account
                    .as_ref()
                    .map(|account| account.handle.as_str())
                    .or(context.name.as_deref())
                    .and_then(player_name)
            })
            .flatten();
        self.game.user_id = user.clone();
        self.game.account_uuid = account.as_ref().map(|account| account.uuid.clone());
        self.game.name = name.clone();
        self.auth = account;
        self.authenticated = true;

        if context.role == Role::Name && !one {
            self.photon.remote.remember_smash(
                &user,
                &request.frame,
                context.version.as_deref(),
                context.sid.as_deref(),
            );
        }
        if context.role != Role::Name {
            let mut state = self.photon.server(context.game);
            state.master.connected(self.game.peer_id, &user);
            self.game.refresh_actor_identity(&mut state.master.registry);
        }
        let mut values = Params::from([
            (225, Value::String(user.clone())),
            (221, Value::String(self.photon.issue(&user, build))),
        ]);
        if context.role != Role::Game
            && let Some(name) = name
        {
            values.insert(202, Value::String(name));
        }
        if context.role == Role::Master && !one {
            values.insert(223, Value::Int(0));
        }
        if context.role == Role::Name {
            values.insert(
                230,
                Value::String(address(&context.host, context.game, "master")),
            );
            values.insert(196, Value::String("default".into()));
        }
        self.emit(response(3, request.op, 0, None, &values));
    }

    fn handle(&mut self, op: u8, params: Params, raw: &wire::RawParams) -> Answer {
        match self.context.role {
            Role::Name if op == GET_REGIONS => {
                let names = if self.context.game == GameMode::OneVOne {
                    &["eu"][..]
                } else {
                    &["us", "usw", "eu", "asia", "sa", "in"][..]
                };
                let addrs =
                    vec![address(&self.context.host, self.context.game, "master"); names.len()];
                Answer::Frames(vec![response(
                    3,
                    op,
                    0,
                    None,
                    &Params::from([
                        (
                            210,
                            Value::Strings(names.iter().map(|name| (*name).to_owned()).collect()),
                        ),
                        (230, Value::Strings(addrs)),
                    ]),
                )])
            }
            Role::Name | Role::Chat => Answer::Unhandled,
            Role::Master => {
                let identity = identity(
                    &self.context,
                    &self.game,
                    self.auth.as_ref(),
                    &self.game_address,
                    &self.photon.remote,
                );
                self.photon.server(self.context.game).master.handle(
                    &mut self.master,
                    &identity,
                    op,
                    params,
                    unix_millis() as u64,
                )
            }
            // The room takes the client's build from its login.
            Role::Game
                if self.context.game == GameMode::OneVOne
                    && !self.authenticated
                    && matches!(op, 226 | 227) =>
            {
                Answer::Frames(vec![response(
                    3,
                    op,
                    -3,
                    Some("Not authenticated".into()),
                    &Params::new(),
                )])
            }
            Role::Game => {
                let mut server = self.photon.server(self.context.game);
                let mut outputs = Vec::new();
                let handled = game::handle(
                    &mut server.master.registry,
                    &mut self.game,
                    self.context.game,
                    op,
                    params,
                    raw,
                    unix_millis() as u64,
                    &mut outputs,
                );
                server.notice(outputs);
                if handled {
                    Answer::Frames(Vec::new())
                } else {
                    Answer::Unhandled
                }
            }
        }
    }

    fn poll(&mut self) {
        let mut server = self.photon.server(self.context.game);
        let now = unix_millis() as u64;
        if self.context.role == Role::Game {
            let mut notices = Vec::new();
            game::poll_pending(
                &mut server.master.registry,
                &mut self.game,
                self.context.game,
                now,
                &mut notices,
            );
            server.notice(notices);
        } else {
            let identity = identity(
                &self.context,
                &self.game,
                self.auth.as_ref(),
                &self.game_address,
                &self.photon.remote,
            );
            if let Some(Answer::Frames(frames)) =
                server.master.poll(&mut self.master, &identity, now)
                && let Some(output) = server.peers.get(&self.game.peer_id)
            {
                for frame in frames {
                    output.send(frame.into());
                }
            }
        }
    }

    fn launch_remote(&self, initial: Vec<u8>) -> RemoteFuture {
        let photon = self.photon.clone();
        let mode = self.context.game;
        let build = self.game.build;
        let user = self.game.user_id.clone();
        let app_id = self.app_id.clone();
        let app_version = self.app_version.clone();
        Box::pin(async move {
            let link = photon
                .remote
                .open_master(MasterLogin {
                    mode,
                    build,
                    user: &user,
                    app_id: app_id.as_deref(),
                    app_version: app_version.as_deref(),
                })
                .await;
            (initial, link)
        })
    }

    fn remote_failed(&mut self) {
        let identity = identity(
            &self.context,
            &self.game,
            self.auth.as_ref(),
            &self.game_address,
            &self.photon.remote,
        );
        let mut server = self.photon.server(self.context.game);
        if let Answer::Frames(frames) =
            server
                .master
                .on_remote_failure(&mut self.master, &identity, unix_millis() as u64)
            && let Some(output) = server.peers.get(&self.game.peer_id)
        {
            for frame in frames {
                output.send(frame.into());
            }
        }
    }
}

fn identity<'a>(
    context: &'a Context,
    game: &'a GameClient,
    account: Option<&'a Account>,
    address: &'a str,
    remote: &Remote,
) -> Identity<'a> {
    Identity {
        peer: game.peer_id,
        ip: &context.ip,
        user: &game.user_id,
        ratings: account.map(|account| &account.ratings),
        address,
        game: context.game,
        remote_enabled: remote.enabled(context.game, game.build),
        build: game.build,
    }
}
