mod accounts;
mod pool;
mod room;

use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use axum::{
    body::{Body, to_bytes},
    extract::{
        Request,
        ws::{CloseFrame, Message, WebSocket},
    },
    http::{Method, StatusCode, Uri},
    response::Response,
};
use rand::Rng;
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc};

use self::{
    accounts::{Account, Accounts, Identity},
    pool::Pool,
    room::{Phase, Queue, Room, diff_views, normalize_name},
};
use crate::transport::RateLimiter;

const ROOM_CODE_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ";
const SEND_LIMIT: usize = 512 * 1024;
const SWEEP: Duration = Duration::from_secs(5);
const HEARTBEAT: Duration = Duration::from_secs(20);
const MAX_BODY: usize = 16 * 1024;
const RESULT_QUEUE_CAP: usize = 500;
const PAGE_SIZE: usize = 50;

struct PartyError {
    status: u16,
    message: String,
    extra: Value,
}

type PartyResult<T> = Result<T, PartyError>;

impl PartyError {
    fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            extra: json!({}),
        }
    }

    fn bad(message: impl Into<String>) -> Self {
        Self::new(400, message)
    }

    fn details(mut self, fields: Value) -> Self {
        self.extra = fields;
        self
    }

    fn response(self) -> Response {
        let mut body = json!({ "ok": false, "error": self.message });
        extend(&mut body, self.extra);
        response(self.status, body)
    }
}

fn extend(result: &mut Value, source: Value) {
    if let (Some(target), Value::Object(fields)) = (result.as_object_mut(), source) {
        target.extend(fields);
    }
}

fn response(status: u16, body: Value) -> Response {
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .header("cache-control", "no-store")
        .header("access-control-allow-origin", "*")
        .body(Body::from(body.to_string()))
        .expect("static headers and valid status")
}

