# Multiplayer migration to Rust

The production target is a standalone Rust multiplayer service compatible with
the existing HTTP routes, WebSocket clients and 55GMS account integrations. Keep
the Node implementation as a reference. The existing deployment uses Node while
the Rust server is exercised locally. The Chromium capture and protocol
investigation tools sit outside the server runtime.

## Migration order

| Unit | Status |
| --- | --- |
| digdig terrain noise | Implemented and enabled by Rust Anything. Gate matched 1,216 recorded cases and 47 held-out inputs after extracting the shared sampler. |
| Server entry point and static HTTP routes | Native HTTP routing in the Axum front door. Replay matched 368 cases, with zero HTTP fallbacks. |
| Shared WebSocket transport and limits | Native limits cover Rust and proxied WebSockets together. |
| Blue Wizard Bros WebSocket matchmaking and lockstep | Seven native handlers wired. Frame parity pending. |
| Kart Bros and Bike Bros session server | Two native handlers wired. Frame parity pending. |
| Ducklings WebSocket relay | Native relay wired. Upstream behavior pending verification. |
| Krillion HTTP and WebSocket rooms | Native routes wired. Recorded guest HTTP behavior matches. WebSocket and signed-in workflows pending parity. |
| Photon protocol and peers | Value codec and name server peer implemented for 1v1. |
| 1v1 and Smash Karts Photon servers, external relays, and accounts | 1v1 name server wired with the shared token secret when available. Master, game and relay roles plus all Smash Karts roles fall back. |
| digdig WebSocket world, maze, and accounts | Native handler wired for all five modes. Frame and signed-in behavior pending parity. |
| Fartnership WebSocket rooms and authoritative simulation | Open. |
| Replay and lift to standalone Rust | Open. |

The HTTP replay measures HTTP fallback only. It does not send or compare frames
on upgraded connections. Stateful protocols need recordings that exercise
consecutive messages, disconnects, and multi-client state. The archived Node
server is the reference for those comparisons.

For local HTTP replay, build `rust/app` and run
`HOST=127.0.0.1 MP_SHARED_SECRET= rust-anything app replay . --build rust/app/target/debug/app`.
To start the migration front door directly, run `cargo run --manifest-path rust/app/Cargo.toml`
from the repository root. It uses the existing `HOST` and `PORT` settings.

During the migration, the `RUST_ANYTHING_UNIT_BROS`, `RUST_ANYTHING_UNIT_KART`,
`RUST_ANYTHING_UNIT_DUCKLINGS`, `RUST_ANYTHING_UNIT_DIGDIG`, `RUST_ANYTHING_UNIT_KRILLION`, and
`RUST_ANYTHING_UNIT_PHOTON_NAMESERVER` settings accept `original` to route
that unit to Node. `RUST_ANYTHING_UNIT_HTTP_ROUTES=original` sends all HTTP
requests back to Node.
