# 8 Ball Pool

`/api/mp/pool/ws`: JSON over WebSocket, one object per message with its type in `t`, at most 1 KB a message. The game is `misc/eight-ball-pool/` in 55gms/assets; its page is `static/misc/eight-ball-pool/index.html` in 55GMS, which also keeps the accounts (`routes/pool.js`).

- `table.js` the physics, `aim.js` the computer's aim (`planShot`), `league.js` the six rivals and their house rules (`finishRules`, `clockFoul`, `canPlaceRule`). All three are byte-identical with the files of the same names in assets, where guests play in the browser. Change them in both, together.
- `tables.js` one table: seats, turns, shot clocks, the shot simulation, results to 55GMS; `DuelTable` (two people).
- `rival.js` `RivalTable`: an account against a computer rival.
- `stays.js` `StaysTable`: Winner Stays.
- `accounts.js` the calls to 55GMS's `/api/pool/internal/*` (`verify`, `result`).
- `index.js` sockets, the first message, quick matching and codes.

Every shot is simulated here; clients animate the same input, and the state sent after the balls settle replaces whatever they drew. A process runs up to 128 tables of any kind, each simulating at most one shot at a time. New sockets stop at 56 shared connections per IP, leaving the last eight for other games.

## Tables

| Mode | First message | Who | Rules | Clock |
| --- | --- | --- | --- | --- |
| duel | `{t:"quick", token?}`, `{t:"host", token?}`, `{t:"join", code, token?}` | two people | none | none; the table closes after 3 minutes without a shot |
| rival | `{t:"rival", rival, token}` | one account against the rival | the rival's | the rival's (Ash and Lucky: 25 s) |
| stays | `{t:"stays", token?}`, `{t:"stays", host: true, token?}`, `{t:"stays", code, token?}` | up to 6 people | none | 45 s a shot |

- **Tokens.** A token comes from 55GMS's `POST /api/pool/token` and makes the player an account: their handle and equipped looks are shown, and their results are reported. A token 55GMS does not know ends the connection, and so does a token when 55GMS cannot be reached: an account never plays as a guest without knowing. Without `MP_SHARED_SECRET` tokens are ignored, everyone is a guest and `rival` is refused. Guests get a made-up name.
- **duel** works as it always has: `quick` pairs with the waiting player or waits (`{t:"waiting"}`), `host` waits with a 6-letter code (`{t:"waiting", code}`), `join` takes one. One account cannot play itself. The table closes when either player leaves.
- **rival** needs the rival in the account's `open` list from `/internal/verify` ("Beat Pip to open The Rooftop" otherwise). The computer thinks for 1.1 to 1.6 s, sends one or two `aim` previews, then `shot` with its call. It breaks straight at the head ball at about 92 power. With ball in hand it places the cue on the spot (on a 50-unit grid, behind the head string under kitchen rules) with the easiest planned shot, or keeps the spot `finishRules` chose when nothing beats it. The game never expires while the player is connected. On a disconnect the clock and the computer stop and the table waits 3 minutes: `{t:"rival"}` with the same rival from the same account picks it up again (another tab takes it over); a different rival closes it. `{t:"leave"}` closes it at once. Rematches start at once, the break alternating.
- **stays** without a code joins the busiest public room with space, else opens one; `host: true` opens a private one with a code (in `state.code`); `code` joins that one. Everyone arrives at the back of the queue. With two people seated the game starts; the newcomer breaks. After a game, 4 s on the result, then the loser goes to the back of the queue and the front of the queue sits in their seat. With only two people they simply play again. Three shot clocks run out in a row lose the game. Someone who leaves mid-game ends it with no result; the other player stays seated with their streak. While fewer than two people are here, `state.phase` is `"waiting"`. `rematch` is ignored.

## Rules and clocks

