import {
  boundary,
  contactTime,
  shotSpeed,
  R,
  pockets,
  playable,
  distance,
  angleTo,
  offset,
} from "./table.js";

// Trace the moving ball's center to its first contact. Shared by the
// aiming guide and the computer's checks for obstructed shots.
export function trace(balls, from, angle) {
  const dx = Math.cos(angle),
    dy = Math.sin(angle);
  let travel = boundary(from, dx, dy)?.t ?? Infinity;
  let hit = null;
  for (const b of balls) {
    if (!b.n || b.down || b === from) continue;
    const t = contactTime(from.x - b.x, from.y - b.y, dx, dy, 2 * R);
    if (t < travel) {
      travel = t;
      hit = b;
    }
  }
  return { end: offset(from, angle, travel), hit };
}

// skill.aim is the aim error in radians (0.028 was the original computer),
// skill.power the spread of power in percent. only, when set, is the one
// pocket index the computer may use (last-pocket rules on the 8). The plan
// names the pocket it is playing for, for call-pocket rules.
export function planShot(
  balls,
  targets,
  skill = { aim: 0.028, power: 0 },
  only = null,
  rng = Math.random,
) {
  const cue = balls[0];
  let best;
  // Prefer short, straight pots. The cue must reach the ghost ball
  // directly behind the target as seen from the pocket.
  for (const b of targets) {
    const direct = angleTo(cue, b);
    const visible = trace(balls, cue, direct).hit === b;
    const score = (visible ? 3000 : 5000) + distance(cue, b);
    if (!best || score < best.score) {
      const near = pockets.reduce((a, p, i) =>
        distance(b, p) < distance(b, pockets[a]) ? i : a, 0);
      best = { score, angle: direct, power: 60, pocket: only ?? near };
    }
    for (const [index, pocket] of pockets.entries()) {
      if (only !== null && index !== only) continue;
      const path = angleTo(b, pocket);
      const ghost = offset(b, path, -2 * R);
      if (!playable(ghost) || trace(balls, b, path).hit) continue;
      const angle = angleTo(cue, ghost);
      const cut = Math.cos(path - angle);
      if (cut < 0.44 || trace(balls, cue, angle).hit !== b) continue;
      const approach = distance(cue, ghost);
      const run = distance(b, pocket);
      const score = approach + run + 1200 * (1 - cut);
      if (score < best.score) {
        // Allow for the object ball sliding before it rolls, then invert
        // the same power curve the cue uses.
        const needed = Math.sqrt(510 * run + 32000) / cut + approach * 0.52;
        let power = 5;
        while (power < 100 && shotSpeed(power) < needed) power++;
        best = { score, angle, power, pocket: index };
      }
    }
  }
  best.angle += (rng() - 0.5) * skill.aim;
  best.power = Math.max(
    5,
    Math.min(100, Math.round(best.power + (rng() - 0.5) * (skill.power || 0))),
  );
  return best;
}
