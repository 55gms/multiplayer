//! 55GMS digdig accounts, including ordered retries for idempotent grants.

use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc::UnboundedSender};

use super::world::Life;

const QUEUE_MAX: usize = 2000;

#[derive(Clone, Default)]
pub struct Stats {
    pub kills: f64,
    pub dirt: f64,
    pub gold: f64,
    pub tags: f64,
    pub br_wins: f64,
    pub ores: u32,
}

impl Stats {
    fn from_value(body: &Value) -> Self {
        let nonzero = |key| number(&body[key]).filter(|n| !n.is_nan()).unwrap_or(0.0);
        Self {
            kills: nonzero("kills"),
            dirt: nonzero("dirt"),
            gold: nonzero("gold"),
            tags: nonzero("tags"),
            br_wins: nonzero("br_wins"),
            ores: nonzero("ores").trunc().rem_euclid(4_294_967_296.0) as u32,
        }
    }

    pub fn add_life(&mut self, life: &Life) {
        self.kills += f64::from(life.kills);
        self.dirt += f64::from(life.dirt);
        self.gold += f64::from(life.gold);
        self.tags += f64::from(life.tags);
        self.br_wins += f64::from(life.br_wins);
        self.ores |= life.ores;
    }
}

#[derive(Clone)]
pub struct Account {
    pub uuid: String,
    pub gold: f64,
    pub items: Vec<String>,
    pub achievements: Vec<String>,
    pub stats: Stats,
}

impl Account {
    fn from_value(body: &Value) -> Option<Self> {
        let list = |key| {
            body[key]
                .as_array()
                .into_iter()
                .flatten()
                .map(to_string)
                .collect()
        };
        Some(Self {
            uuid: body["uuid"].as_str()?.to_owned(),
            gold: number(&body["gold"]).filter(|n| !n.is_nan()).unwrap_or(0.0),
            items: list("items"),
            achievements: list("achievements"),
            stats: Stats::from_value(&body["stats"]),
        })
    }
}

fn to_string(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| {
                if item.is_null() {
                    String::new()
                } else {
                    to_string(item)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".to_owned(),
        _ => value.to_string(),
    }
}

fn fallback_string(value: Option<&Value>, fallback: &str) -> String {
    match value {
        None | Some(Value::Null | Value::Bool(false)) => fallback.to_owned(),
        Some(Value::String(text)) if text.is_empty() => fallback.to_owned(),
        Some(Value::Number(n)) if n.as_f64() == Some(0.0) => fallback.to_owned(),
        Some(value) => to_string(value),
    }
}

fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Null => Some(0.0),
        Value::Bool(value) => Some(if *value { 1.0 } else { 0.0 }),
        Value::Number(value) => value.as_f64(),
        Value::String(text) => parse_number(text),
        Value::Array(_) => parse_number(&to_string(value)),
        Value::Object(_) => None,
    }
}

fn parse_number(text: &str) -> Option<f64> {
    let text = text.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    if text.is_empty() {
        return Some(0.0);
    }
    for (lower, upper, radix) in [("0x", "0X", 16), ("0b", "0B", 2), ("0o", "0O", 8)] {
        if let Some(digits) = text
            .strip_prefix(lower)
            .or_else(|| text.strip_prefix(upper))
        {
            return u64::from_str_radix(digits, radix)
                .ok()
                .map(|number| number as f64);
        }
    }
    text.parse().ok()
}

pub enum Verification {
    Unavailable,
    Invalid,
    Account(Account),
}

#[derive(Clone)]
pub enum AccountUpdate {
    Gold { uuid: String, gold: f64 },
    Achievement(Account),
    Stats { uuid: String, stats: Stats },
}

#[derive(Clone, Copy)]
enum GrantKind {
    Gold,
    Achievement,
    Stats,
}

impl GrantKind {
    fn path(self) -> &'static str {
        match self {
            Self::Gold => "gold",
            Self::Achievement => "achievement",
            Self::Stats => "stats",
        }
    }
}

