// One no-limit Hold'em table. The multiplayer server runs it for online games
// and the browser runs the same file for games against the computer.
import { best, describe, random, score, shuffled } from "./hands.js";
import { botName, decide, temper } from "./bots.js";

export const SEATS = 6;
export const STACK = 1000;
export const SMALL = 5;
export const BIG = 10;
// Bots keep one seat free, so a new player can sit down at once.
const FILL = SEATS - 1;
const BROKE_MS = 120_000;
const WAIT_MS = 600_000;

const newPlayer = (name, bot) => ({
  name, bot, stack: STACK, cards: [], bet: 0, total: 0, won: 0, last: "", misses: 0,
  inHand: false, folded: false, acted: false, shown: false, gone: false,
});
const isLive = (p) => Boolean(p?.inHand && !p.folded);

export class Table {
  // clock: ms a person has to act, 0 for no limit. update(): the table
  // changed. kick(player, message): the player must leave.
  constructor({ clock = 0, bots = true, update, kick = () => {} }) {
    Object.assign(this, { clock, bots, update, kick });
    this.seats = Array(SEATS).fill(null);
    this.queue = [];
    this.phase = "wait";
    this.board = [];
    this.button = random(SEATS);
    this.lastBig = null;
    this.hand = 0;
    this.turn = 0;
    this.toAct = -1;
    this.result = null;
  }

  static player(name) {
    return newPlayer(name, null);
  }

  people() {
    return [...this.seats, ...this.queue].filter((p) => p && !p.bot && !p.gone);
  }

  live() {
    return this.seats.filter(isLive);
  }

  next(from, test) {
    for (let i = 1; i <= SEATS; i++) {
      const seat = (from + i) % SEATS;
      if (this.seats[seat] && test(this.seats[seat])) return seat;
    }
    return -1;
  }

  after(ms, step) {
    clearTimeout(this.timer);
    this.deadline = Date.now() + ms;
    this.timer = setTimeout(step, ms);
  }

  // ---- Coming and going ----

  join(p) {
    this.queue.push(p);
    if (this.phase === "wait") return this.begin();
    this.seatQueue();
    this.update();
  }

  leave(p) {
    clearTimeout(p.broke);
    p.gone = true;
    if (this.queue.includes(p)) {
      this.queue = this.queue.filter((other) => other !== p);
      return this.update();
    }
    const seat = this.seats.indexOf(p);
    if (seat < 0) return;
    if (!p.inHand || this.phase === "show" || this.phase === "wait") {
      this.seats[seat] = null;
      return this.phase === "wait" ? this.begin() : this.update();
    }
    // Their chips stay in the pot, so the seat is only cleared after the hand.
    // Someone already all in keeps their claim, as at a real table.
    if (isLive(p) && p.stack && this.live().length > 1 && this.phase !== "run") {
      p.folded = true;
      p.last = "Left";
    }
    if (this.phase === "bet" && (this.live().length === 1 || !this.needs(this.seats[this.toAct])))
      return this.advance(this.toAct);
    this.update();
  }

  close() {
    clearTimeout(this.timer);
    for (const p of this.people()) clearTimeout(p.broke);
    this.update = () => {};
  }

  setBots(on) {
    this.bots = on;
    if (this.phase === "wait") this.begin();
    else this.update();
  }

  rebuy(p) {
    if (p.stack || p.gone || !this.seats.includes(p)) return;
    if (p.inHand && this.phase !== "show" && this.phase !== "wait") return;
    clearTimeout(p.broke);
    p.broke = null;
    p.stack = STACK;
    if (this.phase === "wait") this.begin();
    else this.update();
  }

  seatQueue(evict) {
    while (this.queue.length) {
      let free = this.seats.flatMap((p, i) => (p ? [] : [i]));
      if (!free.length && evict) free = this.seats.flatMap((p, i) => (p.bot ? [i] : []));
      if (!free.length) return;
      this.seats[free[random(free.length)]] = this.queue.shift();
    }
  }

  // ---- A hand ----

