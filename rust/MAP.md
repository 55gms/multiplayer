# Multiplayer migration to Rust

The production target is a standalone Rust multiplayer service compatible with
the existing HTTP routes, WebSocket clients and 55GMS account integrations. Keep
the Node implementation as a reference. The existing deployment uses Node while
the Rust server is exercised locally. The Chromium capture and protocol
investigation tools sit outside the server runtime.

## Migration order

| Unit | Status |
| --- | --- |
| digdig terrain noise | Implemented and enabled by Rust Anything. Gate matched 1,216 recorded and 49 held-out cases on the first passing run. |
| Server entry point and static HTTP routes | Native HTTP routing in the Axum front door. Replay matched 368 cases, with 28 delegated to Node. |
| Shared WebSocket transport and limits | In progress. |
| Blue Wizard Bros WebSocket matchmaking and lockstep | In progress. |
| Kart Bros and Bike Bros session server | In progress. |
| Ducklings WebSocket relay | In progress. |
| Krillion HTTP and WebSocket rooms | In progress. |
| Photon protocol and peers | Open. |
| 1v1 and Smash Karts Photon servers, external relays, and accounts | Open. |
| digdig WebSocket world, maze, and accounts | Open. |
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
