// Last Stop Blackjack's rules: the stops along the line and one round at a
// table. Byte-identical in 55gms/assets misc/blackjack/table.js (guests play
// solo in the browser) and 55gms/multiplayer games/blackjack/table.js (every
// hand an account plays). No DOM, no Node: plain data and one class.

export const START_CHIPS = 500;
export const SEATS = 5;

// The line. A stop opens for good once the bank reaches `unlock`. `rules`
// switches on each stop's twist; the dealer stands on all 17s unless h17.
export const STOPS = [
  {
    id: "platform",
    name: "Platform Nine",
    host: "ollie",
    min: 5,
    max: 100,
    unlock: 0,
    decks: 6,
    rules: {},
    twist: "Plain rules. The dealer stands on every 17.",
  },
  {
    id: "dining",
    name: "Dining Car",
    host: "marguerite",
    min: 10,
    max: 250,
    unlock: 1500,
    decks: 6,
    rules: { charlie: true },
    twist: "Five cards without busting win 2:1 on the spot.",
  },
  {
    id: "mail",
    name: "Mail Car",
    host: "pell",
    min: 25,
    max: 500,
    unlock: 4000,
    decks: 2,
    rules: { suited: true },
    twist: "A two-deck shoe. A blackjack in one suit pays 2:1.",
  },
  {
    id: "sleeper",
    name: "Sleeper Car",
    host: "dot",
    min: 50,
    max: 1000,
    unlock: 10000,
    decks: 6,
    rules: { surrender: true },
    twist: "Turn in a fresh hand and get half your bet back.",
  },
  {
    id: "ghost",
    name: "The Ghost Car",
    host: "ghost",
    min: 100,
    max: 2500,
    unlock: 25000,
    decks: 8,
    rules: { h17: true, trips: true },
    twist: "The dealer hits soft 17. A 6-7-8 pays 3:1.",
  },
  {
    id: "terminus",
    name: "Last Stop",
    host: "stationmaster",
    min: 250,
    max: 10000,
    unlock: 75000,
    decks: 6,
    rules: { doubleAny: true, resplit: true },
    twist: "Double on any cards. Split up to four hands.",
  },
];

export const stopById = (id) => STOPS.find((s) => s.id === id) || STOPS[0];

// The stops a bank that has peaked at `peak` has opened.
export const stopsFor = (peak) =>
  STOPS.filter((s) => peak >= s.unlock).map((s) => s.id);

// A card is 0..51: suit = floor(c / 13), rank = c % 13 (0 = ace, 12 = king).
export const value = (c) => Math.min(10, (c % 13) + 1);
export const suitOf = (c) => Math.floor(c / 13);

export function score(cards) {
  const low = cards.reduce((s, c) => s + value(c), 0);
  const soft = low <= 11 && cards.some((c) => value(c) === 1);
  return { total: low + (soft ? 10 : 0), soft, low };
}
export const total = (cards) => score(cards).total;

// A shoe of `decks` decks, shuffled with rng() in [0, 1). It reshuffles at
// the cut card, three quarters in.
export class Shoe {
  constructor(decks, rng) {
    this.decks = decks;
    this.rng = rng;
    this.shuffle();
  }
  shuffle() {
    const cards = Array.from({ length: this.decks * 52 }, (_, i) => i % 52);
    for (let i = cards.length - 1; i > 0; i--) {
      const j = Math.floor(this.rng() * (i + 1));
      [cards[i], cards[j]] = [cards[j], cards[i]];
    }
    this.cards = cards;
    this.cut = Math.floor(cards.length / 4);
  }
  get due() {
    return this.cards.length <= this.cut;
  }
  draw() {
    if (!this.cards.length) this.shuffle();
    return this.cards.pop();
  }
}

const isNatural = (hand, players) =>
  hand.cards.length === 2 &&
  total(hand.cards) === 21 &&
  !hand.split &&
  players === 1;

