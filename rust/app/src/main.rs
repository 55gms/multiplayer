mod bros;
mod digdig;
mod ducklings;
mod fartnership;
mod http_routes;
mod kart;
mod krillion;
mod original;
mod photon;
mod transport;
mod units;

use std::{net::SocketAddr, sync::Arc};

use axum::middleware;
use axum::serve::ListenerExt;
use original::shutdown_signal;

#[tokio::main]
async fn main() {
    original::report_fallbacks();
    let transport = Arc::new(transport::Transport::new());
    let original = if transport.needs_original() {
        Some(original::Original::start().await)
    } else {
        None
    };
    transport.start_stats();
    let app = units::router()
        .with_state(original.clone())
        .layer(middleware::from_fn_with_state(
            Arc::new(http_routes::Presence::default()),
            http_routes::route,
        ))
        .layer(axum::Extension(transport.clone()))
        .layer(middleware::from_fn_with_state(transport, transport::route));
    let port = std::env::var("PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .filter(|port| *port != 0)
        .unwrap_or(8093);
    let host = std::env::var("HOST")
        .ok()
        .filter(|host| !host.is_empty())
        .unwrap_or_else(|| "0.0.0.0".into());
    let listener = tokio::net::TcpListener::bind((host.as_str(), port))
        .await
        .expect("binding the port");
    let listener = listener.tap_io(|tcp| {
        let _ = tcp.set_nodelay(true);
    });
    let serving = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal());
    tokio::select! {
        served = std::future::IntoFuture::into_future(serving) => served.expect("serving"),
        () = async {
            shutdown_signal().await;
            tokio::time::sleep(std::time::Duration::from_secs(10)).await;
        } => {}
    }
    if let Some(original) = original {
        original.stop();
    }
}
