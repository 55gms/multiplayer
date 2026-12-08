mod accounts;
mod achievements;
mod bots;
mod cipher;
mod lobby;
mod rules;
mod session;
mod snapshot;
mod stream;
mod terrain;
mod view;
mod world;

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::ws::{Message, WebSocket};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, MissedTickBehavior, interval_at, timeout};

use self::accounts::Accounts;
use self::lobby::{Context, State};
use self::rules::Mode;
use self::world::TICK_MS;
use crate::transport::RateLimiter;

const HEARTBEAT: Duration = Duration::from_secs(20);

pub struct Digdig {
    state: Mutex<State>,
    accounts: Arc<Accounts>,
    run: String,
    radius_tiles: f64,
    time_scale: f64,
}

impl Digdig {
    pub fn new() -> Arc<Self> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let random: u32 = rand::random();
        let app = Arc::new(Self {
            state: Mutex::default(),
            accounts: Accounts::new(),
            run: format!("{now:x}{random:08x}"),
            radius_tiles: config("DIGDIG_ARENA_TILES", 200.0),
            time_scale: config("DIGDIG_TIME_SCALE", 1.0),
        });
        let weak = Arc::downgrade(&app);
        let period = Duration::from_millis(TICK_MS);
        tokio::spawn(async move {
            let mut tick = interval_at(Instant::now() + period, period);
            tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
            loop {
                tick.tick().await;
                let Some(app) = weak.upgrade() else {
                    break;
                };
                app.state().step(&app.context());
            }
        });
        app
    }

    fn context(&self) -> Context<'_> {
        Context {
            accounts: &self.accounts,
            run: &self.run,
            radius_tiles: self.radius_tiles,
            time_scale: self.time_scale,
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|err| err.into_inner())
    }

    pub async fn serve(self: Arc<Self>, requested_mode: Option<String>, socket: WebSocket) {
        let mode = Mode::parse(requested_mode.as_deref());
        let (packets, mut outgoing) = mpsc::channel(16);
        let (stop, mut stopped) = watch::channel(false);
        let (updates, mut account_updates) = mpsc::unbounded_channel();
        let (results, mut account_results) = mpsc::unbounded_channel();
        let id = self
            .state()
            .connect(mode, &self.context(), packets, stop, updates);
        let _connection = Connection {
            app: self.clone(),
            id,
        };
        let (mut sink, mut stream) = socket.split();
        let (pings, mut pending_pings) = mpsc::channel(1);

        let receive = async {
            let mut alive = true;
            let mut heartbeat = interval_at(Instant::now() + HEARTBEAT, HEARTBEAT);
            heartbeat.set_missed_tick_behavior(MissedTickBehavior::Skip);
            let mut rate = RateLimiter::new();
            loop {
                tokio::select! {
                    _ = stopped.changed() => return false,
                    _ = heartbeat.tick() => {
                        if !alive || pings.try_send(()).is_err() { return false; }
                        alive = false;
                    }
                    Some(result) = account_results.recv() => self.state().account_result(id, result),
                    Some(update) = account_updates.recv() => self.state().account_update(id, update),
                    packet = stream.next() => match packet {
                        Some(Ok(Message::Pong(_))) => alive = true,
                        Some(Ok(Message::Close(_))) => return true,
                        Some(Ok(Message::Binary(_) | Message::Text(_))) if !rate.allow() => return false,
                        Some(Ok(Message::Binary(bytes))) => {
                            let jobs = self.state().receive(id, &bytes, &self.context());
                            for job in jobs {
                                let accounts = self.accounts.clone();
                                let results = results.clone();
                                tokio::spawn(async move {
                                    let _ = results.send(job.run(&accounts).await);
                                });
                            }
                        }
                        Some(Ok(_)) => {},
                        None | Some(Err(_)) => return false,
                    }
                }
            }
        };
        let closed = tokio::select! {
            close = receive => close,
            _ = async {
                loop {
                    let packet = tokio::select! {
                        Some(()) = pending_pings.recv() => Message::Ping(Default::default()),
                        Some(bytes) = outgoing.recv() => Message::Binary(bytes.into()),
                        else => break,
                    };
                    if sink.send(packet).await.is_err() { break; }
                }
            } => false,
        };
        if closed {
            let _ = timeout(Duration::from_millis(250), sink.flush()).await;
        }
    }
}

struct Connection {
    app: Arc<Digdig>,
    id: u64,
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.app.state().disconnect(self.id, &self.app.context());
    }
}

fn config(name: &str, fallback: f64) -> f64 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value > 0.0)
        .unwrap_or(fallback)
}
