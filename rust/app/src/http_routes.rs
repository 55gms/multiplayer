use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use axum::body::Body;
use axum::extract::{Extension, Request, State};
use axum::http::{Method, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::Response;
use serde_json::json;

use crate::transport::Transport;

const NOT_FOUND: &str = r#"{"error":"not found"}"#;
const NO_STORE: (&str, &str) = ("cache-control", "no-store");
const CORS: (&str, &str) = ("access-control-allow-origin", "*");
const DISCOVERY_HEADERS: [(&str, &str); 2] = [CORS, NO_STORE];
const DIGDIG_MODES: &[&str] = &["ffa", "teams", "tag", "br", "maze"];
pub const GAMES: &[&str] = &[
    "1v1",
    "basketbros",
    "soccerbros",
    "baseballbros",
    "footballbros",
    "hockeybros",
    "wrestlebros",
    "fightbros",
    "ducklings",
    "digdig",
    "smashkarts",
    "kartbros",
    "bikebros",
    "fartnership",
    "krillion",
];

#[derive(Default)]
pub struct Presence(Mutex<HashMap<Vec<u16>, (Instant, bool)>>);

impl Presence {
    fn update(&self, uri: &Uri) -> String {
        let id = query(uri, "id").unwrap_or_default();
        let id: Vec<_> = id.encode_utf16().take(64).collect();
        let playing_now = query(uri, "s").is_some_and(|s| s == "game");
        let mut entries = self.0.lock().unwrap_or_else(|failure| failure.into_inner());
        let now = Instant::now();
        if !id.is_empty() && (entries.len() < 50_000 || entries.contains_key(&id)) {
            entries.insert(id, (now, playing_now));
        }
        entries.retain(|_, (seen, _)| now.duration_since(*seen) <= Duration::from_secs(30));
        let playing = entries.values().filter(|(_, playing)| *playing).count();
        json!({ "online": entries.len().max(1), "playing": playing }).to_string()
    }
}

pub(crate) fn query(uri: &Uri, key: &str) -> Option<String> {
    url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes())
        .find_map(|(name, value)| (name == key).then(|| value.into_owned()))
}

fn answer(
    status: StatusCode,
    content_type: Option<&'static str>,
    headers: &[(&str, &str)],
    body: impl Into<Body>,
) -> Response {
    let mut response = Response::builder().status(status);
    if let Some(content_type) = content_type {
        response = response.header("content-type", content_type);
    }
    for (name, value) in headers {
        response = response.header(*name, *value);
    }
    // All status codes and header names and values are defined in this module.
    response.body(body.into()).expect("static response headers")
}

fn not_found(headers: &[(&str, &str)]) -> Response {
    answer(
        StatusCode::NOT_FOUND,
        Some("application/json"),
        headers,
        NOT_FOUND,
    )
}

fn ping(uri: &Uri, default_region: &str, success_body: &str, failure_body: &str) -> Response {
    let region = query(uri, "region").filter(|region| !region.is_empty());
    let (status, body) =
        if region.as_deref().unwrap_or(default_region).to_uppercase() == default_region {
            (StatusCode::OK, success_body)
        } else {
            (StatusCode::NOT_FOUND, failure_body)
        };
    answer(
        status,
        Some("text/plain"),
        &DISCOVERY_HEADERS,
        body.to_owned(),
    )
}

pub fn game_path(uri: &Uri) -> Option<(&str, &str)> {
    let path = uri.path().strip_prefix("/api/mp/")?;
    Some(path.split_once('/').unwrap_or((path, "")))
}