struct Grant {
    kind: GrantKind,
    uuid: String,
    source: String,
    body: Value,
}

#[derive(Default)]
struct Queue {
    pending: VecDeque<Grant>,
    waiting: HashMap<String, Vec<UnboundedSender<AccountUpdate>>>,
}

pub struct Accounts {
    endpoint: String,
    secret: String,
    http: reqwest::Client,
    queue: Mutex<Queue>,
    ready: Notify,
}

impl Accounts {
    pub fn new() -> Arc<Self> {
        let gms = std::env::var("GMS_INTERNAL_URL")
            .ok()
            .filter(|url| !url.is_empty())
            .unwrap_or_else(|| "http://127.0.0.1:8080".into());
        let accounts = Arc::new(Self {
            endpoint: format!("{}/api/digdig/internal/", gms.trim_end_matches('/')),
            secret: std::env::var("MP_SHARED_SECRET").unwrap_or_default(),
            http: reqwest::Client::new(),
            queue: Mutex::new(Queue::default()),
            ready: Notify::new(),
        });
        if accounts.enabled() {
            tokio::spawn(Arc::clone(&accounts).flush());
        }
        accounts
    }

    fn enabled(&self) -> bool {
        self.secret.encode_utf16().count() >= 16
    }

    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    async fn call(
        &self,
        path: &str,
        body: &Value,
        timeout: u64,
    ) -> Result<(StatusCode, Value), reqwest::Error> {
        let response = self
            .http
            .post(format!("{}{path}", self.endpoint))
            .header("x-mp-secret", &self.secret)
            .json(body)
            .timeout(Duration::from_millis(timeout))
            .send()
            .await?;
        let status = response.status();
        Ok((status, response.json().await.unwrap_or_else(|_| json!({}))))
    }

    pub async fn verify_token(&self, token: &str) -> Verification {
        if !self.enabled() {
            return Verification::Unavailable;
        }
        if token.is_empty() || token.encode_utf16().count() > 1000 {
            return Verification::Invalid;
        }
        match self.call("verify", &json!({ "token": token }), 3000).await {
            Ok((StatusCode::OK, body)) => {
                Account::from_value(&body).map_or(Verification::Unavailable, Verification::Account)
            }
            Ok((StatusCode::NOT_FOUND, _)) => Verification::Invalid,
            Ok(_) => Verification::Unavailable,
            Err(error) => {
                log(
                    "digdig_verify_failed",
                    json!({ "error": error.to_string() }),
                );
                Verification::Unavailable
            }
        }
    }

    pub async fn buy_skin(&self, uuid: &str, item: &str) -> Result<Account, String> {
        let unavailable = || "unavailable".to_owned();
        if !self.enabled() {
            return Err(unavailable());
        }
        match self
            .call("buy", &json!({ "uuid": uuid, "item": item }), 5000)
            .await
        {
            Ok((StatusCode::OK, body)) => Account::from_value(&body).ok_or_else(unavailable),
            Ok((status, body)) => Err(fallback_string(
                body.get("error"),
                &format!("HTTP {}", status.as_u16()),
            )),
            Err(error) => {
                log("digdig_buy_failed", json!({ "error": error.to_string() }));
                Err(unavailable())
            }
        }
    }

    fn enqueue(
        &self,
        kind: GrantKind,
        uuid: &str,
        source: &str,
        body: Value,
        updates: &UnboundedSender<AccountUpdate>,
    ) {
        if !self.enabled() {
            return;
        }
        let mut queue = self.queue();
        if let Some(waiters) = queue.waiting.get_mut(source) {
            if !waiters.iter().any(|waiter| waiter.same_channel(updates)) {
                waiters.push(updates.clone());
            }
            return;
        }
        // The active grant stays outside the pending queue while it is retried.
        // Overflow can evict unsent work without changing the active payload.
        if queue.waiting.len() >= QUEUE_MAX
            && let Some(dropped) = queue.pending.pop_front()
        {
            queue.waiting.remove(&dropped.source);
            log(
                "digdig_grant_dropped",
                json!({ "source": dropped.source, "reason": "queue_full" }),
            );
        }
        queue
            .waiting
            .insert(source.to_owned(), vec![updates.clone()]);
        queue.pending.push_back(Grant {
            kind,
            uuid: uuid.to_owned(),
            source: source.to_owned(),
            body,
        });
        self.ready.notify_one();
    }