Every table finishes shots with `league.js`'s `finishRules(balls, groups, player, shot, rules, memo, opening)`: the table keeps one `memo()` per game (`lastHole`), and `opening` is true until the first shot of the rack has been taken (a clock that runs out on the break leaves it true). Under call-pocket rules (`rules.call`) a `shoot` after the break must carry `call`, a pocket index 0 to 5, or it is ignored. Under a clock (`rules.clock`, or 45 s in Winner Stays) every aim or place turn carries `deadline` (ms since the epoch); when it passes, `clockFoul` gives the other player ball in hand. Ball in hand with `kitchen: true` must be placed with `x <= KITCHEN_X` (250).

## Results

When a game ends, each account at the table is sent to `/internal/result`:

```js
{ uuid, source: "pool:<table id>:<game no>:<uuid>", kind: "rival" | "online", rival /* rival tables */,
  won, opponentAccount, events: ["combo", "breakEight"] /* that player's shots this game */,
  runOut /* won, took the last shot, and only one visit to the table */, streak /* the winner's wins in a row here; 0 for the loser */ }
```

Duels and Winner Stays are `online`. 55GMS decides the coins; its answer goes to that player as `{t:"you", coins, paid, open, newRival, achievements}`. A result that fails is sent again after 1, 3, 10, 30 and 60 s, then logged as `pool_result_dropped` with the whole request; a 4xx other than 403 and 429 (such as 409 `locked`) is final and logged as `pool_result_refused`.

## Messages

Client to server, after the first message (all but `emote` and `leave` carry the state's `seq`, and are ignored otherwise):

- `{t:"aim", seq, angle, power, spin?, call?}` a cue preview, at most 20 a second, passed on to everyone else at the table
- `{t:"shoot", seq, angle, power, spin?, call?}` `power` an integer 5 to 100, `spin {side, top}` within the unit circle (center ball when missing), `call` a pocket index under call rules
- `{t:"place", seq, x, y}` ball in hand
- `{t:"rematch", seq}` after a game (duel: both must ask; rival: at once)
- `{t:"emote", e}` with `e` one of `nice ouch lucky gg wow hiss`, one per 2 s per person
- `{t:"leave"}`

Server to client:

- `{t:"waiting", code?}` a duel host waiting
- `{t:"state", …}` after every turn, and when people come and go (not while a shot rolls)
- `{t:"aim", angle, power, spin, call?}` someone else's preview (the rival's too)
- `{t:"shot", angle, power, spin, call?}` a shot to animate; `call` under call rules after the break
- `{t:"rematch"}` a duel opponent wants another game
- `{t:"emote", seat, e}` `seat` -1 for someone in the queue
- `{t:"you", coins, paid, open, newRival, achievements}` 55GMS's answer for your game
- `{t:"end", message}` then the socket closes

```js
{
  t: "state",
  seat: 0,               // your seat index, -1 watching from the queue (the same as you)
  you: 0,
  seq: 12,               // echo it in aim, shoot, place and rematch
  balls: [...],          // table.js balls; [0] is the cue ball
  groups: ["Solids", "Stripes"] | [null, null],
  player: 1,             // whose turn, or the winner when over
  phase: "aim" | "place" | "over" | "waiting",
  reason: "Nice shot",
  kitchen: false,        // ball in hand behind the head string only
  events: [],            // the last shot's: combo, breakEight
  mode: "duel" | "rival" | "stays",
  code: "K7MQ2D" | null, // private Winner Stays rooms
  rules: { call, clock, kitchen, lastPocket }, // {} for duels, { clock: 45 } for Winner Stays
  deadline: 1766275200000 | null,
  names: ["jay", "Old Tom"],
  looks: [{ cue, felt, balls, cat, title } | null, null], // accounts' equipped items; null for guests and rivals
  rival: "tom" | null,
  queue: [{ name, cat }],  // Winner Stays, front first; [] elsewhere
  lastHole: [null, 4],     // each player's last group pocket, for last-pocket rules
}
```
