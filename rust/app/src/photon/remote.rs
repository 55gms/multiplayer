//! The public Photon queues and authenticated relay for 1v1 and Smash Karts.

use std::collections::VecDeque;
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::Duration;

use axum::extract::ws::{Message as ClientMessage, WebSocket};
use axum::http::{HeaderValue, header};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use futures_util::{SinkExt, StreamExt};
use indexmap::IndexMap;
use tokio::net::TcpStream;
use tokio::time::{Instant, MissedTickBehavior, interval_at, timeout};
use tokio_tungstenite::tungstenite::{
    Message, client::IntoClientRequest, protocol::WebSocketConfig,
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async_with_config};
use url::Url;

use super::game::GameMode;
use super::referee::RemoteReferee;
use super::wire::{Params, RawParams, Reader, Value, Writer, table_set};
use super::{
    AUTHENTICATE, AUTHENTICATE_ONCE, MAGIC, SUBPROTOCOL, WRITE_LIMIT, response, utf16_prefix,
};
use crate::transport::{MAX_MESSAGE_BYTES, RateLimiter};

const IO_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a login waits for its answer: logins that work answer within
/// about 4 s, and a player waits this long when the other server is silent.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(5);
const HEARTBEAT: Duration = Duration::from_secs(20);
const TICKET_TTL: Duration = Duration::from_secs(120);
const LOGIN_TTL: Duration = Duration::from_secs(1800);
const MAX_ENTRIES: usize = 5000;
const MAX_PENDING: usize = 64;
const TOKEN: u8 = 221;
const USER_ID: u8 = 225;
const ADDRESS: u8 = 230;

pub type Upstream = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct OneConfig {
    endpoint: Url,
    // Other hosts its master and game servers may be on.
    hosts: Vec<String>,
    name: String,
    region: String,
}

impl OneConfig {
    fn allows(&self, url: &Url) -> bool {
        (url.host() == self.endpoint.host() && url.port() == self.endpoint.port())
            || url
                .host_str()
                .is_some_and(|host| url.port().is_none() && self.hosts.iter().any(|allowed| allowed == host))
    }
}

/// 1v1.lol Reloaded's own 4.46 server (its rooms are split by AppVersion,
/// so only a 4.46 player meets its players).
const RELOADED_446_APP_ID: &str = "748df142-c087-424c-b6ca-b57f4b0db24d";

#[derive(Clone)]
struct ClientVersion {
    version: String,
    sid: String,
}

#[derive(Clone)]
struct SmashLogin {
    frame: Vec<u8>,
    version: ClientVersion,
    at: Instant,
}

#[derive(Clone)]
pub struct Ticket {
    mode: GameMode,
    build: &'static str,
    address: Url,
    token: Value,
    user: Option<String>,
    account: Option<String>,
    version: Option<ClientVersion>,
    at: Instant,
}

pub struct Remote {
    one: Option<OneConfig>,
    one446: Option<OneConfig>,
    gaid_key: ring::hmac::Key,
    smash: Option<Url>,
    smash_app: String,
    logins: Mutex<IndexMap<String, SmashLogin>>,
    tickets: Mutex<IndexMap<String, Ticket>>,
}

pub struct MasterLink {
    pub socket: Upstream,
    build: &'static str,
    token: Value,
    user: Option<String>,
    version: Option<ClientVersion>,
}

pub struct MasterLogin<'a> {
    pub mode: GameMode,
    pub build: &'static str,
    pub user: &'a str,
    pub app_id: Option<&'a str>,
    pub app_version: Option<&'a str>,
}

