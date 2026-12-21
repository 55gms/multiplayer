// A league game: one account against a computer rival, at the rival's skill
// and by its house rules. The computer thinks for 1.1 to 1.6 s, shows its cue
// once or twice ({t:"aim"}), then shoots through the same path as a player.
// The table waits while the player is away and closes three minutes after
// they disconnect; {t:"rival"} for the same rival within that time picks the
// game up again.
import { planShot } from "./aim.js";
import { canPlaceRule } from "./league.js";
import { angleTo, targets } from "./table.js";
import { send, Table } from "./tables.js";

const AWAY_MS = 180_000;
const THINK_MS = [1100, 1600];
const PLACE_MS = [600, 1000];
const BREAK_POWER = 92;
const PLACE_STEP = 50;
// Aim and power without error, to compare cue ball spots.
const EXACT = { aim: 0, power: 0 };
const middle = () => 0.5;
const between = ([low, high]) => low + Math.random() * (high - low);

export class RivalTable extends Table {
  constructor({ rival, player, onClose }) {
    super({ mode: "rival", rules: rival.rules, onClose });
    this.rival = rival;
    this.away = null;
    this.seats[0] = player;
    this.seats[1] = { ws: null, account: null, name: rival.name, looks: null, streak: 0, missed: 0, emoteAt: 0, bot: true };
    this.seat(player);
    this.reset(0);
  }

  get uuid() {
    return this.seats[0].account.uuid;
  }

  get here() {
    return Boolean(this.seats[0].ws);
  }

  clockRuns() {
    return this.here;
  }

  // The player is back (or opened the game in another tab).
  attach(ws, account) {
    const p = this.seats[0];
    clearTimeout(this.away);
    this.away = null;
    if (p.ws && p.ws !== ws) {
      const old = p.ws;
      this.unseat(old);
      send(old, { t: "end", message: "This game moved to another tab." });
      old.close();
    }
    p.ws = ws;
    p.account = account;
    p.looks = account.looks;
    this.seat(p);
    // A fresh clock, and the computer carries on if it was its turn.
    if (this.turn.phase === "aim" || this.turn.phase === "place") this.publish(this.turn);
    else this.broadcast();
  }

  // A disconnect: hold the game, stop the clocks and the computer.
  remove(ws) {
    if (this.unseat(ws) !== this.seats[0] || this.closed) return;
    clearTimeout(this.clock);
    this.clock = null;
    this.deadline = null;
    for (const timer of this.timers) clearTimeout(timer);
    this.timers.clear();
    clearTimeout(this.away);
    this.away = setTimeout(() => this.guard("away", () => this.close("The table closed.")), AWAY_MS);
  }

  leave(ws) {
    this.unseat(ws);
    this.close("You left the table.");
  }

  close(message) {
    clearTimeout(this.away);
    super.close(message);
  }

  rematchFrom(seat) {
    if (seat === 0) this.reset(1 - this.breaker);
  }

  published() {
    const { phase, player } = this.turn;
    if (player !== 1 || !this.here) return;
    if (phase === "place") {
      const seq = this.seq;
      this.later(between(PLACE_MS), () => {
        if (seq !== this.seq) return;
        this.placeCue();
        this.publish({ player: 1, phase: "aim", reason: "Cue ball placed" });
      });
    } else if (phase === "aim") this.think();
  }

  // The balls the computer may play at, and the one pocket the 8 must go to
  // under last-pocket rules.
  targets() {
    const list = targets(this.balls, this.groups[1]);
    const last = this.memo.lastHole[1];
    const only = this.rules.lastPocket && list.length === 1 && list[0].n === 8 && Number.isInteger(last) ? last : null;
    return { list, only };
  }

  plan() {
    const { skill } = this.rival;
    if (this.opening) {
      // Break: straight at the head ball, hard.
      return {
        angle: angleTo(this.balls[0], this.balls[1]) + (Math.random() - 0.5) * skill.aim,
        power: Math.max(5, Math.min(100, Math.round(BREAK_POWER + (Math.random() - 0.5) * (skill.power || 0)))),
        pocket: 0,
      };
    }
    const { list, only } = this.targets();
    return planShot(this.balls, list, skill, only);
  }

  think() {
    const seq = this.seq;
    const plan = this.plan();
    const delay = between(THINK_MS);
    const call = this.calling ? plan.pocket : null;
    const spin = { side: 0, top: 0 };
    // One or two looks at the shot, closing in on the real angle.
    const looks = Math.random() < 0.5 ? [0.45] : [0.3, 0.65];
    looks.forEach((at, i) => {
      const drift = (looks.length - i) * 0.06 * (Math.random() < 0.5 ? -1 : 1);
      this.later(delay * at, () => {
        if (seq === this.seq) this.preview(1, plan.angle + drift, plan.power, spin, call);
      });
    });
    this.later(delay, () => {
      if (seq === this.seq && this.turn.phase === "aim") this.shoot(1, plan.angle, plan.power, spin, call);
    });
  }

  // Ball in hand: the spot with the easiest planned shot, or the spot
  // finishRules chose when nothing beats it.
  placeCue() {
    const cue = this.balls[0];
    const home = { x: cue.x, y: cue.y };
    const ok = (p) => canPlaceRule(this.balls, p, this.rules, this.turn.kitchen);
    let best = null;
    if (this.opening) {
      const spot = { x: 250, y: 250 };
      if (ok(spot)) best = { spot };
    } else {
      const { list, only } = this.targets();
      const score = (spot) => {
        Object.assign(cue, spot);
        return planShot(this.balls, list, EXACT, only, middle).score;
      };
      if (ok(home)) best = { spot: home, score: score(home) };
      for (let x = PLACE_STEP; x < 1000; x += PLACE_STEP) {
        for (let y = PLACE_STEP; y < 500; y += PLACE_STEP) {
          const spot = { x, y };
          if (!ok(spot)) continue;
          const s = score(spot);
          if (!best || s < best.score) best = { spot, score: s };
        }
      }
    }
    Object.assign(cue, best?.spot ?? home, { vx: 0, vy: 0, down: false });
  }
}
