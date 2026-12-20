import { equity, random } from "./hands.js";

const NAMES = ["Mabel", "Otis", "Juno", "Felix", "Pearl", "Hugo", "Dot", "Cyrus", "Wren", "Basil", "Ida", "Rocco", "Nell", "Gus", "Opal", "Ziggy"];

export function botName(taken) {
  const free = NAMES.filter((name) => !taken.includes(name));
  return free[random(free.length)];
}

// How a bot plays: loose ones call more, bold ones bet and bluff more.
export const temper = () => ({ loose: Math.random() * 0.08 - 0.03, bold: 0.35 + Math.random() * 0.45 });

// A bot sees what a player in its seat sees: its cards, the board and the bets.
export function decide({ cards, board, opponents, pot, options, currentBet, raises, stack, big, style }) {
  const { call, min, max, canRaise } = options;
  // Most players fold before the flop, so few of them are worth counting then.
  const against = Math.min(opponents, board.length ? 3 : 2);
  const fair = 1 / (against + 1);
  // A big bet usually means a better hand than a random one.
  const pressure = board.length && call ? 0.07 * Math.min(1.5, call / Math.max(1, pot - call)) : 0;
  const strength = equity(cards, board, against) - pressure;
  const nerve = Math.random();

  const raise = (share) => {
    let to = currentBet + share * (pot + call);
    if (!board.length) to = Math.max(to, currentBet * 2.5);
    to = Math.round(to / 5) * 5;
    if (to > max * 0.6) to = max;
    return { a: "raise", to: Math.max(min, Math.min(max, to)) };
  };

  if (!call) {
    const value = strength > fair * 1.4 && nerve < style.bold + 0.25;
    const bluff = nerve < style.bold * 0.15;
    if (canRaise && (value || bluff)) return raise(0.45 + Math.random() * 0.4);
    return { a: "call" };
  }
  const strong = strength > (board.length ? Math.max(0.6, fair * 1.6) : fair * 1.5);
  if (canRaise && strong && nerve < style.bold + 0.2 && (raises < 3 || strength > 0.82))
    return raise(0.6 + Math.random() * 0.5);
  const odds = call / (pot + call);
  const commitment = call > stack * 0.4 && call > big * 4 ? 0.08 : 0;
  return { a: strength + style.loose >= odds + commitment ? "call" : "fold" };
}