impl Remote {
    pub fn from_env() -> Self {
        let one_url = std::env::var("MP_1V1_REMOTE_URL")
            .unwrap_or_else(|_| "wss://ws.onecloudcdn.site/ns".into());
        let name = utf16_prefix(&environment("MP_1V1_REMOTE_NAME", "55gms.com"), 32);
        let region = environment("MP_1V1_REMOTE_REGION", "us");
        let one = websocket_address(&one_url).map(|endpoint| OneConfig {
            endpoint,
            hosts: Vec::new(),
            name: name.clone(),
            region: region.clone(),
        });
        let one446_url = std::env::var("MP_1V1_REMOTE_446_URL")
            .unwrap_or_else(|_| "wss://1v1lolreloaded.com/ws/ns".into());
        let one446 = websocket_address(&one446_url).map(|endpoint| OneConfig {
            endpoint,
            hosts: environment("MP_1V1_REMOTE_446_HOSTS", "ws.1v1lolreloaded.com")
                .split(',')
                .filter(|host| !host.is_empty())
                .map(str::to_owned)
                .collect(),
            name,
            region,
        });
        let smash = (std::env::var("MP_SK_REMOTE").as_deref() != Ok("off"))
            .then(|| {
                websocket_address(&environment(
                    "MP_SK_REMOTE_NS",
                    "wss://ns.photonengine.io:19093/",
                ))
            })
            .flatten();
        Self {
            one,
            one446,
            gaid_key: ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &rand::random::<[u8; 32]>()),
            smash,
            smash_app: environment("MP_SK_APP_ID", "32cef7fc-1db1-46a0-b3f2-f80d0eefce18"),
            logins: Mutex::default(),
            tickets: Mutex::default(),
        }
    }

    /// Whether a player of this game and build can be sent to another server.
    pub fn enabled(&self, mode: GameMode, build: &str) -> bool {
        match mode {
            GameMode::OneVOne => self.one_config(build).is_some(),
            GameMode::SmashKarts => self.smash.is_some(),
        }
    }

    fn one_config(&self, build: &str) -> Option<&OneConfig> {
        if build == super::BUILD_446 {
            self.one446.as_ref()
        } else {
            self.one.as_ref()
        }
    }

    /// The anonymous player id Reloaded's name server asks for: stable for a
    /// player while this process runs, and never their 55GMS id.
    fn gaid(&self, user: &str) -> String {
        let digest = ring::hmac::sign(&self.gaid_key, user.as_bytes());
        let mut id = URL_SAFE_NO_PAD.encode(digest);
        id.truncate(28);
        format!("fbanon:{id}")
    }

    fn allowed(&self, mode: GameMode, build: &str, text: &str) -> Option<Url> {
        let url = websocket_address(text)?;
        let allowed = match mode {
            GameMode::OneVOne => self
                .one_config(build)
                .is_some_and(|config| config.allows(&url)),
            GameMode::SmashKarts => {
                url.scheme() == "wss"
                    && url.domain().is_some_and(|host| {
                        host.ends_with(".exitgames.com") || host.ends_with(".photonengine.io")
                    })
            }
        };
        allowed.then_some(url)
    }

    pub fn remember_smash(
        &self,
        user: &str,
        frame: &[u8],
        version: Option<&str>,
        sid: Option<&str>,
    ) {
        if frame.len() > 8192 {
            return;
        }
        let version = version
            .filter(|value| {
                !value.is_empty()
                    && value.len() <= 16
                    && value
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.'))
            })
            .unwrap_or("4.1.6.11");
        let sid = sid
            .filter(|value| {
                !value.is_empty()
                    && value.len() <= 4
                    && value.bytes().all(|byte| byte.is_ascii_digit())
            })
            .unwrap_or("30");
        let mut logins = lock(&self.logins);
        prune(&mut logins, LOGIN_TTL, |login| login.at);
        logins.insert(
            user.to_owned(),
            SmashLogin {
                frame: frame.to_vec(),
                at: Instant::now(),
                version: ClientVersion {
                    version: version.into(),
                    sid: sid.into(),
                },
            },
        );
    }

    pub async fn open_master(&self, login: MasterLogin<'_>) -> Option<MasterLink> {
        let (ns, frame, base_login, version) = match login.mode {
            GameMode::OneVOne => {
                let config = self.one_config(login.build)?;
                let four = login.build == super::BUILD_446;
                let app_id = if four {
                    RELOADED_446_APP_ID
                } else {
                    login.app_id.unwrap_or("82620531-8737-4824-8fd2-a4d29e2417d8")
                };
                let params = Params::from([
                    (224, Value::String(app_id.into())),
                    (
                        220,
                        Value::String(login.app_version.unwrap_or("3.800").into()),
                    ),
                    (202, Value::String(config.name.clone())),
                ]);
                let mut region = params.clone();
                region.insert(210, Value::String(config.region.clone()));
                let mut endpoint = config.endpoint.clone();
                if four {
                    endpoint
                        .query_pairs_mut()
                        .append_pair("bv", super::BUILD_446)
                        .append_pair("gaid", &self.gaid(login.user));
                }
                (
                    endpoint,
                    operation(AUTHENTICATE, &region, &RawParams::new()),
                    params,
                    None,
                )
            }
            GameMode::SmashKarts => {
                let login = lock(&self.logins).get(login.user).cloned()?;
                let ns = url_for(self.smash.clone()?, &login.version, "NameServer", false);
                (ns, login.frame, Params::new(), Some(login.version))
            }
        };
        let mut socket = connect(ns).await?;
        let auth = ask(&mut socket, AUTHENTICATE, frame).await?;
        drop(socket);
        if auth.status != 0 {
            return None;
        }
        let master_address =
            self.allowed(login.mode, login.build, auth.params.get(&ADDRESS)?.text()?)?;
        let master_address = if let Some(version) = &version {
            url_for(master_address, version, &self.smash_app, true)
        } else {
            master_address
        };
        let mut socket = connect(master_address).await?;
        let mut authentication = base_login;
        authentication.insert(
            TOKEN,
            auth.params.get(&TOKEN).cloned().unwrap_or(Value::Null),
        );
        let session = ask(
            &mut socket,
            AUTHENTICATE,
            operation(AUTHENTICATE, &authentication, &RawParams::new()),
        )
        .await?;
        if session.status != 0 {
            return None;
        }
        let token = fallback_param(&session.params, &auth.params, TOKEN)
            .cloned()
            .unwrap_or(Value::Null);
        let user = fallback_param(&session.params, &auth.params, USER_ID)
            .and_then(Value::text)
            .map(str::to_owned);
        Some(MasterLink {
            socket,
            build: login.build,
            token,
            user,
            version,
        })
    }

    pub fn master_frame(
        &self,
        mode: GameMode,
        link: &mut MasterLink,
        frame: Vec<u8>,
        address: &str,
        account: Option<&str>,
    ) -> MasterFrame {
        match frame.as_slice() {
            [MAGIC, 4, ..] => return MasterFrame::Forward(frame),
            [MAGIC, 5, ..] => return MasterFrame::Close,
            _ => {}
        }
        let Some(mut reply) = read_response(&frame) else {
            return MasterFrame::Ignore;
        };
        if let Some(Value::String(token)) = reply.params.get(&TOKEN) {
            link.token = Value::String(token.clone());
        }
        let Some(game_address) = reply
            .params
            .get(&ADDRESS)
            .and_then(Value::text)
            .filter(|_| reply.status == 0)
        else {
            return MasterFrame::Forward(frame);
        };
        let Some(upstream) = self.allowed(mode, link.build, game_address) else {
            return MasterFrame::Forward(response(3, reply.op, -1, None, &Params::new()));
        };
        let ticket = Ticket {
            mode,
            build: link.build,
            address: upstream,
            token: link.token.clone(),
            user: link.user.clone(),
            account: account.map(str::to_owned),
            version: link.version.clone(),
            at: Instant::now(),
        };
        let random: [u8; 18] = rand::random();
        let id = URL_SAFE_NO_PAD.encode(random);
        {
            let mut tickets = lock(&self.tickets);
            prune(&mut tickets, TICKET_TTL, |ticket| ticket.at);
            tickets.insert(id.clone(), ticket);
        }
        let address = if mode == GameMode::OneVOne {
            format!("{address}?ticket={id}")
        } else {
            format!("{address}/{id}")
        };
        reply.raw.shift_remove(&ADDRESS);
        MasterFrame::Forward(rebuild_response(
            reply.op,
            reply.status,
            &reply.debug,
            &Params::from([(ADDRESS, Value::String(address))]),
            &reply.raw,
        ))
    }

    pub fn ticket(&self, mode: GameMode, id: &str) -> Option<Ticket> {
        lock(&self.tickets)
            .get(id)
            .filter(|ticket| {
                ticket.mode == mode
                    && ticket.at.elapsed() <= TICKET_TTL
                    && self.allowed(mode, ticket.build, ticket.address.as_str()).is_some()
            })
            .cloned()
    }

    pub async fn relay(&self, mut client: WebSocket, ticket: Ticket) {
        let address = if let Some(version) = &ticket.version {
            url_for(ticket.address.clone(), version, &self.smash_app, true)
        } else {
            ticket.address.clone()
        };
        let dial = connect(address);
        tokio::pin!(dial);
        let mut pending = VecDeque::new();
        let mut heartbeat = interval_at(Instant::now() + HEARTBEAT, HEARTBEAT);
        heartbeat.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut limiter = RateLimiter::new();
        let mut alive = true;
        let mut upstream = loop {
            tokio::select! {
                result = &mut dial => match result { Some(socket) => break socket, None => return },
                _ = heartbeat.tick() => if !ping_client(&mut client, &mut alive).await { return; },
                inbound = client.recv() => match client_frame(inbound, &mut limiter, &mut alive) {
                    ClientFrame::Data(bytes) if pending.len() < MAX_PENDING => pending.push_back(bytes),
                    ClientFrame::Ignore => {},
                    _ => return,
                }
            }
        };
        let public_name = self
            .one_config(ticket.build)
            .map(|config| config.name.as_str());
        let mut state = RelayState::new(ticket, public_name);
        while let Some(bytes) = pending.pop_front() {
            if !send_upstream(&mut upstream, state.outbound(bytes)).await {
                return;
            }
        }
        loop {
            tokio::select! {
                _ = heartbeat.tick() => if !ping_client(&mut client, &mut alive).await { break; },
                inbound = client.recv() => match client_frame(inbound, &mut limiter, &mut alive) {
                    ClientFrame::Data(bytes) => if !send_upstream(&mut upstream, state.outbound(bytes)).await { break; },
                    ClientFrame::Ignore => {},
                    ClientFrame::Close => break,
                },
                inbound = upstream.next() => match inbound {
                    Some(Ok(Message::Binary(bytes))) => if !send_client(&mut client, ClientMessage::Binary(state.inbound(bytes.to_vec()).into())).await { break; },
                    Some(Ok(Message::Text(bytes))) => if !send_client(&mut client, ClientMessage::Binary(state.inbound(bytes.as_bytes().to_vec()).into())).await { break; },
                    Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                    _ => {},
                }
            }
        }
        let _ = timeout(Duration::from_millis(250), upstream.close(None)).await;
        let _ = timeout(
            Duration::from_millis(250),
            client.send(ClientMessage::Close(None)),
        )
        .await;
    }
}

