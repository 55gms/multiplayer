import assert from "node:assert/strict";
import test from "node:test";
import { open, withServers } from "./harness.mjs";

const path = "/api/mp/fartnership/ws";
const player = (name) => ({ name, animal: "capy", tint: 1, outfit: "kilt" });

async function inRoom(socket, phase = "lobby") {
  return socket.json(({ t, room }) => t === "room" && room.phase === phase);
}

async function lobby(base) {
  const host = await open(base, path);
  const friend = await open(base, path);
  const [hostId, friendId] = await Promise.all([host.json(), friend.json()]);
  host.sendJson({ t: "create", players: [player("Host")] });
  const { room } = await inRoom(host);
  friend.sendJson({ t: "join", code: room.code.toLowerCase(), players: [player("Friend")] });
  const [[hostRoom, friendRoom], pong] = await Promise.all([
    Promise.all([inRoom(host), inRoom(friend)]),
    (async () => {
      const third = await open(base, path);
      await third.json();
      third.sendJson({ t: "ping", c: "2.5" });
      return third.json(({ t }) => t === "pong");
    })(),
  ]);
  assert.deepEqual(hostRoom.room, friendRoom.room);
  host.close();
  const transferred = await friend.json(({ t, room }) => t === "room" && room.players.length === 1);
  assert.equal(transferred.room.host, friendId.id);
  return {
    host: hostId,
    friend: friendId,
    seats: [hostRoom.you, friendRoom.you],
    roster: friendRoom.room.players,
    successor: transferred.room,
    pong,
  };
}

test("Fartnership room seats, ping and host handoff match the reference", { timeout: 10_000 }, async (t) => {
  await withServers(t, async ({ js, rust }) => {
    const [reference, actual] = await Promise.all([lobby(js), lobby(rust)]);
    delete reference.successor.code;
    delete actual.successor.code;
    assert.deepEqual(actual, reference);
  });
});

async function match(base, mode) {
  const socket = await open(base, path);
  await socket.json(({ t }) => t === "welcome");
  socket.sendJson({ t: "create", players: [player("First"), player("Second")] });
  await inRoom(socket);
  socket.sendJson({ t: "config", config: { mode, chill: true, teamSize: 1 } });
  await socket.json(({ t, room }) => t === "room" && room.config.mode === mode && room.config.chill);
  socket.sendJson({ t: "start" });
  const { setup } = await socket.json(({ t }) => t === "start");
  socket.sendJson({ t: "in", p: [[0, true], [0, false]] });
  const countdown = await socket.json(({ t, s }) => t === "snap" && s.t === 0.2, 5000);
  const running = await socket.json(({ t, s }) => t === "snap" && s.t === 3.75, 8000);
  assert.equal(running.s.phase, "running");
  assert.equal(running.s.rafts[0].chars[0].f, 1);
  socket.close();
  return { setup, countdown: countdown.s, running: running.s, events: running.ev };
}

test("Fartnership native simulations match reference frames in all modes", { timeout: 20_000 }, async (t) => {
  await withServers(t, async ({ js, rust }) => {
    const modes = ["coop", "race", "sumo", "beans", "ball", "tag"];
    await Promise.all(modes.map(async (mode) => {
      const [reference, actual] = await Promise.all([match(js, mode), match(rust, mode)]);
      assert.deepEqual(actual, reference, `${mode} snapshots and events differ`);
    }));
  });
});
