use std::{
    collections::{HashMap, VecDeque},
    sync::Mutex,
    time::{Duration, Instant},
};

use reqwest::StatusCode;
use serde_json::{Value, json};

use super::{js_string, lock, utf16_slice};

#[derive(Clone)]
pub struct Account {
    pub uuid: String,
    pub handle: String,
    pub rating: f64,
}

#[derive(Clone)]
pub enum Identity {
    Guest,
    Expired,
    Account(Account),
}

#[derive(Default)]
struct AccountCache {
    values: HashMap<String, (Identity, Instant)>,
    order: VecDeque<String>,
}

pub struct Accounts {
    endpoint: String,
    secret: String,
    client: reqwest::Client,
    cache: Mutex<AccountCache>,
}

impl Accounts {
    pub fn new() -> Self {
        let base = std::env::var("GMS_INTERNAL_URL")
            .ok()
            .filter(|base| !base.is_empty())
            .unwrap_or_else(|| "http://127.0.0.1:8080".into());
        Self {
            endpoint: format!("{}/api/krillion/internal/", base.trim_end_matches('/')),
            secret: std::env::var("MP_SHARED_SECRET").unwrap_or_default(),
            client: reqwest::Client::new(),
            cache: Mutex::new(AccountCache::default()),
        }
    }

    pub fn enabled(&self) -> bool {
        self.secret.encode_utf16().count() >= 16
    }

    pub fn sweep_cache(&self) {
        let mut cache = lock(&self.cache);
        let now = Instant::now();
        while cache
            .order
            .front()
            .is_some_and(|key| cache.values.get(key).is_none_or(|(_, until)| *until <= now))
        {
            if let Some(expired) = cache.order.pop_front() {
                cache.values.remove(&expired);
            }
        }
    }

    async fn call(
        &self,
        path: &str,
        query: Option<(&str, &str)>,
        body: Option<&Value>,
        timeout_ms: u64,
    ) -> Result<(StatusCode, Value), reqwest::Error> {
        let url = format!("{}{path}", self.endpoint);
        let request = if let Some(body) = body {
            self.client.post(url).json(body)
        } else {
            self.client.get(url)
        };
        let request = if let Some(query) = query {
            request.query(&[query])
        } else {
            request
        };
        let response = request
            .timeout(Duration::from_millis(timeout_ms))
            .header("content-type", "application/json")
            .header("x-mp-secret", &self.secret)
            .send()
            .await?;
        let status = response.status();
        Ok((status, response.json().await.unwrap_or_else(|_| json!({}))))
    }

    pub async fn identify(&self, token: &Value) -> Identity {
        let Some(token) = token.as_str() else {
            return Identity::Guest;
        };
        if token.is_empty()
            || token == "guest"
            || token.encode_utf16().count() > 1000
            || !self.enabled()
        {
            return Identity::Guest;
        }
        if let Some((identity, until)) = lock(&self.cache).values.get(token)
            && *until > Instant::now()
        {
            return identity.clone();
        }
        let identity = match self
            .call("verify", None, Some(&json!({ "token": token })), 2000)
            .await
        {
            Ok((StatusCode::NOT_FOUND, _)) => Identity::Expired,
            Ok((StatusCode::OK, response)) if response["uuid"].is_string() => {
                let rating = response["rating"]
                    .as_f64()
                    .or_else(|| {
                        response["rating"]
                            .as_str()
                            .and_then(|rating| rating.parse().ok())
                    })
                    .filter(|rating| rating.is_finite() && *rating != 0.0)
                    .unwrap_or(1200.0);
                Identity::Account(Account {
                    uuid: js_string(&response["uuid"]),
                    handle: if response["handle"].is_null() {
                        String::new()
                    } else {
                        utf16_slice(&js_string(&response["handle"]), 16)
                    },
                    rating,
                })
            }
            _ => return Identity::Guest,
        };
        let mut cache = lock(&self.cache);
        cache.order.retain(|key| key != token);
        cache.order.push_back(token.to_owned());
        cache.values.insert(
            token.to_owned(),
            (identity.clone(), Instant::now() + Duration::from_secs(60)),
        );
        if cache.values.len() > 10_000
            && let Some(expired) = cache.order.pop_front()
        {
            cache.values.remove(&expired);
        }
        identity
    }

    pub async fn rating(&self, uuid: &str) -> Value {
        match self
            .call("rating", None, Some(&json!({ "uuid": uuid })), 2000)
            .await
        {
            Ok((StatusCode::OK, body)) if body["rating"].is_number() => body,
            _ => Value::Null,
        }
    }

    pub async fn pool(&self, version: Option<&str>) -> Option<Value> {
        match self
            .call("pool", version.map(|v| ("version", v)), None, 60_000)
            .await
        {
            Ok((StatusCode::OK, body)) => Some(body),
            _ => None,
        }
    }

    pub async fn post_result(&self, result: &Value) -> Result<(StatusCode, Value), ()> {
        let (status, body) = self
            .call("game", None, Some(result), 10_000)
            .await
            .map_err(|_| ())?;
        if status.is_server_error() || status == StatusCode::FORBIDDEN {
            Err(())
        } else {
            Ok((status, body))
        }
    }
}