pub enum MasterFrame {
    Ignore,
    Close,
    Forward(Vec<u8>),
}

struct OperationResponse {
    op: u8,
    status: i16,
    debug: Value,
    params: Params,
    raw: RawParams,
}

fn read_response(bytes: &[u8]) -> Option<OperationResponse> {
    let [MAGIC, 3, op, low, high, payload @ ..] = bytes else {
        return None;
    };
    let mut reader = Reader::new(payload);
    let debug = reader.read_value().ok()?;
    let params = reader.clone().params().ok()?;
    let raw = reader.raw_params().ok()?;
    Some(OperationResponse {
        op: *op,
        status: i16::from_le_bytes([*low, *high]),
        debug,
        params,
        raw,
    })
}

fn rebuild_response(
    op: u8,
    status: i16,
    debug: &Value,
    params: &Params,
    raw: &RawParams,
) -> Vec<u8> {
    let [lo, hi] = status.to_le_bytes();
    let mut writer = Writer::new(&[MAGIC, 3, op, lo, hi]);
    writer.value(debug);
    writer.params_and_raw(params, raw);
    writer.finish()
}

fn operation(op: u8, params: &Params, raw: &RawParams) -> Vec<u8> {
    let mut writer = Writer::new(&[MAGIC, 2, op]);
    writer.params_and_raw(params, raw);
    writer.finish()
}

