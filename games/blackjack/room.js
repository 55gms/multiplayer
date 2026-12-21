// One Last Stop Blackjack table: a private solo table, a shared table at a
// stop (up to five seats), or an Express race (two to four players, ten hands
// on race stacks). The rules are table.js's Round; this file paces it with
// timers, takes the stakes and pays the results.
//
// Seats hold { ws, name, account, stack, bet, ... }. A seat's index is its
// player id in the Round. Someone who leaves mid-round keeps their seat,
// marked gone, until the round is paid: their hands stand and an account's
// stake is still settled with 55GMS.
import { log } from "../../src/log.js";
import { placeBet, racePrize, settle } from "./accounts.js";
import { Round, SEATS, Shoe, START_CHIPS, stopById } from "./table.js";

const BET_MS = 12_000; // betting closes this long after the first bet
const CARD_MS = 350;
const DEALER_MS = 450;
const TURN_MS = 20_000;
const RESULTS_MS = 3000;
const RACE_START_MS = 10_000;
const RACE_END_MS = 10_000; // longest wait for race prizes before the end
export const RACE_SEATS = 4;
const RACE_HANDS = 10;
const RACE_STACK = 1000;
const GUEST_STACK = START_CHIPS;
const IDLE_MS = 10 * 60_000;
const EMOTE_MS = 2000;
const MISSES = 2;
const EMOTES = new Set(["nice", "ouch", "allaboard", "wow", "gg", "zzz"]);
const ACTIONS = new Set(["hit", "stand", "double", "split", "surrender"]);
const ALPHABET = "ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const FIRST = ["Lucky", "Quiet", "Bold", "Sleepy", "Swift", "Golden", "Sly", "Happy", "Mellow", "Brave", "Velvet", "Foggy"];
const SECOND = ["Otter", "Fox", "Heron", "Badger", "Lynx", "Moose", "Gecko", "Raven", "Panda", "Koala", "Bison", "Finch"];

// Express races play the platform's rules with their own limits.
const RACE_STOP = { ...stopById("platform"), min: 10, max: 500 };

// Unbiased 0..n-1 from the platform's cryptographic generator.
export function random(n) {
  const limit = Math.floor(2 ** 32 / n) * n;
  const word = new Uint32Array(1);
  do crypto.getRandomValues(word);
  while (word[0] >= limit);
  return word[0] % n;
}

// [0, 1) with 53 random bits, for the shoe.
function rng() {
  const words = new Uint32Array(2);
  crypto.getRandomValues(words);
  return ((words[0] >>> 5) * 67108864 + (words[1] >>> 6)) / 9007199254740992;
}

export const randomCode = (length) => Array.from({ length }, () => ALPHABET[random(ALPHABET.length)]).join("");

export function send(ws, message) {
  if (!ws || ws.readyState !== ws.OPEN) return;
  if (ws.bufferedAmount > 65536) return ws.terminate();
  ws.send(JSON.stringify(message));
}

export function end(ws, message) {
  send(ws, { t: "end", message });
  ws.close();
}

export class Room {
  // mode: "solo" | "table" | "race". onClose(room) runs once, when it empties.
  constructor({ mode, stop, code = null, onClose }) {
    // Unique across restarts too: 55GMS applies each bet and settle source once.
    this.id = randomCode(14);
    this.mode = mode;
    this.stop = mode === "race" ? RACE_STOP : stop;
    this.code = code;
    this.onClose = onClose;
    this.seats = Array(mode === "solo" ? 1 : mode === "race" ? RACE_SEATS : SEATS).fill(null);
    this.shoe = new Shoe(this.stop.decks, rng);
    this.phase = mode === "race" ? "waiting" : "betting";
    this.deadline = null;
    this.timer = null;
    this.round = null;
    this.roundNo = 0;
    this.dealt = null; // cards shown so far while the deal goes out
    this.busy = false; // waiting on 55GMS to take a stake
    this.closed = false;
    this.race = mode === "race" ? { hand: 0, winners: null } : null;
  }

  // ---- Seats ----

  get people() {
    return this.seats.filter((s) => s && !s.gone);
  }

  get live() {
    return this.phase === "deal" || this.phase === "play" || this.phase === "dealer";
  }

  canJoin(uuid) {
    if (this.closed || !this.seats.includes(null)) return false;
    if (this.mode === "race" && this.phase !== "waiting") return false;
    return !uuid || !this.seats.some((s) => s?.account?.uuid === uuid);
  }

