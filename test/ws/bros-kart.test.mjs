import assert from "node:assert/strict";
import test from "node:test";

import { Reader, Writer } from "../../games/bros/wire.js";
import { NAME, clientFrame, decode, sequenced } from "../../games/kartbros/wire.js";
import { open, withServers } from "./harness.mjs";

const DUEL_GAMES = ["basketbros", "soccerbros", "baseballbros", "wrestlebros"];
const LOBBY_GAMES = ["footballbros", "hockeybros", "fightbros"];
const BROS_ROOM = 0x123456;
const PERKS = [12, 34];
const OUTFIT = [9, 8, 7, 6, 5, 4];

function brosJoin(skin, name, lobby = false) {
  const packet = new Writer()
    .int(1)
    .int(skin)
    .int(17)
    .int(3)
    .int(PERKS.length)
    .bytes(PERKS)
    .bytes(OUTFIT)
    .bytes(Buffer.alloc(16))
    .int(BROS_ROOM)
    .bytes(Buffer.from(name, "latin1"));
  if (lobby) packet.int(2);
  return packet.finish();
}

function brosInts(...ints) {
  const packet = new Writer();
  for (const value of ints) packet.int(value);
  return packet.finish();
}

function brosChat(text) {
  const bytes = Buffer.from(text, "latin1");
  return new Writer().int(6).int(bytes.length).bytes(bytes).finish();
}

async function withSockets(base, run) {
  const sockets = [];
  try {
    return await run(async (game) => {
      const socket = await open(base, `/api/mp/${game}/play`);
      sockets.push(socket);
      return socket;
    });
  } finally {
    await Promise.all(sockets.map((socket) => socket.close()));
  }
}

function isBrosType(message, type) {
  return message.binary && message.data.length >= 4 && message.data.readInt32LE(0) === type;
}

async function brosRead(socket, type = undefined) {
  const message = type === undefined ? await socket.next() : await socket.next((frame) => isBrosType(frame, type));
  assert.equal(message.binary, true);
  return new Reader(message.data);
}

function brosPlayer(reader, lobby) {
  assert.equal(reader.int(), 1);
  const id = reader.int();
  const skin = reader.int();
  const wins = reader.int();
  const losses = reader.int();
  const perks = [...reader.bytes(reader.int())];
  const outfit = [...reader.bytes(6)];
  const you = reader.int();
  const side = lobby ? reader.int() : id;
  const name = reader.bytes(reader.int()).toString("utf8");
  assert.equal(reader.left(), 0);
  return { id, skin, wins, losses, perks, outfit, you, side, name };
}

function brosPlayerExpected(id, skin, name, you, side = id) {
  return { id, skin, wins: 17, losses: 3, perks: PERKS, outfit: OUTFIT, you, side, name };
}

function brosStrings(reader) {
  assert.equal(reader.int(), 6);
  const side = reader.int();
  const text = reader.bytes(reader.int()).toString("utf8");
  assert.equal(reader.left(), 0);
  return { side, text };
}

function readInts(reader, count) {
  const result = Array.from({ length: count }, () => reader.int());
  assert.equal(reader.left(), 0);
  return result;
}

async function duelTick(socket, expected, after = 0) {
  const wanted = Buffer.from(expected);
  const { data } = await socket.next(
    (frame) => isBrosType(frame, 0) && frame.data.length === 16
      && frame.data.readInt32LE(4) > after && frame.data.subarray(8).equals(wanted),
  );
  const frame = data.readInt32LE(4);
  assert.ok(frame > 0);
  return { frame, bySide: [[...data.subarray(8, 12)], [...data.subarray(12)]] };
}

