# Last Stop Blackjack

`/api/mp/blackjack/ws`: JSON over WebSocket, one object per message with its type in `t`, at most 1 KB a message. The game is `misc/blackjack/` in 55gms/assets; its page is `static/misc/blackjack/index.html` in 55GMS, which also keeps the accounts (`routes/blackjack.js`).

- `table.js` the rules: the six stops, the shoe and one `Round`. Byte-identical with `misc/blackjack/table.js` in 55gms/assets, where guests play solo in the browser. Change both together.
- `room.js` one table: seats, betting, pacing the round with timers, stakes and payouts, the Express race.
- `accounts.js` the calls to 55GMS's `/api/blackjack/internal/*` (`verify`, `bet`, `settle`, `race`).
- `index.js` sockets, the first message, quick matching and codes.

Every card comes from a shoe shuffled with `crypto.getRandomValues`. Every hand an account plays is dealt here and paid by 55GMS; this server never decides an account's balance.

## Tables

| Mode | Entered with | Seats | Who | Clocks |
| --- | --- | --- | --- | --- |
| solo | `{t:"solo", stop, token}` | 1 | accounts only (guests play solo in the browser) | none |
| table | `{t:"quick", stop, token?}`, `{t:"host", stop, token?, name?}`, `{t:"join", code, token?, name?}` | 5 | anyone; guests only at `platform` | betting 12 s after the first bet, turns 20 s |
| race | `{t:"race", token?}`, `{t:"host", race: true, token?, name?}`, `{t:"join", code, ...}` | 2 to 4 | anyone | starts 10 s after the second player (at once with four), betting 12 s, turns 20 s |

- A stop the player has not opened is refused: accounts may sit at the stops in `stops` from `/internal/verify`, guests only at `platform`.
- `quick` sits at the busiest public table at that stop with a free seat, else opens one. `host` opens a private table with a 6-letter code; `join` takes a code for a table or a race that has not started. An account cannot take two seats at one table.
- Guests at private tables keep the name they typed (letters, digits, `_ . ' -`, 12 characters); strangers get a made-up one. Accounts show their handle.
- A token 55GMS does not know ends the connection ("sign in again"), and so does a token when 55GMS cannot be reached: an account never plays as a guest without knowing. Without `MP_SHARED_SECRET` tokens are ignored and everyone is a guest.

## The round

1. **betting** Each player sends `{t:"bet", amount}`, an integer within the stop's min..max (guests and racers: also within their stack). A bet can be changed until the window closes: 12 s after the first bet, or as soon as every seated player has bet. Players with no bet sit the round out. Solo tables close as soon as the bet is in.
2. **deal** 55GMS takes each account's stake (`/internal/bet`, source `bj:<room>:<round>:<uuid>:0`); a refused or unanswered stake sits that player out; an unanswered one is voided with 55GMS (`/internal/void`) in the background, in case it was taken after all. Guests and racers pay from their table stacks. The cards go out one per 350 ms, with a state after each: each player, then the dealer, twice, the hole card face down.
3. **play** Hands in seat order. The player on turn sends `{t:"act", a, serial}` with `a` one of `hit stand double split surrender` and `serial` the round's current `serial` (anything else is ignored). An account's double or split is staked with 55GMS first (`...:1`, `:2`, ...); while that call runs, the state shows no options and no clock. A turn not taken in 20 s stands; two missed turns in a row give up the seat.
4. **dealer** The hole card turns over, then one card per 450 ms.
5. **done** Results for 3 s, then the next betting window. Each account's round is sent to `/internal/settle` (source `bj:<room>:<round>:<uuid>`, with `paid`, `staked`, `stop`, `events`, `won` and the player's current win `streak` at this table); the answer comes to that player as `{t:"you", chips, peak, stops, newStops, achievements}`. A settle that fails is sent again after 1, 3, 10, 30 and 60 s, then logged as `blackjack_settle_dropped` with the whole request so it can be put right by hand.

A guest whose stack falls below the stop's minimum gets a fresh 500 when the next betting window opens. Someone who leaves mid-round keeps their seat (shown with `left: true`) until the round is paid: their hands stand, and an account's stake is still settled. When everyone has left, the round is played out at once, paid, and the table closes. Anyone who sends nothing for 10 minutes is asked to leave.

## Express race

Two to four players, each with a race stack of 1,000 (not account chips), ten hands at the platform's rules with bets of 10 to 500. A player who does not bet bets the minimum (or all they have, when that is less); a player with nothing left sits out. After hand 10, or once fewer than two players have chips, the biggest stack wins and ties share. Players who leave forfeit. When at least two of the players still seated are accounts, each winning account is sent to `/internal/race` (source `race:<room>:<uuid>`) and gets the answer as `{t:"you", race: true, chips, prize, achievements}` (`prize` is 0 past 55GMS's daily cap). The last state has `race.winners`; then everyone gets `{t:"end", message}`.

## Messages

Client to server, once seated: `{t:"bet", amount}`, `{t:"act", a, serial}`, `{t:"emote", e}` (`nice ouch allaboard wow gg zzz`, one per 2 s; everyone at the table gets `{t:"emote", seat, e}`), `{t:"leave"}`.

Server to client, after every change:

```js
{
  t: "state",
  code: "K7MQ2D" | null,        // private tables and races
  mode: "solo" | "table" | "race",
  stop: "platform",             // races: "platform"
  phase: "waiting" | "betting" | "deal" | "play" | "dealer" | "done",
  deadline: 1766275200000 | null, // ms since the epoch: betting close, turn clock, race start, results end
  you: 2,                       // your seat index
  seats: [                      // 5 (race 4, solo 1); null for an empty seat
    { name, account: true, avatar, back, title, // cosmetics from equipped; null for guests (draw the default)
      stack, bet, out, left }   // stack: account chips (as 55GMS last said), table or race stack
  ],
  round: Round.view() | null,   // player ids are seat indexes; while dealing only the cards out so far
  options: ["hit", "stand", "double"], // yours, only on your turn
  race: { hand: 3, of: 10, stacks: [1000, null, 870, ...], winners: null | [seat] } | null,
}
```

`{t:"end", message}` closes the connection: a refused entry, a full table, a lost seat, the end of a race.