  freeName(wanted) {
    const taken = new Set(this.seats.map((s) => s?.name));
    if (wanted) {
      let name = wanted;
      for (let i = 2; taken.has(name); i++) name = `${wanted} ${i}`;
      return name;
    }
    let name;
    do name = `${FIRST[random(FIRST.length)]} ${SECOND[random(SECOND.length)]}`;
    while (taken.has(name));
    return name;
  }

  add(ws, { name, account }) {
    const index = this.seats.indexOf(null);
    const stack = this.mode === "race" ? RACE_STACK : account ? account.chips : GUEST_STACK;
    const seat = {
      ws, account, stack,
      name: account ? account.handle : this.freeName(name),
      bet: 0, extra: 0, misses: 0, streak: 0, gone: false, emoteAt: 0, activeAt: Date.now(),
    };
    this.seats[index] = seat;
    ws.room = this;
    ws.seat = seat;
    if (this.mode === "race") this.countdown();
    else this.publish();
  }

  remove(ws) {
    const seat = ws.seat;
    if (!seat || seat.gone) return;
    ws.seat = null;
    ws.room = null;
    seat.ws = null;
    seat.gone = true;
    const index = this.seats.indexOf(seat);
    // A stake in play keeps the seat until the round is paid.
    if (!(this.live && seat.bet > 0)) this.seats[index] = null;
    if (this.closed) return;
    if (!this.people.length) {
      if (!this.live) return this.close();
      if (!this.busy) this.fastForward();
      return; // a stake call in flight finishes the round when it returns
    }
    if (this.phase === "waiting") return this.countdown();
    // A race down to one player is over.
    if (this.mode === "race" && this.phase === "betting" && this.people.length < 2) return this.finishRace();
    if (this.phase === "betting" && this.allBet()) return this.closeBetting();
    if (this.phase === "play" && !this.busy && this.round.toAct?.id === index) return this.play();
    this.publish();
  }

  kick(seat, message) {
    const { ws } = seat;
    if (!ws) return;
    this.remove(ws);
    end(ws, message);
  }

  close() {
    if (this.closed) return;
    this.closed = true;
    clearTimeout(this.timer);
    this.timer = null;
    this.onClose?.(this);
  }

  after(ms, step) {
    clearTimeout(this.timer);
    this.timer = setTimeout(() => this.guard("timer", step), ms);
  }

  // Runs a step of the table; a bug in one table is logged, not fatal.
  guard(where, step) {
    try {
      const result = step();
      if (result?.catch) result.catch((err) => this.failed(where, err));
    } catch (err) {
      this.failed(where, err);
    }
  }

  failed(where, err) {
    log("blackjack_error", { where, room: this.id, error: String(err?.stack || err) });
  }

  // ---- What each player is sent ----

  seatView(s) {
    if (!s) return null;
    return {
      name: s.name,
      account: Boolean(s.account),
      avatar: s.account?.avatar ?? null,
      back: s.account?.back ?? null,
      title: s.account?.title ?? null,
      stack: s.stack,
      bet: s.bet,
      out: this.isOut(s),
      left: s.gone,
    };
  }

  isOut(s) {
    if (this.mode === "race" && this.phase !== "waiting" && s.stack <= 0 && !s.bet) return true;
    if (!this.round || this.phase === "betting" || this.phase === "waiting") return false;
    return !this.round.players.some((p) => p.id === this.seats.indexOf(s));
  }

  // The round while the deal goes out: only the first `dealt` cards, in the
  // order they are dealt (each player, then the dealer, twice), hole card down.
  dealView() {
    const view = this.round.view();
    const players = view.players.length;
    const shown = (i) => Math.floor(this.dealt / (players + 1)) + (this.dealt % (players + 1) > i ? 1 : 0);
    for (let i = 0; i < players; i++) {
      const hand = view.players[i].hands[0];
      hand.cards = hand.cards.slice(0, shown(i));
    }
    view.dealer = view.dealer.slice(0, shown(players)).map((c, i) => (i === 1 ? null : c));
    view.phase = "deal";
    view.turn = null;
    return view;
  }

  stateFor(seat) {
    const you = this.seats.indexOf(seat);
    const round = this.round ? (this.dealt !== null ? this.dealView() : this.round.view()) : null;
    const turn = this.phase === "play" && !this.busy ? this.round?.toAct : null;
    return {
      t: "state",
      code: this.code,
      mode: this.mode,
      stop: this.stop.id,
      phase: this.phase,
      deadline: this.deadline,
      you,
      seats: this.seats.map((s) => this.seatView(s)),
      round,
      options: turn && turn.id === you ? this.round.options(seat.stack) : [],
      race: this.race
        ? { hand: this.race.hand, of: RACE_HANDS, stacks: this.seats.map((s) => (s && !s.gone ? s.stack : null)), winners: this.race.winners }
        : null,
    };
  }