async function duel(base, game) {
  return await withSockets(base, async (player) => {
    const a = await player(game);
    a.send(brosJoin(4, " aL\0pha "));
    const b = await player(game);
    b.send(brosJoin(5, "bEta"));

    const playersA = [brosPlayer(await brosRead(a), false), brosPlayer(await brosRead(a), false)];
    const playersB = [brosPlayer(await brosRead(b), false), brosPlayer(await brosRead(b), false)];
    const playerOrder = playersA[0].name === "ALPHA" ? ["ALPHA", "BETA"] : ["BETA", "ALPHA"];
    const expectedPlayers = (you) => playerOrder.map((name, id) =>
      brosPlayerExpected(id, name === "ALPHA" ? 4 : 5, name, Number(you === name)),
    );
    assert.deepEqual(playersA, expectedPlayers("ALPHA"));
    assert.deepEqual(playersB, expectedPlayers("BETA"));

    const inputA = [1, 255, 3, 7];
    const inputB = [2, 4, 6, 8];
    a.send(brosInts(0, 257, -1, 3, 7));
    b.send(brosInts(0, ...inputB));
    const bySide = (aBytes, bBytes) => playersA[0].you ? [...aBytes, ...bBytes] : [...bBytes, ...aBytes];
    const inPlayerOrder = (values) => playersA[0].you ? values : values.toReversed();
    const inputs = bySide(inputA, inputB);
    const [tickA, tickB] = await Promise.all([duelTick(a, inputs), duelTick(b, inputs)]);
    assert.deepEqual(tickA, tickB);

    a.send(brosChat(" Hí!\0 "));
    const chat = brosStrings(await brosRead(a, 6));
    assert.deepEqual(chat, brosStrings(await brosRead(b, 6)));
    assert.deepEqual(chat, { side: playersA.find((p) => p.you).side, text: "ALPHA : H!" });

    b.close();
    const disconnected = bySide(inputA, [0, 0, 0, 0]);
    const afterLeave = await duelTick(a, disconnected, tickA.frame);
    return {
      players: inPlayerOrder(playersA.map(({ id, side, ...player }) => player)),
      inputs: inPlayerOrder(tickA.bySide),
      chat: chat.text,
      afterLeave: inPlayerOrder(afterLeave.bySide),
    };
  });
}

function lobbyTickData(data, ids) {
  const reader = new Reader(data);
  assert.equal(reader.int(), 0);
  const frame = reader.int();
  assert.ok(frame > 0);
  const players = Array.from({ length: reader.int() }, () => {
    const id = ids.indexOf(reader.int());
    assert.notEqual(id, -1);
    return [id, [...reader.bytes(5)]];
  });
  assert.equal(reader.left(), 0);
  return { frame, players };
}

async function lobbyTick(socket, ids, expected) {
  const { data } = await socket.next((message) => {
    if (!isBrosType(message, 0)) return false;
    const { players } = lobbyTickData(message.data, ids);
    return players.length === expected.length && players.every(([id, input], index) =>
      id === expected[index][0] && Buffer.from(input).equals(Buffer.from(expected[index][1])),
    );
  });
  return lobbyTickData(data, ids).frame;
}