// One round at one table. Players are { id, bet } in seat order. The caller
// paces it: deal(), then act() for each toAct until it is null, then
// dealerStep() until it returns false, then settle(). Each draw pushes onto
// a hand, so a snapshot after any call shows the new card.
//
// Hand outcomes: blackjack, charlie, win, push, loss, bust, surrender.
export class Round {
  constructor(stop, shoe, players) {
    this.stop = stop;
    this.rules = stop.rules;
    this.shoe = shoe;
    this.players = players.map(({ id, bet }) => ({
      id,
      hands: [{ cards: [], bet, split: false, doubled: false, done: false }],
    }));
    this.dealer = [];
    this.hidden = true;
    this.phase = "deal"; // deal, play, dealer, done
    this.turn = null; // { p, h }
    this.serial = 0; // bumps on every turn change, so stale clicks miss
  }

  deal() {
    for (let i = 0; i < 2; i++) {
      for (const p of this.players) p.hands[0].cards.push(this.shoe.draw());
      this.dealer.push(this.shoe.draw());
    }
    // The dealer peeks under an ace or a ten: a blackjack ends the round.
    if (total(this.dealer) === 21) {
      for (const p of this.players) p.hands[0].done = true;
      this.hidden = false;
      this.phase = "dealer";
      return;
    }
    for (const p of this.players)
      if (total(p.hands[0].cards) === 21) p.hands[0].done = true;
    this.phase = "play";
    this.advance();
  }

  get toAct() {
    if (this.phase !== "play" || !this.turn) return null;
    const p = this.players[this.turn.p];
    return { id: p.id, p: this.turn.p, h: this.turn.h, hand: p.hands[this.turn.h] };
  }

  // The first hand, in seat order, still waiting on its player.
  advance() {
    for (let p = 0; p < this.players.length; p++) {
      const hands = this.players[p].hands;
      for (let h = 0; h < hands.length; h++) {
        const hand = hands[h];
        if (hand.done) continue;
        // A split hand is dealt its second card when its turn comes.
        if (hand.cards.length === 1) {
          hand.cards.push(this.shoe.draw());
          if (value(hand.cards[0]) === 1 && !this.rules.resplit) {
            hand.done = true;
            continue;
          }
          if (this.finished(hand)) continue;
        }
        this.turn = { p, h };
        this.serial++;
        return;
      }
    }
    this.turn = null;
    this.serial++;
    this.phase = "dealer";
    this.hidden = false;
  }

  // Marks a hand done when its cards decide it: 21, a bust or a charlie.
  finished(hand) {
    const t = total(hand.cards);
    if (t >= 21 || (this.rules.charlie && hand.cards.length >= 5)) {
      hand.done = true;
      return true;
    }
    return false;
  }

  // What the hand whose turn it is may do. `bank` is what the player can
  // still put down: doubling and splitting each cost one more bet.
  options(bank = Infinity) {
    const turn = this.toAct;
    if (!turn) return [];
    const { hand } = turn;
    const hands = this.players[turn.p].hands;
    const fresh = hand.cards.length === 2;
    const afford = bank >= hand.bet;
    const out = ["hit", "stand"];
    if (afford && (fresh || this.rules.doubleAny) && !hand.doubled)
      out.push("double");
    const maxHands = this.rules.resplit ? 4 : 2;
    if (
      afford &&
      fresh &&
      hands.length < maxHands &&
      value(hand.cards[0]) === value(hand.cards[1])
    )
      out.push("split");
    if (this.rules.surrender && fresh && hands.length === 1) out.push("surrender");
    return out;
  }

  // Returns the extra chips the move put down (double, split), or -1 if it
  // was not allowed. The caller takes those chips from the player's bank.
  act(id, action, bank = Infinity) {
    const turn = this.toAct;
    if (!turn || turn.id !== id || !this.options(bank).includes(action)) return -1;
    const { hand } = turn;
    const hands = this.players[turn.p].hands;
    let cost = 0;
    if (action === "stand") hand.done = true;
    else if (action === "surrender") {
      hand.surrendered = true;
      hand.done = true;
    } else if (action === "split") {
      cost = hand.bet;
      const other = { cards: [hand.cards.pop()], bet: hand.bet, split: true, doubled: false, done: false };
      hand.split = true;
      hands.splice(turn.h + 1, 0, other);
      hand.cards.push(this.shoe.draw());
      if (value(hand.cards[0]) === 1 && !this.rules.resplit) hand.done = true;
      else this.finished(hand);
    } else {
      if (action === "double") {
        cost = hand.bet;
        hand.bet *= 2;
        hand.doubled = true;
      }
      hand.cards.push(this.shoe.draw());
      if (!this.finished(hand) && action === "double") hand.done = true;
    }
    if (hand.done) this.advance();
    else this.serial++;
    return cost;
  }

