// Coordinates are in felt units, measured from the top left cushion.
export const W = 1000,
  H = 500,
  R = 14,
  border = 48;
export const pockets = [0, H].flatMap((y) =>
  [0, W / 2, W].map((x) => ({ x, y })),
);
export const group = (n) => (n === 8 ? "8 ball" : n < 8 ? "Solids" : "Stripes");
export const distance = (a, b) => Math.hypot(a.x - b.x, a.y - b.y);
export const angleTo = (a, b) => Math.atan2(b.y - a.y, b.x - a.x);
export const offset = (p, angle, d) => ({
  x: p.x + Math.cos(angle) * d,
  y: p.y + Math.sin(angle) * d,
});

export function rack() {
  const balls = [];
  function add(n, x, y) {
    balls[n] = { n, x, y, vx: 0, vy: 0, down: false };
  }
  add(0, 250, 250);
  const order = [1, 10, 3, 4, 8, 12, 13, 5, 11, 6, 7, 14, 2, 15, 9];
  let index = 0;
  for (let row = 0; row < 5; row++) {
    for (let col = 0; col <= row; col++) {
      add(
        order[index++],
        750 + row * Math.sqrt(3) * (R + 0.06),
        250 + (2 * col - row) * (R + 0.06),
      );
    }
  }
  return balls;
}

function nearPocket(p) {
  return pockets.some((h) => distance(p, h) < (h.x === W / 2 ? 24 : 32));
}

export function playable(p) {
  return p.x >= R && p.x <= W - R && p.y >= R && p.y <= H - R && !nearPocket(p);
}

export function canPlace(balls, p) {
  return (
    playable(p) &&
    balls.every((b) => !b.n || b.down || distance(p, b) > 2 * R + 0.1)
  );
}

// Resolve equal-mass impacts along the line between centers. The tangential
// velocity stays with each ball, giving a cut shot its two separate paths.
export function step(balls, dt, shot, sound) {
  for (const b of balls) {
    if (b.down) continue;
    b.x += b.vx * dt;
    b.y += b.vy * dt;
    if (nearPocket(b)) {
      b.down = true;
      b.vx = b.vy = 0;
      shot.potted.push(b.n);
      sound(110, 1);
      continue;
    }
    if (b.x < R || b.x > W - R) {
      b.x = Math.max(R, Math.min(W - R, b.x));
      b.vx = (b.x === R ? 1 : -1) * Math.abs(b.vx) * 0.82;
      sound(210, Math.abs(b.vx) / 900);
    }
    if (b.y < R || b.y > H - R) {
      b.y = Math.max(R, Math.min(H - R, b.y));
      b.vy = (b.y === R ? 1 : -1) * Math.abs(b.vy) * 0.82;
      sound(210, Math.abs(b.vy) / 900);
    }
  }

  for (const a of balls) {
    if (a.down) continue;
    for (let i = a.n + 1; i < balls.length; i++) {
      const b = balls[i];
      if (b.down) continue;
      const d = distance(a, b);
      if (d > 2 * R || !d) continue;
      const nx = (b.x - a.x) / d,
        ny = (b.y - a.y) / d;
      const overlap = R - d / 2;
      a.x -= nx * overlap;
      a.y -= ny * overlap;
      b.x += nx * overlap;
      b.y += ny * overlap;
      const closing = (a.vx - b.vx) * nx + (a.vy - b.vy) * ny;
      if (closing <= 0) continue;
      if (!a.n) shot.first ??= b.n;
      const impulse = closing * 0.985;
      a.vx -= nx * impulse;
      a.vy -= ny * impulse;
      b.vx += nx * impulse;
      b.vy += ny * impulse;
      sound(770, closing / 850);
    }
  }

  // Resolve contacts with the velocities that moved the balls. Friction
  // can bring a soft shot to rest on the very step it reaches its target.
  let moving = false;
  for (const b of balls) {
    const speed = Math.hypot(b.vx, b.vy);
    if (!speed) continue;
    const slow = Math.max(0, 1 - dt * (155 / speed + 0.28));
    b.vx *= slow;
    b.vy *= slow;
    if (slow > 0) moving = true;
  }
  return moving;
}

// Shared with games/pool/table.js on the multiplayer server. Every shot
// advances in the same fixed steps regardless of either screen's refresh rate.
export const TICK = 1 / 240;

export function targets(balls, assigned) {
  const left = balls.filter(
    (b) =>
      b.n && !b.down && b.n !== 8 && (!assigned || assigned === group(b.n)),
  );
  return left.length ? left : [balls[8]];
}

export function startShot(balls, assigned, angle, power) {
  balls[0].vx = Math.cos(angle) * 16 * power;
  balls[0].vy = Math.sin(angle) * 16 * power;
  // Clearing the last stripe or solid does not legalize the 8 on this shot.
  return {
    first: null,
    potted: [],
    legal: targets(balls, assigned).map((b) => b.n),
  };
}

export function finishShot(balls, groups, player, shot) {
  const { first, potted, legal } = shot;
  const foul = potted.includes(0)
    ? "Scratch"
    : !first
      ? "No contact"
      : !legal.includes(first)
        ? "Wrong ball first"
        : "";
  if (potted.includes(8)) {
    const loss = foul || !legal.includes(8);
    return {
      phase: "over",
      player: loss ? 1 - player : player,
      reason: foul || (loss ? "8 ball sunk early" : "8 ball sunk"),
    };
  }
  if (foul) {
    // These 16 spots are more than two diameters apart. At most 15
    // object balls remain, so at least one spot is always free.
    for (let i = 0; i < 16; i++) {
      const spot = { x: 250 + (i % 8) * 64, y: 250 + Math.floor(i / 8) * 64 };
      if (canPlace(balls, spot)) {
        Object.assign(balls[0], spot, { down: false });
        break;
      }
    }
    return { phase: "place", player: 1 - player, reason: foul };
  }
  if (potted.length && !groups[player]) {
    groups[player] = group(potted[0]);
    groups[1 - player] = groups[player] === "Solids" ? "Stripes" : "Solids";
  }
  const keep = potted.some((n) => legal.includes(n));
  return {
    phase: "aim",
    player: keep ? player : 1 - player,
    reason: keep ? "Nice shot" : "Turn over",
  };
}