async function lobby(base, game) {
  return await withSockets(base, async (player) => {
    const a = await player(game);
    a.send(brosJoin(4, "Alpha", true));
    const first = brosPlayer(await brosRead(a), true);
    assert.deepEqual(first, brosPlayerExpected(first.id, 4, "Alpha", 1, 0));
    const firstTeams = [readInts(await brosRead(a), 3), readInts(await brosRead(a), 3)];
    assert.deepEqual(firstTeams, [[8, -1000, 4], [8, -1001, 1]]);
    assert.deepEqual(readInts(await brosRead(a), 1), [9]);

    const b = await player(game);
    b.send(brosJoin(5, "Beta", true));
    const second = brosPlayer(await brosRead(b), true);
    const ids = [first.id, second.id];
    assert.notEqual(ids[0], ids[1]);
    assert.deepEqual(second, brosPlayerExpected(ids[1], 5, "Beta", 1, 1));
    assert.deepEqual(brosPlayer(await brosRead(b), true), brosPlayerExpected(ids[0], 4, "Alpha", 0, 0));
    const secondTeams = [readInts(await brosRead(b), 3), readInts(await brosRead(b), 3)];
    assert.deepEqual(secondTeams, [[8, -1000, 4], [8, -1001, 5]]);
    assert.deepEqual(brosPlayer(await brosRead(a), true), brosPlayerExpected(ids[1], 5, "Beta", 0, 1));
    assert.deepEqual(readInts(await brosRead(a), 1), [9]);

    a.send(brosInts(8, 17));
    assert.deepEqual(readInts(await brosRead(b), 3), [8, ids[0], 17]);
    b.send(brosInts(2, 0));
    assert.deepEqual(readInts(await brosRead(a), 3), [2, ids[1], 0]);
    a.send(brosInts(7));
    const start = await Promise.all([brosRead(a), brosRead(b)]);
    for (const reader of start) assert.deepEqual(readInts(reader, 1), [7]);

    const startA = [brosPlayer(await brosRead(a), true), brosPlayer(await brosRead(a), true)];
    const startB = [brosPlayer(await brosRead(b), true), brosPlayer(await brosRead(b), true)];
    const skins = game === "fightbros" ? [4, 5] : [17, 17];
    for (let i = 0; i < 2; i++) {
      const name = i === 0 ? "Alpha" : "Beta";
      assert.deepEqual(startA[i], brosPlayerExpected(ids[i], skins[i], name, Number(i === 0), 0));
      assert.deepEqual(startB[i], brosPlayerExpected(ids[i], skins[i], name, Number(i === 1), 0));
    }

    const inputs = [[0, [1, 255, 3, 7, 9]], [1, [2, 4, 6, 8, 10]]];
    a.send(brosInts(0, 257, -1, 3, 7, 9));
    b.send(brosInts(0, ...inputs[1][1]));
    const [frameA, frameB] = await Promise.all([lobbyTick(a, ids, inputs), lobbyTick(b, ids, inputs)]);
    assert.equal(frameA, frameB);

    b.send(brosChat("Ready?"));
    const chat = brosStrings(await brosRead(a, 6));
    assert.deepEqual(chat, { side: 0, text: "Beta : Ready?" });
    assert.deepEqual(brosStrings(await brosRead(b, 6)), chat);

    a.close();
    const left = readInts(await brosRead(b, 3), 2);
    assert.deepEqual(left, [3, ids[0]]);
    assert.ok(await lobbyTick(b, ids, [inputs[1]]) > frameB);
    return {
      firstTeams,
      secondTeams,
      players: startA.map((p) => ({ ...p, id: ids.indexOf(p.id) })),
      inputs,
      chat,
      left: [left[0], ids.indexOf(left[1])],
    };
  });
}

test("Bros duel and team-lobby WebSocket behavior matches Node", async (t) => {
  await withServers(t, async ({ js, rust }) => {
    for (const game of DUEL_GAMES) {
      await t.test(game, async () => {
        const [baseline, native] = await Promise.all([duel(js, game), duel(rust, game)]);
        assert.deepEqual(native, baseline);
      });
    }
    for (const game of LOBBY_GAMES) {
      await t.test(game, async () => {
        const [baseline, native] = await Promise.all([lobby(js, game), lobby(rust, game)]);
        assert.deepEqual(native, baseline);
      });
    }
  });
});

// The production JS decoder handles the flat Kart structs. The joined
// response is the one with nested player records, so decode that separately.
function sessionJoined(body) {
  let at = 0;
  function int() {
    const value = body.readInt32LE(at);
    at += 4;
    return value;
  }
  function byte() {
    return body.readUInt8(at++);
  }
  function bool() {
    return byte() !== 0;
  }
  function text() {
    const head = int();
    if (head === -1) return null;
    if (head === 0) return "";
    if (head > 0) {
      const value = body.toString("utf16le", at, at + head * 2);
      at += head * 2;
      return value;
    }
    const units = int();
    const bytes = ~head;
    const value = body.toString("utf8", at, at + bytes);
    at += bytes;
    assert.equal(value.length, units);
    return value;
  }

  assert.equal(byte(), 11);
  const sessionId = text();
  const clientId = text();
  const playerId = byte();
  const clientCount = int();
  const players = Array.from({ length: int() }, () => {
    assert.equal(byte(), 5);
    return { playerId: byte(), playerName: text(), broId: text(), flagId: text(), isWaiting: bool() };
  });
  const result = {
    sessionId, clientId, playerId, clientCount, players, raceActive: bool(),
    rematchInProgress: bool(), isWaiting: bool(), currentTrackId: text(),
    currentBotDifficulty: text(), currentBotCount: int(),
  };
  assert.equal(at, body.length);
  return result;
}

