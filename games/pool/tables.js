// One pool table: two seats, the balls, whose turn it is and the server's own
// simulation of every shot. Three kinds share it:
//   duel   two people, from quick, host and join (DuelTable, below)
//   rival  one account against a computer rival (rival.js)
//   stays  Winner Stays, two at the table and a queue watching (stays.js)
// Every shot is decided by table.js and league.js's finishRules with the
// table's rules; clocks run out through clockFoul. When a game ends, each
// account at the table is reported to 55GMS, which answers with its coins.
import { randomInt } from "node:crypto";
import { log } from "../../src/log.js";
import { reportResult } from "./accounts.js";
import { canPlaceRule, clockFoul, finishRules, memo, RUN_OUT_VISITS } from "./league.js";
import { pockets, rack, startShot, step, STROKE_SECONDS, TICK } from "./table.js";

const ALPHABET = "ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const EMOTES = new Set(["nice", "ouch", "lucky", "gg", "wow", "hiss"]);
const EMOTE_MS = 2000;
const AIM_MS = 50; // at most 20 cue previews a second
const DUEL_IDLE_MS = 180_000;
const FIRST = ["Lucky", "Quiet", "Bold", "Sleepy", "Swift", "Golden", "Sly", "Happy", "Mellow", "Brave", "Velvet", "Foggy"];
const SECOND = ["Tabby", "Calico", "Tom", "Kitten", "Moggy", "Whisker", "Paws", "Mouser", "Ginger", "Sooty", "Patch", "Tiger"];

export const randomCode = (length) => Array.from({ length }, () => ALPHABET[randomInt(ALPHABET.length)]).join("");
const guestName = () => `${FIRST[randomInt(FIRST.length)]} ${SECOND[randomInt(SECOND.length)]}`;
const live = (phase) => phase === "aim" || phase === "place";

export function send(ws, message) {
  if (!ws || ws.readyState !== ws.OPEN) return;
  if (ws.bufferedAmount > 65536) return ws.terminate();
  ws.send(JSON.stringify(message));
}

export function end(ws, message) {
  send(ws, { t: "end", message });
  ws.close();
}

// Someone at a table or in a Winner Stays queue. account is from
// accounts.js's verifyToken, or null for a guest.
export function person(ws, account) {
  return {
    ws,
    account,
    name: account?.handle || guestName(),
    looks: account?.looks ?? null,
    streak: 0, // games won in a row at this table
    missed: 0, // shot clocks run out in a row
    emoteAt: 0,
  };
}

// A pocket index, or null.
const pocketOf = (value) => (Number.isInteger(value) && value >= 0 && value < pockets.length ? value : null);

export class Table {
  constructor({ mode, rules = {}, code = null, onClose = null }) {
    // Unique across restarts too: 55GMS applies each result source once.
    this.id = randomCode(14);
    this.mode = mode;
    this.rules = rules;
    this.code = code;
    this.onClose = onClose;
    this.rival = null;
    this.seats = [null, null];
    this.seq = 0;
    this.gameNo = 0;
    this.turn = null;
    this.deadline = null;
    this.closed = false;
    this.clock = null; // the shot clock
    this.sim = null; // the shot being simulated
    this.idle = null; // duel tables: closes them after three quiet minutes
    this.timers = new Set(); // everything else: the computer's moves, Winner Stays' pauses
    this.nextAim = 0;
    this.rackUp(0);
  }

  // ---- Who is here ----

  // The people sent every state, aim and shot.
  get audience() {
    return this.seats.filter((p) => p?.ws);
  }

  seat(p) {
    if (!p.ws) return;
    p.ws.table = this;
    p.ws.person = p;
  }

  // Lifts a socket off the table. Each kind decides what that does to the game.
  unseat(ws) {
    const p = ws.person;
    ws.table = null;
    ws.person = null;
    if (p?.ws === ws) p.ws = null;
    return p;
  }

  remove(ws) {
    this.unseat(ws);
  }

  // {t:"leave"}; the same as disconnecting unless a kind says otherwise.
  leave(ws) {
    this.remove(ws);
  }

  close(message) {
    if (this.closed) return;
    this.closed = true;
    this.stopTimers();
    clearTimeout(this.idle);
    for (const p of this.audience) {
      const { ws } = p;
      this.unseat(ws);
      end(ws, message);
    }
    this.onClose?.(this);
  }

  stopTimers() {
    clearTimeout(this.clock);
    clearInterval(this.sim);
    this.clock = this.sim = null;
    for (const timer of this.timers) clearTimeout(timer);
    this.timers.clear();
  }

  later(ms, fn) {
    const timer = setTimeout(() => {
      this.timers.delete(timer);
      this.guard("timer", fn);
    }, ms);
    this.timers.add(timer);
  }

  // Runs a step of the table; a bug in one table is logged, not fatal.
  guard(where, fn) {
    try {
      fn();
    } catch (err) {
      this.failed(where, err);
    }
  }

  failed(where, err) {
    log("pool_error", { where, table: this.id, error: String(err?.stack || err) });
  }

  // ---- A game ----

