use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{ConnectInfo, FromRequestParts, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::{
    bros::Bros, digdig::Digdig, ducklings, fartnership, http_routes, kart::Kart,
    krillion::Krillion, original, photon,
};

pub const MAX_MESSAGE_BYTES: usize = 64 * 1024;
pub const MAX_BUFFERED_BYTES: usize = 256 * 1024;
const MAX_PER_IP: usize = 64;
const BROS_GAMES: &[&str] = &[
    "basketbros",
    "soccerbros",
    "baseballbros",
    "footballbros",
    "hockeybros",
    "wrestlebros",
    "fightbros",
];
const KART_GAMES: &[&str] = &["kartbros", "bikebros"];

pub struct Transport {
    connections: Mutex<HashMap<HeaderValue, usize>>,
    bros: Bros,
    kart: Kart,
    digdig: Option<Arc<Digdig>>,
    fartnership: Option<Arc<fartnership::Fartnership>>,
    pub(crate) krillion: Option<Arc<Krillion>>,
    photon: Option<Arc<photon::Photon>>,
}

pub struct Connection {
    transport: Arc<Transport>,
    ip: HeaderValue,
}

impl Transport {
    pub fn new() -> Self {
        Self {
            connections: Mutex::default(),
            bros: Bros::default(),
            kart: Kart::default(),
            digdig: enabled("RUST_ANYTHING_UNIT_DIGDIG").then(Digdig::new),
            fartnership: enabled("RUST_ANYTHING_UNIT_FARTNERSHIP")
                .then(fartnership::Fartnership::new),
            krillion: enabled("RUST_ANYTHING_UNIT_KRILLION").then(Krillion::new),
            photon: (enabled("RUST_ANYTHING_UNIT_PHOTON")
                && enabled("RUST_ANYTHING_UNIT_PHOTON_NAMESERVER"))
            .then(photon::Photon::from_env)
            .flatten()
            .map(Arc::new),
        }
    }

    pub fn needs_original(&self) -> bool {
        self.photon.is_none()
            || self.krillion.is_none()
            || self.digdig.is_none()
            || self.fartnership.is_none()
            || [
                "RUST_ANYTHING_UNIT_BROS",
                "RUST_ANYTHING_UNIT_KART",
                "RUST_ANYTHING_UNIT_DUCKLINGS",
                "RUST_ANYTHING_UNIT_HTTP_ROUTES",
            ]
            .iter()
            .any(|name| !enabled(name))
    }

    pub fn start_stats(self: &Arc<Self>) {
        if let Some(photon) = &self.photon {
            photon.start_sweep();
        }
        let transport = Arc::downgrade(self);
        let period = Duration::from_secs(60);
        tokio::spawn(async move {
            let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticks.tick().await;
                let Some(transport) = transport.upgrade() else {
                    break;
                };
                let mut games: serde_json::Map<String, serde_json::Value> = BROS_GAMES
                    .iter()
                    .map(|game| (game.to_string(), transport.bros.stats(game)))
                    .collect();
                games.extend(
                    KART_GAMES
                        .iter()
                        .map(|game| (game.to_string(), transport.kart.stats(game))),
                );
                if let Some(krillion) = &transport.krillion {
                    games.insert("krillion".into(), krillion.stats());
                }
                if let Some(fartnership) = &transport.fartnership {
                    games.insert("fartnership".into(), fartnership.stats());
                }
                if let Some(photon) = &transport.photon {
                    games.insert("1v1".into(), photon.stats("1v1"));
                    games.insert("smashkarts".into(), photon.stats("smashkarts"));
                }
                let timestamp = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis();
                println!(
                    "{}",
                    serde_json::json!({
                        "ts": timestamp, "event": "rust_stats", "connections": transport.connection_count(), "games": games
                    })
                );
            }
        });
    }

    fn accept(self: &Arc<Self>, ip: HeaderValue) -> Option<Connection> {
        let mut connections = self
            .connections
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let count = connections.entry(ip.clone()).or_default();
        if *count >= MAX_PER_IP {
            return None;
        }
        *count += 1;
        Some(Connection {
            transport: self.clone(),
            ip,
        })
    }

    pub fn connection_count(&self) -> usize {
        self.connections
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .values()
            .sum()
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        let mut connections = self
            .transport
            .connections
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(count) = connections.get_mut(&self.ip) {
            *count -= 1;
            if *count == 0 {
                connections.remove(&self.ip);
            }
        }
    }
}

pub struct RateLimiter {
    tokens: f64,
    updated: Instant,
}

impl RateLimiter {
    pub fn new() -> Self {
        Self {
            tokens: 800.0,
            updated: Instant::now(),
        }
    }

    pub fn allow(&mut self) -> bool {
        let elapsed = self.updated.elapsed().as_secs_f64();
        self.updated = Instant::now();
        self.tokens = (self.tokens + elapsed * 400.0).min(800.0);
        if self.tokens < 1.0 {
            return false;
        }
        self.tokens -= 1.0;
        true
    }
}

fn is_game_socket(game: &str, path: &str) -> bool {
    match game {
        "1v1" | "smashkarts" => matches!(
            path.split('/').next(),
            Some("ns" | "master" | "game" | "remote")
        ),
        "fartnership" => path == "ws",
        "krillion" => krillion_code(path).is_some(),
        "basketbros" | "soccerbros" | "baseballbros" | "footballbros" | "hockeybros"
        | "wrestlebros" | "fightbros" | "ducklings" | "kartbros" | "bikebros" | "digdig" => {
            path == "play"
        }
        _ => false,
    }
}