function kartPacket(packet) {
  assert.equal(packet.binary, true);
  const frames = [];
  for (let at = 0; at < packet.data.length; ) {
    const length = packet.data.readUInt16LE(at);
    assert.ok(length > 0);
    const end = at + 2 + length;
    assert.ok(end <= packet.data.length);
    let frame = packet.data.subarray(at + 2, end);
    at = end;
    let seq = null;
    if (frame[0] === 6) {
      seq = frame.readUInt32LE(1);
      frame = frame.subarray(5);
    }
    const kind = frame.readUInt8(0);
    if (kind === 5) {
      frames.push({ seq, kind, sender: frame.readUInt8(1), epoch: frame.readUInt8(2), bytes: [...frame.subarray(3)] });
      continue;
    }
    assert.ok(kind === 1 || kind === 2);
    const name = NAME[frame.readUInt32LE(1)];
    assert.ok(name);
    const body = frame.subarray(5);
    frames.push({ seq, kind, name, body: name === "session_joined" ? sessionJoined(body) : decode(name, body) });
  }
  return frames;
}

async function kartRead(socket) {
  return kartPacket(await socket.next());
}

function kartFrame(name, body, seq = null, kind = 2) {
  return { seq, kind, name, body };
}

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;

function kartWelcome(frames) {
  assert.equal(frames.length, 2);
  assert.deepEqual(frames[0], kartFrame("session_host_state", {
    hostPlayerId: 0, hostEpoch: 1, sessionCapabilities: 7,
  }, 1));
  const token = frames[1].body.token;
  assert.equal(token.length, 16);
  assert.ok(token.every((byte) => Number.isInteger(byte) && byte >= 0 && byte <= 255));
  assert.deepEqual(frames[1], kartFrame("session_resume_token", { token }, 2));
}