fn preflight() -> Response {
    Response::builder()
        .status(StatusCode::NO_CONTENT)
        .header("access-control-allow-origin", "*")
        .header("access-control-allow-methods", "GET, POST")
        .header("access-control-allow-headers", "content-type")
        .header("access-control-max-age", "86400")
        .body(Body::empty())
        .expect("static headers")
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn utf16_slice(value: &str, max_units: usize) -> String {
    let mut units = 0;
    let end = value
        .char_indices()
        .find_map(|(i, c)| {
            units += c.len_utf16();
            (units > max_units).then_some(i)
        })
        .unwrap_or(value.len());
    value[..end].to_owned()
}

fn js_string(value: &Value) -> String {
    match value {
        Value::String(value) => value.clone(),
        Value::Object(_) => "[object Object]".to_owned(),
        Value::Array(values) => values
            .iter()
            .map(|item| {
                if item.is_null() {
                    String::new()
                } else {
                    js_string(item)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        _ => value.to_string(),
    }
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64() != Some(0.0),
        Value::String(value) => !value.is_empty(),
        _ => true,
    }
}

fn query(uri: &Uri, name: &str) -> Option<String> {
    url::form_urlencoded::parse(uri.query()?.as_bytes())
        .find_map(|(key, value)| (key == name).then(|| value.into_owned()))
}

fn cursor(uri: &Uri) -> usize {
    let value = query(uri, "cursor").unwrap_or_default();
    let digits = value
        .trim_start_matches(pool::is_js_space)
        .trim_start_matches('+')
        .split(|character: char| !character.is_ascii_digit())
        .next()
        .unwrap_or_default();
    if digits.is_empty() {
        0
    } else {
        digits.parse().unwrap_or(usize::MAX)
    }
}

fn log(event: &str, fields: Value) {
    let mut entry = json!({ "at": now(), "event": event });
    extend(&mut entry, fields);
    println!("{entry}");
}

#[derive(Clone)]
struct SocketTx {
    id: u64,
    tx: mpsc::UnboundedSender<SocketEvent>,
    bytes: Arc<AtomicUsize>,
    saturated: Arc<Notify>,
}

enum SocketEvent {
    Text(BufferedText),
    Close(u16, &'static str, Duration),
}

struct BufferedText {
    text: Arc<str>,
    bytes: Arc<AtomicUsize>,
}

impl Drop for BufferedText {
    fn drop(&mut self) {
        self.bytes.fetch_sub(self.text.len(), Ordering::Relaxed);
    }
}

impl SocketTx {
    fn text(&self, message: Arc<str>) {
        if self.bytes.fetch_add(message.len(), Ordering::Relaxed) > SEND_LIMIT {
            self.bytes.fetch_sub(message.len(), Ordering::Relaxed);
            self.saturated.notify_one();
            return;
        }
        let _ = self.tx.send(SocketEvent::Text(BufferedText {
            text: message,
            bytes: Arc::clone(&self.bytes),
        }));
    }

    fn send(&self, message: Value) {
        self.text(message.to_string().into());
    }

    fn removed(&self, message: &str) {
        self.send(json!({ "t": "removed", "message": message }));
        let _ = self
            .tx
            .send(SocketEvent::Close(4403, "removed", Duration::ZERO));
    }

    fn left(&self) {
        let _ = self
            .tx
            .send(SocketEvent::Close(1000, "left", Duration::from_millis(250)));
    }

    fn gone(&self) {
        self.send(json!({ "t": "gone" }));
        let _ = self
            .tx
            .send(SocketEvent::Close(4410, "gone", Duration::ZERO));
    }
}

struct SeatBucket {
    tokens: f64,
    touched: Instant,
}

#[derive(Default)]
struct State {
    rooms: Vec<(u64, Room)>,
    serial: u64,
    pool: Pool,
    seat_limits: HashMap<String, SeatBucket>,
    act_limits: HashMap<String, RateLimiter>,
    results: VecDeque<(u64, Value)>,
    sending: bool,
}

impl State {
    fn room(&self, code: &str) -> Option<usize> {
        self.rooms
            .iter()
            .position(|(_, r)| r.code == code && !r.closed)
    }

    fn seat_of(&self, account: Option<&Account>) -> Option<(usize, usize)> {
        let uuid = account?.uuid.as_str();
        self.rooms
            .iter()
            .enumerate()
            .filter(|(_, (_, room))| !room.closed)
            .find_map(|(room, (_, r))| {
                r.players
                    .iter()
                    .position(|p| !p.left && p.uuid() == Some(uuid))
                    .map(|p| (room, p))
            })
    }

    fn check_elsewhere(
        &mut self,
        account: Option<&Account>,
        replace: bool,
        code: Option<&str>,
    ) -> PartyResult<()> {
        let Some((i, p)) = self.seat_of(account) else {
            return Ok(());
        };
        let room = &mut self.rooms[i].1;
        if Some(room.code.as_str()) == code {
            return Ok(());
        }
        if replace {
            room.drop_player(p, None, false);
            Ok(())
        } else {
            Err(
                PartyError::new(409, format!("You're already in room {}.", room.code))
                    .details(json!({ "code": "seated-elsewhere", "room": room.code })),
            )
        }
    }

    fn create_room(
        &mut self,
        private: bool,
        queue: Option<Queue>,
        rated: bool,
    ) -> PartyResult<usize> {
        if self.rooms.iter().filter(|(_, room)| !room.closed).count() >= 3000 {
            return Err(PartyError::new(
                503,
                "The party is full right now. Try again soon.",
            ));
        }
        if self.pool.prompts.is_empty() {
            return Err(PartyError::new(
                503,
                "Puffer Party is warming up. Try again in a minute.",
            ));
        }
        let mut rng = rand::rng();
        for _ in 0..50 {
            let code: String = (0..4)
                .map(|_| ROOM_CODE_ALPHABET[rng.random_range(0..ROOM_CODE_ALPHABET.len())] as char)
                .collect();
            if self.room(&code).is_some() {
                continue;
            }
            self.serial += 1;
            let index = self.rooms.len();
            self.rooms
                .push((self.serial, Room::new(code, private, queue, rated)));
            return Ok(index);
        }
        Err(PartyError::new(503, "No room codes are free. Try again."))
    }

    fn allow(&mut self, ip: &str, light: bool) -> bool {
        if light {
            return self
                .act_limits
                .entry(ip.to_owned())
                .or_insert_with(RateLimiter::new)
                .allow();
        }
        let now = Instant::now();
        let bucket = self.seat_limits.entry(ip.to_owned()).or_insert(SeatBucket {
            tokens: 40.0,
            touched: now,
        });
        bucket.tokens =
            (bucket.tokens + now.duration_since(bucket.touched).as_secs_f64() / 2.0).min(40.0);
        bucket.touched = now;
        if bucket.tokens < 1.0 {
            false
        } else {
            bucket.tokens -= 1.0;
            true
        }
    }

    fn sweep(&mut self, time: u64) {
        for (_, room) in &mut self.rooms {
            room.sweep(time);
        }
        self.seat_limits
            .retain(|_, bucket| bucket.touched.elapsed() <= Duration::from_secs(120));
        if self.act_limits.len() > 5000 {
            self.act_limits.clear();
        }
    }

    fn dispatch_changes(&mut self) {
        for (serial, room) in &mut self.rooms {
            if let Some(data) = room.completed.take() {
                if self.results.len() + usize::from(self.sending) >= RESULT_QUEUE_CAP
                    && let Some((_, evicted)) = self.results.pop_front()
                {
                    log(
                        "krillion_game_dropped",
                        json!({ "gameId": evicted["gameId"] }),
                    );
                }
                self.results.push_back((*serial, data));
            }
            if !room.closed
                && room
                    .last_view
                    .as_ref()
                    .and_then(|v| v["version"].as_u64())
                    .is_some_and(|v| v != room.version())
            {
                snapshot(room);
            }
        }
        self.rooms.retain(|(_, room)| !room.closed);
    }
}

fn snapshot(room: &mut Room) -> &Value {
    if room.last_view.as_ref().and_then(|v| v["version"].as_u64()) != Some(room.version()) {
        let view = room.view();
        let message = room.last_view.as_ref().map_or_else(
            || json!({ "t": "snap", "room": view }),
            |previous| json!({ "t": "patch", "patch": diff_views(previous, &view) }),
        );
        let text: Arc<str> = message.to_string().into();
        for socket in room.players.iter().flat_map(|p| &p.sockets) {
            socket.text(Arc::clone(&text));
        }
        room.last_view = Some(view);
    }
    room.last_view
        .as_ref()
        .expect("snapshot initializes last_view")
}

fn name_for(body: &Value, account: Option<&Account>) -> PartyResult<String> {
    account
        .and_then(|a| normalize_name(&Value::String(a.handle.clone())))
        .or_else(|| normalize_name(&body["name"]))
        .ok_or_else(|| PartyError::bad("2 to 16 letters, numbers or spaces"))
}

fn seat_in(
    room: &mut Room,
    body: &Value,
    account: Option<Account>,
    ip: &str,
) -> PartyResult<Value> {
    if room.banned(account.as_ref(), ip) {
        return Err(PartyError::new(403, "You can't join this room."));
    }
    if room.rated && account.is_none() {
        return Err(sign_in());
    }
    room.add_player(name_for(body, account.as_ref())?, body, account, ip)
}

fn no_room() -> PartyError {
    PartyError::new(404, "No room here.")
}
fn sign_in() -> PartyError {
    PartyError::new(403, "Sign in to 55GMS to play rated games.")
}

pub struct Krillion {
    accounts: Accounts,
    state: Mutex<State>,
    timers_changed: Notify,
    results_ready: Notify,
    next_socket: AtomicU64,
}

impl Krillion {
    pub fn new() -> Arc<Self> {
        let app = Arc::new(Self {
            accounts: Accounts::new(),
            state: Mutex::new(State::default()),
            timers_changed: Notify::new(),
            results_ready: Notify::new(),
            next_socket: AtomicU64::new(1),
        });
        tokio::spawn(Arc::clone(&app).maintain());
        if app.accounts.enabled() {
            tokio::spawn(Arc::clone(&app).refresh_pool());
            tokio::spawn(Arc::clone(&app).deliver_results());
        } else {
            log(
                "krillion_pool_off",
                json!({ "reason": "MP_SHARED_SECRET is not set" }),
            );
        }
        app
    }

    pub fn stats(&self) -> Value {
        let state = lock(&self.state);
        json!({
            "rooms": state.rooms.len(),
            "players": state.rooms.iter().flat_map(|(_, room)| &room.players).filter(|p| !p.left).count(),
            "sockets": state.rooms.iter().flat_map(|(_, room)| &room.players).map(|p| p.sockets.len()).sum::<usize>(),
            "categories": state.pool.prompts.len(),
        })
    }

    async fn refresh_pool(self: Arc<Self>) {
        loop {
            let version = lock(&self.state).pool.version.clone();
            let body = self.accounts.pool(version.as_deref()).await;
            let next = {
                let mut state = lock(&self.state);
                if body.is_some_and(|body| state.pool.update(&body)) {
                    if state.pool.version != version {
                        log(
                            "krillion_pool",
                            json!({ "prompts": state.pool.prompts.len(), "version": state.pool.version }),
                        );
                    }
                } else {
                    log(
                        "krillion_pool_failed",
                        json!({ "error": "no usable pool response" }),
                    );
                }
                if state.pool.prompts.is_empty() {
                    Duration::from_secs(30)
                } else {
                    Duration::from_secs(30 * 60)
                }
            };
            tokio::time::sleep(next).await;
        }
    }

    async fn deliver_results(self: Arc<Self>) {
        let mut backoff = Duration::from_secs(1);
        loop {
            let item = {
                let mut state = lock(&self.state);
                let item = state.results.pop_front();
                state.sending = item.is_some();
                item
            };
            let Some((serial, result)) = item else {
                self.results_ready.notified().await;
                continue;
            };
            loop {
                match self.accounts.post_result(&result).await {
                    Ok((status, body)) => {
                        log(
                            "krillion_game_posted",
                            json!({ "gameId": result["gameId"], "status": status.as_u16() }),
                        );
                        let mut state = lock(&self.state);
                        state.sending = false;
                        if status == StatusCode::OK
                            && let Some((_, room)) =
                                state.rooms.iter_mut().find(|(id, _)| *id == serial)
                        {
                            room.apply_ratings(&body["players"]);
                            state.dispatch_changes();
                        }
                        backoff = Duration::from_secs(1);
                        break;
                    }
                    Err(()) => {
                        log(
                            "krillion_game_post_failed",
                            json!({ "gameId": result["gameId"], "retryMs": backoff.as_millis() as u64 }),
                        );
                        tokio::time::sleep(backoff).await;
                        backoff = (backoff * 2).min(Duration::from_secs(60));
                    }
                }
            }
        }
    }

    fn changed(&self, state: &mut State) {
        state.dispatch_changes();
        self.timers_changed.notify_one();
        if !state.results.is_empty() {
            self.results_ready.notify_one();
        }
    }

    async fn maintain(self: Arc<Self>) {
        let mut next_sweep = Instant::now() + SWEEP;
        loop {
            let time = now();
            let at = {
                let mut state = lock(&self.state);
                let State { rooms, pool, .. } = &mut *state;
                for (_, room) in rooms {
                    room.tick(pool, time);
                }
                if next_sweep <= Instant::now() {
                    state.sweep(time);
                    self.accounts.sweep_cache();
                    next_sweep = Instant::now() + SWEEP;
                }
                state.dispatch_changes();
                if !state.results.is_empty() {
                    self.results_ready.notify_one();
                }
                state
                    .rooms
                    .iter()
                    .filter_map(|(_, room)| room.deadline())
                    .min()
            };
            let wait = next_sweep
                .saturating_duration_since(Instant::now())
                .min(at.map_or(SWEEP, |at| Duration::from_millis(at.saturating_sub(now()))));
            tokio::select! {
                _ = self.timers_changed.notified() => {},
                _ = tokio::time::sleep(wait) => {},
            }
        }
    }

    async fn identify(&self, body: &Value) -> PartyResult<Option<Account>> {
        match self.accounts.identify(&body["guestToken"]).await {
            Identity::Account(account) => Ok(Some(account)),
            Identity::Guest => Ok(None),
            Identity::Expired => Err(PartyError::new(401, "Your sign-in ran out. Reconnecting…")
                .details(json!({ "code": "guest-token" }))),
        }
    }

    fn quick_play(
        &self,
        state: &mut State,
        body: &Value,
        account: Option<Account>,
        ip: &str,
    ) -> PartyResult<Value> {
        let queue = Queue::parse(&js_string(&body["size"]));
        let rated = body["rated"].as_bool() == Some(true);
        if rated && !self.accounts.enabled() {
            return Err(PartyError::new(503, "Rated games are off right now."));
        }
        if rated && account.is_none() {
            return Err(sign_in());
        }
        let from_code = body["from"].as_str().or_else(|| body["moveFrom"].as_str());
        let from = from_code.and_then(|code| state.room(code));
        let from_player = from.and_then(|i| {
            state.rooms[i]
                .1
                .by_key(body["fromKey"].as_str())
                .map(|p| (i, p))
        });
        let rating = account.as_ref().map_or(1200.0, |account| account.rating);
        let mut open: Vec<_> = state
            .rooms
            .iter()
            .enumerate()
            .filter(|(i, (_, room))| {
                Some(*i) != from
                    && !room.closed
                    && room.queue == Some(queue)
                    && room.rated == rated
                    && room.phase == Phase::Lobby
                    && room.has_room()
                    && !room.banned(account.as_ref(), ip)
            })
            .map(|(i, _)| i)
            .collect();
        if truthy(&body["from"]) {
            let here = from.map_or(0, |i| state.rooms[i].1.ready());
            open.retain(|i| {
                let room = &state.rooms[*i].1;
                room.ready() > here
                    || (room.ready() == here
                        && from_code.is_some_and(|code| room.code.as_str() < code))
            });
            open.sort_by_key(|i| std::cmp::Reverse(state.rooms[*i].1.ready()));
            let (Some(&destination), Some((from, player))) = (open.first(), from_player) else {
                return Ok(json!({ "stay": true }));
            };
            if state.rooms[from].1.players[player].uuid()
                != account.as_ref().map(|a| a.uuid.as_str())
                || state
                    .seat_of(account.as_ref())
                    .is_some_and(|seat| seat != (from, player))
            {
                return Ok(json!({ "stay": true }));
            }
            let mut seat = seat_in(&mut state.rooms[destination].1, body, account, ip)?;
            state.rooms[from].1.drop_player(player, None, true);
            seat["quickPlay"] = "joined".into();
            return Ok(seat);
        }
        if let Some((from, player)) = from_player {
            state.rooms[from].1.drop_player(player, None, true);
        }
        state.check_elsewhere(
            account.as_ref(),
            body["replace"].as_bool() == Some(true),
            None,
        )?;
        name_for(body, account.as_ref())?;
        if rated {
            open.sort_by(|a, b| {
                (state.rooms[*a].1.average_rating() - rating)
                    .abs()
                    .total_cmp(&(state.rooms[*b].1.average_rating() - rating).abs())
            });
        } else {
            open.sort_by_key(|i| std::cmp::Reverse(state.rooms[*i].1.ready()));
        }
        let candidate = open.into_iter().find(|i| {
            let room = &state.rooms[*i].1;
            !room.closed
                && (!rated
                    || (room.average_rating() - rating).abs()
                        <= 150.0 + now().saturating_sub(room.lobby_since) as f64 / 200.0)
        });
        let (index, operation) = match candidate {
            Some(i) => (i, "joined"),
            None => (state.create_room(false, Some(queue), rated)?, "created"),
        };
        let mut seat = seat_in(&mut state.rooms[index].1, body, account, ip)?;
        seat["quickPlay"] = operation.into();
        Ok(seat)
    }

    fn get(&self, rest: &str, uri: &Uri) -> Response {
        match rest {
            "rooms" => {
                let state = lock(&self.state);
                let cursor = cursor(uri);
                let mut open: Vec<_> = state
                    .rooms
                    .iter()
                    .map(|(_, r)| r)
                    .filter(|r| !r.closed && !r.private() && r.seated() > 0)
                    .collect();
                open.sort_by_key(|r| std::cmp::Reverse((r.phase == Phase::Lobby, r.seated())));
                let next = cursor
                    .checked_add(PAGE_SIZE)
                    .filter(|next| *next < open.len())
                    .map(|next| next.to_string());
                let rooms: Vec<_> = open
                    .into_iter()
                    .skip(cursor)
                    .take(PAGE_SIZE)
                    .map(Room::listing)
                    .collect();
                response(200, json!({ "rooms": rooms, "nextCursor": next }))
            }
            "activity" => {
                let state = lock(&self.state);
                let players = state
                    .rooms
                    .iter()
                    .flat_map(|(_, r)| &r.players)
                    .filter(|p| p.connected && !p.left)
                    .count();
                response(200, json!({ "players": players }))
            }
            _ => response(404, json!({ "error": "Not found." })),
        }
    }

    pub async fn http(&self, rest: &str, ip: &str, request: Request) -> Response {
        match *request.method() {
            Method::OPTIONS => return preflight(),
            Method::GET => return self.get(rest, request.uri()),
            Method::POST => {}
            _ => {
                let head = request.method() == Method::HEAD;
                let mut response = response(405, json!({ "error": "Method not allowed." }));
                if head {
                    *response.body_mut() = Body::empty();
                }
                return response;
            }
        }
        let Ok(bytes) = to_bytes(request.into_body(), MAX_BODY).await else {
            return PartyError::new(413, "Too much data.").response();
        };
        let body = if bytes.is_empty() {
            json!({})
        } else {
            match serde_json::from_str::<Value>(&String::from_utf8_lossy(&bytes)) {
                Ok(body) if body.is_object() => body,
                _ => return PartyError::bad("Bad request.").response(),
            }
        };
        let parts: Vec<_> = rest.split('/').filter(|part| !part.is_empty()).collect();
        let is_act = matches!(parts.as_slice(), ["rooms", _, "act"]);
        if !lock(&self.state).allow(ip, is_act || rest == "rating") {
            return PartyError::new(429, "Too many tries. Wait a moment.").response();
        }
        if rest == "rating" {
            return if let Identity::Account(account) =
                self.accounts.identify(&body["guestToken"]).await
            {
                response(
                    200,
                    json!({ "rating": self.accounts.rating(&account.uuid).await, "account": true, "merged": 0 }),
                )
            } else {
                response(
                    200,
                    json!({ "rating": null, "account": false, "merged": 0 }),
                )
            };
        }
        let operation = match (rest, parts.as_slice()) {
            ("rooms", _) => Operation::Create,
            ("quick-play", _) => Operation::QuickPlay,
            (_, ["rooms", code, "join"]) => Operation::Join(code.to_uppercase()),
            (_, ["rooms", code, "act"]) => Operation::Act(code.to_uppercase()),
            _ => return response(404, json!({ "error": "Not found." })),
        };
        let account = if matches!(operation, Operation::Act(_)) {
            None
        } else {
            match self.identify(&body).await {
                Ok(account) => account,
                Err(error) => return error.response(),
            }
        };
        let mut state = lock(&self.state);
        let result = self.operation(&mut state, operation, body, account, ip);
        self.changed(&mut state);
        match result {
            Ok(out) => response(200, out),
            Err(error) => error.response(),
        }
    }

    fn operation(
        &self,
        state: &mut State,
        operation: Operation,
        body: Value,
        account: Option<Account>,
        ip: &str,
    ) -> PartyResult<Value> {
        let replace = body["replace"].as_bool() == Some(true);
        match operation {
            Operation::Create => {
                name_for(&body, account.as_ref())?;
                state.check_elsewhere(account.as_ref(), replace, None)?;
                let index =
                    state.create_room(body["isPrivate"].as_bool() == Some(true), None, false)?;
                seat_in(&mut state.rooms[index].1, &body, account, ip)
            }
            Operation::Join(code) => {
                let index = state.room(&code).ok_or_else(no_room)?;
                if let Some(p) = state.rooms[index].1.by_key(body["playerKey"].as_str()) {
                    return Ok(state.rooms[index].1.seat(p));
                }
                name_for(&body, account.as_ref())?;
                state.check_elsewhere(account.as_ref(), replace, Some(&code))?;
                let room = &mut state.rooms[index].1;
                if let Some(account) = &account
                    && let Some(p) = room
                        .players
                        .iter()
                        .position(|p| !p.left && p.uuid() == Some(&account.uuid))
                {
                    return Ok(room.seat(p));
                }
                seat_in(room, &body, account, ip)
            }
            Operation::Act(code) => {
                let index = state.room(&code).ok_or_else(no_room)?;
                let room = &mut state.rooms[index].1;
                let player = room
                    .by_key(body["playerKey"].as_str())
                    .ok_or_else(|| PartyError::new(403, "You are not in this room."))?;
                let mut reply = json!({ "ok": true });
                extend(&mut reply, room.act(&state.pool, player, &body["action"])?);
                if !room.closed {
                    reply["room"] = snapshot(room).clone();
                }
                Ok(reply)
            }
            Operation::QuickPlay => self.quick_play(state, &body, account, ip),
        }
    }

    pub async fn serve(&self, code: &str, key: Option<&str>, ip: &str, mut socket: WebSocket) {
        let code = code.to_uppercase();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let sender = SocketTx {
            id: self.next_socket.fetch_add(1, Ordering::Relaxed),
            tx,
            bytes: Arc::new(AtomicUsize::new(0)),
            saturated: Arc::new(Notify::new()),
        };
        let connection = self.connect(&code, key, &sender);
        let (serial, player) = match connection {
            Ok(result) => result,
            Err((code, reason)) => {
                close_socket(&mut socket, code, reason).await;
                return;
            }
        };
        let mut rate = RateLimiter::new();
        let mut heart =
            tokio::time::interval_at(tokio::time::Instant::now() + HEARTBEAT, HEARTBEAT);
        heart.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut alive = true;
        let mut close = None;
        loop {
            let deadline = close.map(|(at, _, _)| at);
            tokio::select! {
                _ = sender.saturated.notified() => break,
                timer = close_timer(deadline) => if timer {
                    if let Some((_, code, reason)) = close { close_socket(&mut socket, code, reason).await; }
                    break;
                },
                queued = rx.recv() => match queued {
                    Some(SocketEvent::Text(text)) => {
                        if !matches!(tokio::time::timeout(HEARTBEAT, socket.send(Message::Text(text.text.as_ref().into()))).await, Ok(Ok(()))) {
                            break;
                        }
                    }
                    Some(SocketEvent::Close(code, reason, delay)) if delay.is_zero() => {
                        close_socket(&mut socket, code, reason).await;
                        break;
                    }
                    Some(SocketEvent::Close(code, reason, delay)) => close = Some((tokio::time::Instant::now() + delay, code, reason)),
                    None => break,
                },
                _ = heart.tick() => {
                    if !alive { break; }
                    alive = false;
                    if !matches!(tokio::time::timeout(HEARTBEAT, socket.send(Message::Ping(Default::default()))).await, Ok(Ok(()))) { break; }
                }
                inbound = socket.recv() => match inbound {
                    Some(Ok(Message::Text(text))) => {
                        if close.is_some() { continue; }
                        if !rate.allow() { break; }
                        self.socket_message(serial, &player, &sender, text.as_str());
                    }
                    Some(Ok(Message::Binary(bytes))) => {
                        if close.is_some() { continue; }
                        if !rate.allow() { break; }
                        self.socket_message(serial, &player, &sender, &String::from_utf8_lossy(&bytes));
                    }
                    Some(Ok(Message::Pong(_))) => alive = true,
                    Some(Ok(Message::Ping(_))) => {},
                    Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                },
            }
        }
        let _ = ip;
        let mut state = lock(&self.state);
        if let Some((_, room)) = state.rooms.iter_mut().find(|(id, _)| *id == serial) {
            room.disconnect(&player, sender.id);
            self.changed(&mut state);
        }
    }

    fn connect(
        &self,
        code: &str,
        key: Option<&str>,
        sender: &SocketTx,
    ) -> Result<(u64, String), (u16, &'static str)> {
        let mut state = lock(&self.state);
        let index = state.room(code).ok_or((4404, "no room"))?;
        let (serial, room) = &mut state.rooms[index];
        let player = room.by_key(key).ok_or((4403, "no seat"))?;
        let reference = (*serial, room.players[player].id.clone());
        sender.send(json!({ "t": "snap", "room": snapshot(room) }));
        room.connect(player, sender.clone());
        self.changed(&mut state);
        Ok(reference)
    }

    fn socket_message(&self, serial: u64, player: &str, sender: &SocketTx, text: &str) {
        let Ok(message) = serde_json::from_str::<Value>(text) else {
            return;
        };
        let mut state = lock(&self.state);
        let State { rooms, pool, .. } = &mut *state;
        let Some((_, room)) = rooms.iter_mut().find(|(id, r)| *id == serial && !r.closed) else {
            return;
        };
        let Some(player) = room.player(player).filter(|i| !room.players[*i].left) else {
            return;
        };
        match message["t"].as_str() {
            Some("ping") => sender.send(json!({ "t": "pong" })),
            Some("sync") => sender.send(json!({ "t": "snap", "room": snapshot(room) })),
            Some("act") => {
                let cid = utf16_slice(message["cid"].as_str().unwrap_or_default(), 64);
                match room.act(pool, player, &message["action"]) {
                    Ok(out) => {
                        if !room.closed { snapshot(room); }
                        let mut reply = json!({ "t": "ack", "cid": cid, "ok": true, "status": 200 });
                        extend(&mut reply, out);
                        sender.send(reply);
                    }
                    Err(error) => sender.send(json!({ "t": "ack", "cid": cid, "ok": false, "status": error.status, "error": error.message })),
                }
                self.changed(&mut state);
            }
            _ => {}
        }
    }
}

enum Operation {
    Create,
    Join(String),
    Act(String),
    QuickPlay,
}

async fn close_timer(deadline: Option<tokio::time::Instant>) -> bool {
    if let Some(at) = deadline {
        tokio::time::sleep_until(at).await;
        true
    } else {
        std::future::pending().await
    }
}

async fn close_socket(socket: &mut WebSocket, code: u16, reason: &'static str) {
    let frame = Some(CloseFrame {
        code,
        reason: reason.into(),
    });
    let _ = tokio::time::timeout(HEARTBEAT, socket.send(Message::Close(frame))).await;
}