  rackUp(breaker) {
    this.breaker = breaker;
    this.balls = rack();
    this.groups = [null, null];
    this.memo = memo();
    this.opening = true;
    this.visits = [0, 0];
    this.atTable = null;
    this.events = [new Set(), new Set()];
    this.rematch = null;
    for (const p of this.seats) if (p) p.missed = 0;
  }

  reset(breaker) {
    this.gameNo++;
    this.rackUp(breaker);
    this.publish({ player: breaker, phase: "aim", reason: "Break" });
  }

  get clockSeconds() {
    return this.rules.clock || 0;
  }

  // Whether the shot clock runs now (rival tables stop it while the player is away).
  clockRuns() {
    return true;
  }

  // The shot on the table needs a called pocket.
  get calling() {
    return Boolean(this.rules.call) && !this.opening;
  }

  publish(turn) {
    if (this.closed) return;
    clearTimeout(this.clock);
    this.clock = null;
    // A visit starts each time the table passes to the other player.
    if (live(turn.phase) && turn.player !== this.atTable) {
      this.atTable = turn.player;
      this.visits[turn.player]++;
    }
    this.turn = turn;
    this.seq++;
    this.deadline = null;
    if (this.clockSeconds && live(turn.phase) && this.clockRuns()) {
      const seq = this.seq;
      this.deadline = Date.now() + this.clockSeconds * 1000;
      this.clock = setTimeout(() => this.guard("clock", () => this.clockRanOut(seq)), this.clockSeconds * 1000);
    }
    this.broadcast();
    this.published();
  }

  // After each publish: duels restart their idle timer, rivals think.
  published() {}

  // Sends everyone the table as it is, without starting a new turn. Not while
  // a shot rolls: the state after it settles carries any change.
  broadcast() {
    if (this.closed || !this.turn || this.turn.phase === "rolling") return;
    for (const p of this.audience) send(p.ws, this.stateFor(p));
  }

  queueView() {
    return [];
  }

  stateFor(p) {
    const you = this.seats.indexOf(p);
    return {
      t: "state",
      seat: you,
      seq: this.seq,
      balls: this.balls,
      groups: this.groups,
      ...this.turn,
      kitchen: Boolean(this.turn.kitchen),
      events: this.turn.events ?? [],
      mode: this.mode,
      code: this.code,
      rules: this.rules,
      deadline: this.deadline,
      names: this.seats.map((s) => s?.name ?? null),
      looks: this.seats.map((s) => s?.looks ?? null),
      rival: this.rival?.id ?? null,
      queue: this.queueView(),
      lastHole: this.memo.lastHole,
      you,
    };
  }

  clockRanOut(seq) {
    if (seq !== this.seq || !live(this.turn?.phase)) return;
    const { player } = this.turn;
    const p = this.seats[player];
    if (p) p.missed++;
    if (this.forfeitsOnClock(p)) {
      return this.finish({ phase: "over", player: 1 - player, reason: "Three shot clocks missed", events: [] }, null);
    }
    this.publish(clockFoul(player, this.rules, this.balls));
  }

  forfeitsOnClock() {
    return false;
  }

  // ---- Messages ----

  message(ws, m) {
    if (m.t === "emote") return this.emote(ws, m.e);
    if (m.t === "leave") {
      this.leave(ws);
      return ws.close();
    }
    const seat = this.seats.indexOf(ws.person);
    if (seat >= 0) this.action(seat, m);
  }

  emote(ws, e) {
    const p = ws.person;
    if (!p || !EMOTES.has(e)) return;
    const now = Date.now();
    if (now - p.emoteAt < EMOTE_MS) return;
    p.emoteAt = now;
    const seat = this.seats.indexOf(p);
    for (const q of this.audience) send(q.ws, { t: "emote", seat, e });
  }

  rematchFrom() {}

  action(seat, m) {
    if (!this.turn || m.seq !== this.seq) return;
    const { player, phase } = this.turn;
    if (phase === "over") {
      if (m.t === "rematch") this.rematchFrom(seat);
      return;
    }
    if (player !== seat || !live(phase)) return;
    if (phase === "place") {
      if (m.t !== "place" || !Number.isFinite(m.x) || !Number.isFinite(m.y)) return;
      const spot = { x: m.x, y: m.y };
      if (!canPlaceRule(this.balls, spot, this.rules, this.turn.kitchen)) return;
      this.seats[seat].missed = 0;
      Object.assign(this.balls[0], spot);
      return this.publish({ player, phase: "aim", reason: "Cue ball placed" });
    }
    if (!Number.isFinite(m.angle) || !Number.isInteger(m.power) || m.power < 5 || m.power > 100) return;
    // Clients without a spin picker still play center-ball shots.
    const { angle, power, spin = { side: 0, top: 0 } } = m;
    if (!Number.isFinite(spin?.side) || !Number.isFinite(spin?.top) ||
        Math.hypot(spin.side, spin.top) > 1.000001) return;
    const contact = { side: spin.side, top: spin.top };
    const call = pocketOf(m.call);
    if (m.t === "aim") {
      const now = Date.now();
      if (now < this.nextAim) return;
      this.nextAim = now + AIM_MS;
      return this.preview(seat, angle, power, contact, call);
    }
    if (m.t !== "shoot") return;
    if (this.calling && call === null) return;
    this.shoot(seat, angle, power, contact, call);
  }