async function kart(base, game) {
  return await withSockets(base, async (player) => {
    const a = await player(game);
    const b = await player(game);
    const other = await player(game === "kartbros" ? "bikebros" : "kartbros");
    const code = game === "kartbros" ? "RAKR01" : "RABK01";
    const infoA = { playerName: "Ari", broId: "racer-a", flagId: "blue", networkVersion: "2.17", gameId: game };
    const infoB = { playerName: "Béa", broId: "racer-b", flagId: "red", networkVersion: "2.17", gameId: game };

    a.send(clientFrame("create_session", { sessionId: code.toLowerCase(), ...infoA }));
    kartWelcome(await kartRead(a));
    const created = await kartRead(a);
    const hostUuid = created[0].body.clientId;
    assert.match(hostUuid, UUID);
    assert.deepEqual(created, [
      kartFrame("session_created", { sessionId: code, clientId: hostUuid, playerId: 0 }),
      kartFrame("session_roles", { spectatorIds: [], yourRole: 0 }, 3),
    ]);

    other.send(clientFrame("join_session", { sessionId: code, ...infoB }));
    const isolation = await kartRead(other);
    assert.deepEqual(isolation, [kartFrame("invalid_session", {})]);

    b.send(clientFrame("join_session", { sessionId: code, ...infoB }));
    kartWelcome(await kartRead(b));
    const joined = await kartRead(b);
    const memberUuid = joined[0].body.clientId;
    assert.match(memberUuid, UUID);
    assert.notEqual(hostUuid, memberUuid);
    const appearance = (info, playerId) => ({
      playerId, playerName: info.playerName, broId: info.broId, flagId: info.flagId, isWaiting: false,
    });
    assert.deepEqual(joined, [
      kartFrame("session_joined", {
        sessionId: code, clientId: memberUuid, playerId: 1, clientCount: 2,
        players: [appearance(infoA, 0), appearance(infoB, 1)], raceActive: false,
        rematchInProgress: false, isWaiting: false, currentTrackId: null,
        currentBotDifficulty: null, currentBotCount: 0,
      }),
      kartFrame("session_roles", { spectatorIds: [], yourRole: 0 }, 3),
    ]);
    assert.deepEqual(await kartRead(a), [
      kartFrame("client_joined", {
        clientId: memberUuid, sessionId: code, clientCount: 2,
        ...appearance(infoB, 1), networkVersion: "2.17",
      }, 4),
    ]);

    b.send(clientFrame("set_member_role", { role: 1 }));
    const spectating = await Promise.all([kartRead(a), kartRead(b)]);
    assert.deepEqual(spectating, [
      [kartFrame("member_role", { playerId: 1, role: 1 }, 5)],
      [kartFrame("member_role", { playerId: 1, role: 1 }, 4)],
    ]);
    b.send(clientFrame("set_member_role", { role: 0 }));
    assert.deepEqual(await Promise.all([kartRead(a), kartRead(b)]), [
      [kartFrame("member_role", { playerId: 1, role: 0 }, 6)],
      [kartFrame("member_role", { playerId: 1, role: 0 }, 5)],
    ]);

    a.send(clientFrame("host_transfer_request", { preferredPlayerId: 1 }));
    const transfer = await Promise.all([kartRead(a), kartRead(b)]);
    const takeover = { hostPlayerId: 1, hostEpoch: 2, previousHostPlayerId: 0, reason: 1 };
    assert.deepEqual(transfer, [[kartFrame("host_changed", takeover, 7)], [kartFrame("host_changed", takeover, 6)]]);

    const rpc = Buffer.from([4, 9, 22, 33, 44, 0xfe, 0xed]);
    b.send(sequenced(42, rpc));
    const relay = await kartRead(a);
    assert.deepEqual(relay, [{ seq: 8, kind: 5, sender: 1, epoch: 2, bytes: [...rpc] }]);

    const roster = { startDelay: 0.75, racerIds: [1, 0] };
    b.send(clientFrame("race_start_roster", roster));
    assert.deepEqual(await Promise.all([kartRead(a), kartRead(b)]), [
      [kartFrame("race_start_roster", roster, 9, 1)],
      [kartFrame("race_start_roster", roster, 7, 1)],
    ]);

    const finishA = { playerId: 0, finishTime: 10.5 };
    a.send(clientFrame("player_finished", finishA));
    assert.deepEqual(await Promise.all([kartRead(a), kartRead(b)]), [
      [kartFrame("race_timeout_update", { remainingTime: 30 }, 10)],
      [kartFrame("race_timeout_update", { remainingTime: 30 }, 8)],
    ]);
    assert.deepEqual(await kartRead(b), [kartFrame("player_finished", finishA, 9, 1)]);

    const finishB = { playerId: 1, finishTime: 11.5 };
    b.send(clientFrame("player_finished", finishB));
    const finish = await Promise.all([kartRead(a), kartRead(b)]);
    const order = { finishOrder: [0, 1], disconnectedPlayers: [] };
    assert.deepEqual(finish, [
      [kartFrame("race_finished", order, 11)],
      [kartFrame("race_finished", order, 10)],
    ]);
    assert.deepEqual(await kartRead(a), [kartFrame("player_finished", finishB, 12, 1)]);

    a.close();
    const [disconnect] = await kartRead(b);
    assert.deepEqual(disconnect, kartFrame("client_disconnected", {
      clientId: hostUuid, sessionId: code, clientCount: 1, playerId: 0, wasWaiting: false,
    }, 11));

    return { isolation, players: joined[0].body.players, spectating, transfer, relay, finish };
  });
}

test("Kart and Bike session and racing traffic matches Node", async (t) => {
  await withServers(t, async ({ js, rust }) => {
    for (const game of ["kartbros", "bikebros"]) {
      await t.test(game, async () => {
        const [baseline, native] = await Promise.all([kart(js, game), kart(rust, game)]);
        assert.deepEqual(native, baseline);
      });
    }
  });
});
