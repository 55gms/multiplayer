import assert from "node:assert/strict";
import { once } from "node:events";
import test from "node:test";
import { WebSocketServer } from "ws";
import { ActorProp, Cache, Err, Ev, GameProp, MsgType, Op, Param, Receivers } from "../../src/photon/codes.js";
import { Hashtable, Raw, Reader, StringArray, T, Writer, byte } from "../../src/photon/protocol18.js";
import { ClientCipher, ServerCipher } from "../../games/digdig/cipher.js";
import { STREAM_MASK, readVarint, unmaskClient, varint } from "../../games/digdig/stream.js";
import { open, withServers } from "./harness.mjs";

const MAGIC = 0xf3;

function photonFrame(type, code, entries) {
  return Buffer.from(new Writer().byte(MAGIC).byte(type).byte(code).params(new Map(entries)).finish());
}

async function readPhoton(socket, type, code) {
  const { data } = await socket.next(({ data, binary }) => (
    binary && data[0] === MAGIC && data[1] === type && data[2] === code
  ));
  const reader = new Reader(data, 3);
  const response = type === MsgType.OperationResponse || type === MsgType.InternalOperationResponse;
  const status = response ? reader.short() : undefined;
  const message = response ? reader.value() : undefined;
  const params = reader.params();
  assert.equal(reader.remaining, 0);
  return { data, status, message, params };
}

function operation(socket, code, entries = []) {
  socket.send(photonFrame(MsgType.Operation, code, entries));
  return readPhoton(socket, MsgType.OperationResponse, code);
}

function address(base, game, role) {
  const url = new URL(`/api/mp/${game}/${role}`, base);
  url.protocol = "ws:";
  return url.href;
}