pub fn ping(counter: i32) -> Vec<u8> {
    let mut writer = Writer::new(&[MAGIC, 6, 1]);
    writer.params(&Params::from([(1, Value::Int(counter))]));
    writer.finish()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

fn prune<T>(entries: &mut IndexMap<String, T>, ttl: Duration, time: impl Fn(&T) -> Instant) {
    entries.retain(|_, entry| time(entry).elapsed() <= ttl);
    if entries.len() >= MAX_ENTRIES {
        entries.shift_remove_index(0);
    }
}

fn environment(key: &str, default: &str) -> String {
    std::env::var(key)
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| default.to_owned())
}

fn websocket_address(address: &str) -> Option<Url> {
    let address = Url::parse(address).ok()?;
    (matches!(address.scheme(), "ws" | "wss")
        && address.host().is_some()
        && address.username().is_empty()
        && address.password().is_none())
    .then_some(address)
}

fn url_for(mut base: Url, version: &ClientVersion, app: &str, trailing_slash: bool) -> Url {
    if trailing_slash && !base.path().ends_with('/') {
        base.set_path(&format!("{}/", base.path()));
    }
    let pairs: Vec<_> = base
        .query_pairs()
        .into_owned()
        .filter(|(key, _)| !matches!(key.as_str(), "libversion" | "sid" | "app"))
        .collect();
    base.query_pairs_mut()
        .clear()
        .extend_pairs(pairs)
        .append_pair("libversion", &version.version)
        .append_pair("sid", &version.sid)
        .append_pair("app", app);
    base
}

