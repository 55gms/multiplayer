import assert from "node:assert/strict";
import test from "node:test";
import { TICK, R, W, H, rack, step, startShot, finishShot } from "./table.js";

const silent = () => {};
function settle(balls, shot, sound = silent) {
  for (let t = 0; t < 12 / TICK; t++) {
    if (!step(balls, TICK, shot, sound)) return;
  }
  assert.fail("shot did not settle");
}

test("cut direction agrees with the ghost ball at every power that reaches it", () => {
  for (const power of [35, 48, 60, 75, 85, 100]) {
    const balls = rack().slice(0, 2);
    const angle = Math.PI / 6;
    Object.assign(balls[1], { x: 500 + 2 * R * Math.cos(angle), y: 250 + R });
    const shot = startShot(balls, null, 0, power);
    while (!shot.first && step(balls, TICK, shot, silent)) {}
    assert.equal(shot.first, 1);
    assert.ok(Math.abs(Math.atan2(balls[1].vy, balls[1].vx) - angle) < 1e-9);
  }
});

test("slide transitions to roll and the last tick still registers contact", () => {
  const balls = rack().slice(0, 2);
  const shot = startShot(balls, null, 0, 12);
  const cue = balls[0];
  assert.ok(cue.rx < cue.vx);
  for (let i = 0; i < 35; i++) step(balls, TICK, shot, silent);
  assert.ok(cue.vx > 0);
  assert.equal(cue.rx, cue.vx);
  cue.vx = cue.rx = 0.2;
  balls[1].x = cue.x + 2 * R + 0.0004;
  settle(balls, shot);
  assert.equal(shot.first, 1);
  assert.equal(cue.vx, 0);
});

test("a close straight shot draws back, stops short or follows depending on tip height", () => {
  function end(top) {
    const balls = rack().slice(0, 2);
    balls[1].x = 370;
    settle(balls, startShot(balls, null, 0, 55, { top }));
    return balls[0].x;
  }
  assert.ok(end(-1) < 250);
  assert.ok(Math.abs(end(0) - 342) < 25);
  assert.ok(end(1) > 450);
});

test("opposite sidespin produces mirrored rebounds and a harder bank loses more speed", () => {
  function bank(side, power) {
    const balls = rack().slice(0, 2);
    const cue = balls[0];
    Object.assign(cue, { x: 960, y: 150 });
    const shot = startShot(balls, null, 0, power, { side });
    const initial = cue.vx;
    for (let i = 0; i < 100 && cue.vx > 0; i++) step(balls, TICK, shot, silent);
    assert.ok(cue.vx < 0);
    return { y: cue.vy, ratio: -cue.vx / initial };
  }
  const left = bank(-1, 60),
    right = bank(1, 60);
  assert.ok(left.y < 0 && left.y === -right.y);
  assert.ok(bank(0, 100).ratio < bank(0, 50).ratio);
});

test("side pocket accepts a clean shot, rattles a near miss in, and rejects a wider shot", () => {
  for (const [offset, events] of [
    [0, ["pocket"]],
    [18, ["rail", "pocket"]],
    [22, ["rail"]],
  ]) {
    const balls = rack().slice(0, 2);
    Object.assign(balls[0], { x: 500 + offset, y: 100 });
    const sounds = [];
    const shot = startShot(balls, null, -Math.PI / 2, 40);
    settle(balls, shot, (kind) => sounds.push(kind));
    assert.deepEqual(sounds, events);
    if (balls[0].down) {
      const turn = finishShot(balls, [null, null], 0, shot);
      assert.equal(turn.phase, "place");
      assert.equal(balls[0].side, 0);
    }
  }
});

test("a spinning break settles deterministically, in bounds, without overlap", () => {
  function simulate() {
    const balls = rack();
    const shot = startShot(balls, null, 0.015, 100, { side: 0.6, top: -0.8 });
    settle(balls, shot);
    assert.equal(shot.first, 1);
    for (const b of balls.filter((b) => !b.down)) {
      assert.ok(b.x >= 0 && b.x <= W && b.y >= 0 && b.y <= H);
      assert.equal(Math.hypot(b.vx, b.vy, b.rx, b.ry, b.side), 0);
      for (const other of balls)
        if (!other.down && other !== b)
          assert.ok(Math.hypot(b.x - other.x, b.y - other.y) >= 2 * R - 1e-6);
    }
    return balls;
  }
  assert.deepEqual(simulate(), simulate());
});

test("a center break spreads the rack instead of only ejecting the corners", () => {
  const balls = rack();
  const initial = rack();
  settle(balls, startShot(balls, null, 0, 85));
  const spread = balls
    .slice(1)
    .filter(
      (b) =>
        b.down || Math.hypot(b.x - initial[b.n].x, b.y - initial[b.n].y) > 50,
    );
  assert.ok(spread.length >= 7);
});