  publish() {
    if (this.closed) return;
    for (const seat of this.seats) if (seat?.ws) send(seat.ws, this.stateFor(seat));
  }

  // ---- Messages from a seated player ----

  message(ws, m) {
    const seat = ws.seat;
    if (!seat) return;
    seat.activeAt = Date.now();
    if (m.t === "bet") this.bet(seat, m.amount);
    else if (m.t === "act") this.act(seat, m.a, m.serial);
    else if (m.t === "emote") this.emote(seat, m.e);
    else if (m.t === "leave") {
      this.remove(ws);
      ws.close();
    }
  }

  emote(seat, e) {
    if (!EMOTES.has(e)) return;
    const now = Date.now();
    if (now - seat.emoteAt < EMOTE_MS) return;
    seat.emoteAt = now;
    const index = this.seats.indexOf(seat);
    for (const s of this.seats) if (s?.ws) send(s.ws, { t: "emote", seat: index, e });
  }

  // Kicks anyone who has sent nothing for a long time (run every 20 s).
  sweep(now) {
    for (const seat of this.seats)
      if (seat?.ws && now - seat.activeAt > IDLE_MS) this.kick(seat, "You were away for a while, so your seat went to the next passenger.");
  }

  // ---- Express race: waiting for players ----

  countdown() {
    if (this.phase !== "waiting") return;
    const count = this.people.length;
    if (count >= RACE_SEATS) return this.startRace();
    if (count < 2) {
      clearTimeout(this.timer);
      this.deadline = null;
    } else if (this.deadline === null) {
      this.deadline = Date.now() + RACE_START_MS;
      this.after(RACE_START_MS, () => this.startRace());
    }
    this.publish();
  }

  startRace() {
    if (this.closed || this.phase !== "waiting") return;
    this.race.hand = 1;
    for (const s of this.people) s.stack = RACE_STACK;
    this.openBetting();
  }

  // ---- Betting ----

  openBetting() {
    if (this.closed) return;
    clearTimeout(this.timer);
    for (let i = 0; i < this.seats.length; i++) if (this.seats[i]?.gone) this.seats[i] = null;
    if (!this.people.length) return this.close();
    this.round = null;
    this.dealt = null;
    this.phase = "betting";
    this.deadline = null;
    for (const s of this.people) {
      s.bet = 0;
      s.extra = 0;
      // A guest who runs dry boards again with a fresh table stack.
      if (this.mode !== "race" && !s.account && s.stack < this.stop.min) s.stack = GUEST_STACK;
    }
    // Races always have a clock; a shared table's starts with the first bet.
    if (this.mode === "race") {
      this.deadline = Date.now() + BET_MS;
      this.after(BET_MS, () => this.closeBetting());
    }
    this.publish();
  }

  // The players who could bet this round.
  bettors() {
    return this.people.filter((s) => this.mode !== "race" || s.stack > 0);
  }

  allBet() {
    const bettors = this.bettors();
    return bettors.length > 0 && bettors.every((s) => s.bet > 0);
  }

  // The smallest and largest bet a seat may make now.
  limits(seat) {
    const { min, max } = this.stop;
    if (this.mode === "race") return [Math.min(min, seat.stack), Math.min(max, seat.stack)];
    // An account's balance is 55GMS's to check: it may have changed elsewhere.
    if (seat.account) return [min, max];
    return [min, Math.min(max, seat.stack)];
  }

  bet(seat, amount) {
    if (this.phase !== "betting" || this.busy || !Number.isSafeInteger(amount)) return;
    const [lo, hi] = this.limits(seat);
    if (hi <= 0 || amount < lo || amount > hi) return;
    seat.bet = amount;
    if (this.allBet()) return this.closeBetting();
    if (this.mode === "table" && this.deadline === null) {
      this.deadline = Date.now() + BET_MS;
      this.after(BET_MS, () => this.closeBetting());
    }
    this.publish();
  }

  source(seat, extra) {
    const base = `bj:${this.id}:${this.roundNo}:${seat.account.uuid}`;
    return extra === undefined ? base : `${base}:${extra}`;
  }

  // Closes the betting window: 55GMS takes each account's stake (a refused or
  // unanswered one sits the player out), guests and racers pay from their
  // table stacks, and the cards go out.
  closeBetting() {
    this.guard("bet", () => this.takeStakes());
  }