async fn connect(address: Url) -> Option<Upstream> {
    let mut request = address.as_str().into_client_request().ok()?;
    request.headers_mut().insert(
        header::ORIGIN,
        HeaderValue::from_static("https://55gms.com"),
    );
    request.headers_mut().insert(
        header::SEC_WEBSOCKET_PROTOCOL,
        HeaderValue::from_static(SUBPROTOCOL),
    );
    let config = WebSocketConfig::default()
        .write_buffer_size(0)
        .max_write_buffer_size(WRITE_LIMIT)
        .max_message_size(Some(MAX_MESSAGE_BYTES))
        .max_frame_size(Some(MAX_MESSAGE_BYTES));
    timeout(
        IO_TIMEOUT,
        connect_async_with_config(request, Some(config), true),
    )
    .await
    .ok()?
    .ok()
    .map(|(stream, _)| stream)
}

async fn ask(socket: &mut Upstream, op: u8, frame: Vec<u8>) -> Option<OperationResponse> {
    timeout(LOGIN_TIMEOUT, async {
        socket.send(Message::Binary(frame.into())).await.ok()?;
        while let Some(Ok(message)) = socket.next().await {
            let reply = match message {
                Message::Binary(bytes) => read_response(&bytes),
                Message::Text(bytes) => read_response(bytes.as_bytes()),
                Message::Close(_) => return None,
                _ => None,
            };
            if let Some(reply) = reply.filter(|reply| reply.op == op) {
                return Some(reply);
            }
        }
        None
    })
    .await
    .ok()?
}

fn fallback_param<'a>(primary: &'a Params, secondary: &'a Params, field: u8) -> Option<&'a Value> {
    primary
        .get(&field)
        .filter(|value| **value != Value::Null)
        .or_else(|| secondary.get(&field))
}

