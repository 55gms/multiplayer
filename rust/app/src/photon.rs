mod wire;

use std::future::{Future, pending};
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::ws::{Message, WebSocket};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use indexmap::IndexMap;
use ring::hmac;
use serde_json::{Value as Json, json};
use tokio::time::{Instant, sleep_until, timeout};
use unicode_normalization::UnicodeNormalization;

use crate::transport::RateLimiter;
use wire::{Params, Reader, Value, Writer};

const MAGIC: u8 = 0xf3;
const GET_REGIONS: u8 = 220;
const AUTHENTICATE: u8 = 230;
const AUTHENTICATE_ONCE: u8 = 231;
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const TOKEN_LIFETIME_MS: u128 = 12 * 60 * 60 * 1000;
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
}

struct Gms {
    base: String,
    secret: String,
    client: reqwest::Client,
    cache: Mutex<IndexMap<String, (Instant, Option<Account>)>>,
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

pub struct Nameserver {
    key: hmac::Key,
    gms: Option<Gms>,
}

impl Nameserver {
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
            let key = std::fs::read(Path::new(crate::original::ROOT).join(file)).ok()?;
            if key.len() < 32 {
                return None;
            }
            key
        };
        Some(Self {
            key: hmac::Key::new(hmac::HMAC_SHA256, &key),
            gms: Gms::from_env(),
        })
    }

    fn issue(&self, user: &str) -> String {
        let payload = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(user),
            unix_millis() + TOKEN_LIFETIME_MS
        );
        let signature = URL_SAFE_NO_PAD.encode(hmac::sign(&self.key, payload.as_bytes()));
        format!("{payload}.{signature}")
    }

    fn read(&self, token: &str) -> Option<String> {
        if token.len() > 300 {
            return None;
        }
        let (payload, signature) = token.rsplit_once('.')?;
        let (id, expires) = payload.split_once('.')?;
        let signature = URL_SAFE_NO_PAD.decode(signature).ok()?;
        hmac::verify(&self.key, payload.as_bytes(), &signature).ok()?;
        if expires.parse::<u128>().ok()? <= unix_millis() {
            return None;
        }
        Some(String::from_utf8_lossy(&URL_SAFE_NO_PAD.decode(id).ok()?).into_owned())
    }

    fn authenticate(
        &self,
        authentication: Auth,
        account: Option<Account>,
        name: Option<&str>,
        address: &str,
    ) -> Vec<u8> {
        let known = authentication
            .params
            .get(&221)
            .and_then(Value::text)
            .and_then(|token| self.read(token))
            .filter(|id| !id.starts_with("gms:"));
        let asked = authentication
            .params
            .get(&225)
            .and_then(Value::text)
            .filter(|id| !id.is_empty() && !id.starts_with("gms:"))
            .map(|id| utf16_prefix(id, 64));
        let user = if let Some(account) = &account {
            format!("gms:{}", account.uuid)
        } else {
            known.or(asked).unwrap_or_else(uuid)
        };
        let mut values = Params::from([
            (225, Value::String(user.clone())),
            (221, Value::String(self.issue(&user))),
        ]);
        if let Some(nick) = account
            .as_ref()
            .map(|account| account.handle.as_str())
            .or(name)
            .and_then(player_name)
        {
            values.insert(202, Value::String(nick));
        }
        values.insert(230, Value::String(address.to_owned()));
        values.insert(196, Value::String("default".into()));
        response(3, authentication.op, 0, None, &values)
    }

    pub async fn serve(
        self: Arc<Self>,
        mut socket: WebSocket,
        host: String,
        gms: Option<String>,
        name: Option<String>,
    ) {
        if !send(&mut socket, vec![MAGIC, 1, 0]).await {
            return;
        }
        let address = master_address(&host);
        let mut limiter = RateLimiter::new();
        let mut authenticated = false;
        let mut auth: Option<AuthFuture> = None;
        let mut idle = Instant::now() + IDLE_TIMEOUT;
        loop {
            let outgoing = tokio::select! {
                _ = sleep_until(idle) => break,
                (authentication, account) = resolve_auth(&mut auth) => {
                    auth = None;
                    authenticated = true;
                    self.authenticate(authentication, account, name.as_deref(), &address)
                }
                result = socket.recv() => {
                    let Some(Ok(message)) = result else { return; };
                    let frame = match message {
                        Message::Binary(frame) => frame,
                        Message::Text(_) => break,
                        Message::Close(_) => return,
                        _ => continue,
                    };
                    idle = Instant::now() + IDLE_TIMEOUT;
                    if !limiter.allow() { break; }
                    let [MAGIC, kind @ (2 | 6), op, payload @ ..] = frame.as_ref() else { break; };
                    let Ok(params) = Reader::new(payload).params() else { break; };
                    if *kind == 6 {
                        if *op != 1 { break; }
                        let time = params.get(&1).filter(|value| **value != Value::Null).cloned().unwrap_or(Value::Int(0));
                        response(7, 1, 0, None, &Params::from([
                            (1, time), (2, Value::Int((unix_millis() % (1 << 31)) as i32))
                        ]))
                    } else {
                        match *op {
                            GET_REGIONS => response(3, *op, 0, None, &Params::from([
                                (210, Value::Strings(vec!["eu".into()])),
                                (230, Value::Strings(vec![address.clone()])),
                            ])),
                            AUTHENTICATE | AUTHENTICATE_ONCE if authenticated || auth.is_some() =>
                                response(3, *op, -3, Some("Already authenticated".into()), &Params::new()),
                            AUTHENTICATE | AUTHENTICATE_ONCE => {
                                let request = Auth { op: *op, params };
                                let server = self.clone();
                                let token = gms.clone();
                                auth = Some(Box::pin(async move {
                                    let account = match (&server.gms, token) {
                                        (Some(gms), Some(token)) => gms.verify(&token).await,
                                        _ => None,
                                    };
                                    (request, account)
                                }));
                                continue;
                            }
                            _ => response(3, *op, -2, Some(format!("Operation {op} not supported")), &Params::new()),
                        }
                    }
                }
            };
            if !send(&mut socket, outgoing).await {
                return;
            }
        }
        let _ = timeout(
            Duration::from_millis(250),
            socket.send(Message::Close(None)),
        )
        .await;
    }
}

struct Auth {
    op: u8,
    params: Params,
}
type AuthFuture = Pin<Box<dyn Future<Output = (Auth, Option<Account>)> + Send>>;
async fn resolve_auth(future: &mut Option<AuthFuture>) -> (Auth, Option<Account>) {
    match future {
        Some(future) => future.await,
        None => pending().await,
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

fn master_address(host: &str) -> String {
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
    format!("{scheme}://{host}/api/mp/1v1/master")
}

fn response(kind: u8, op: u8, status: i16, debug: Option<String>, values: &Params) -> Vec<u8> {
    let [low, high] = status.to_le_bytes();
    let mut writer = Writer::new(&[MAGIC, kind, op, low, high]);
    writer.value(&debug.map_or(Value::Null, Value::String));
    writer.params(values);
    writer.finish()
}

async fn send(socket: &mut WebSocket, bytes: Vec<u8>) -> bool {
    timeout(IDLE_TIMEOUT, socket.send(Message::Binary(bytes.into())))
        .await
        .is_ok_and(|result| result.is_ok())
}
