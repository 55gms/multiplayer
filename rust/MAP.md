# Multiplayer migration to Rust

The production target is a standalone Rust multiplayer service compatible with
the existing HTTP routes, WebSocket clients and 55GMS account integrations. Keep
the Node implementation as a reference. Production runs Node: the Rust binary ran it
briefly on 2026-12-08 but used ~3x Node's CPU under bros WebSocket load, so it
goes back only once it beats Node on that load. The Chromium capture and protocol
investigation tools sit outside the server runtime.

## Migration order

| Unit | Status |
| --- | --- |
| digdig terrain noise | Implemented and enabled by Rust Anything. The latest gate matched 1,216 recorded cases and 48 held-out inputs. |
| Server entry point and static HTTP routes | Native HTTP routing in the Axum front door. Replay matched 368 cases, with zero HTTP fallbacks. |
| Shared WebSocket transport and limits | Native limits cover Rust and proxied WebSockets together. |
| Blue Wizard Bros WebSocket matchmaking and lockstep | Local frame parity passed for all seven games, including pairing, lobbies, and input ticks. |
| Kart Bros and Bike Bros session server | Local parity passed for session roles, host transfer, racing rosters, and finish order. |
| Ducklings WebSocket relay | Native relay wired. Upstream behavior pending verification. |
| Krillion HTTP and WebSocket rooms | Local guest room, turn, and reconnect parity passed. Signed-in workflows remain unverified. |
| Photon protocol and peers | Native value codec and peer transport wired for both games. |
| 1v1 and Smash Karts Photon servers, external relays, and accounts | Local name server, matchmaking, and room protocol parity passed for both games. The 1v1 remote relay also matched a loopback Photon server. Live upstream and account integration remain unverified. |
| digdig WebSocket world, maze, and accounts | Local cipher, reliable stream, and snapshot acknowledgment parity passed. Signed-in workflows remain unverified. |
| Fartnership WebSocket rooms and authoritative simulation | Local parity passed for room seats, host handoff, and live snapshots in all six modes. Course geometry is embedded in the binary. |
| Replay and lift to standalone Rust | The native binary passed all 368 HTTP cases with no Node executable on PATH. Rust Anything lift still requires tool-managed unit wiring, removal of the compatibility proxy, and coverage decisions for the obligation ledger. |

The HTTP replay measures HTTP fallback. Run the separate WebSocket parity suite
against the JavaScript reference and the Rust binary with `node --test test/ws/*.test.mjs`.
The suite uses loopback servers, including a local 1v1 matchmaking upstream.

For local HTTP replay, build `rust/app` and run
`HOST=127.0.0.1 MP_SHARED_SECRET= rust-anything app replay . --build rust/app/target/debug/app`.
Start the native server from the repository root with
`cargo run --release --locked --manifest-path rust/app/Cargo.toml`.
It uses the existing `HOST` and `PORT` settings.

During the migration, the `RUST_ANYTHING_UNIT_BROS`, `RUST_ANYTHING_UNIT_KART`,
`RUST_ANYTHING_UNIT_DUCKLINGS`, `RUST_ANYTHING_UNIT_DIGDIG`, `RUST_ANYTHING_UNIT_KRILLION`,
`RUST_ANYTHING_UNIT_FARTNERSHIP`, and
`RUST_ANYTHING_UNIT_PHOTON` settings accept `original` to route
that unit to Node. `RUST_ANYTHING_UNIT_HTTP_ROUTES=original` sends all HTTP
requests back to Node.