  // A cue preview for everyone but the shooter.
  preview(seat, angle, power, spin, call) {
    const message = { t: "aim", angle, power, spin };
    if (this.calling && call !== null) message.call = call;
    const shooter = this.seats[seat];
    for (const p of this.audience) if (p !== shooter) send(p.ws, message);
  }

  shoot(seat, angle, power, spin, call) {
    const p = this.seats[seat];
    if (p) p.missed = 0;
    clearTimeout(this.clock);
    clearTimeout(this.idle);
    this.clock = null;
    this.deadline = null;
    this.turn = { ...this.turn, phase: "rolling" };
    const shot = startShot(this.balls, this.groups[seat], angle, power, spin);
    const message = { t: "shot", angle, power, spin };
    if (this.calling) shot.call = message.call = call;
    for (const q of this.audience) send(q.ws, message);
    // Clients animate the same input. Only this simulation decides the next
    // turn, and the snapshot replaces any drift or missed frames.
    // Leave every screen time to animate the cue before the first tick.
    let windup = Math.round(STROKE_SECONDS / TICK);
    this.sim = setInterval(() => {
      try {
        for (let i = 0; i < 6; i++) {
          if (windup > 0) {
            windup--;
            continue;
          }
          if (step(this.balls, TICK, shot, silent)) continue;
          clearInterval(this.sim);
          this.sim = null;
          this.settle(seat, shot);
          break;
        }
      } catch (err) {
        clearInterval(this.sim);
        this.sim = null;
        this.failed("shot", err);
        this.close("Something went wrong at the table.");
      }
    }, TICK * 6000);
  }

  settle(seat, shot) {
    const turn = finishRules(this.balls, this.groups, seat, shot, this.rules, this.memo, this.opening);
    this.opening = false;
    for (const e of turn.events ?? []) this.events[seat].add(e);
    if (turn.phase === "over") return this.finish(turn, seat);
    this.publish(turn);
  }

  // A game is over: shooter took the last shot (null when the clock ended it).
  finish(turn, shooter) {
    const winner = turn.player;
    // A run-out: the winner never gave up the table after their first visit.
    const runOut = shooter === winner && this.visits[winner] === RUN_OUT_VISITS;
    const [w, l] = [this.seats[winner], this.seats[1 - winner]];
    if (w) w.streak++;
    if (l) l.streak = 0;
    this.publish(turn);
    for (const seat of [0, 1]) {
      const p = this.seats[seat];
      if (p?.account) this.report(p, seat === winner, seat, runOut);
    }
    this.ended(turn);
  }

  // After a game ends: Winner Stays moves the queue on.
  ended() {}

  report(p, won, seat, runOut) {
    const { uuid } = p.account;
    const body = {
      uuid,
      source: `pool:${this.id}:${this.gameNo}:${uuid}`,
      kind: this.rival ? "rival" : "online",
      ...(this.rival ? { rival: this.rival.id } : {}),
      won,
      opponentAccount: Boolean(this.seats[1 - seat]?.account),
      events: [...this.events[seat]].slice(0, 64),
      runOut: won && runOut,
      streak: won ? p.streak : 0,
    };
    reportResult(body)
      .then((answer) => {
        if (!answer || typeof answer !== "object") return;
        if (Array.isArray(answer.open)) p.account.open = answer.open.filter((id) => typeof id === "string");
        send(p.ws, {
          t: "you",
          coins: Number.isFinite(Number(answer.coins)) ? Number(answer.coins) : null,
          paid: Number(answer.paid) || 0,
          open: p.account.open,
          newRival: typeof answer.newRival === "string" ? answer.newRival : null,
          achievements: Array.isArray(answer.achievements) ? answer.achievements : [],
        });
      })
      .catch((err) => this.failed("result", err));
  }
}

function silent() {}

// Two people: the first message was quick, host or join. The table closes when
// either leaves, or after three minutes without a shot.
export class DuelTable extends Table {
  constructor({ host, code = null, onClose }) {
    super({ mode: "duel", code, onClose });
    this.seats[0] = host;
    this.seat(host);
    this.expire();
  }

  get paired() {
    return Boolean(this.seats[1]);
  }

  expire() {
    clearTimeout(this.idle);
    this.idle = setTimeout(() => this.guard("idle", () => this.close("Table closed after three minutes of inactivity.")), DUEL_IDLE_MS);
  }

  published() {
    this.expire();
  }

  join(p) {
    this.seats[1] = p;
    this.seat(p);
    this.reset(0);
  }

  rematchFrom(seat) {
    if (this.rematch === seat) return;
    if (this.rematch !== null) return this.reset(1 - this.breaker);
    this.rematch = seat;
    send(this.seats[1 - seat]?.ws, { t: "rematch" });
  }

  remove(ws) {
    this.unseat(ws);
    this.close("Your opponent left the table.");
  }
}