async function photonScenario(base, game) {
  const sockets = [];
  async function connect(role, name) {
    const path = `/api/mp/${game}/${role}?name=${name}`;
    const socket = await open(base, path, ["GpBinaryV18"]);
    sockets.push(socket);
    assert.deepEqual(await socket.next(), { data: Buffer.from([MAGIC, MsgType.InitResponse, 0]), binary: true });
    return socket;
  }

  async function authenticate(socket, name, token) {
    const params = token ? [[Param.Token, token]] : [[Param.UserId, name]];
    const response = await operation(socket, Op.Authenticate, params);
    assert.equal(response.status, Err.Ok, response.message);
    const userId = game === "smashkarts" ? `fb:${name}` : name;
    assert.equal(response.params.get(Param.UserId), userId);
    const secret = response.params.get(Param.Secret);
    assert.match(secret, /^[\w-]+\.\d+\.[\w-]+$/);
    assert.equal(Buffer.from(secret.split(".")[0], "base64url").toString(), userId);
    return response.params;
  }

  const transcript = {};
  const roomName = `local-parity-${game}`;
  const lobbyName = "parity-lobby";
  const roomFlags = 2 | 8 | 32; // cache cleanup, user IDs, broadcast property changes to all
  const options = [
    [Param.RoomName, roomName],
    [Param.LobbyName, lobbyName],
    [Param.RoomOptionFlags, roomFlags],
    [Param.GameProperties, new Hashtable([
      ["C0", "LocalParity"],
      ["round", 1],
      [byte(GameProp.MaxPlayers), byte(2)],
      [byte(GameProp.PropsListedInLobby), StringArray.from(["C0", "round"])],
    ])],
  ];

  try {
    const ns = await connect("ns", "Alice");
    ns.send(photonFrame(MsgType.InternalOperationRequest, Op.Ping, [[1, 4567]]));
    const ping = await readPhoton(ns, MsgType.InternalOperationResponse, Op.Ping);
    assert.equal(ping.status, Err.Ok);
    assert.equal(ping.params.get(1), 4567);
    assert.ok(Number.isInteger(ping.params.get(2)) && ping.params.get(2) >= 0);

    const regions = await operation(ns, Op.GetRegions);
    assert.equal(regions.status, Err.Ok);
    transcript.regions = Array.from(regions.params.get(Param.Region));
    assert.deepEqual(transcript.regions, game === "1v1" ? ["eu"] : ["us", "usw", "eu", "asia", "sa", "in"]);
    assert.deepEqual(
      Array.from(regions.params.get(Param.Address)),
      transcript.regions.map(() => address(base, game, "master")),
    );

    const nsAuth = await authenticate(ns, "Alice");
    assert.equal(nsAuth.get(Param.Address), address(base, game, "master"));
    assert.equal(nsAuth.get(Param.Cluster), "default");
    if (game === "1v1") assert.equal(nsAuth.get(Param.Nickname), "Alice");

    const aliceMaster = await connect("master", "Alice");
    const aliceMasterAuth = await authenticate(aliceMaster, "Alice", nsAuth.get(Param.Token));
    transcript.firstStats = (await readPhoton(aliceMaster, MsgType.Event, Ev.AppStats)).data;
    const joinedLobby = await operation(aliceMaster, Op.JoinLobby, [[Param.LobbyName, lobbyName]]);
    assert.equal(joinedLobby.status, Err.Ok);
    if (game === "1v1") {
      const gameList = await readPhoton(aliceMaster, MsgType.Event, Ev.GameList);
      assert.equal(gameList.params.get(Param.GameList).size, 0);
      transcript.emptyLobby = gameList.data;
    }

    const created = await operation(aliceMaster, Op.CreateGame, options);
    assert.equal(created.status, Err.Ok, created.message);
    assert.equal(created.params.get(Param.RoomName), roomName);
    assert.equal(created.params.get(Param.Address), address(base, game, "game"));

    const alice = await connect("game", "Alice");
    await authenticate(alice, "Alice", aliceMasterAuth.get(Param.Token));
    const firstJoin = await operation(alice, Op.CreateGame, options);
    assert.equal(firstJoin.status, Err.Ok, firstJoin.message);
    assert.equal(firstJoin.params.get(Param.ActorNr), 1);
    assert.equal(firstJoin.params.get(Param.GameProperties).get("C0"), "LocalParity");
    assert.equal(firstJoin.params.get(Param.RoomOptionFlags), roomFlags);
    transcript.firstJoin = firstJoin.data;
    transcript.firstJoinEvent = (await readPhoton(alice, MsgType.Event, Ev.Join)).data;

    // The noncanonical two-byte form checks that relays and cache replays
    // forward the original payload encoding, even when Photon can decode it.
    const payload = new Raw(Uint8Array.of(T.Int2, 7, 0));
    alice.send(photonFrame(MsgType.Operation, Op.RaiseEvent, [
      [Param.Code, byte(42)], [Param.Cache, byte(Cache.AddToRoomCache)],
      [Param.ReceiverGroup, byte(Receivers.All)], [Param.Data, payload],
    ]));
    const cached = await readPhoton(alice, MsgType.Event, 42);
    assert.equal(cached.params.get(Param.ActorNr), 1);
    assert.equal(cached.params.get(Param.Data), 7);
    assert.deepEqual(cached.data, photonFrame(MsgType.Event, 42, [[Param.ActorNr, 1], [Param.Data, payload]]));

    const bobMaster = await connect("master", "Bob");
    const bobAuth = await authenticate(bobMaster, "Bob");
    const matched = await operation(bobMaster, Op.JoinRandomGame, [
      [Param.LobbyName, lobbyName],
      [Param.GameProperties, new Hashtable([["C0", "LocalParity"], [byte(GameProp.MaxPlayers), byte(2)]])],
    ]);
    assert.equal(matched.status, Err.Ok, matched.message);
    assert.equal(matched.params.get(Param.RoomName), roomName);
    assert.equal(matched.params.get(Param.Address), address(base, game, "game"));

    const bob = await connect("game", "Bob");
    await authenticate(bob, "Bob", bobAuth.get(Param.Token));
    const secondJoin = await operation(bob, Op.JoinGame, [[Param.RoomName, roomName]]);
    assert.equal(secondJoin.status, Err.Ok, secondJoin.message);
    assert.equal(secondJoin.params.get(Param.ActorNr), 2);
    assert.deepEqual(Array.from(secondJoin.params.get(Param.ActorList)), [1, 2]);
    const aliceProps = secondJoin.params.get(Param.PlayerProperties).get(1);
    assert.equal(aliceProps.get(byte(ActorProp.UserId)), game === "1v1" ? "Alice" : "fb:Alice");
    transcript.secondJoin = secondJoin.data;
    transcript.secondJoinEvent = (await readPhoton(bob, MsgType.Event, Ev.Join)).data;
    assert.deepEqual((await readPhoton(alice, MsgType.Event, Ev.Join)).data, transcript.secondJoinEvent);
    transcript.cacheReplay = (await readPhoton(bob, MsgType.Event, 42)).data;
    assert.deepEqual(transcript.cacheReplay, cached.data);

    const change = [[Param.Properties, new Hashtable([["round", 2]])]];
    const successfulCas = await operation(alice, Op.SetProperties, [...change, [
      Param.ExpectedValues, new Hashtable([["round", byte(1)]]),
    ]]);
    assert.equal(successfulCas.status, Err.Ok, successfulCas.message);
    const propertyEvent = await readPhoton(bob, MsgType.Event, Ev.PropertiesChanged);
    assert.equal(propertyEvent.params.get(Param.Properties).get("round"), 2);
    assert.deepEqual((await readPhoton(alice, MsgType.Event, Ev.PropertiesChanged)).data, propertyEvent.data);
    transcript.propertyEvent = propertyEvent.data;

    const failedCas = await operation(alice, Op.SetProperties, [
      [Param.Properties, new Hashtable([["round", 3]])],
      [Param.ExpectedValues, new Hashtable([["round", 1]])],
    ]);
    assert.equal(failedCas.status, Err.InvalidOperation);
    assert.equal(failedCas.message, "CAS update failed");
    transcript.failedCas = failedCas.data;

    const removed = await operation(alice, Op.Leave);
    assert.equal(removed.status, Err.Ok);
    const leave = await readPhoton(bob, MsgType.Event, Ev.Leave);
    assert.equal(leave.params.get(Param.ActorNr), 1);
    assert.equal(leave.params.get(Param.MasterClientId), 2);
    transcript.leave = leave.data;

    const properties = await operation(bob, Op.GetProperties);
    assert.equal(properties.status, Err.Ok);
    const gameProperties = properties.params.get(Param.GameProperties);
    assert.equal(gameProperties.get("round"), 2);
    assert.equal(gameProperties.get(byte(GameProp.MasterClientId)), 2);
    assert.equal(gameProperties.get(byte(GameProp.PlayerCount)).v, 1);
    transcript.finalProperties = properties.data;
    return transcript;
  } finally {
    for (const socket of sockets) socket.close();
  }
}

