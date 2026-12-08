use std::collections::VecDeque;
use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket};
use axum::http::{HeaderValue, header};
use futures_util::{SinkExt, StreamExt};
use tokio::time::{Instant, MissedTickBehavior, interval_at, timeout};
use tokio_tungstenite::{connect_async_with_config, tungstenite as upstream_ws};
use upstream_ws::client::IntoClientRequest;
use upstream_ws::protocol::WebSocketConfig;

use crate::transport::{MAX_BUFFERED_BYTES, MAX_MESSAGE_BYTES, RateLimiter};

const UPSTREAM: &str = "wss://multiplayer.ducklings.io/ws";
const HEARTBEAT: Duration = Duration::from_secs(20);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_PENDING: usize = 64;

fn close(code: u16, reason: impl Into<String>) -> CloseFrame {
    let mut reason = reason.into();
    if reason.len() > 120 {
        let mut end = 120;
        while !reason.is_char_boundary(end) {
            end -= 1;
        }
        reason.truncate(end);
    }
    let code = if matches!(code, 1000..=1003 | 1007..=1014 | 3000..=4999) {
        code
    } else {
        1011
    };
    CloseFrame {
        code,
        reason: reason.into(),
    }
}

enum ClientEvent {
    Data(upstream_ws::Message),
    Pong,
    Close(CloseFrame),
    Ignore,
}

fn client_message(
    message: Option<Result<Message, axum::Error>>,
    limiter: &mut RateLimiter,
) -> ClientEvent {
    match message {
        Some(Ok(Message::Text(_) | Message::Binary(_))) if !limiter.allow() => {
            ClientEvent::Close(close(1008, "rate"))
        }
        Some(Ok(Message::Binary(bytes))) => ClientEvent::Data(upstream_ws::Message::Binary(bytes)),
        Some(Ok(Message::Text(text))) => {
            ClientEvent::Data(upstream_ws::Message::Text(text.as_str().into()))
        }
        Some(Ok(Message::Pong(_))) => ClientEvent::Pong,
        Some(Ok(Message::Ping(_))) => ClientEvent::Ignore,
        Some(Ok(Message::Close(Some(frame)))) => {
            ClientEvent::Close(close(frame.code, frame.reason.as_str()))
        }
        _ => ClientEvent::Close(close(1011, "")),
    }
}

async fn send(client: &mut WebSocket, message: Message) -> bool {
    timeout(CONNECT_TIMEOUT, client.send(message))
        .await
        .is_ok_and(|result| result.is_ok())
}

async fn heartbeat(client: &mut WebSocket, alive: &mut bool) -> Result<(), CloseFrame> {
    if !std::mem::replace(alive, false) {
        return Err(close(1001, "timeout"));
    }
    if send(client, Message::Ping(Default::default())).await {
        Ok(())
    } else {
        Err(close(1011, "slow"))
    }
}

/// Relay application messages to the existing upstream while keeping each side's
/// WebSocket control frames local to its own connection.
pub async fn serve(mut client: WebSocket, user_agent: HeaderValue) {
    let mut request = UPSTREAM
        .into_client_request()
        .expect("fixed WebSocket upstream");
    request.headers_mut().insert(
        header::ORIGIN,
        HeaderValue::from_static("https://ducklings.io"),
    );
    request.headers_mut().insert(header::USER_AGENT, user_agent);
    let config = WebSocketConfig::default()
        .write_buffer_size(0)
        .max_write_buffer_size(MAX_BUFFERED_BYTES)
        .max_message_size(Some(MAX_MESSAGE_BYTES))
        .max_frame_size(Some(MAX_MESSAGE_BYTES));
    let dial = timeout(
        CONNECT_TIMEOUT,
        connect_async_with_config(request, Some(config), true),
    );
    tokio::pin!(dial);
    let mut alive = true;
    let mut limiter = RateLimiter::new();
    let mut pending = VecDeque::new();
    let mut tick = interval_at(Instant::now() + HEARTBEAT, HEARTBEAT);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);

    let upstream = loop {
        tokio::select! {
            result = &mut dial => break result.ok().and_then(Result::ok)
                .map(|(socket, _)| socket).ok_or_else(|| close(1011, "upstream")),
            _ = tick.tick() => if let Err(frame) = heartbeat(&mut client, &mut alive).await { break Err(frame); },
            message = client.recv() => match client_message(message, &mut limiter) {
                ClientEvent::Data(_) if pending.len() >= MAX_PENDING => break Err(close(1008, "too many")),
                ClientEvent::Data(message) => pending.push_back(message),
                ClientEvent::Pong => alive = true,
                ClientEvent::Close(frame) => break Err(frame),
                ClientEvent::Ignore => {}
            }
        }
    };

    let frame = match upstream {
        Err(frame) => frame,
        Ok(mut upstream) => {
            let frame = 'relay: {
                while let Some(message) = pending.pop_front() {
                    if !timeout(CONNECT_TIMEOUT, upstream.send(message))
                        .await
                        .is_ok_and(|result| result.is_ok())
                    {
                        break 'relay close(1011, "slow");
                    }
                }
                loop {
                    tokio::select! {
                        _ = tick.tick() => if let Err(frame) = heartbeat(&mut client, &mut alive).await { break frame; },
                        message = client.recv() => match client_message(message, &mut limiter) {
                            ClientEvent::Data(message) => {
                                if !timeout(CONNECT_TIMEOUT, upstream.send(message)).await.is_ok_and(|result| result.is_ok()) {
                                    break close(1011, "slow");
                                }
                            }
                            ClientEvent::Pong => alive = true,
                            ClientEvent::Close(frame) => break frame,
                            ClientEvent::Ignore => {}
                        },
                        message = upstream.next() => {
                            let outgoing = match message {
                                Some(Ok(upstream_ws::Message::Binary(bytes))) => Message::Binary(bytes),
                                Some(Ok(upstream_ws::Message::Text(text))) => Message::Text(text.as_str().into()),
                                Some(Ok(upstream_ws::Message::Close(Some(frame)))) =>
                                    break close(frame.code.into(), frame.reason.as_str()),
                                Some(Ok(upstream_ws::Message::Close(None))) => break close(1011, ""),
                                Some(Ok(_)) => continue,
                                None | Some(Err(_)) => break close(1011, "upstream"),
                            };
                            if !send(&mut client, outgoing).await {
                                break close(1011, "slow");
                            }
                        }
                    }
                }
            };
            let reason = frame.reason.as_str().into();
            let _ = timeout(
                CONNECT_TIMEOUT,
                upstream.close(Some(upstream_ws::protocol::CloseFrame {
                    code: frame.code.into(),
                    reason,
                })),
            )
            .await;
            frame
        }
    };
    send(&mut client, Message::Close(Some(frame))).await;
}