fn native_http(presence: &Presence, transport: &Transport, req: &Request) -> Option<Response> {
    let Some((game, rest)) = game_path(req.uri()) else {
        return Some(not_found(&[NO_STORE]));
    };
    let uri = req.uri();
    let response = match (game, rest) {
        ("health", _) => answer(
            StatusCode::OK,
            Some("application/json"),
            &[NO_STORE],
            json!({ "ok": true, "games": GAMES, "connections": transport.connection_count() })
                .to_string(),
        ),
        ("krillion", _) => return None,
        (
            "basketbros" | "soccerbros" | "baseballbros" | "footballbros" | "hockeybros"
            | "wrestlebros" | "fightbros",
            "ping",
        ) => ping(uri, "EA", "pong", "pong"),
        ("kartbros" | "bikebros", "ping") => ping(uri, "DA", "pong\n", ""),
        (
            "basketbros" | "soccerbros" | "baseballbros" | "footballbros" | "hockeybros"
            | "wrestlebros" | "fightbros" | "kartbros" | "bikebros",
            _,
        ) => answer(StatusCode::NOT_FOUND, Some("text/plain"), &[], ""),
        ("1v1" | "smashkarts", "ping") => {
            answer(StatusCode::OK, Some("text/plain"), &DISCOVERY_HEADERS, "")
        }
        ("1v1", "time")
            if matches!(*req.method(), Method::GET | Method::POST | Method::OPTIONS) =>
        {
            let body = if *req.method() == Method::OPTIONS {
                String::new()
            } else {
                json!(httpdate::fmt_http_date(SystemTime::now())).to_string()
            };
            answer(
                StatusCode::OK,
                Some("application/json; charset=utf-8"),
                &[CORS, ("access-control-allow-headers", "*"), NO_STORE],
                body,
            )
        }
        ("digdig", "servers") => {
            let mode = query(uri, "mode").filter(|mode| DIGDIG_MODES.contains(&mode.as_str()));
            let server = json!({ "id": mode.as_deref().unwrap_or("ffa"), "ipv4": "127.0.0.1", "ipv6": "::1" });
            answer(
                StatusCode::OK,
                Some("application/json"),
                &DISCOVERY_HEADERS,
                json!({ "servers": { "vultr-chicago": server } }).to_string(),
            )
        }
        ("digdig", "server") => {
            if let Some(id) = query(uri, "id").filter(|id| DIGDIG_MODES.contains(&id.as_str())) {
                answer(
                    StatusCode::OK,
                    Some("application/json"),
                    &DISCOVERY_HEADERS,
                    json!({ "id": id, "ipv4": "127.0.0.1", "ipv6": "::1" }).to_string(),
                )
            } else {
                answer(StatusCode::NOT_FOUND, None, &[CORS], "")
            }
        }
        ("digdig", _) => answer(StatusCode::NOT_FOUND, None, &[], ""),
        ("fartnership", "api/presence") if matches!(*req.method(), Method::GET | Method::HEAD) => {
            answer(
                StatusCode::OK,
                Some("application/json"),
                &DISCOVERY_HEADERS,
                presence.update(uri),
            )
        }
        ("fartnership" | "1v1" | "smashkarts", _) => not_found(&[]),
        _ => not_found(&[NO_STORE]),
    };
    Some(response)
}

pub async fn route(
    State(presence): State<Arc<Presence>>,
    Extension(transport): Extension<Arc<Transport>>,
    req: Request,
    next: Next,
) -> Response {
    if crate::original::is_upgrade(req.headers())
        || std::env::var("RUST_ANYTHING_UNIT_HTTP_ROUTES").as_deref() == Ok("original")
    {
        return next.run(req).await;
    }
    if let Some(("krillion", rest)) = game_path(req.uri())
        && let Some(krillion) = &transport.krillion
    {
        let rest = rest.to_owned();
        let ip = crate::transport::request_ip(&req);
        let is_head = *req.method() == Method::HEAD;
        let mut response = krillion
            .http(&rest, ip.to_str().unwrap_or_default(), req)
            .await;
        if is_head {
            *response.body_mut() = Body::empty();
        }
        return response;
    }
    if let Some(mut response) = native_http(&presence, &transport, &req) {
        if *req.method() == Method::HEAD {
            *response.body_mut() = Body::empty();
        }
        return response;
    }
    next.run(req).await
}