for (const game of ["1v1", "smashkarts"]) {
  test(`${game} WebSocket parity through Photon name server, lobby and game`, { timeout: 20_000 }, (t) => (
    withServers(t, async ({ js, rust }) => {
      const expected = await photonScenario(js, game);
      assert.deepEqual(await photonScenario(rust, game), expected);
    })
  ));
}

test("1v1 remote matchmaking and game relay match Node with a loopback Photon server", { timeout: 15_000 }, async (t) => {
  const upstream = new WebSocketServer({ host: "127.0.0.1", port: 0 });
  await once(upstream, "listening");
  t.after(async () => {
    for (const client of upstream.clients) client.terminate();
    await new Promise((resolve) => upstream.close(resolve));
  });
  const upstreamBase = `ws://127.0.0.1:${upstream.address().port}`;
  const seen = [];
  const event = photonFrame(MsgType.Event, 42, [[Param.Data, new Raw(Uint8Array.of(T.Int2, 7, 0))]]);
  upstream.on("connection", (socket, request) => {
    socket.on("error", () => {});
    socket.on("message", (data, binary) => {
      const role = request.url.split("?")[0];
      const op = data[2];
      if (data[1] !== MsgType.Operation) return;
      const params = new Reader(data, 3).params();
      seen.push({ role, op, params, binary, protocol: socket.protocol, origin: request.headers.origin });
      const reply = (entries) => socket.send(new Writer().byte(MAGIC).byte(MsgType.OperationResponse)
        .byte(op).short(0).value(null).params(new Map(entries)).finish());
      if (role === "/ns" && op === Op.Authenticate) {
        reply([[Param.Address, `${upstreamBase}/master`], [Param.Token, "name-server-token"]]);
      } else if (role === "/master" && op === Op.Authenticate) {
        reply([[Param.Token, "master-token"], [Param.UserId, "upstream-user"]]);
      } else if (role === "/master" && op === Op.JoinRandomGame) {
        reply([[Param.Address, `${upstreamBase}/game`], [Param.RoomName, "upstream-room"], [Param.Token, "game-token"]]);
      } else if (role === "/game" && op === Op.Authenticate) {
        reply([[Param.UserId, "upstream-user"]]);
      } else if (role === "/game" && op === Op.RaiseEvent) {
        socket.send(event);
      }
    });
  });

  async function relayScenario(base) {
    const offset = seen.length;
    const master = await open(base, "/api/mp/1v1/master?name=Alice", ["GpBinaryV18"]);
    const auth = await operation(master, Op.Authenticate, [
      [Param.UserId, "Alice"], [Param.ApplicationId, "test-app"], [Param.AppVersion, "test-version"],
    ]);
    assert.equal(auth.status, Err.Ok);
    const found = await operation(master, Op.JoinRandomGame);
    assert.equal(found.status, Err.Ok, found.message);
    assert.equal(found.params.get(Param.RoomName), "upstream-room");
    const target = new URL(found.params.get(Param.Address));
    assert.equal(target.host, new URL(base).host);
    assert.equal(target.pathname, "/api/mp/1v1/remote");
    assert.match(target.searchParams.get("ticket"), /^[\w-]+$/);

    const game = await open(base, target.pathname + target.search, ["GpBinaryV18"]);
    const gameAuth = await operation(game, Op.Authenticate, [
      [Param.Token, "client-token"], [Param.UserId, "Alice"], [Param.AppVersion, "test-version"],
    ]);
    assert.equal(gameAuth.status, Err.Ok);
    game.send(photonFrame(MsgType.Operation, Op.RaiseEvent, [[Param.Code, byte(42)]]));
    assert.deepEqual((await readPhoton(game, MsgType.Event, 42)).data, event);
    game.close();
    master.close();

    const trace = seen.slice(offset);
    assert.deepEqual(trace.map(({ role, op }) => [role, op]), [
      ["/ns", Op.Authenticate], ["/master", Op.Authenticate], ["/master", Op.JoinRandomGame],
      ["/game", Op.Authenticate], ["/game", Op.RaiseEvent],
    ]);
    assert.equal(trace[0].params.get(Param.Nickname), "Parity Relay");
    assert.equal(trace[0].params.get(Param.Region), "eu");
    assert.equal(trace[1].params.get(Param.Token), "name-server-token");
    assert.equal(trace[3].params.get(Param.Token), "game-token");
    assert.equal(trace[3].params.get(Param.UserId), "upstream-user");
    assert.equal(trace[3].params.get(Param.AppVersion), "test-version");
    assert.ok(trace.every(({ binary, protocol, origin }) => binary && protocol === "GpBinaryV18" && origin === "https://55gms.com"));
    return trace;
  }

  await withServers(t, async ({ js, rust }) => {
    const expected = await relayScenario(js);
    assert.deepEqual(await relayScenario(rust), expected);
  }, { MP_1V1_REMOTE_URL: `${upstreamBase}/ns`, MP_1V1_REMOTE_NAME: "Parity Relay", MP_1V1_REMOTE_REGION: "eu" });
});