  async takeStakes() {
    if (this.closed || this.phase !== "betting" || this.busy) return;
    clearTimeout(this.timer);
    this.deadline = null;
    if (this.mode === "race") for (const s of this.bettors()) if (!s.bet) s.bet = this.limits(s)[0];
    const stakers = this.seats.filter((s) => s && s.bet > 0);
    if (!stakers.length) return this.openBetting();
    this.roundNo++;
    this.phase = "deal";
    this.busy = true;
    this.publish();
    await Promise.all(
      stakers.map(async (s) => {
        if (this.mode === "race" || !s.account) {
          s.stack -= s.bet;
          return;
        }
        const answer = await placeBet(s.account.uuid, this.source(s, 0), s.bet);
        if (answer.chips !== undefined && !answer.refused) s.stack = answer.chips;
        else {
          if (answer.refused && answer.chips !== null && answer.chips !== undefined) s.stack = answer.chips;
          s.bet = 0;
        }
      }),
    );
    this.busy = false;
    if (this.closed) return;
    const players = this.seats.map((s, id) => (s && s.bet > 0 ? { id, bet: s.bet } : null)).filter(Boolean);
    if (!players.length) return this.openBetting();
    if (this.shoe.due) this.shoe.shuffle();
    this.round = new Round(this.stop, this.shoe, players);
    this.round.deal();
    if (!this.people.length) return this.fastForward();
    this.dealt = 0;
    const cards = 2 * (players.length + 1);
    const next = () => {
      this.dealt++;
      if (this.dealt >= cards) {
        this.dealt = null;
        return this.play();
      }
      this.publish();
      this.after(CARD_MS, next);
    };
    next();
  }

  // ---- Playing the hands ----

  // Moves the round on to whoever acts next, or to the dealer.
  play() {
    if (this.closed) return;
    clearTimeout(this.timer);
    if (!this.people.length) return this.fastForward();
    while (this.round.phase === "play") {
      const turn = this.round.toAct;
      const seat = this.seats[turn.id];
      if (seat && !seat.gone) break;
      this.round.timeout(); // a player who left stands
    }
    if (this.round.phase !== "play") return this.dealerTurn();
    this.phase = "play";
    const turn = this.round.toAct;
    if (this.mode === "solo") this.deadline = null;
    else {
      const serial = this.round.serial;
      this.deadline = Date.now() + TURN_MS;
      this.after(TURN_MS, () => this.timedOut(turn.id, serial));
    }
    this.publish();
  }

  timedOut(id, serial) {
    if (this.closed || this.busy || this.phase !== "play" || this.round.serial !== serial) return;
    const seat = this.seats[id];
    this.round.timeout();
    if (seat) seat.misses++;
    this.play();
    if (seat?.ws && seat.misses >= MISSES) this.kick(seat, "You missed two turns, so your seat went to the next passenger.");
  }

  act(seat, a, serial) {
    this.guard("act", () => this.move(seat, a, serial));
  }

  async move(seat, a, serial) {
    const id = this.seats.indexOf(seat);
    if (this.phase !== "play" || this.busy || !ACTIONS.has(a) || serial !== this.round.serial) return;
    const turn = this.round.toAct;
    if (turn?.id !== id || !this.round.options(seat.stack).includes(a)) return;
    seat.misses = 0;
    if ((a === "double" || a === "split") && seat.account && this.mode !== "race") {
      // 55GMS takes the second stake before the move is made.
      this.busy = true;
      clearTimeout(this.timer);
      this.deadline = null;
      this.publish();
      const answer = await placeBet(seat.account.uuid, this.source(seat, ++seat.extra), turn.hand.bet);
      this.busy = false;
      if (this.closed) return;
      if (answer.chips !== undefined && !answer.refused) {
        seat.stack = answer.chips;
        // Nothing moves the turn while the stake is taken, so this cannot miss.
        if (this.round.act(id, a, Infinity) < 0) log("blackjack_stake_unused", { room: this.id, source: this.source(seat, seat.extra) });
      } else if (answer.refused && answer.chips !== null && answer.chips !== undefined) seat.stack = answer.chips;
      return this.play();
    }
    const cost = this.round.act(id, a, seat.stack);
    if (cost < 0) return;
    if (this.mode === "race" || !seat.account) seat.stack -= cost;
    this.play();
  }

  // ---- The dealer and the results ----

  dealerTurn() {
    this.phase = "dealer";
    this.deadline = null;
    this.publish();
    const step = () => {
      if (this.closed) return;
      if (this.round.dealerStep()) {
        this.publish();
        this.after(DEALER_MS, step);
      } else this.finishRound();
    };
    this.after(DEALER_MS, step);
  }