    pub fn grant_gold(
        &self,
        uuid: &str,
        amount: u32,
        source: &str,
        updates: &UnboundedSender<AccountUpdate>,
    ) {
        if amount == 0 {
            return;
        }
        self.enqueue(
            GrantKind::Gold,
            uuid,
            source,
            json!({ "uuid": uuid, "amount": amount, "source": source }),
            updates,
        );
    }

    pub fn unlock_achievement(
        &self,
        uuid: &str,
        achievement: &str,
        updates: &UnboundedSender<AccountUpdate>,
    ) {
        let source = format!("achievement:{uuid}:{achievement}");
        self.enqueue(
            GrantKind::Achievement,
            uuid,
            &source,
            json!({ "uuid": uuid, "achievement": achievement }),
            updates,
        );
    }

    pub fn add_stats(
        &self,
        uuid: &str,
        life: &Life,
        source: &str,
        updates: &UnboundedSender<AccountUpdate>,
    ) {
        self.enqueue(
            GrantKind::Stats,
            uuid,
            source,
            json!({
                "uuid": uuid, "source": source, "stats": {
                    "kills": life.kills, "dirt": life.dirt, "gold": life.gold,
                    "tags": life.tags, "br_wins": life.br_wins, "ores": life.ores,
                },
            }),
            updates,
        );
    }

    async fn flush(self: Arc<Self>) {
        loop {
            let item = self.queue().pending.pop_front();
            let Some(item) = item else {
                self.ready.notified().await;
                continue;
            };
            let mut backoff = 1000;
            let path = item.kind.path();
            let value = loop {
                let retry = match self.call(path, &item.body, 10_000).await {
                    Ok((status, _))
                        if status.is_server_error() || status == StatusCode::FORBIDDEN =>
                    {
                        format!("HTTP {}", status.as_u16())
                    }
                    Ok((StatusCode::OK, body)) => break Some(body),
                    Ok((status, body)) => {
                        log(
                            "digdig_grant_refused",
                            json!({
                                "path": path, "source": item.source, "status": status.as_u16(),
                                "error": fallback_string(body.get("error"), ""),
                            }),
                        );
                        break None;
                    }
                    Err(error) => error.to_string(),
                };
                log(
                    "digdig_grant_failed",
                    json!({ "path": path, "source": item.source, "error": retry, "retryMs": backoff }),
                );
                tokio::time::sleep(Duration::from_millis(backoff)).await;
                backoff = (backoff * 2).min(60_000);
            };
            let waiters = self.queue().waiting.remove(&item.source);
            if let (Some(value), Some(waiters)) = (value, waiters) {
                let update = match item.kind {
                    GrantKind::Gold => value
                        .get("gold")
                        .and_then(number)
                        .filter(|gold| gold.is_finite())
                        .map(|gold| AccountUpdate::Gold {
                            uuid: item.uuid,
                            gold,
                        }),
                    GrantKind::Achievement => {
                        Account::from_value(&value).map(AccountUpdate::Achievement)
                    }
                    GrantKind::Stats => {
                        value
                            .get("stats")
                            .filter(|body| !body.is_null())
                            .map(|body| AccountUpdate::Stats {
                                uuid: item.uuid,
                                stats: Stats::from_value(body),
                            })
                    }
                };
                if let Some(update) = update {
                    for waiter in waiters {
                        let _ = waiter.send(update.clone());
                    }
                }
            }
        }
    }
}

fn log(event: &str, mut fields: Value) {
    fields["event"] = event.into();
    println!("{fields}");
}
