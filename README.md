# 55GMS multiplayer

One server for the multiplayer games on [55GMS](https://github.com/55gms/55GMS). Each game has its own endpoints under `/api/mp/<game>/`, speaking the protocol that game's client already expects, so the game files stay as they are. Players on 55GMS play each other, except in Ducklings.io, where the server only relays the game to its own, still running, server.

| Game                                 | Endpoints                                                                                 | Protocol                                                                          |
| ------------------------------------ | ----------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------- |
| 1v1.lol                              | `/api/mp/1v1/ns` (name server), `/api/mp/1v1/master`, `/api/mp/1v1/game`, `/api/mp/1v1/chat` | Photon PUN 2 (binary protocol 1.8 over WebSocket)                                 |
| BasketBros, SoccerBros, BaseballBros, WrestleBros | `/api/mp/<game>/play`, `/api/mp/<game>/ping` (`basketbros`, `soccerbros`, `baseballbros`, `wrestlebros`) | Blue Wizard's lockstep server (little-endian ints over WebSocket), one against one |
| FootballBros, HockeyBros             | `/api/mp/<game>/play`, `/api/mp/<game>/ping` (`footballbros`, `hockeybros`)              | The same server with a lobby of up to three a side                                 |
| FightBros                            | `/api/mp/fightbros/play`, `/api/mp/fightbros/ping`                                        | The same lobby, up to four fighters, no teams                                      |
| Ducklings.io                         | `/api/mp/ducklings/play`                                                                  | Passed through unchanged to `wss://multiplayer.ducklings.io/ws`                   |
| digdig.io                            | `/api/mp/digdig/play`, `/api/mp/digdig/servers`                                           | M28's own protocol (`games/digdig/README.md`); the game runs here, with bots       |
| Smash Karts                          | `/api/mp/smashkarts/ns`, `/master`, `/game`, `/remote/<ticket>`                           | Photon PUN 2 (binary protocol 1.8 over WebSocket); PLAY goes on to the official Photon cloud |
| Kart Bros                            | `/api/mp/kartbros/play`, `/api/mp/kartbros/ping`                                          | Blue Wizard's session server (MemoryPack frames over WebSocket): lobbies, host, relay |
| Bike Bros                            | `/api/mp/bikebros/play`, `/api/mp/bikebros/ping`                                          | Kart Bros's session server, with its own sessions                                  |
| Fartnership                          | `/api/mp/fartnership/ws`, `/api/mp/fartnership/api/presence`                              | JSON over WebSocket; rooms by 4-letter code, the game's own world runs here       |
| Krillion: Puffer Party               | `/api/mp/krillion/rooms`, `/quick-play`, `/rating`, `/activity`, `/rooms/<code>/join`, `/act`, `/ws` | JSON over HTTP and WebSocket (`docs/krillion-party.md`); the game runs here       |
| 8 Ball Pool | `/api/mp/pool/ws` | JSON over WebSocket: quick and private two-player tables, league games against computer rivals and Winner Stays rooms, with server-side physics and results on 55GMS accounts (`games/pool/README.md`) |
| Texas Holdem Poker | `/api/mp/poker/ws` | JSON over WebSocket, public and private six-seat tables dealt by the server, with bots |
| Last Stop Blackjack | `/api/mp/blackjack/ws` | JSON over WebSocket: solo, shared five-seat and Express race tables dealt by the server, chips on 55GMS accounts (`games/blackjack/README.md`) |
| nitro.car                            | `/api/mp/nitro/regions`, `/presence`, `/matchmaking/*`, `/r/<region>/rooms/{party,match}/*` | JSON + binary frames over HTTP and WebSocket; authoritative 120 Hz sim here with 10 s local queue before client Wisp fallback |

`GET /api/mp/health` reports the games and open connections.

## Rust server

```bash
cargo run --release --locked --manifest-path rust/app/Cargo.toml
```

The Rust server defaults to `HOST=0.0.0.0` and `PORT=8093`. It handles HTTP,
WebSocket sessions, and the authoritative game simulations in one process.
The Fartnership course data is embedded in the executable. The migration
status and protocol verification coverage are tracked in [rust/MAP.md](rust/MAP.md).

## JavaScript reference

```bash
npm ci
node .                # PORT (default 8093), HOST (default 0.0.0.0)
MP_DEBUG=1 node .     # also log every operation with its parameters
```

55GMS accounts need `MP_SHARED_SECRET`, the same long random string as in 55GMS's `.env`, and reach 55GMS at `GMS_INTERNAL_URL` (default `http://127.0.0.1:8080`). Without the secret everyone is a guest and no results are kept.

## Layout

- `src/server.js` routes `/api/mp/<game>/<rest>` (HTTP and websocket upgrades) to `games/<game>/index.js`
- `src/limits.js` caps: 64 KiB per message, 120 messages/s per connection, 64 connections per IP, 60 s idle, 16 players per room
- `src/photon/` the Photon layer any Photon game can reuse: `protocol18.js` (value codec), `codes.js` (operation, parameter and event codes), `peer.js` (framing, ping, limits)
- `games/bros/` the seven Blue Wizard lockstep games: `wire.js` (message bytes), `clock.js` (the shared 60 Hz tick), `duel.js` (one against one), `lobby.js` (FootballBros, HockeyBros, FightBros), `index.js` (sockets, limits, the region ping)
- `games/ducklings/` a pass-through relay to Ducklings.io's own server
- `games/fartnership/` rooms and the match loop (`rooms.js`), sockets and the presence count (`index.js`), and `sim.js`, the game's own simulation cut from its bundle by `tools/fartnership-sim.mjs`
- `games/digdig/` digdig.io: the packet cipher (`cipher.js`), the client's stream and snapshots (`stream.js`, `snapshot.js`), the map (`terrain.js`, the same as the client's), the game (`world.js`), what each player is shown (`connection.js`), bots (`bots.js`) and lobbies (`index.js`). `DIGDIG_ARENA_TILES` sets the arena radius (200 tiles), `DIGDIG_DEBUG=1` logs every client message. `tools/digdig/` holds the tools that worked the protocol out
- `games/smashkarts/` the three Photon roles for Smash Karts (copies of 1v1's `rooms.js`, `game.js` and `presence.js`, without the referee and ranked code), and `remote.js`, the relay to the official Photon cloud
- `games/kartbros/` Kart Bros's session server, also Bike Bros's: `wire.js` (frames, MemoryPack, the message ids and fields) and `index.js` (`sessionGame(name)`: sessions, members, host, relay)
- `games/krillion/` Puffer Party: the rules (`room.js`), rooms, quick play and sockets (`index.js`), the categories read from 55GMS (`pool.js`) and 55GMS accounts and ratings (`accounts.js`); `docs/krillion-party.md`
- `games/pool/` 8 Ball Pool: the physics, the computer's aim and the league rules (`table.js`, `aim.js`, `league.js`, identical to `misc/eight-ball-pool/` in 55gms/assets), one table (`tables.js`), rival and Winner Stays tables (`rival.js`, `stays.js`), 55GMS accounts (`accounts.js`) and sockets and codes (`index.js`); `games/pool/README.md`
- `games/poker/` Texas Holdem: hand values (`hands.js`), the computer players (`bots.js`), one table's rules and timing (`table.js`), and sockets, rooms and codes (`index.js`). Keep the first three identical to `misc/texas-holdem-poker/` in 55gms/assets, which runs them in the browser for offline games.
- `games/blackjack/` Last Stop Blackjack: the rules (`table.js`, identical to `misc/blackjack/table.js` in 55gms/assets), one table's flow (`room.js`), 55GMS accounts (`accounts.js`) and sockets and codes (`index.js`); `games/blackjack/README.md`
- `games/nitro/` nitro.car: parties, private matches, party-vs-bots, the 10 s local matchmaking queue (`index.js`), authoritative 120 Hz match rooms (`match.js`), and the game's own WASM simulation (`sim.js`, `mt9sAKpN.wasm`) built from the client bundles by `tools/nitro-sim.mjs`
- `games/1v1/` the three Photon roles over one in-memory room registry (`rooms.js`), 55GMS accounts (`accounts.js`), the match referee (`referee.js`) and Photon Chat for 4.46's friends (`chat.js`)

## 8 Ball Pool

Pool admits up to 128 tables of any kind per process (two-player, league and Winner Stays). Each table simulates at most one shot at a time. New Pool sockets stop at 56 shared connections per IP, leaving the final eight slots for other games. A two-player table's three-minute idle timer pauses during a shot and restarts when the server publishes the settled table. See `games/pool/README.md` for the protocol.

## Texas Holdem Poker

No-limit, blinds 5/10. Everyone sits down with 1,000 chips and can take another 1,000 when broke; nothing is stored. The first message is `{t:"quick"}`, `{t:"host",name,bots}` or `{t:"join",code,name}`. After that a client sends `{t:"act",turn,a:"fold"|"call"|"raise",to}` (`call` also checks, `to` is the total bet for the street), `{t:"rebuy"}` or, from the host of a private table, `{t:"bots",on}`.

The server answers with `{t:"state",…}` after every change, built per player by `Table.view()`: another player's cards are `null` until they are turned over, and the deck is never sent. A turn lasts 20 s; missing it checks or folds, and missing two in a row gives up the seat. Public tables hold bots up to five players, and bots leave between hands as people arrive. A process runs up to 100 tables.

## 1v1.lol

The build 55GMS hosts is 1v1.LOL 4.46 (Unity 2021.3, PUN 2, AppVersion `0.287_2.42`); 3.800, whose own Photon app was shut down, is no longer served. The game page in 55GMS (`static/misc/nowgg/index.html`) sends the game's Photon connections to `/api/mp/1v1/ns` on the page's own host. For local work, set `localStorage["gms-mp-base"] = "ws://localhost:8093/api/mp"` on the 55GMS page.

What the game does, and what the server answers:

- Name server: `GetRegions` gets one region whose address is our master; the HTTP region pings (`https://<host>/photon/m/?ping`) fail and the client carries on. `Authenticate` accepts any AppId but only 4.46's AppVersion (anything else is told to reload the page) and returns a token; the token maps back to the user id on the master and game servers.
- Master: PLAY sends `JoinRandomGame` in the SQL lobby `1v1Lobby` with `C0 = '<mode>'` and `MaxPlayers` 2 (or the mode's size). No match → `CreateGame`; the new room takes the searched properties and lobby at once, so players pressing PLAY together land in the same room. A search that fails while someone is creating the same room waits up to 1.5 s for it, and a player who reaches the room before its creator waits up to 5 s.
- Game server: rooms, actors, room and player properties (CAS, `BroadcastPropsChangeToAll`), `RaiseEvent` relay with receivers, targets, interest groups and the room event cache (PUN instantiation and buffered RPCs), master client handover on leave. A room is removed when its last player leaves.
- Signed-in players: the 55GMS page adds the account's game token as `?gms=`; `Authenticate` asks 55GMS whose it is (`games/1v1/accounts.js`) and gives the player the user id `gms:<uuid>` and their handle as name. Nobody else can take a `gms:` user id. Without the token, or with 55GMS unreachable, the player is a guest.
- Solo casual matchmaking checks local rooms first, then immediately tries 1v1.lol Reloaded. On the Node server, another matching search during login, search or room creation brings both players back to the local queue. If Reloaded has no open room, the game can create one there with its normal countdown and Cancel button. Each upstream request has a 5 s timeout. Failed searches recheck local rooms, and failed room creation falls back to local creation.
- Reloaded 4.46 uses `MP_1V1_REMOTE_URL` (default `wss://1v1lolreloaded.com/ws/ns`, set to `off` to disable), `MP_1V1_REMOTE_REGION` (default `us`) and `MP_1V1_REMOTE_HOSTS` (default `ws.1v1lolreloaded.com`). The relay sends the build and an anonymous player ID to the name server. All three sockets connect server-to-server without a browser `Origin`, since Reloaded silently ignores authentication with a foreign origin. Only the configured hosts can supply master and game endpoints.
- A successful remote match gives the game a local `/api/mp/1v1/remote?ticket=…` address. The relay uses the upstream token for the first `Authenticate`. The player is named `55gms.com` there (`MP_1V1_REMOTE_NAME`) and keeps their own name locally. Opponents get random names from `games/1v1/opponent-names.txt` for the match. 4.46 casual matches are unreadable by the remote referee (`docs/1v1-match-events.md`), so they post no results.
- Parties: the leader's search carries the party's user ids (`ExpectedUsers`). It stays on this server, joins only a room with space for the whole party, and keeps the members' places for 30 s while they follow the leader (`FindFriends`, then `JoinGame` by name).
- Ranked (`…_Competitive` modes): accounts only, one ranked room each. A ranked search joins the waiting ranked room closest to its 55GMS rating; the game's own `C1`/`C2` range filter is ignored (it overflows, never widens, and a waiting player never searches again). Two ranked players searching together wait up to 12 s for each other's room.
- Results: `games/1v1/referee.js` reads each `1v1_Competitive` match from the relayed messages and posts the result to 55GMS, which keeps ratings, XP, stats and the battle pass. See `docs/1v1-match-events.md` for what it reads and why it can be trusted. Results wait in memory and are retried while 55GMS is unreachable; 55GMS applies each match id once.
- Friends: the game's Photon Chat client asks the same name server with the chat AppId (`a91bc262-…`) and is sent to `/api/mp/1v1/chat` (`games/1v1/chat.js`). Its user id is the plain 55GMS uuid, taken only from the verified account (guests get a throwaway id and no friends). It keeps online statuses, the friends each player listed (`AddFriends`/`RemoveFriends`) and private messages, which carry party invites and the friend request notices. Friends come from 55GMS (`POST /api/1v1/internal/friends`): a status reaches only accepted friends, and a private message goes only to a friend or someone with a pending request either way. Public channels are not kept. Accounts, the shop and LOL Pass are 55GMS's (`docs/1v1-backend.md` there).

`tools/capture.mjs` opens the game in headless Chromium and logs every Photon message, which is how the above was worked out: `CHROME_PATH=… node tools/capture.mjs http://localhost:8080/misc/nowgg/ --pages 2 --mp ws://localhost:8093/api/mp --click 1075,620@60 --size 640x360`. Software rendering is slow; two players on a small VM take long enough loading a map that the game may give up.

## BasketBros, SoccerBros, BaseballBros, FootballBros, HockeyBros, WrestleBros, FightBros

Blue Wizard's games are Haxe builds that find their server from the page's own hostname: `https://<region>.<hostname>/ping` to list regions and `wss://<region>.<hostname>/<n>` to play. On 55GMS those hosts do not exist, and the originals (`*.basketbros.io`, one set of servers for all five games) are what school filters block. A script on each game page in 55GMS (`static/assets/js/bros-mp.js`) sends both to `/api/mp/<game>/ping` and `/api/mp/<game>/play` on the page's own host. Only the `EA` region answers its ping, so the game shows one server; the region in a private code is ignored.

The protocol was read from the game bundles and checked byte for byte against the original servers. Every message is one binary frame: an int32 type, then little-endian int32s, bytes and strings. The server simulates nothing. Once a match starts it sends every player the same tick 60 times a second (each game steps once per tick, so this is the game's speed) carrying every player's latest buttons. Names and chat are cleaned to printable ASCII.

Client to server, all five games:

| Type                    | Body                                                                                                                                                                                                                  |
| ----------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 1 join                  | skin (team index in BaseballBros, FootballBros and HockeyBros), wins, losses, perk count, perks (bytes), 6 outfit bytes, 4 guid ints, private game number (0 = public), raw name to the end (FootballBros and HockeyBros add an int 2 after it) |
| 0 input                 | BasketBros/SoccerBros/BaseballBros: 4 ints, the low byte of each relayed. FootballBros/HockeyBros: 5 ints (left, right, up, punch, down)                                                                                       |
| 6 chat                  | length, text                                                                                                                                                                                                          |
| 5 score                 | mine, theirs (classic games, after each goal; ignored)                                                                                                                                                                |
| 2 side, 8 team, 7 start | FootballBros and HockeyBros lobby: move side (3 a side at most), pick the side's team, host starts                                                                                                                    |

Server to client, BasketBros, SoccerBros, BaseballBros (`duel.js`): nothing until a second player with the same private game number (or public) arrives, then both get a `1` for each player (side 0 left / 1 right, skin, wins, losses, perks, outfit, isYou, length-prefixed upper-cased name) and the ticks start: `0, frame, left 4 bytes, right 4 bytes`. Chat comes back to both as `6, side, "NAME : text"`. When one leaves the other keeps getting ticks, as on the originals.

Server to client, FootballBros and HockeyBros (`lobby.js`): the joiner gets its own `1` (client id, team, wins, losses, perks, outfit, isYou, side, name), every other player's `1`, and each side's team as `8, -1000 - side, team`; the others get the joiner's `1`; the host gets `9`. Side and team changes go to the others as `2, id, side` and `8, id, team`, a player leaving as `3, id` (a new host gets `9`). The host's `7` sends `7` to all, every player's `1` again, then ticks: `0, frame, count, then per player id and 5 input bytes`.

HockeyBros (`/api/mp/hockeybros/`) speaks exactly FootballBros's lobby protocol, read from its bundle (`MultiplayerLobby` and `MainGame.ReceiveMessage` in `HockeyBros.js`): the same join with the trailing int 2, the same lobby messages, three a side at most, and the same ticks (it reads the tick's first int as its random seed, which every player gets the same). Its title screen pings the same regions, and its old one-against-one `StartOnlineGame` path is never called, so every online game goes through the lobby.

WrestleBros (`/api/mp/wrestlebros/`) is a classic one against one game: the same join, `duel.js`'s two `1`s and its ticks (`WrestleBros.js`, `NetworkCore` and `MainGame.ReceiveMessage`). Its input packs the buttons into the low bytes itself (left, right, jump, punch, down in the first, the six taunts in the second), which the duel relays as it does every game's.

FightBros (`/api/mp/fightbros/`) speaks FootballBros's lobby protocol (`FightBros.js`, `OnlineLobby` and `MainGame.ReceiveMessage`) with four differences, set by `lobbyGame({ maxPlayers: 4, teams: false })`: a lobby holds four (the game only fights its first four by client id and sends any others home on start); each player's `1` carries that player's own skin where FootballBros has the side's team; sides and teams mean nothing to it (it reads and drops `2` and `8`); and its fighters, outfits and stage travel as chat lines (`#KBPICK#id,skin,5 colours,0,seq`, `#KBSTAGE#n`) that every player reads from the `NAME : text` the server sends back. Its client also sends `#KBPING#` as chat every 5 s when it has sent nothing else; the server drops that line. Input is 5 ints (left, right, jump, punch | kick << 1, down), the tick is FootballBros's, and its first int is the match's random seed.

`node` with two `ws` clients is enough to try it: connect to `ws://localhost:8093/api/mp/soccerbros/play` twice, send each a join, and both start getting ticks.

## Ducklings.io

Ducklings.io's server still runs, but the game can no longer reach it from 55GMS: the address in the game, `wss://ducklings.io/ws`, now redirects to `wss://multiplayer.ducklings.io/ws` (browsers do not follow redirects for WebSockets), that server answers 401 to any `Origin` but `https://ducklings.io`, and filters block the domain. An inline script in the game's page on 55GMS (`static/misc/ducklings-io/index.html`) sends any `ducklings.io` WebSocket to `/api/mp/ducklings/play`. For each connection there, `games/ducklings/index.js` opens one to the real server with `Origin: https://ducklings.io` and passes frames both ways unchanged; when either side closes, so does the other. Frames the game sends before the real server answers wait (64 at most).

The server only does matchmaking and WebRTC signalling (JSON text frames such as `ping`, rooms, offers, ICE candidates, `turnCredentials`). A match itself runs between the players' browsers over WebRTC data channels, directly or through the game's TURN server, so it never passes through here; on a network that blocks that, players find a room and then fail to connect to each other. Every player reaches the real server from this box's address.

## Smash Karts

Tall Team's Unity WebGL game plays on Photon PUN 2 (app `32cef7fc-…`, name server `wss://ns.photonengine.io:19093`). The page in 55GMS (`static/misc/smashkarts/index.html`) wraps `WebSocket` so that name-server address becomes `/api/mp/smashkarts/ns` on the page's own host; our name server then hands out our own master and game servers. For local work set `localStorage["gms-mp-base"] = "ws://localhost:8093/api/mp"` on the 55GMS page.

What the game does:

- Login: custom authentication. The game sends its Firebase ID token to the name server (parameter 214, a Photon-encoded dictionary) with the Firebase uid as the user id (225), and Photon's cloud checks the token with a webhook. Here any login is accepted and the player is `fb:<uid>`, taken as given (it only names a seat in a room). Every login is remembered for 30 minutes (`remote.js`) so the player can be passed on to the cloud.
- PLAY: one `JoinRandomGame` on the master that is also "or create": `GameProperties` (248) are the properties to match (`gm` mode, `wm` weapons, `gv` version, `mm`, `gl` arena, max players), `Properties` (251) and the other room options are what to create with, and the room name (255) is the name to give it. The master answers with a room name and a game server address, never "no match found". The player then joins it on the game server with `JoinGame` and create-if-not-exists.
- Create / Join (private games and parties): `JoinGame` on the master with room name `us<6 digits>` (the code), lobby `pvt`, join mode create-if-not-exists for the creator and default for whoever types the code. Up to 24 players.
- AppStats after the master login: 227 players on the master, 228 rooms, 229 players. The game throws a `NullReferenceException` without all three.

Matchmaking here, in order:

1. a room on this server that matches (`Room.matches`, as Photon) and has space;
2. the official Photon cloud, with the player's own login: the name-server Authenticate frame is replayed to `ns.photonengine.io`, the master gets the token that answers, and the player's master connection then passes through to it. The game server address it answers with becomes `/api/mp/smashkarts/remote/<ticket>` (the client adds `/?libversion=…` to the address, so the ticket is a path segment, not a query), which relays the connection frame for frame and rewrites only the first Authenticate to carry the cloud's token and user id. Only `*.exitgames.com` and `*.photonengine.io` are dialled. `MP_SK_REMOTE=off` turns this off, `MP_SK_APP_ID` and `MP_SK_REMOTE_NS` change the app and name server;
3. a new room here, if the cloud cannot be reached.

Private games and parties never go to the cloud: a code is looked up in this server's rooms, and a code that is not here answers "Game does not exist". Because PLAY looks for a room here first and leaves for the cloud when it finds none, rooms here are mostly private ones.

All game logic stays in the clients (the master client decides), so `game.js` only relays, as for 1v1.lol. There are no 55GMS accounts, results or ranks: names and progress are Smash Karts' own (Firebase), and the Firebase sign-in works from 55GMS's domain because the game's own page treats unknown hosts like a portal.

## Kart Bros

Kart Bros (Unity 6, network version 2.17) finds its servers at `wss://kart{da,ea,eu,mw,we}.kartbros.io/<n>` and pings `https://kart<xx>.kartbros.io/ping`, all hard-coded. An inline script in its 55GMS page (`static/misc/kart-bros/index.html`) sends the socket to `/api/mp/kartbros/play` and the pings to `/api/mp/kartbros/ping` on the page's host; only `DA` answers, so the game picks "US Dallas". Nothing goes to Blue Wizard's servers.

The original server is a relay with a lobby, not a game server: the host's game runs the race (karts, bots, items) and streams it, and the server keeps the sessions and passes each member's frames to the others. This one does the same. The protocol was read from the build (the message structs and their fields from `global-metadata.dat`, the ids from the registered names) and checked against captures of the original server.

Frames (`wire.js`): a client sends one frame per WebSocket message; the server sends one or more, each prefixed with its uint16 length. The first byte is the kind: `1` for the server, `2` from the server, `3` for every other member, `4` the game's own RPCs (item boxes, projectiles; their own serializer) for every other member, `0` unsequenced state for the others (the host's world state, ~30 a second), `5` a relayed frame (`[5][sender][host epoch][the sender's frame]`), and `6` wraps any of them with a uint32 sequence number, counted per direction and per member. A message is `[kind][id][MemoryPack payload]`, the id being FNV-1a of its registered name (`session_joined`).

What the server does:

- `protocol_hello`, `client_capabilities`: nothing to answer.
- `create_session` carries the code the client made up (`DA` and six hex digits; the three words on screen are the same number). The creator is player 0 and host, and gets `session_host_state` (host 0, epoch 1, capabilities 7), `session_resume_token`, `session_created` and `session_roles`.
- `join_session` by code: up to six players, then up to eight spectators, else `session_full`; an unknown code gets `invalid_session`. The joiner gets the same first two, then `session_joined` with every member, then `session_roles`; the others get `client_joined`. A player who joins mid-race waits for the next one.
- Kinds `0`, `3` and `4` are passed on stamped with the sender's id and the host epoch. The lobby (settings, rules, cup, ready, player info, chat), the race setup (`game_config`, `config_received`, `intro_seq_complete`) and the race itself are all messages between the members.
- Kind `1` messages the server does not handle itself go to the other members as they came, unstamped (the host's `player_finished`, which it sends for every racer and bot; bots have ids from 100). The host's `race_start_roster` goes to every member, the host too, as the original does. `race_start_roster` from the host marks the race as running for anyone who joins. The host's `race_countdown_start` comes with zero times: the server sets `serverTime` to its clock (Unix seconds) and `startTime` one second later, and sends it to everyone the same way.
- Race end: the host reports each finish (`player_finished`, checked against a capture with bots finishing); the server passes it on and keeps the order of the human racers. The rest is from the build's own messages, as no capture got that far: the first human finish starts a 30 s limit (`race_timeout_update`); when every racer still connected has finished, the server sends `race_finished` with the order and who left. When time runs out it asks the host (`request_race_order`) and finishes with the host's `race_order_response`, or after 5 s with the order it has. `rematch_ready` is counted into `rematch_status_update`, and the host's `rematch_triggered` clears it.
- Leaving or dropping: `client_disconnected` to the rest; if the host left, the lowest remaining player becomes host (`host_changed`, epoch + 1, reason HostLeft). `host_transfer_request` (MAKE HOST) and `host_claim` (only once the host is gone), `set_member_role` (player or spectator; refused mid-race, when seats are full, or for the last player) and `member_away_report` are kept here too. Rejoining a dropped session (`resume_session`) is refused (`RoomGone`); the player joins again with the code.
- `ping` gets `pong`.

## Bike Bros

Bike Bros (Unity 6, the same studio's downhill racer) plays on Kart Bros's servers: its build dials the same `wss://kart{da,ea,eu,mw,we}.kartbros.io/<n>` and pings the same `/ping`, and its session messages are Kart Bros's (the same registered names and fields; it only lacks the cup messages). So `/api/mp/bikebros/` is the same server as Kart Bros's (`sessionGame("bikebros")` in `games/kartbros/index.js`) with its own sessions, so a Kart Bros code never finds a Bike Bros lobby. The 55GMS page (`static/misc/bike-bros/index.html`) sends its socket and pings there.

Checked with two headless clients of build 1.19 against this server: host, join by the three words, ready, race start roster, intro sync, the countdown (stamped here) and the race's state frames all work. Software-rendered clients are slow enough to reach the game's own 30 s intro watchdog, against Blue Wizard's server as well as this one.

## Fartnership

Fartnership (`static/misc/fartnership/` in 55GMS) is a Vite-built 3D rafting game whose online rooms ran on its developer's server, `wss://64-225-56-42.sslip.io/ws`, a bare-IP host that may go away. The game page in 55GMS sends that socket to `/api/mp/fartnership/ws` and the menu's presence call (`/api/presence?id=…&s=menu|game`) to `/api/mp/fartnership/api/presence` on the page's own host; `localStorage["gms-mp-base"]` overrides it for local work, as for Ducklings.io.

The server is authoritative, as the original was. The client sends its stick and fart button about 30 times a second; the server steps the world at the game's fixed 60 Hz and sends a snapshot every third step (20 a second), which clients draw 100 ms behind, predicting only their own raft. The world is the game's own: `sim.js` is the class the client runs for local play (and to build its first online frame), cut out of the bundle with everything it does not reach dropped. So snapshots, events and results are the client's own format by construction. A new build of the game is picked up with `node tools/fartnership-sim.mjs <path to its index-*.js>` (it uses `npx esbuild`); each export is found by a string next to it, and the script fails if one is missing.

Every message is a JSON text frame with a type in `t`. Client to server:

| `t`         | Body                                                                                | Server                                                                                                  |
| ----------- | ----------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------- |
| `hello`     | `v` (3)                                                                             | `welcome` with the connection's id (also sent on connect)                                               |
| `ping`      | `c`                                                                                 | `pong` with the same `c`                                                                                |
| `create`    | `players`: `[{name, animal, tint, fart, outfit}]`                                   | a new room, this connection its host                                                                    |
| `join`      | `code`, `players`                                                                   | joins in the lobby only; bots give up their seats to people                                             |
| `leave`     |                                                                                     | `left`; the others get the room; mid-game the leaver's seat is steered by the game's bot                 |
| `config`    | `config`: any of `mode`, `courseId`, `chill`, `teamSize` (host, lobby)              | party modes take their arena (`sumo` → `arena-sky`, the others `arena-pool`)                            |
| `bots`      | `count` (host, lobby)                                                               | up to 4 players in co-op, 8 otherwise                                                                   |
| `start`     | (host, lobby)                                                                       | `room` (phase `playing`), then `start` with `setup`, then `snap`s                                       |
| `in`        | `p`: `[[move, fart], …]`, one per player of this connection                         | the world's input                                                                                       |
| `respawn`   |                                                                                     | puts the sender's raft back at its checkpoint                                                           |
| `emote`     | `pid`, `k` (0–3)                                                                    | `emote` to the room with `text`, so everyone sees the same name in "It was {name}!"                     |
| `vote`      | `target` (a pid; results only, one per connection, can change)                      | `votes` with `tally` `{pid: count}`                                                                     |
| `lobby`     | (host)                                                                              | back to the lobby: `room` with phase `lobby`                                                            |
| `sound`     | `id`, `data` (a custom fart, base64 WAV, at most 200 KiB; one every 2 s)            | relayed to the room; newcomers get everyone's on joining                                                |

Server to client: `welcome`, `pong`, `room` (`room`: `{code, host, phase, config, players: [{id, name, animal, tint, fart, outfit, bot}]}`, `you`: this connection's player ids), `left`, `start` (`setup`: `{courseId, mode, chill, teams: [[player]]}`, the teams made as the game makes them for local play), `snap` (`s`: the world's snapshot, `ev`: its events since the last one), `results` (the world's results, once, when it ends), `votes`, `emote`, `sound`, `error` (`msg`, shown to the player).

A match ends when the world says so, or after 15 minutes; the world runs on for 3 s under the results screen. A room is removed when its last person leaves. This server's limits apply, except that a message may be 256 KiB for the custom sounds. An 8-raft match of bots costs about 8% of a core (people cost less than bots) and sends 2.6 KB snapshots, about 420 KB/s to a full room, so rooms are capped at 60.

## Krillion: Puffer Party

Puffer Party is Krillion's multiplayer category game: the player holding the puffer names an answer to the category to pass it on before it pops. krillion.io runs it on its own closed server (`party.krillion.io`, with a Turnstile check and its own category bank), so the game runs here. The Party pages on 55GMS (`static/misc/krillion/party/`) are snapshots of krillion.io's with the server's address in the game's chunk changed to `/api/mp/krillion` on the page's host.

The categories are every Krillion prompt 55GMS keeps (`services/krillionPool.js` there: each day's seven, and the games krillion.io gives away), with their answer tables; this server reads them from 55GMS's `/api/krillion/internal/pool` every 30 minutes. With no `MP_SHARED_SECRET` there are none and rooms cannot be made. Players signed in to 55GMS play under their handle and can play rated quick play; 55GMS keeps the ratings. `docs/krillion-party.md` has the rules, the API and the room state.

## Production

The same box as 55GMS. systemd runs `gms-multiplayer` on `127.0.0.1:8093` from `/root/multiplayer`; Caddy sends `/api/mp/*` to it on every hostname. The process is the Node server (`node index.js`). A push to `main` runs `.github/workflows/deploy.yml`: syntax checks and `cargo check` (the Rust port must keep compiling), then SSH with a key that may only run `/root/deploy-mp/entry.sh` (checkout, `npm ci`, installing the unit from the release, restart, health check, restore on failure). Without the deploy secrets the deploy step is skipped.

The Rust server ran production briefly on 2026-12-08 and was taken back off: under bros game load it used ~3x Node's CPU with worse tick jitter. `entry.sh` still builds it (with the toolchain in `rust-toolchain.toml`, one binary per release in `/root/deploy-mp/bin/`) for any release whose unit runs `/root/deploy-mp/multiplayer`, so switching back is a unit change.

One-time setup on the server:

```bash
git clone https://github.com/55gms/multiplayer /root/multiplayer
cd /root/multiplayer && npm ci --omit=dev
mkdir -p /root/deploy-mp && install -m 755 deploy/entry.sh /root/deploy-mp/entry.sh
install -m 644 deploy/gms-multiplayer.service /etc/systemd/system/
printf 'MP_SHARED_SECRET=%s\n' '<the value in /root/55gms/.env>' > /etc/gms-multiplayer.env && chmod 600 /etc/gms-multiplayer.env
systemctl daemon-reload && systemctl enable --now gms-multiplayer
curl -s 127.0.0.1:8093/api/mp/health
```

- `/root/.ssh/authorized_keys`: the deploy key's line starts with `command="/root/deploy-mp/entry.sh",no-pty,no-port-forwarding,no-agent-forwarding,no-X11-forwarding`. Repo secrets: `DEPLOY_SSH_KEY` (its private half), `DEPLOY_HOST`, `DEPLOY_KNOWN_HOSTS`.
- Caddyfile, in the catch-all site block, ahead of the app (next to the Wisp route):

  ```
  @mp path /api/mp/*
  handle @mp {
      reverse_proxy 127.0.0.1:8093
  }
  ```

  then `caddy validate --config /etc/caddy/Caddyfile && systemctl reload caddy`.

- When `deploy/entry.sh` changes, copy it to `/root/deploy-mp/entry.sh` again. The unit is installed by each deploy from the release it deploys.
