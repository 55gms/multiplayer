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
    balls[n] = { n, x, y, vx: 0, vy: 0, rx: 0, ry: 0, side: 0, down: false };
  }
  add(0, 250, 250);
  const order = [1, 10, 3, 4, 8, 12, 13, 5, 11, 6, 7, 14, 2, 15, 9];
  let index = 0;
  for (let row = 0; row < 5; row++) {
    for (let col = 0; col <= row; col++) {
      add(
        order[index++],
        750 + row * Math.sqrt(3) * R,
        250 + (2 * col - row) * R,
      );
    }
  }
  return balls;
}

// Straight cushions end at the same coordinates as the painted noses.
// Round the ends around a point behind each rail so glancing shots can
// catch either jaw before the center of the ball crosses the pocket shelf.
export const CORNER = 42,
  SIDE = 33;
const NOSE = 7,
  EPS = 1e-8;
const jaws = [];
for (const y of [0, H]) {
  for (const x of [CORNER, W / 2 - SIDE, W / 2 + SIDE, W - CORNER])
    jaws.push({ x, y: y === 0 ? -NOSE : H + NOSE });
}
for (const x of [0, W]) {
  for (const y of [CORNER, H - CORNER])
    jaws.push({ x: x === 0 ? -NOSE : W + NOSE, y });
}
const shelf = (pocket) => (pocket.x === W / 2 ? 17 : 24);

export function playable(p) {
  return (
    p.x >= R &&
    p.x <= W - R &&
    p.y >= R &&
    p.y <= H - R &&
    !pockets.some((h) => distance(p, h) <= shelf(h))
  );
}

export function canPlace(balls, p) {
  return (
    playable(p) &&
    balls.every((b) => !b.n || b.down || distance(p, b) > 2 * R + 0.1)
  );
}

// First entry time into a circle in relative coordinates. A unit direction
// gives distance instead of seconds, which lets the aim guide use this too.
export function contactTime(x, y, vx, vy, r) {
  const approach = -(x * vx + y * vy);
  if (approach <= EPS) return Infinity;
  const speed2 = vx * vx + vy * vy;
  const gap = x * x + y * y - r * r;
  const disc = approach * approach - speed2 * gap;
  if (disc <= 0) return Infinity;
  // Keep touching rack contacts simultaneous despite rounding in sqrt(3).
  if (gap < EPS) return 0;
  return Math.max(0, gap / (approach + Math.sqrt(disc)));
}

export function boundary(p, vx, vy, limit = Infinity) {
  const { x, y } = p;
  // A tick in the middle of the cloth can't reach any rail or jaw.
  if (Math.min(x, W - x, y, H - y) > 24 + limit * (Math.abs(vx) + Math.abs(vy)))
    return null;
  let hit = null;
  function rail(t, nx, ny) {
    if (t >= -EPS && t <= limit) {
      limit = Math.max(0, t);
      hit = { t: limit, nx, ny };
    }
  }
  if (vx !== 0) {
    const t = ((vx < 0 ? R : W - R) - x) / vx,
      at = y + vy * t;
    if (at >= CORNER && at <= H - CORNER) rail(t, vx < 0 ? 1 : -1, 0);
  }
  if (vy !== 0) {
    const t = ((vy < 0 ? R : H - R) - y) / vy,
      at = x + vx * t;
    if (at >= CORNER && at <= W - CORNER && Math.abs(at - W / 2) >= SIDE)
      rail(t, 0, vy < 0 ? 1 : -1);
  }
  for (const jaw of jaws) {
    const dx = x - jaw.x,
      dy = y - jaw.y;
    const t = contactTime(dx, dy, vx, vy, R + NOSE);
    if (t < Infinity && t <= limit)
      rail(t, (dx + vx * t) / (R + NOSE), (dy + vy * t) / (R + NOSE));
  }
  for (const hole of pockets) {
    const t = contactTime(x - hole.x, y - hole.y, vx, vy, shelf(hole));
    if (t < Infinity && t <= limit) {
      limit = t;
      hit = { t, hole };
    }
  }
  return hit;
}

function nextImpact(balls, limit) {
  let first = null;
  for (let i = 0; i < balls.length; i++) {
    const a = balls[i];
    if (a.down) continue;
    if (a.vx || a.vy) {
      const wall = boundary(a, a.vx, a.vy, limit);
      if (wall) {
        first = { a, ...wall };
        limit = wall.t;
      }
    }
    for (let j = i + 1; j < balls.length; j++) {
      const b = balls[j];
      if (b.down) continue;
      const dx = a.x - b.x,
        dy = a.y - b.y,
        vx = a.vx - b.vx,
        vy = a.vy - b.vy;
      if (
        Math.abs(dx) > 2 * R + Math.abs(vx) * limit ||
        Math.abs(dy) > 2 * R + Math.abs(vy) * limit
      )
        continue;
      const t = contactTime(dx, dy, vx, vy, 2 * R);
      if (t <= limit) {
        limit = t;
        first = { t, a, b };
      }
    }
  }
  return first;
}