  begin() {
    clearTimeout(this.timer);
    const { seats } = this;
    seats.forEach((p, i) => {
      if (p && (p.gone || (p.bot && (!this.bots || !p.stack)))) seats[i] = null;
    });
    this.seatQueue(true);
    const spare = () => seats.filter(Boolean).length;
    while (spare() > FILL && seats.some((p) => p?.bot)) seats[seats.findIndex((p) => p?.bot)] = null;
    while (this.bots && spare() < FILL) {
      const free = seats.flatMap((p, i) => (p ? [] : [i]));
      const name = botName(seats.filter(Boolean).map((p) => p.name));
      seats[free[random(free.length)]] = newPlayer(name, temper());
    }

    this.board = [];
    this.result = null;
    this.toAct = -1;
    for (const p of seats) {
      if (!p) continue;
      Object.assign(p, {
        cards: [], bet: 0, total: 0, won: 0, last: "",
        inHand: p.stack > 0, folded: false, acted: false, shown: false,
      });
      if (!p.stack && this.clock && !p.broke)
        p.broke = setTimeout(() => this.kick(p, "You ran out of chips and your seat was given up."), BROKE_MS);
    }
    const ready = this.live();
    if (ready.length < 2 || ready.every((p) => p.bot)) {
      for (const p of ready) p.inHand = false;
      this.phase = "wait";
      if (this.clock)
        this.after(WAIT_MS, () => {
          for (const p of this.people()) this.kick(p, "The table closed after ten minutes without a game.");
        });
      return this.update();
    }

    this.hand++;
    this.street = 0;
    this.deck = shuffled();
    for (const p of ready) p.cards = [this.deck.pop(), this.deck.pop()];
    this.button = this.next(this.button, isLive);
    // With two players the dealer posts the small blind; advance past a
    // repeat big blind when play narrows to heads-up.
    if (ready.length === 2 && this.seats[this.next(this.button, isLive)] === this.lastBig)
      this.button = this.next(this.button, isLive);
    const small = ready.length === 2 ? this.button : this.next(this.button, isLive);
    const big = this.next(small, isLive);
    this.lastBig = this.seats[big];
    this.pay(this.seats[small], SMALL);
    this.pay(this.seats[big], BIG);
    this.seats[small].last = "Small blind";
    this.seats[big].last = "Big blind";
    this.openStreet(BIG);
    this.advance(big);
  }

  openStreet(bet) {
    this.currentBet = bet;
    this.minRaise = BIG;
    this.raises = 0;
  }

  pay(p, amount) {
    const paid = Math.min(amount, p.stack);
    p.stack -= paid;
    p.bet += paid;
    p.total += paid;
  }

  pot() {
    return this.seats.reduce((sum, p) => sum + (p?.total || 0), 0);
  }

  // What the player must match, and whether anyone is left to bet against.
  facing(p) {
    const others = this.live().filter((other) => other !== p);
    if (others.some((other) => other.stack)) return { price: this.currentBet, open: true };
    return { price: Math.max(0, ...others.map((other) => other.bet)), open: false };
  }

  needs(p) {
    if (!isLive(p) || !p.stack) return false;
    const { price, open } = this.facing(p);
    return p.bet < price || (!p.acted && open);
  }

  options(p) {
    const { price, open } = this.facing(p);
    const call = Math.min(p.stack, Math.max(0, price - p.bet));
    const max = p.bet + p.stack;
    // An all-in smaller than a full raise does not let someone who has already
    // acted raise again.
    const reopened = !p.acted || this.currentBet - p.bet >= this.minRaise;
    return {
      call, max, min: Math.min(max, this.currentBet + this.minRaise),
      canRaise: open && reopened && p.stack > call,
    };
  }

  advance(from) {
    clearTimeout(this.timer);
    if (this.live().length === 1) return this.finish();
    const seat = this.next(from, (p) => this.needs(p));
    if (seat < 0) return this.closeStreet();
    this.phase = "bet";
    this.toAct = seat;
    this.turn++;
    const p = this.seats[seat];
    if (p.bot) this.after(800 + random(1300), () => this.act(p, this.think(p)));
    else if (this.clock) this.after(this.clock, () => this.expire(p));
    this.update();
  }

  think(p) {
    return decide({
      cards: p.cards, board: this.board, opponents: this.live().length - 1, pot: this.pot(),
      options: this.options(p), currentBet: this.currentBet, raises: this.raises,
      stack: p.stack, big: BIG, style: p.bot,
    });
  }

  expire(p) {
    p.misses++;
    this.act(p, { a: this.options(p).call ? "fold" : "call" });
    if (p.misses > 1) this.kick(p, "You were away for two turns, so you left the table.");
  }

  // Returns whether the move was legal. "call" also means check.
  act(p, { a, to }) {
    if (this.phase !== "bet" || this.seats[this.toAct] !== p) return false;
    const { call, min, max, canRaise } = this.options(p);
    if (a === "fold") {
      p.folded = true;
      p.last = "Fold";
    } else if (a === "call") {
      this.pay(p, call);
      p.last = !call ? "Check" : p.stack ? "Call" : "All in";
    } else if (a === "raise") {
      if (!canRaise || !Number.isInteger(to) || to < min || to > max) return false;
      const by = to - this.currentBet;
      this.pay(p, to - p.bet);
      p.last = !p.stack ? "All in" : this.currentBet ? "Raise" : "Bet";
      this.minRaise = Math.max(this.minRaise, by);
      this.currentBet = to;
      this.raises++;
    } else return false;
    p.acted = true;
    this.advance(this.toAct);
    return true;
  }