  // Pays the round: guests and racers on their table stacks, accounts through
  // 55GMS, whose answer is what the player then sees.
  finishRound(quiet = false) {
    clearTimeout(this.timer);
    const results = this.round.settle();
    this.phase = "done";
    this.deadline = Date.now() + RESULTS_MS;
    for (const result of results) {
      const seat = this.seats[result.id];
      if (!seat) continue;
      if (this.mode === "race" || !seat.account) {
        seat.stack += result.paid;
        continue;
      }
      if (result.net > 0) seat.streak++;
      else if (result.net < 0) seat.streak = 0;
      const body = {
        uuid: seat.account.uuid,
        source: this.source(seat),
        paid: result.paid,
        staked: result.staked,
        stop: this.stop.id,
        events: result.events,
        won: result.net > 0,
        streak: seat.streak,
      };
      settle(body).then((answer) => {
        if (!answer || typeof answer !== "object") return;
        const chips = Number(answer.chips);
        if (Number.isFinite(chips)) seat.stack = chips;
        if (Array.isArray(answer.stops)) seat.account.stops = answer.stops.filter((s) => typeof s === "string");
        send(seat.ws, {
          t: "you",
          chips: Number.isFinite(chips) ? chips : null,
          peak: Number(answer.peak) || 0,
          stops: seat.account.stops,
          newStops: Array.isArray(answer.newStops) ? answer.newStops : [],
          achievements: Array.isArray(answer.achievements) ? answer.achievements : [],
        });
        this.publish();
      }).catch((err) => this.failed("settle", err));
    }
    if (quiet) return;
    this.publish();
    this.after(RESULTS_MS, () => this.afterResults());
  }

  afterResults() {
    if (this.closed) return;
    if (this.mode !== "race") return this.openBetting();
    // Ten hands, or nobody left to race: the biggest stack wins.
    if (this.race.hand >= RACE_HANDS || this.bettors().length < 2) return this.finishRace();
    this.race.hand++;
    this.openBetting();
  }

  // Nobody is left at a round in play: stand what is left, deal the dealer
  // out and pay it (accounts' stakes are still settled), then close.
  fastForward() {
    if (this.closed || this.busy) return;
    clearTimeout(this.timer);
    if (this.round && this.round.phase !== "done") {
      while (this.round.phase === "play") this.round.timeout();
      this.finishRound(true); // nobody to show it to: pay without the pauses
    }
    this.close();
  }

  // ---- Express race: the finish ----

  finishRace() {
    if (this.race.winners) return;
    this.guard("race", () => this.raceOver());
  }

  async raceOver() {
    clearTimeout(this.timer);
    for (let i = 0; i < this.seats.length; i++) if (this.seats[i]?.gone) this.seats[i] = null;
    const standing = this.people;
    if (!standing.length) return this.close();
    const best = Math.max(...standing.map((s) => s.stack));
    const winners = standing.filter((s) => s.stack === best);
    this.race.winners = winners.map((s) => this.seats.indexOf(s));
    this.round = null;
    this.phase = "done";
    this.deadline = null;
    this.publish();
    const prizes = [];
    // Prizes need at least two accounts racing, so nobody farms them alone.
    if (standing.filter((s) => s.account).length >= 2) {
      for (const s of winners) {
        if (!s.account) continue;
        prizes.push(
          racePrize(s.account.uuid, `race:${this.id}:${s.account.uuid}`).then((answer) => {
            if (!answer || typeof answer !== "object") return;
            const chips = Number(answer.chips);
            send(s.ws, {
              t: "you",
              race: true,
              chips: Number.isFinite(chips) ? chips : null,
              prize: Number(answer.prize) || 0,
              achievements: Array.isArray(answer.achievements) ? answer.achievements : [],
            });
          }).catch((err) => this.failed("prize", err)),
        );
      }
    }
    const pause = new Promise((resolve) => setTimeout(resolve, RESULTS_MS));
    const cap = new Promise((resolve) => setTimeout(resolve, RACE_END_MS));
    await Promise.race([Promise.all([pause, ...prizes]), cap]);
    if (this.closed) return;
    const names = winners.map((s) => s.name);
    const who = names.length === 1 ? names[0] : `${names.slice(0, -1).join(", ")} and ${names.at(-1)}`;
    for (const s of this.seats) {
      if (!s?.ws) continue;
      const won = winners.includes(s);
      const message = won
        ? winners.length > 1 ? `You tied for the Express with ${best.toLocaleString("en-US")} chips.` : `You won the Express with ${best.toLocaleString("en-US")} chips.`
        : `${who} won the Express with ${best.toLocaleString("en-US")} chips.`;
      const { ws } = s;
      ws.seat = null;
      ws.room = null;
      end(ws, message);
    }
    this.close();
  }
}