fn krillion_code(path: &str) -> Option<&str> {
    let (code, suffix) = path.strip_prefix("rooms/")?.split_once('/')?;
    (suffix == "ws").then_some(code)
}

fn enabled(unit: &str) -> bool {
    std::env::var(unit).as_deref() != Ok("original")
}

pub(crate) fn request_ip(req: &Request) -> HeaderValue {
    req.extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map_or_else(
            || HeaderValue::from_static(""),
            |ConnectInfo(peer)| original::client_ip(*peer, req.headers()),
        )
}

pub async fn route(
    State(transport): State<Arc<Transport>>,
    mut req: Request,
    next: Next,
) -> Response {
    if !original::is_upgrade(req.headers())
        || !http_routes::game_path(req.uri()).is_some_and(|(game, path)| is_game_socket(game, path))
    {
        return next.run(req).await;
    }
    let ip = request_ip(&req);
    let Some(connection) = transport.accept(ip.clone()) else {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [(header::CONNECTION, "close")],
        )
            .into_response();
    };
    // A native route takes the same connection guard as a proxied socket, so
    // migrating handlers cannot raise the combined limit above 64 per IP.
    let (game, path) = http_routes::game_path(req.uri()).unwrap_or_default();
    enum SocketRoute {
        Ducklings(HeaderValue),
        Bros,
        Kart,
        Digdig(Arc<Digdig>, Option<String>),
        Fartnership(Arc<fartnership::Fartnership>),
        Krillion(Arc<Krillion>, String, Option<String>),
        Photon(Arc<photon::Photon>, Box<photon::Endpoint>),
    }
    let target = if game == "ducklings" && enabled("RUST_ANYTHING_UNIT_DUCKLINGS") {
        let agent = req
            .headers()
            .get(header::USER_AGENT)
            .filter(|agent| !agent.is_empty())
            .cloned()
            .unwrap_or_else(|| HeaderValue::from_static("Mozilla/5.0"));
        SocketRoute::Ducklings(agent)
    } else if BROS_GAMES.contains(&game) && enabled("RUST_ANYTHING_UNIT_BROS") {
        SocketRoute::Bros
    } else if KART_GAMES.contains(&game) && enabled("RUST_ANYTHING_UNIT_KART") {
        SocketRoute::Kart
    } else if game == "digdig"
        && let Some(digdig) = &transport.digdig
    {
        SocketRoute::Digdig(digdig.clone(), http_routes::query(req.uri(), "mode"))
    } else if game == "fartnership"
        && let Some(app) = &transport.fartnership
    {
        SocketRoute::Fartnership(app.clone())
    } else if game == "krillion"
        && let Some(krillion) = &transport.krillion
        && let Some(code) = krillion_code(path)
    {
        SocketRoute::Krillion(
            krillion.clone(),
            code.to_owned(),
            http_routes::query(req.uri(), "key"),
        )
    } else if let Some(photon) = &transport.photon
        && let Some(endpoint) = photon.endpoint(game, path, ip.to_str().unwrap_or_default(), &req)
    {
        if matches!(endpoint, photon::Endpoint::Rejected) {
            return StatusCode::NOT_FOUND.into_response();
        }
        SocketRoute::Photon(photon.clone(), Box::new(endpoint))
    } else {
        req.extensions_mut().insert(Arc::new(connection));
        return next.run(req).await;
    };
    let game = game.to_owned();
    let (mut parts, _) = req.into_parts();
    match WebSocketUpgrade::from_request_parts(&mut parts, &()).await {
        Ok(upgrade) => {
            let (upgrade, buffer, message_limit) = match target {
                SocketRoute::Photon(..) => (
                    upgrade.protocols([photon::SUBPROTOCOL]),
                    photon::WRITE_LIMIT,
                    MAX_MESSAGE_BYTES,
                ),
                SocketRoute::Fartnership(..) => {
                    (upgrade, fartnership::MAX_BUFFERED, fartnership::MAX_PAYLOAD)
                }
                _ => (upgrade, MAX_BUFFERED_BYTES, MAX_MESSAGE_BYTES),
            };
            upgrade
                .max_message_size(message_limit)
                .max_frame_size(message_limit)
                .max_write_buffer_size(buffer)
                .write_buffer_size(0)
                .on_upgrade(move |socket| async move {
                    let _connection = connection;
                    match target {
                        SocketRoute::Bros => transport.bros.serve(&game, socket).await,
                        SocketRoute::Kart => transport.kart.serve(&game, socket).await,
                        SocketRoute::Digdig(digdig, mode) => digdig.serve(mode, socket).await,
                        SocketRoute::Fartnership(app) => app.serve(socket).await,
                        SocketRoute::Ducklings(agent) => ducklings::serve(socket, agent).await,
                        SocketRoute::Krillion(krillion, code, key) => {
                            krillion
                                .serve(
                                    &code,
                                    key.as_deref(),
                                    ip.to_str().unwrap_or_default(),
                                    socket,
                                )
                                .await
                        }
                        SocketRoute::Photon(photon, endpoint) => {
                            photon.serve(*endpoint, socket).await
                        }
                    }
                })
        }
        Err(rejection) => rejection.into_response(),
    }
}