  // Gives back the part of a bet nobody matched.
  refund() {
    const bets = this.seats.map((p) => p?.bet || 0);
    const top = Math.max(...bets);
    const p = this.seats[bets.indexOf(top)];
    const extra = top - Math.max(...bets.filter((_, i) => i !== bets.indexOf(top)));
    if (!isLive(p) || extra <= 0) return;
    p.bet -= extra;
    p.total -= extra;
    p.stack += extra;
  }

  closeStreet() {
    this.refund();
    this.toAct = -1;
    // Nobody can bet any more: turn the hands over and deal the rest.
    const run = this.live().filter((p) => p.stack).length < 2;
    if (run) for (const p of this.live()) p.shown = true;
    this.phase = run ? "run" : "deal";
    this.after(run ? 1500 : 800, () => this.nextStreet());
    this.update();
  }

  nextStreet() {
    for (const p of this.seats) {
      if (!p) continue;
      p.bet = 0;
      p.acted = false;
      if (isLive(p) && p.stack) p.last = "";
    }
    if (this.street === 3 || this.live().length === 1) return this.finish();
    this.street++;
    for (let i = this.street === 1 ? 3 : 1; i; i--) this.board.push(this.deck.pop());
    this.openStreet(0);
    this.advance(this.button);
  }

  finish() {
    this.refund();
    this.phase = "show";
    this.toAct = -1;
    const live = this.live();
    if (live.length === 1) {
      live[0].won = this.pot();
      this.result = { hand: "", best: [] };
    } else this.showdown(live);
    for (const p of this.seats) {
      if (!p) continue;
      p.stack += p.won;
      p.bet = 0;
    }
    this.after(live.length === 1 ? 2800 : 6000, () => this.begin());
    this.update();
  }

  showdown(live) {
    for (const p of live) {
      p.shown = true;
      p.value = score([...p.cards, ...this.board]);
      p.last = describe(p.value);
    }
    // One pot per amount a remaining player put in. Anything folded players
    // put in above that goes to the last one.
    const levels = [...new Set(live.map((p) => p.total))].sort((a, b) => a - b);
    let below = 0;
    levels.forEach((level, i) => {
      const cap = i === levels.length - 1 ? Infinity : level;
      const amount = this.seats.reduce((sum, p) => sum + (p ? Math.max(0, Math.min(p.total, cap) - below) : 0), 0);
      const entitled = live.filter((p) => p.total >= level);
      const top = Math.max(...entitled.map((p) => p.value));
      const winners = entitled.filter((p) => p.value === top);
      const share = Math.floor(amount / winners.length);
      let odd = amount - share * winners.length;
      // Odd chips go to the first winners after the dealer.
      for (let s = 1; s <= SEATS; s++) {
        const p = this.seats[(this.button + s) % SEATS];
        if (!winners.includes(p)) continue;
        p.won += share + (odd > 0 ? 1 : 0);
        odd--;
      }
      below = level;
    });
    const top = Math.max(...live.map((p) => p.value));
    const winners = live.filter((p) => p.value === top);
    this.result = {
      hand: describe(top),
      best: [...new Set(winners.flatMap((p) => best([...p.cards, ...this.board])))],
    };
  }

  // ---- What one player may see ----

  // Other players' cards are only ever included once they are turned over.
  view(viewer) {
    const acting = this.seats[this.toAct];
    const inPlay = viewer.cards.length && !viewer.folded && !viewer.gone;
    return {
      seat: this.seats.indexOf(viewer),
      phase: this.phase, hand: this.hand, turn: this.turn, toAct: this.toAct, button: this.button,
      board: this.board, pot: this.pot(), bots: this.bots, result: this.result,
      clock: acting && !acting.bot ? this.clock : 0,
      left: acting && !acting.bot && this.clock ? Math.max(0, this.deadline - Date.now()) : 0,
      hint: inPlay ? describe(score([...viewer.cards, ...this.board])) : "",
      options: acting === viewer ? { ...this.options(viewer), bet: viewer.bet, current: this.currentBet } : null,
      seats: this.seats.map((p) => p && {
        name: p.name, bot: Boolean(p.bot), stack: p.stack, bet: p.bet, won: p.won, last: p.last,
        inHand: p.inHand, folded: p.folded, gone: p.gone,
        cards: p === viewer || p.shown ? p.cards : p.cards.map(() => null),
      }),
    };
  }
}
