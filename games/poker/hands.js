// Cards are 0..51: rank = card >> 2 (0 is a two, 12 an ace), suit = card & 3.
const ONE = ["Two", "Three", "Four", "Five", "Six", "Seven", "Eight", "Nine", "Ten", "Jack", "Queen", "King", "Ace"];
const many = (rank) => (rank === 4 ? "Sixes" : ONE[rank] + "s");

// Unbiased, from the platform's cryptographic generator.
export function random(n) {
  const limit = Math.floor(2 ** 32 / n) * n;
  const word = new Uint32Array(1);
  do crypto.getRandomValues(word);
  while (word[0] >= limit);
  return word[0] % n;
}

export function shuffled() {
  const deck = Array.from({ length: 52 }, (_, i) => i);
  for (let i = 51; i > 0; i--) {
    const j = random(i + 1);
    [deck[i], deck[j]] = [deck[j], deck[i]];
  }
  return deck;
}

// The top card of a straight in a bit mask of ranks, or -1.
function straight(mask) {
  for (let top = 12; top >= 4; top--) if (((mask >> (top - 4)) & 31) === 31) return top;
  return (mask & 0x100f) === 0x100f ? 3 : -1;
}

function size(mask) {
  let n = 0;
  for (; mask; mask &= mask - 1) n++;
  return n;
}

// category, then up to five ranks, four bits each: a higher number wins.
function pack(category, ranks, mask = 0, kickers = 0) {
  let value = category;
  let used = 0;
  for (const rank of ranks) {
    value = value * 16 + rank;
    used++;
  }
  for (let rank = 12; rank >= 0 && kickers > 0; rank--) {
    if (!((mask >> rank) & 1)) continue;
    value = value * 16 + rank;
    used++;
    kickers--;
  }
  return value * 16 ** (5 - used);
}

// The value of the best five-card hand in two to seven cards.
export function score(cards) {
  const counts = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
  const suits = [0, 0, 0, 0];
  let mask = 0;
  for (const card of cards) {
    const rank = card >> 2;
    counts[rank]++;
    suits[card & 3] |= 1 << rank;
    mask |= 1 << rank;
  }
  let flush = 0;
  for (const suit of suits) if (size(suit) >= 5) flush = suit;
  if (flush) {
    const top = straight(flush);
    if (top >= 0) return pack(8, [top]);
  }
  let four = -1, three = -1, pair = -1, second = -1;
  for (let rank = 12; rank >= 0; rank--) {
    const n = counts[rank];
    if (n === 4 && four < 0) four = rank;
    else if (n === 3 && three < 0) three = rank;
    else if (n >= 2) {
      if (pair < 0) pair = rank;
      else if (second < 0) second = rank;
    }
  }
  if (four >= 0) return pack(7, [four], mask & ~(1 << four), 1);
  if (three >= 0 && pair >= 0) return pack(6, [three, pair]);
  if (flush) return pack(5, [], flush, 5);
  const top = straight(mask);
  if (top >= 0) return pack(4, [top]);
  if (three >= 0) return pack(3, [three], mask & ~(1 << three), 2);
  if (second >= 0) return pack(2, [pair, second], mask & ~(1 << pair) & ~(1 << second), 1);
  if (pair >= 0) return pack(1, [pair], mask & ~(1 << pair), 3);
  return pack(0, [], mask, 5);
}

export function describe(value) {
  const rank = (i) => Math.floor(value / 16 ** (4 - i)) % 16;
  const a = rank(0), b = rank(1);
  switch (Math.floor(value / 16 ** 5)) {
    case 8: return a === 12 ? "Royal flush" : `Straight flush to the ${ONE[a]}`;
    case 7: return `Four ${many(a)}`;
    case 6: return `Full house, ${many(a)} over ${many(b)}`;
    case 5: return `Flush, ${ONE[a]} high`;
    case 4: return `Straight to the ${ONE[a]}`;
    case 3: return `Three ${many(a)}`;
    case 2: return `Two pair, ${many(a)} and ${many(b)}`;
    case 1: return `Pair of ${many(a)}`;
    default: return `${ONE[a]} high`;
  }
}

// The five of the seven cards that make the hand.
export function best(cards) {
  const value = score(cards);
  for (let i = 0; i < cards.length; i++)
    for (let j = i + 1; j < cards.length; j++) {
      const five = cards.filter((_, k) => k !== i && k !== j);
      if (score(five) === value) return five;
    }
  return cards;
}

// The share of random deals these cards win against this many opponents.
export function equity(cards, board, opponents, deals = 120) {
  const seen = new Set([...cards, ...board]);
  const deck = [];
  for (let card = 0; card < 52; card++) if (!seen.has(card)) deck.push(card);
  const missing = 5 - board.length;
  const need = missing + opponents * 2;
  let won = 0;
  for (let deal = 0; deal < deals; deal++) {
    for (let i = 0; i < need; i++) {
      const j = i + Math.floor(Math.random() * (deck.length - i));
      const card = deck[i];
      deck[i] = deck[j];
      deck[j] = card;
    }
    const full = board.concat(deck.slice(0, missing));
    const mine = score(full.concat(cards));
    let ties = 1;
    for (let o = 0; o < opponents && ties; o++) {
      const at = missing + o * 2;
      const theirs = score(full.concat(deck[at], deck[at + 1]));
      if (theirs > mine) ties = 0;
      else if (theirs === mine) ties++;
    }
    if (ties) won += 1 / ties;
  }
  return won / deals;
}