enum ClientFrame {
    Data(Vec<u8>),
    Close,
    Ignore,
}

fn client_frame(
    message: Option<Result<ClientMessage, axum::Error>>,
    limiter: &mut RateLimiter,
    alive: &mut bool,
) -> ClientFrame {
    match message {
        Some(Ok(ClientMessage::Pong(_))) => {
            *alive = true;
            ClientFrame::Ignore
        }
        Some(Ok(ClientMessage::Ping(_))) => ClientFrame::Ignore,
        Some(Ok(ClientMessage::Binary(bytes))) if limiter.allow() => {
            ClientFrame::Data(bytes.to_vec())
        }
        Some(Ok(ClientMessage::Text(text))) if limiter.allow() => {
            ClientFrame::Data(text.as_bytes().to_vec())
        }
        _ => ClientFrame::Close,
    }
}

pub async fn send_upstream(socket: &mut Upstream, bytes: Vec<u8>) -> bool {
    timeout(IO_TIMEOUT, socket.send(Message::Binary(bytes.into())))
        .await
        .is_ok_and(|result| result.is_ok())
}

async fn send_client(socket: &mut WebSocket, message: ClientMessage) -> bool {
    timeout(IO_TIMEOUT, socket.send(message))
        .await
        .is_ok_and(|result| result.is_ok())
}

async fn ping_client(socket: &mut WebSocket, alive: &mut bool) -> bool {
    std::mem::replace(alive, false)
        && send_client(socket, ClientMessage::Ping(Default::default())).await
}

struct RelayState<'a> {
    ticket: Ticket,
    authed: bool,
    names: Option<Names<'a>>,
    observer: Option<RemoteReferee>,
}

impl<'a> RelayState<'a> {
    fn new(ticket: Ticket, public_name: Option<&'a str>) -> Self {
        let one = ticket.mode == GameMode::OneVOne;
        let observer = if one {
            RemoteReferee::new(ticket.account.as_deref(), ticket.build)
        } else {
            None
        };
        let names = public_name.filter(|_| one).map(Names::new);
        Self {
            ticket,
            authed: false,
            names,
            observer,
        }
    }

    fn outbound(&mut self, mut bytes: Vec<u8>) -> Vec<u8> {
        if !self.authed
            && let Some(rewritten) = self.rewrite_auth(&bytes)
        {
            self.authed = true;
            bytes = rewritten;
        }
        if let Some(observer) = &mut self.observer {
            observer.out(&bytes);
        }
        self.names
            .as_mut()
            .and_then(|names| names.outbound(&bytes))
            .unwrap_or(bytes)
    }

    fn inbound(&mut self, bytes: Vec<u8>) -> Vec<u8> {
        if let Some(observer) = &mut self.observer {
            observer.inbound(&bytes);
        }
        self.names
            .as_mut()
            .and_then(|names| names.inbound(&bytes))
            .unwrap_or(bytes)
    }

    fn rewrite_auth(&self, bytes: &[u8]) -> Option<Vec<u8>> {
        let [
            MAGIC,
            2,
            op @ (AUTHENTICATE | AUTHENTICATE_ONCE),
            payload @ ..,
        ] = bytes
        else {
            return None;
        };
        let mut raw = Reader::new(payload).raw_params().ok()?;
        raw.shift_remove(&TOKEN);
        raw.shift_remove(&USER_ID);
        let mut params = Params::from([(TOKEN, self.ticket.token.clone())]);
        if let Some(user) = &self.ticket.user {
            params.insert(USER_ID, Value::String(user.clone()));
        }
        Some(operation(*op, &params, &raw))
    }
}

impl Drop for RelayState<'_> {
    fn drop(&mut self) {
        if let Some(observer) = &mut self.observer {
            observer.end();
        }
    }
}

struct Names<'a> {
    public: &'a str,
    own: Option<String>,
    actor: Option<i32>,
    opponents: IndexMap<i32, String>,
}

