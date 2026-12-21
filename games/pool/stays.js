// Winner Stays: up to six people, two at the table and the rest in a queue,
// watching. The winner keeps their seat; the loser goes to the back of the
// queue and the front of the queue takes their seat and breaks. With fewer
// than two people the table waits. Every shot has a 45 s clock, so nobody
// holds up the queue, and three clocks run out in a row lose the game.
import { Table } from "./tables.js";

export const STAYS_PEOPLE = 6;
const CLOCK = 45;
const RESULTS_MS = 4000;
const MISSED = 3;
const WAITING = { player: 0, phase: "waiting", reason: "Waiting for a challenger" };

export class StaysTable extends Table {
  constructor({ code = null, onClose }) {
    super({ mode: "stays", rules: { clock: CLOCK }, code, onClose });
    this.queue = [];
    this.turn = { ...WAITING };
  }

  get people() {
    return [...this.seats.filter(Boolean), ...this.queue];
  }

  get audience() {
    return this.people.filter((p) => p.ws);
  }

  queueView() {
    return this.queue.map((p) => ({ name: p.name, cat: p.looks?.cat ?? null }));
  }

  canJoin(uuid) {
    if (this.closed || this.people.length >= STAYS_PEOPLE) return false;
    return !uuid || !this.people.some((p) => p.account?.uuid === uuid);
  }

  add(p) {
    this.queue.push(p);
    this.seat(p);
    this.fill();
  }

  // Seats the front of the queue in any empty seat, and racks up when both
  // are taken; otherwise sends everyone the new queue.
  fill() {
    if (this.turn.phase !== "waiting") return this.broadcast();
    let newcomer = null;
    for (const seat of [0, 1]) {
      if (this.seats[seat] || !this.queue.length) continue;
      this.seats[seat] = this.queue.shift();
      this.seats[seat].streak = 0;
      newcomer = seat;
    }
    if (this.seats[0] && this.seats[1]) return this.reset(newcomer ?? 0);
    this.rackUp(0);
    this.publish({ ...WAITING });
  }

  remove(ws) {
    const p = this.unseat(ws);
    if (!p || this.closed) return;
    const queued = this.queue.indexOf(p);
    if (queued >= 0) this.queue.splice(queued, 1);
    else {
      const seat = this.seats.indexOf(p);
      if (seat >= 0) this.seats[seat] = null;
      // A game cut short counts for nobody; the one still seated stays on.
      if (seat >= 0 && this.turn.phase !== "over") {
        clearTimeout(this.clock);
        clearInterval(this.sim);
        this.clock = this.sim = null;
        this.turn = { ...WAITING };
      }
    }
    if (!this.people.length) return this.close();
    this.fill();
  }

  forfeitsOnClock(p) {
    return p && p.missed >= MISSED;
  }

  ended(turn) {
    this.later(RESULTS_MS, () => this.rotate(turn.player));
  }

  rotate(winner) {
    const seat = 1 - winner;
    const loser = this.seats[seat];
    if (loser) {
      this.seats[seat] = null;
      this.queue.push(loser);
    }
    this.turn = { ...WAITING };
    this.fill();
  }
}
