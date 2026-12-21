// The Lucky Cat league: six rivals, one room each, and the house rule
// each one plays by. Byte-identical in 55gms/assets misc/eight-ball-pool/
// league.js and 55gms/multiplayer games/pool/league.js, like table.js and
// aim.js. Plain data and pure functions: no DOM, no Node.
import { canPlace, finishShot, group } from "./table.js";

// rules: clock (seconds per shot, else a foul), call (name the pocket),
// kitchen (ball in hand behind the head string only), lastPocket (the 8 goes
// where your last ball went). skill feeds aim.js planShot. purse is what a
// first win pays; a rematch pays REMATCH_SHARE of it.
export const RIVALS = [
  {
    id: "pip",
    name: "Pip",
    room: "The Back Room",
    rules: {},
    skill: { aim: 0.075, power: 14 },
    purse: 100,
    rule: "House rules. Sink your group, then the 8.",
  },
  {
    id: "ash",
    name: "Ash",
    room: "The Rooftop",
    rules: { clock: 25 },
    skill: { aim: 0.05, power: 10 },
    purse: 200,
    rule: "Shot clock. 25 seconds a shot, or ball in hand.",
  },
  {
    id: "tom",
    name: "Old Tom",
    room: "The Fish Market",
    rules: { call: true },
    skill: { aim: 0.036, power: 8 },
    purse: 350,
    rule: "Call your pocket. Anything else is a turn over.",
  },
  {
    id: "velvet",
    name: "Velvet",
    room: "The Jazz Basement",
    rules: { kitchen: true },
    skill: { aim: 0.026, power: 6 },
    purse: 600,
    rule: "Ball in hand goes behind the line only.",
  },
  {
    id: "udon",
    name: "Udon",
    room: "The Ramen Bar",
    rules: { lastPocket: true },
    skill: { aim: 0.018, power: 4 },
    purse: 1000,
    rule: "The 8 drops where your last ball dropped.",
  },
  {
    id: "lucky",
    name: "Lucky",
    room: "The High Table",
    rules: { call: true, clock: 25, kitchen: true },
    skill: { aim: 0.011, power: 3 },
    purse: 2000,
    rule: "Called pockets, a shot clock, behind the line.",
  },
];

export const REMATCH_SHARE = 0.25;
export const rivalById = (id) => RIVALS.find((r) => r.id === id) || null;

// The head string: ball in hand under kitchen rules stays left of it.
export const KITCHEN_X = 250;

export function canPlaceRule(balls, p, rules = {}, kitchen = false) {
  return canPlace(balls, p) && (!(rules.kitchen && kitchen) || p.x <= KITCHEN_X);
}

// A fresh record of what the rules remember across shots.
export const memo = () => ({ lastHole: [null, null] });

// finishShot with the room's rules on top. opening is true on the break
// (nothing to call). shot.call is the pocket the shooter named. Returns the
// same turn shape as finishShot, plus kitchen: true when ball in hand is
// limited, and events: what achievements count (run, combo, breakEight).
export function finishRules(balls, groups, player, shot, rules = {}, state, opening) {
  const holeOf = (n) => shot.holes?.[shot.potted.indexOf(n)] ?? null;
  const events = [];
  const legalPots = shot.potted.filter((n) => shot.legal.includes(n));
  if (legalPots.length >= 2) events.push("combo");
  // A clean break that drops the 8 wins on the spot (the bar rule the
  // Lucky Break achievement is named for). A scratch with it still loses.
  if (opening && shot.potted.includes(8) && !shot.potted.includes(0) && shot.first !== null) {
    events.push("breakEight");
    return { phase: "over", player, reason: "8 on the break", events };
  }

  // The 8 into the wrong pocket loses, like sinking it early.
  if (
    shot.potted.includes(8) &&
    !shot.potted.includes(0) &&
    shot.legal.includes(8) &&
    shot.first !== null &&
    shot.legal.includes(shot.first)
  ) {
    const hole = holeOf(8);
    if (rules.call && !opening && hole !== shot.call)
      return { phase: "over", player: 1 - player, reason: "8 ball in the wrong pocket", events };
    const last = state?.lastHole[player];
    if (rules.lastPocket && last !== null && last !== undefined && hole !== last)
      return { phase: "over", player: 1 - player, reason: "8 ball missed the last pocket", events };
  }

  const turn = finishShot(balls, groups, player, shot);
  turn.events = events;

  // Remember where this player's last group ball dropped.
  if (state && groups[player]) {
    for (let i = 0; i < shot.potted.length; i++) {
      const n = shot.potted[i];
      if (n && n !== 8 && group(n) === groups[player])
        state.lastHole[player] = shot.holes?.[i] ?? null;
    }
  }

  if (
    rules.call &&
    !opening &&
    turn.phase === "aim" &&
    turn.player === player &&
    !shot.potted.some((n, i) => shot.legal.includes(n) && shot.holes?.[i] === shot.call)
  ) {
    return { phase: "aim", player: 1 - player, reason: "Not the called pocket", events };
  }

  if (turn.phase === "place" && rules.kitchen) {
    turn.kitchen = true;
    // finishShot spotted the cue anywhere; bring it behind the line.
    toKitchen(balls);
  }
  return turn;
}

// Moves a cue ball past the line to a free spot behind it.
function toKitchen(balls) {
  if (balls[0].x <= KITCHEN_X) return;
  for (let i = 0; i < 12; i++) {
    const spot = { x: 120 + (i % 3) * 64, y: 90 + Math.floor(i / 3) * 107 };
    if (canPlace(balls, spot)) {
      Object.assign(balls[0], spot, { down: false });
      break;
    }
  }
}

// A shot clock that ran out: the other player gets ball in hand, behind
// the line under kitchen rules (balls is moved in place).
export function clockFoul(player, rules = {}, balls) {
  if (rules.kitchen && balls) toKitchen(balls);
  return { phase: "place", player: 1 - player, reason: "Shot clock", kitchen: !!rules.kitchen, events: [] };
}

// Whether a won game was a run-out: the winner never gave up the table
// after the break. The caller counts the winner's visits.
export const RUN_OUT_VISITS = 1;