function digdigMessage(cipher, seq, code, payload = []) {
  const body = Buffer.from([0, ...varint(seq), ...varint(code), ...payload]);
  for (let i = 1; i < body.length; i++) body[i] ^= STREAM_MASK[(i - 1) & 255];
  return cipher.seal(1, body);
}

async function nextDigdig(socket, cipher, type, predicate = () => true) {
  // Cipher state advances on every packet, including interleaved snapshots.
  for (let i = 0; i < 64; i++) {
    const { data, binary } = await socket.next();
    assert.equal(binary, true);
    const packet = cipher.open(data);
    assert.ok(packet, "digdig server sent an undecodable packet");
    if (packet.type === type && predicate(packet.body)) return packet.body;
  }
  assert.fail(`digdig did not send packet type ${type}`);
}

function snapshotHeader(body) {
  const [world, afterWorld] = readVarint(body, 0);
  const [tick, afterTick] = readVarint(body, afterWorld);
  const [ack, afterAck] = readVarint(body, afterTick);
  assert.ok(afterAck < body.length, "digdig snapshot includes an entity stream after its header");
  return { world, tick, ack };
}

async function digdigScenario(base) {
  const socket = await open(base, "/api/mp/digdig/play?mode=ffa");
  const outgoing = new ClientCipher();
  const incoming = new ServerCipher();
  try {
    socket.send(outgoing.seal(48, Buffer.alloc(0)));
    const ready = unmaskClient(await nextDigdig(socket, incoming, 5));
    assert.deepEqual(ready, Buffer.from([1, 1, 26]));

    function joinSquad(seq, request) {
      socket.send(digdigMessage(outgoing, seq, 32, [...varint(request), ...Buffer.from("absent\0")]));
    }

    joinSquad(1, 17);
    const firstRefusal = unmaskClient(await nextDigdig(socket, incoming, 5));
    assert.deepEqual(firstRefusal, Buffer.concat([Buffer.from([1, 2, 27, 17]), Buffer.from("Squad doesn't exist\0")]));

    joinSquad(1, 18); // Already acknowledged, so this request must not produce a response.
    joinSquad(2, 19);
    const secondRefusal = unmaskClient(await nextDigdig(socket, incoming, 5));
    assert.deepEqual(secondRefusal, Buffer.concat([Buffer.from([1, 3, 27, 19]), Buffer.from("Squad doesn't exist\0")]));

    socket.send(digdigMessage(outgoing, 3, 16, Buffer.from("Parity Player\0")));
    socket.send(digdigMessage(outgoing, 4, 1));
    const snapshot = await nextDigdig(socket, incoming, 1, (body) => snapshotHeader(body).ack === 4);
    const { world, tick, ack } = snapshotHeader(snapshot);
    assert.equal(world, 1);
    assert.ok(tick > 0);
    return { ready, firstRefusal, secondRefusal, world, ack };
  } finally {
    socket.close();
  }
}

test("digdig cipher, reliable stream and snapshot acknowledgment parity", { timeout: 20_000 }, (t) => (
  withServers(t, async ({ js, rust }) => {
    const expected = await digdigScenario(js);
    assert.deepEqual(await digdigScenario(rust), expected);
  })
));