  // Stands the hand whose turn it is: a player who ran out of time.
  timeout() {
    const turn = this.toAct;
    if (turn) this.act(turn.id, "stand");
  }

  // Whether any hand still needs the dealer to draw.
  get dealerDraws() {
    return this.players.some((p) =>
      p.hands.some((h) => {
        if (h.surrendered || total(h.cards) > 21) return false;
        if (this.rules.charlie && h.cards.length >= 5) return false;
        return !isNatural(h, p.hands.length);
      }),
    );
  }

  // Draws one dealer card. Returns false once the dealer is done.
  dealerStep() {
    if (this.phase !== "dealer") return false;
    this.hidden = false;
    const { total: t, soft } = score(this.dealer);
    const hits = t < 17 || (t === 17 && soft && this.rules.h17);
    if (!this.dealerDraws || !hits || this.dealer.length === 2 && t === 21) {
      this.phase = "done";
      return false;
    }
    this.dealer.push(this.shoe.draw());
    return true;
  }

  // Pays the round: for each player { id, staked, paid, net, hands, events },
  // where paid is what goes back to the bank (stakes included). events are
  // what the achievements count: blackjack, suited, charlie, trips, doubleWin,
  // splitSweep (every split hand won).
  settle() {
    while (this.dealerStep());
    this.phase = "done";
    this.hidden = false;
    const dealer = total(this.dealer);
    const dealerBJ = this.dealer.length === 2 && dealer === 21;
    return this.players.map((p) => {
      let staked = 0;
      let paid = 0;
      const events = [];
      for (const hand of p.hands) {
        staked += hand.bet;
        const t = total(hand.cards);
        const natural = isNatural(hand, p.hands.length);
        let factor;
        if (hand.surrendered) {
          factor = -0.5;
          hand.outcome = "surrender";
        } else if (t > 21) {
          factor = -1;
          hand.outcome = "bust";
        } else if (natural && dealerBJ) {
          factor = 0;
          hand.outcome = "push";
        } else if (natural) {
          const suited =
            this.rules.suited && suitOf(hand.cards[0]) === suitOf(hand.cards[1]);
          factor = suited ? 2 : 1.5;
          hand.outcome = "blackjack";
          events.push("blackjack");
          if (suited) events.push("suited");
        } else if (dealerBJ) {
          factor = -1;
          hand.outcome = "loss";
        } else if (this.rules.charlie && hand.cards.length >= 5) {
          factor = 2;
          hand.outcome = "charlie";
          events.push("charlie");
        } else if (
          this.rules.trips &&
          hand.cards.length === 3 &&
          [...hand.cards].map(value).sort((a, b) => a - b).join() === "6,7,8"
        ) {
          factor = 3;
          hand.outcome = "win";
          events.push("trips");
        } else if (dealer > 21 || t > dealer) {
          factor = 1;
          hand.outcome = "win";
        } else if (t === dealer) {
          factor = 0;
          hand.outcome = "push";
        } else {
          factor = -1;
          hand.outcome = "loss";
        }
        hand.net = Math.floor(hand.bet * factor);
        paid += hand.bet + hand.net;
        if (hand.doubled && hand.net > 0) events.push("doubleWin");
      }
      if (p.hands.length > 1 && p.hands.every((h) => h.net > 0))
        events.push("splitSweep");
      return { id: p.id, staked, paid, net: paid - staked, hands: p.hands, events };
    });
  }

  // A snapshot to draw: the hole card is null until the dealer turns it.
  view() {
    return {
      phase: this.phase,
      serial: this.serial,
      turn: this.turn,
      dealer: this.dealer.map((c, i) => (i === 1 && this.hidden ? null : c)),
      players: this.players.map((p) => ({
        id: p.id,
        hands: p.hands.map((h) => ({
          cards: h.cards,
          bet: h.bet,
          doubled: h.doubled,
          surrendered: !!h.surrendered,
          outcome: h.outcome || null,
          net: h.net ?? null,
        })),
      })),
    };
  }
}