impl<'a> Names<'a> {
    fn new(public: &'a str) -> Self {
        Self {
            public,
            own: None,
            actor: None,
            opponents: IndexMap::new(),
        }
    }

    fn name_for(&mut self, actor: i32) -> Option<&str> {
        if Some(actor) == self.actor {
            return self.own.as_deref();
        }
        static NAMES: LazyLock<Vec<String>> = LazyLock::new(|| {
            include_str!("../../../../games/1v1/opponent-names.txt")
                .lines()
                .map(str::trim)
                .filter(|name| !name.is_empty() && !name.starts_with('#'))
                .map(|name| utf16_prefix(name, 16))
                .collect()
        });
        if !self.opponents.contains_key(&actor) {
            let free: Vec<_> = NAMES
                .iter()
                .filter(|name| !self.opponents.values().any(|used| used == *name))
                .collect();
            let chosen = if !free.is_empty() {
                free[rand::random_range(0..free.len())].clone()
            } else if NAMES.is_empty() {
                "Player".into()
            } else {
                NAMES[rand::random_range(0..NAMES.len())].clone()
            };
            self.opponents.insert(actor, chosen);
        }
        self.opponents.get(&actor).map(String::as_str)
    }

    fn outbound(&mut self, buf: &[u8]) -> Option<Vec<u8>> {
        let [MAGIC, 2, op @ (226 | 227 | 252), payload @ ..] = buf else {
            return None;
        };
        let params = Reader::new(payload).params().ok()?;
        let key = if *op == 252 {
            if params.get(&254).and_then(Value::int).unwrap_or_default() == 0 {
                return None;
            }
            251
        } else {
            249
        };
        let current = params.get(&key)?.table()?;
        if let Some((_, Value::String(own))) = current.get("b:255") {
            self.own = Some(own.clone());
        }
        let replacement = renamed(params.get(&key)?, self.public)?;
        let mut raw = Reader::new(payload).raw_params().ok()?;
        raw.shift_remove(&key);
        Some(operation(*op, &Params::from([(key, replacement)]), &raw))
    }

    fn inbound(&mut self, buf: &[u8]) -> Option<Vec<u8>> {
        if matches!(buf, [MAGIC, 3, 225..=227, ..]) {
            let mut reply = read_response(buf)?;
            if let Some(Value::Int(actor)) = reply.params.get(&254) {
                self.actor = Some(*actor);
            }
            let mut actors = reply.params.get(&249)?.table()?.clone();
            for (actor, props) in actors.values_mut() {
                if let Some(actor) = actor.int()
                    && let Some(replacement) =
                        self.name_for(actor).and_then(|name| renamed(props, name))
                {
                    *props = replacement;
                }
            }
            reply.raw.shift_remove(&249);
            return Some(rebuild_response(
                reply.op,
                reply.status,
                &reply.debug,
                &Params::from([(249, Value::Table(actors))]),
                &reply.raw,
            ));
        }
        let [MAGIC, 4, op @ (255 | 253), payload @ ..] = buf else {
            return None;
        };
        let (key, actor_field) = if *op == 255 { (249, 254) } else { (251, 253) };
        let params = Reader::new(payload).params().ok()?;
        let Value::Int(actor) = params.get(&actor_field)? else {
            return None;
        };
        if *actor == 0 {
            return None;
        }
        let replacement = renamed(params.get(&key)?, self.name_for(*actor)?)?;
        let mut raw = Reader::new(payload).raw_params().ok()?;
        raw.shift_remove(&key);
        let mut writer = Writer::new(&[MAGIC, 4, *op]);
        writer.params_and_raw(&Params::from([(key, replacement)]), &raw);
        Some(writer.finish())
    }
}

fn renamed(value: &Value, name: &str) -> Option<Value> {
    let mut table = value.table()?.clone();
    table.get("b:255")?;
    table_set(&mut table, Value::Byte(255), Value::String(name.to_owned()));
    Some(Value::Table(table))
}
