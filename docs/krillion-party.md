# Puffer Party

What krillion.io's Party client (its Next.js chunks, snapshotted into 55GMS) sends and expects, and the rules `games/krillion/room.js` plays by. The client was read from its bundle: the room shape and the rules come from the preview fixtures it ships (`buildFixture`, `buildFlowFixture`), the API from its party module. The constants (`DEFAULT_SETTINGS`, `QUICK_PLAY_TABLES`, the timings) are the client's own.

## The game

- Players sit in a ring (seat order). The host starts a room of 2 or more; a quick play table starts itself once it has its size's minimum (`duel` 2, `trio` 3, `party` 4–6 after a 15 s gather, `crowd` 8–10 after 20 s), at once when full.
- A 3 s countdown, then a random player holds the puffer and a category is dealt: the prompt nobody alive has seen if there is one (the page sends the keys of categories it has seen), never one already dealt this game.
- The holder types; a known answer (aliases count, "the …" may be dropped) not used yet in this category passes the puffer to the next living player and fills the answerer's meter by its tier (plankton 10, too clever 15, schooler 30, rare 60, deep cut 85, krillion 100). A full meter (`meterTarget`, 600) is a heart, up to `maxLives`. Anything else is rejected (`miss` or `repeat`) and the holder keeps it.
- Each category's puffer has a hidden fuse of 10–30 s from when it is dealt. It pops on whoever holds it then, but never before they have held it for `minTurnMs` (8 s). A pop costs a life; at 0 the player is out with the place of how many were left. After a pop the next living player gets a new category after 1.5 s.
- A category that takes `threshold` answers (6–12, a tenth of its answer table) is cleared: a new one is dealt after 1.3 s, with a new fuse.
- The last one floating wins. If every other player leaves, the one left wins; if nobody is left, nobody does.
- A player who leaves mid-game is out (they cannot come back into it). Mid-game newcomers watch and are dealt into the next game. After a game, players press again (or have auto-join on) to sit in the next lobby.
- Host tools: settings (lobby only, not on quick play tables), chat on/off, mute, remove, ban (by 55GMS account, or by address for guests; one room only; not on a player in a rated game once its countdown starts). Reports are logged.
- A quick play table whose countdown loses players below its size's minimum goes back to gathering.

## Identity

Each call carries the page's token from 55GMS (`/api/krillion/party/token`): `"guest"`, or a signed-in account's scoped token, which 55GMS's `/api/krillion/internal/verify` turns into `{ uuid, handle, rating }`. Signed-in players play under their handle and have one seat at a time (`seated-elsewhere`); rated quick play is for them only. A seat is its `playerKey`, which the page keeps per room and rejoins with.

## HTTP (`/api/mp/krillion/…`)

| Call | Body | Answer |
| --- | --- | --- |
| `GET rooms[?cursor=n]` | | `{ rooms: [{ code, hostName, players, maxPlayers, phase, queue?, rated?, rating?, lobbySince? }], nextCursor }`, public rooms 50 at a time, lobbies first |
| `GET activity` | | `{ players }` |
| `POST rooms` | `name, character, isPrivate, replace?, seen, guestToken` | `{ code, playerId, playerKey }` |
| `POST rooms/<code>/join` | `name, character, playerKey?, replace?, seen, guestToken` | `{ code, playerId, playerKey }`; the same seat for a known key or account |
| `POST quick-play` | `name, character, size, rated, from?/moveFrom?, fromKey?, replace?, seen, guestToken` | `{ code, playerId, playerKey, quickPlay: "joined" \| "created" }`, or `{ stay: true }` when a waiting table (`from`) has nowhere fuller to go |
| `POST rooms/<code>/act` | `playerKey, action, guestToken` | `{ ok, submit?, room }` (used when the socket is down, and for `leave` on unload) |
| `POST rating` | `guestToken` | `{ rating: { rating, games, wins, peak, recent: [{ gameId, delta }] } \| null, account, merged: 0 }` |

Errors are `{ ok: false, error }` with a status; `401 { code: "guest-token" }` makes the page fetch a new token, `409 { code: "seated-elsewhere", room }` offers to leave the other room, `404` is no such room.

## Socket (`/api/mp/krillion/rooms/<code>/ws?key=<playerKey>&token=…`)

JSON text frames with a type in `t`. The server sends `snap` (`room`) on connect and on `sync`, then `patch`es: `{ base, v, now, set?, players?, drop?, events?, eventsLength?, chat?, chatLength? }`, applied only on top of version `base` (else the page asks for `sync`). `ack` answers an `act` (`cid, ok, status, error?, submit?`). `pong` answers `ping`. `removed` (`message`) and `gone` end the connection, closed 4403 and 4410; an unknown room closes 4404, an unknown key 4403.

Actions (`{ t: "act", cid, action }`): `typing {text}` (holder only, 40 chars), `submit {text}` → `submit: { accepted, tier?, answer?, why? }`, `start`, `again`, `auto-join {enabled}`, `settings {settings}`, `chat {text}`, `chat-enabled {enabled}`, `moderate {playerId, action: mute|unmute|remove|ban}`, `report {playerId, reason, …}`, `leave`, `ping`.

## The room

`{ code, version, phase: lobby|countdown|round|over, settings, hostId, players, holderId, holderSince, category: { index, text, threshold, accepted }, countdownEndsAt, winnerId, gameNumber, gameId, chatEnabled, events, chat, now }`, plus `queue, rated, gatherEndsAt` on quick play tables. `holderSince` may be in the future (the pause after a pop or a cleared category). Times are the server's clock; the page corrects by `now`.

A player: `{ id, name, character, seat, isHost, connected, lives, meter, alive, answers, pops, best, typing, lastAnswer: { text, tier }, place, autoJoin, ready, observer?, chatMuted?, rating?, ratingDelta? }`. `ready` in the lobby is "sitting at the table"; in a game it marks who joins the next one.

Events (the last 80, by `seq`, each with `at`): `lobby`, `join {playerId}`, `countdown {endsAt}`, `start {holderId}`, `category {why: start|pop|cleared, index, holderId}`, `pass {from, to, answer, tier}`, `reject {playerId, text, why}`, `spare {playerId, lives}`, `pop {playerId, livesLeft}`, `out {playerId, place}`, `win {playerId}`. Chat (the last 60): `{ id, at, playerId, name, text }`, `playerId` null for the room's own lines.

## Ratings

A rated table's places go to 55GMS's `/api/krillion/internal/game` (`{ gameId, queue, players: [{ uuid, place }] }`), which applies each `gameId` once: Elo over every pair at the table, K 32 shared over the opponents. Its answer (`players: { uuid: { rating, delta } }`) is shown on the room's results; a result 55GMS cannot take yet is retried.
