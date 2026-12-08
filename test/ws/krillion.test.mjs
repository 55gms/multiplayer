import assert from "node:assert/strict";
import { once } from "node:events";
import { createServer } from "node:http";
import { test } from "node:test";
import { setTimeout as delay } from "node:timers/promises";
import { open, withServers } from "./harness.mjs";

const basePath = "/api/mp/krillion";
const category = "Things at a picnic";
const answer = "Watermelon";
const secret = "local-krillion-parity-fixture-secret";

async function fixture(t) {
  const answers = [
    "Watermelon", "Sandwich", "Blanket", "Apple", "Pie", "Lemonade",
    "Basket", "Napkin", "Salad", "Cookie", "Plate", "Bottle",
  ].map((answer, index) => ({ answer, tier: index === 0 ? "krillion" : "plankton" }));

  const server = createServer((req, res) => {
    req.resume();
    if (req.headers["x-mp-secret"] !== secret) {
      res.writeHead(403).end();
      return;
    }
    if (req.method === "GET" && req.url.startsWith("/api/krillion/internal/pool")) {
      res.writeHead(200, { "content-type": "application/json" });
      res.end(JSON.stringify({ version: "test-v1", prompts: [{ text: category, answers }] }));
      return;
    }
    res.writeHead(404).end();
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  t.after(() => new Promise((resolve) => server.close(resolve)));
  return `http://127.0.0.1:${server.address().port}`;
}

async function request(base, path, data) {
  const response = await fetch(`${base}${basePath}/${path}`, data === undefined ? undefined : {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(data),
  });
  return { status: response.status, body: await response.json() };
}

async function createRoom(base) {
  for (let attempt = 0; attempt < 25; attempt++) {
    const response = await request(base, "rooms", { name: "Alice", character: "krill", guestToken: "guest" });
    if (response.status !== 503) return response;
    assert.equal(response.body.error, "Puffer Party is warming up. Try again in a minute.");
    await delay(100);
  }
  assert.fail("Krillion did not load the loopback category pool");
}

function seatPath(seat) {
  return `${basePath}/rooms/${seat.code}/ws?key=${encodeURIComponent(seat.playerKey)}`;
}

async function act(socket, cid, action) {
  socket.sendJson({ t: "act", cid, action });
  return socket.json((message) => message.t === "ack" && message.cid === cid);
}

async function roundTrace(base) {
  const connections = [];
  try {
    const create = await createRoom(base);
    assert.equal(create.status, 200);
    const host = create.body;
    assert.match(host.code, /^[A-HJ-NP-Z]{4}$/);
    assert.match(host.playerId, /^[a-zA-Z0-9_-]{12}$/);
    assert.match(host.playerKey, /^[a-zA-Z0-9_-]{32}$/);

    const join = await request(base, `rooms/${host.code.toLowerCase()}/join`, {
      name: "Bob", character: "shrimp", guestToken: "guest",
    });
    assert.equal(join.status, 200);
    const guest = join.body;
    assert.equal(guest.code, host.code);
    assert.notEqual(guest.playerKey, host.playerKey);
    const listing = await request(base, "rooms?cursor=0");
    assert.equal(listing.status, 200);
    assert.equal(listing.body.rooms.length, 1);
    assert.equal(listing.body.rooms[0].code, host.code);
    const { code, ...listedRoom } = listing.body.rooms[0];
    assert.deepEqual(listedRoom, { hostName: "Alice", players: 2, maxPlayers: 6, phase: "lobby" });

    const returning = await request(base, `rooms/${host.code}/join`, { playerKey: guest.playerKey });
    assert.deepEqual(returning, { status: 200, body: guest });
    const expired = await request(base, "quick-play", { guestToken: "test-expired", name: "Expired" });
    assert.deepEqual(expired, { status: 401, body: {
      ok: false, error: "Your sign-in ran out. Reconnecting…", code: "guest-token",
    } });

    const noRoom = await open(base, seatPath({ code: "0000", playerKey: guest.playerKey }));
    connections.push(noRoom);
    assert.deepEqual(await noRoom.closed(), { code: 4404, reason: "no room" });
    const noSeat = await open(base, seatPath({ code: host.code, playerKey: "invalid" }));
    connections.push(noSeat);
    assert.deepEqual(await noSeat.closed(), { code: 4403, reason: "no seat" });

    const hostSocket = await open(base, seatPath(host));
    connections.push(hostSocket);
    const hostSnapshot = await hostSocket.json((message) => message.t === "snap");
    assert.equal(hostSnapshot.room.hostId, host.playerId);
    assert.deepEqual(hostSnapshot.room.players.map(({ name, connected, isHost }) => ({ name, connected, isHost })), [
      { name: "Alice", connected: false, isHost: true },
      { name: "Bob", connected: false, isHost: false },
    ]);

    const guestSocket = await open(base, seatPath(guest));
    connections.push(guestSocket);
    await guestSocket.json((message) => message.t === "snap");
    await guestSocket.json((message) => message.t === "patch" &&
      message.patch.players?.some((player) => player.id === guest.playerId && player.connected));
    assert.deepEqual(await request(base, "activity"), { status: 200, body: { players: 2 } });

    guestSocket.sendJson({ t: "ping" });
    assert.deepEqual(await guestSocket.json((message) => message.t === "pong"), { t: "pong" });
    const guestStart = await act(guestSocket, "guest-start", { type: "start" });
    assert.deepEqual(guestStart, {
      t: "ack", cid: "guest-start", ok: false, status: 403, error: "Only the host can start the game.",
    });

    const settings = await request(base, `rooms/${host.code}/act`, { playerKey: host.playerKey, action: {
      type: "settings", settings: { lives: 1, maxLives: 3, meterTarget: 50, minTurnMs: 3000, maxPlayers: 4 },
    } });
    assert.equal(settings.status, 200);
    assert.equal(settings.body.room.settings.lives, 1);
    assert.equal(settings.body.room.settings.maxPlayers, 4);

    assert.deepEqual(await act(hostSocket, "chat", { type: "chat", text: "   Ready   to play? " }), {
      t: "ack", cid: "chat", ok: true, status: 200,
    });
    const chat = await guestSocket.json((message) => message.t === "patch" &&
      message.patch.chat?.some((item) => item.text === "Ready to play?"));
    assert.ok(chat.patch.chat.some((item) => item.playerId === host.playerId && item.name === "Alice"));

    // The server sends the countdown patch before it acknowledges the host's action.
    hostSocket.sendJson({ t: "act", cid: "start", action: { type: "start" } });
    const countdown = await hostSocket.json((message) => message.patch?.set?.phase === "countdown" || message.cid === "start");
    assert.equal(countdown.t, "patch");
    assert.ok(countdown.patch.set.countdownEndsAt > countdown.patch.now);
    const hostStart = await hostSocket.json((message) => message.t === "ack" && message.cid === "start");
    assert.deepEqual(hostStart, { t: "ack", cid: "start", ok: true, status: 200 });

    const start = await hostSocket.json((message) => message.t === "patch" && message.patch.set?.phase === "round", 5000);
    const { holderId, category: startedCategory } = start.patch.set;
    assert.ok(holderId === host.playerId || holderId === guest.playerId);
    assert.deepEqual(startedCategory, { index: 1, text: category, threshold: 6, accepted: 0 });
    const opponentId = holderId === host.playerId ? guest.playerId : host.playerId;
    const holderSocket = holderId === host.playerId ? hostSocket : guestSocket;
    const opponentSocket = holderId === host.playerId ? guestSocket : hostSocket;

    const wrongTurn = await act(opponentSocket, "wrong-turn", { type: "submit", text: answer });
    assert.deepEqual(wrongTurn, { t: "ack", cid: "wrong-turn", ok: false, status: 409, error: "It isn't your turn." });

    holderSocket.sendJson({ t: "act", cid: "answer", action: { type: "submit", text: "watermelon" } });
    const pass = await holderSocket.json((message) => message.cid === "answer" ||
      message.patch?.events?.some((event) => event.kind === "pass"));
    assert.equal(pass.t, "patch");
    assert.equal(pass.patch.set.holderId, opponentId);
    const { answers: answered, lives, meter, lastAnswer } = pass.patch.players.find((player) => player.id === holderId);
    assert.deepEqual({ answered, lives, meter, lastAnswer }, {
      answered: 1, lives: 2, meter: 50, lastAnswer: { text: answer, tier: "krillion" },
    });
    const accepted = await holderSocket.json((message) => message.t === "ack" && message.cid === "answer");
    assert.deepEqual(accepted, {
      t: "ack", cid: "answer", ok: true, status: 200, submit: { accepted: true, tier: "krillion", answer },
    });
    const repeat = await act(opponentSocket, "repeat", { type: "submit", text: answer });
    assert.deepEqual(repeat, {
      t: "ack", cid: "repeat", ok: true, status: 200, submit: { accepted: false, why: "repeat" },
    });

    opponentSocket.close();
    const disconnected = await holderSocket.json((message) => message.t === "patch" &&
      message.patch.players?.some((player) => player.id === opponentId && !player.connected));
    assert.equal(disconnected.patch.players.find((player) => player.id === opponentId).typing, null);
    const activity = await request(base, "activity");
    assert.deepEqual(activity, { status: 200, body: { players: 1 } });

    const reconnect = await open(base, seatPath(opponentId === host.playerId ? host : guest));
    connections.push(reconnect);
    const afterReconnect = await reconnect.json((message) => message.t === "snap");
    assert.equal(afterReconnect.room.holderId, opponentId);
    assert.equal(afterReconnect.room.category.accepted, 1);
    await reconnect.json((message) => message.t === "patch" &&
      message.patch.players?.some((player) => player.id === opponentId && player.connected));

    return {
      listing: listedRoom,
      settings: settings.body.room.settings,
      guestStart,
      hostStart,
      startCategory: startedCategory,
      wrongTurn,
      accepted,
      repeat,
      disconnectActivity: activity,
      reconnectAccepted: afterReconnect.room.category.accepted,
    };
  } finally {
    for (const socket of connections) socket.close();
  }
}

test("Krillion room, countdown, turn actions and reconnection match Node", { timeout: 25_000 }, async (t) => {
  const gms = await fixture(t);
  await withServers(t, async ({ js, rust }) => {
    const [original, port] = await Promise.all([roundTrace(js), roundTrace(rust)]);
    assert.deepEqual(port, original);
  }, { GMS_INTERNAL_URL: gms, MP_SHARED_SECRET: secret });
});