function bounce(b, nx, ny, sound) {
  const speed = -(b.vx * nx + b.vy * ny);
  const tangent = b.vy * nx - b.vx * ny;
  // The rubber grips the point touching it. Limit grip on shallow banks.
  const grip =
    Math.min(0.17 * speed, Math.abs(tangent - b.side) * 0.21) *
    Math.sign(b.side - tangent);
  const rebound = speed * (1.92 - 0.15 * Math.min(1, speed / 1200));
  b.vx += rebound * nx - grip * ny;
  b.vy += rebound * ny + grip * nx;
  b.side -= 2.5 * grip;
  // Compression at the nose takes some of the forward roll off a bank.
  const roll = b.rx * nx + b.ry * ny;
  b.rx -= roll * nx * 0.8;
  b.ry -= roll * ny * 0.8;
  sound("rail", speed / 900, b.x);
}

function collide(a, b, shot, sound) {
  const d = distance(a, b);
  const nx = (b.x - a.x) / d,
    ny = (b.y - a.y) / d;
  const closing = (a.vx - b.vx) * nx + (a.vy - b.vy) * ny;
  if (a.n === 0) shot.first ??= b.n;
  const impulse = closing * 0.985;
  a.vx -= nx * impulse;
  a.vy -= ny * impulse;
  b.vx += nx * impulse;
  b.vy += ny * impulse;
  sound("ball", closing / 900, a.x);
}

// rx/ry are rolling surface speeds (angular velocity times radius), not
// distances. Contact friction reduces slip and spins up a solid sphere
// by 5/2 of the linear change. At zero slip rolling resistance takes over.
function cloth(b, dt) {
  const dx = b.rx - b.vx,
    dy = b.ry - b.vy;
  const slip = Math.hypot(dx, dy);
  const slide = Math.min(dt, slip / (3.5 * 680));
  if (slip > 0) {
    const fraction = (680 * slide) / slip;
    b.vx += dx * fraction;
    b.vy += dy * fraction;
    b.rx -= 2.5 * dx * fraction;
    b.ry -= 2.5 * dy * fraction;
  }
  b.side *= Math.exp(-1.1 * dt);
  if (slide === dt) return true;
  const speed = Math.hypot(b.vx, b.vy);
  const loss = (122 + 0.00015 * speed * speed) * (dt - slide);
  const factor = speed > loss ? 1 - loss / speed : 0;
  b.rx = b.vx *= factor;
  b.ry = b.vy *= factor;
  if (!factor) b.side = 0;
  return factor > 0;
}

export function step(balls, dt, shot, sound) {
  // Split the tick at each actual contact. A dense rack can transfer an
  // impulse through several rows during one tick. Bound pathological piles.
  let remaining = dt;
  for (let i = 0; remaining > 0 && i < 64; i++) {
    const hit = nextImpact(balls, remaining);
    const travel = hit ? hit.t : remaining;
    for (const b of balls) {
      if (b.down) continue;
      b.x += b.vx * travel;
      b.y += b.vy * travel;
    }
    if (!hit) break;
    remaining -= travel;
    const { a, b, hole, nx, ny } = hit;
    if (hole) {
      sound("pocket", Math.hypot(a.vx, a.vy) / 850, a.x);
      a.down = true;
      a.vx = a.vy = a.rx = a.ry = a.side = 0;
      shot.potted.push(a.n);
      // Which pocket, by index into pockets: call-pocket rules need it.
      (shot.holes ??= []).push(pockets.indexOf(hole));
    } else if (b) collide(a, b, shot, sound);
    else bounce(a, nx, ny, sound);
  }
  let moving = false;
  for (const b of balls) {
    if (!b.down && cloth(b, dt)) moving = true;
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

export const STROKE_SECONDS = 0.125;

export function shotSpeed(power) {
  return power * (13 + 0.055 * power);
}

export function startShot(balls, assigned, angle, power, spin = {}) {
  for (const b of balls) b.rx = b.ry = b.side = 0;
  const cue = balls[0];
  const speed = shotSpeed(power);
  cue.vx = Math.cos(angle) * speed;
  cue.vy = Math.sin(angle) * speed;
  cue.rx = cue.vx * (spin.top ?? 0) * 1.25;
  cue.ry = cue.vy * (spin.top ?? 0) * 1.25;
  cue.side = -speed * (spin.side ?? 0);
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
