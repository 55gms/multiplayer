// Krillion's Puffer Party, run here instead of on party.krillion.io. The
// party page on 55GMS (static/misc/krillion/party/) sends what the game
// would send to https://party.krillion.io to /api/mp/krillion/ instead:
//   GET  rooms[?cursor]            public rooms, a page at a time
//   GET  activity                  { players } playing right now
//   POST rooms                     create a room
//   POST rooms/<code>/join         take (or get back) a seat
//   POST rooms/<code>/act          one action, when the socket is down
//   POST quick-play                find or make a quick play table
//   POST rating                    the player's rating (55GMS accounts)
//   WS   rooms/<code>/ws?key=      the room: snapshots and patches out, actions in
// Each request carries the token 55GMS's /api/krillion/party/token gave the
// page ("guest", or a signed-in account's). docs/krillion-party.md has more.
import { WebSocketServer } from "ws";
import { randomInt } from "node:crypto";
import { acceptConnection, clientIp, rateLimiter, MAX_MESSAGE_BYTES } from "../../src/limits.js";
import { log } from "../../src/log.js";
import { accountsEnabled, identify, postGame, ratingOf } from "./accounts.js";
import { poolSize, startPool } from "./pool.js";
import {
  PartyError,
  QUICK_PLAY_TABLES,
  ROOM_CODE_ALPHABET,
  Room,
  cleanCharacter,
  cleanText,
  diffViews,
  normalizeName,
} from "./room.js";

const MAX_ROOMS = 3000;
const MAX_BODY = 16 * 1024;
const PAGE_SIZE = 50;
const SWEEP_MS = 5000;
const EMPTY_ROOM_MS = 2 * 60 * 1000;
const IDLE_ROOM_MS = 30 * 60 * 1000;
const HEARTBEAT_MS = 20_000;
const MAX_BUFFERED = 512 * 1024;
const SEEN_MAX = 300;

const rooms = new Map(); // code -> Room
const sockets = new Set();

// --- rooms -------------------------------------------------------------------

function newCode() {
  for (let i = 0; i < 50; i++) {
    let code = "";
    for (let j = 0; j < 4; j++) code += ROOM_CODE_ALPHABET[randomInt(ROOM_CODE_ALPHABET.length)];
    if (!rooms.has(code)) return code;
  }
  throw new PartyError("No room codes are free. Try again.", 503);
}

const hooks = {
  broadcast: (room) => scheduleFlush(room),
  closed: (room) => closeRoom(room),
  gameOver(room, result) {
    log("krillion_game_over", {
      room: room.code,
      gameId: room.gameId,
      players: room.players.filter((p) => p.place !== null).length,
      rated: !!result,
    });
    if (result) postGame(result, (players) => room.applyRatings(players));
  },
  report(room, reporter, action) {
    const target = room.player(action?.playerId);
    log("krillion_report", {
      room: room.code,
      reporter: reporter.id,
      reporterIp: reporter.ip,
      target: target?.id ?? null,
      targetName: target?.name ?? null,
      targetIp: target?.ip ?? null,
      reason: cleanText(action?.reason, 40),
      note: cleanText(action?.note ?? action?.details, 500),
      chat: room.chat.filter((c) => c.playerId === target?.id).slice(-10).map((c) => c.text),
    });
  },
};

function createRoom(options) {
  if (rooms.size >= MAX_ROOMS) throw new PartyError("The party is full right now. Try again soon.", 503);
  if (!poolSize()) throw new PartyError("Puffer Party is warming up. Try again in a minute.", 503);
  const room = new Room({ code: newCode(), hooks, ...options });
  rooms.set(room.code, room);
  return room;
}

function closeRoom(room, paused = false) {
  if (room.closed) return;
  room.close();
  rooms.delete(room.code);
  for (const p of room.players) for (const s of p.sockets) s.gone(paused);
}

// A player's seat anywhere, by 55GMS account: one seat per account.
function seatOf(account) {
  if (!account) return null;
  for (const room of rooms.values()) {
    const p = room.players.find((x) => !x.left && x.account?.uuid === account.uuid);
    if (p) return { room, player: p };
  }
  return null;
}

// --- broadcasting ------------------------------------------------------------

const pending = new Set();

function scheduleFlush(room) {
  if (pending.has(room)) return;
  pending.add(room);
  setImmediate(() => flush(room));
}

// Sends everyone in the room what changed since the last send.
function flush(room) {
  pending.delete(room);
  if (room.closed) return;
  const view = room.view();
  const patch = diffViews(room.lastView, view);
  room.lastView = view;
  const message = JSON.stringify(patch ? { t: "patch", patch } : { t: "snap", room: view });
  for (const p of room.players) for (const s of p.sockets) s.sendRaw(message);
}

function snapshot(room) {
  if (pending.has(room) || !room.lastView) flush(room);
  return room.lastView;
}

// --- HTTP --------------------------------------------------------------------

function send(res, status, body) {
  res.writeHead(status, {
    "content-type": "application/json",
    "cache-control": "no-store",
    "access-control-allow-origin": "*",
  });
  res.end(JSON.stringify(body));
}

function readBody(req) {
  return new Promise((resolve, reject) => {
    let size = 0;
    const chunks = [];
    req.on("data", (chunk) => {
      size += chunk.length;
      if (size > MAX_BODY) {
        reject(new PartyError("Too much data.", 413));
        req.destroy();
      } else chunks.push(chunk);
    });
    req.on("end", () => {
      try {
        resolve(chunks.length ? JSON.parse(Buffer.concat(chunks).toString("utf8")) : {});
      } catch {
        reject(new PartyError("Bad request."));
      }
    });
    req.on("error", reject);
  });
}

// Per-address buckets for the calls that make seats and rooms.
const seatBuckets = new Map();
function allowSeat(ip) {
  const now = Date.now();
  let b = seatBuckets.get(ip);
  if (!b) seatBuckets.set(ip, (b = { tokens: 40, at: now }));
  b.tokens = Math.min(40, b.tokens + (now - b.at) / 2000);
  b.at = now;
  if (b.tokens < 1) return false;
  b.tokens -= 1;
  return true;
}
const actBuckets = new Map();
function allowAct(ip) {
  let limiter = actBuckets.get(ip);
  if (!limiter) actBuckets.set(ip, (limiter = rateLimiter()));
  return limiter.allow();
}

async function who(body) {
  const account = await identify(body.guestToken);
  if (account === undefined) throw new PartyError("Your sign-in ran out. Reconnecting…", 401, { code: "guest-token" });
  return account;
}

function nameFor(body, account) {
  const handle = account ? normalizeName(account.handle) : null;
  const name = handle || normalizeName(body.name);
  if (!name) throw new PartyError("2 to 16 letters, numbers or spaces");
  return name;
}

function seenFrom(body) {
  const seen = Array.isArray(body.seen) ? body.seen : [];
  return new Set(seen.filter((k) => typeof k === "string" && /^[0-9a-z]{1,7}$/.test(k)).slice(-SEEN_MAX));
}

// Refuses a second seat for an account unless the page asked to give up the
// first ("LEAVE ROOM ABCD AND CONTINUE").
function checkElsewhere(account, body, code = null) {
  const seat = seatOf(account);
  if (!seat || seat.room.code === code) return;
  if (body.replace === true) return seat.room.dropPlayer(seat.player);
  throw new PartyError(`You're already in room ${seat.room.code}.`, 409, {
    code: "seated-elsewhere",
    room: seat.room.code,
  });
}

function seatIn(room, body, account, ip) {
  if (room.isBanned(account, ip)) throw new PartyError("You can't join this room.", 403);
  if (room.rated && !account) throw new PartyError("Sign in to 55GMS to play rated games.", 403);
  const p = room.addPlayer({
    name: nameFor(body, account),
    character: cleanCharacter(body.character),
    account,
    ip,
    seen: seenFrom(body),
  });
  return { code: room.code, playerId: p.id, playerKey: p.key };
}

async function create(body, ip) {
  const account = await who(body);
  nameFor(body, account);
  checkElsewhere(account, body);
  const room = createRoom({ settings: { isPrivate: body.isPrivate === true } });
  return seatIn(room, body, account, ip);
}

async function join(code, body, ip) {
  const account = await who(body);
  const room = rooms.get(code);
  if (!room) throw new PartyError("No room here.", 404);
  // Back to a seat this page already has.
  const mine = room.byKey(body.playerKey);
  if (mine) return { code, playerId: mine.id, playerKey: mine.key };
  nameFor(body, account);
  checkElsewhere(account, body, code);
  const same = account && room.players.find((p) => !p.left && p.account?.uuid === account.uuid);
  if (same) return { code, playerId: same.id, playerKey: same.key };
  return seatIn(room, body, account, ip);
}

// Quick play: the fullest open table of the size asked for (for rated, the
// closest in rating among them), else a new one.
async function quickPlay(body, ip) {
  const account = await who(body);
  const size = Object.hasOwn(QUICK_PLAY_TABLES, body.size) ? body.size : "party";
  const rated = body.rated === true;
  if (rated && !accountsEnabled) throw new PartyError("Rated games are off right now.", 503);
  if (rated && !account) throw new PartyError("Sign in to 55GMS to play rated games.", 403);
  const fromCode = typeof body.from === "string" ? body.from : typeof body.moveFrom === "string" ? body.moveFrom : null;
  const from = fromCode ? rooms.get(fromCode) : null;
  const fromPlayer = from?.byKey(body.fromKey) || null;
  const rating = account?.rating ?? 1200;
  const open = [...rooms.values()].filter(
    (r) =>
      r !== from &&
      !r.closed &&
      r.queue === size &&
      r.rated === rated &&
      r.phase === "lobby" &&
      r.hasRoom() &&
      !r.isBanned(account, ip),
  );
  const count = (r) => r.ready().length;
  if (body.from) {
    // A table waiting for players asks every few seconds whether a fuller
    // one has a seat; only ever move up, so two tables never swap places.
    const here = from ? count(from) : 0;
    const better = open
      .filter((r) => count(r) > here || (count(r) === here && r.code < fromCode))
      .sort((a, b) => count(b) - count(a));
    if (!better.length || !fromPlayer) return { stay: true };
    // The seat that moves is this account's (or a guest's, for a guest), and
    // the account has no other seat: an account never sits twice.
    if ((fromPlayer.account?.uuid ?? null) !== (account?.uuid ?? null)) return { stay: true };
    const elsewhere = seatOf(account);
    if (elsewhere && elsewhere.player !== fromPlayer) return { stay: true };
    const seat = seatIn(better[0], body, account, ip);
    from.dropPlayer(fromPlayer, { silent: true });
    return { ...seat, quickPlay: "joined" };
  }
  if (fromPlayer) from.dropPlayer(fromPlayer, { silent: true });
  checkElsewhere(account, body);
  nameFor(body, account);
  const ranked = rated
    ? open.sort((a, b) => Math.abs(a.averageRating() - rating) - Math.abs(b.averageRating() - rating))
    : open.sort((a, b) => count(b) - count(a));
  for (const room of ranked) {
    // Giving up a seat above can have closed a table that was open.
    if (room.closed) continue;
    if (rated && Math.abs(room.averageRating() - rating) > 150 + (Date.now() - room.lobbySince) / 200) continue;
    return { ...seatIn(room, body, account, ip), quickPlay: "joined" };
  }
  const room = createRoom({ queue: size, rated, settings: { maxPlayers: QUICK_PLAY_TABLES[size].max } });
  return { ...seatIn(room, body, account, ip), quickPlay: "created" };
}

async function actHttp(code, body) {
  const room = rooms.get(code);
  if (!room) throw new PartyError("No room here.", 404);
  const p = room.byKey(body.playerKey);
  if (!p) throw new PartyError("You are not in this room.", 403);
  const out = room.act(p, body.action);
  return { ok: true, ...out, room: room.closed ? undefined : snapshot(room) };
}

async function rating(body) {
  const account = await identify(body.guestToken);
  if (!account) return { rating: null, account: false, merged: 0 };
  const r = await ratingOf(account.uuid);
  return { rating: r, account: true, merged: 0 };
}

function listRooms(url) {
  const cursor = Math.max(0, Number.parseInt(url.searchParams.get("cursor") || "0", 10) || 0);
  const open = [...rooms.values()]
    .filter((r) => !r.settings.isPrivate && r.seated().length > 0)
    .sort((a, b) => (b.phase === "lobby") - (a.phase === "lobby") || b.seated().length - a.seated().length);
  const page = open.slice(cursor, cursor + PAGE_SIZE).map((r) => r.listing());
  return { rooms: page, nextCursor: cursor + PAGE_SIZE < open.length ? String(cursor + PAGE_SIZE) : null };
}

function activity() {
  let players = 0;
  for (const room of rooms.values()) players += room.players.filter((p) => p.connected && !p.left).length;
  return { players };
}

async function handle(req, res, rest, ip) {
  const url = new URL(req.url, "http://x");
  const parts = rest.split("/").filter(Boolean);
  if (req.method === "OPTIONS") {
    res.writeHead(204, {
      "access-control-allow-origin": "*",
      "access-control-allow-methods": "GET, POST",
      "access-control-allow-headers": "content-type",
      "access-control-max-age": "86400",
    });
    return res.end();
  }
  if (req.method === "GET") {
    if (rest === "rooms") return send(res, 200, listRooms(url));
    if (rest === "activity") return send(res, 200, activity());
    return send(res, 404, { error: "Not found." });
  }
  if (req.method !== "POST") return send(res, 405, { error: "Method not allowed." });
  const body = await readBody(req);
  if (!body || typeof body !== "object" || Array.isArray(body)) throw new PartyError("Bad request.");
  // Each call here may ask 55GMS who the token is: all are rate limited
  // first (the rating panel on the action budget, as it is asked often).
  const isAct = parts.length === 3 && parts[0] === "rooms" && parts[2] === "act";
  const light = isAct || rest === "rating";
  if (light ? !allowAct(ip) : !allowSeat(ip)) throw new PartyError("Too many tries. Wait a moment.", 429);
  if (rest === "rating") return send(res, 200, await rating(body));
  if (rest === "rooms") return send(res, 200, await create(body, ip));
  if (rest === "quick-play") return send(res, 200, await quickPlay(body, ip));
  if (parts.length === 3 && parts[0] === "rooms") {
    const code = parts[1].toUpperCase();
    if (parts[2] === "join") return send(res, 200, await join(code, body, ip));
    if (isAct) return send(res, 200, await actHttp(code, body));
  }
  return send(res, 404, { error: "Not found." });
}

// --- sockets -----------------------------------------------------------------

const wss = new WebSocketServer({ noServer: true, maxPayload: MAX_MESSAGE_BYTES, perMessageDeflate: false });

class Socket {
  constructor(ws, room, player, ip) {
    this.ws = ws;
    this.room = room;
    this.player = player;
    this.ip = ip;
    this.alive = true;
    this.closed = false;
    this.limiter = rateLimiter();
  }

  sendRaw(text) {
    if (this.ws.readyState !== this.ws.OPEN) return;
    if (this.ws.bufferedAmount > MAX_BUFFERED) return this.ws.terminate();
    this.ws.send(text);
  }

  send(message) {
    this.sendRaw(JSON.stringify(message));
  }

  removed(message) {
    this.send({ t: "removed", ...(message ? { message } : {}) });
    this.detach();
    this.ws.close(4403, "removed");
  }

  // The player gave up the seat: the answer to their "leave" still goes out.
  left() {
    if (this.closed) return;
    this.closed = true;
    sockets.delete(this);
    setTimeout(() => this.ws.close(1000, "left"), 250).unref?.();
  }

  gone(paused) {
    this.send({ t: "gone", ...(paused ? { paused: true } : {}) });
    this.detach();
    this.ws.close(4410, "gone");
  }

  detach() {
    if (this.closed) return;
    this.closed = true;
    sockets.delete(this);
    this.room.disconnect(this.player, this);
  }
}

function onMessage(socket, data) {
  if (socket.closed) return;
  if (!socket.limiter.allow()) return socket.ws.terminate();
  let msg;
  try {
    msg = JSON.parse(String(data));
  } catch {
    return;
  }
  const { room, player } = socket;
  switch (msg?.t) {
    case "ping":
      return socket.send({ t: "pong" });
    case "sync":
      return socket.send({ t: "snap", room: snapshot(room) });
    case "act": {
      const cid = typeof msg.cid === "string" ? msg.cid.slice(0, 64) : "";
      try {
        const out = room.act(player, msg.action);
        // The ack goes after the patch the action caused, so the page sees
        // the room it changed.
        if (!room.closed) snapshot(room);
        socket.send({ t: "ack", cid, ok: true, status: 200, ...out });
      } catch (err) {
        const status = err instanceof PartyError ? err.status : 500;
        if (!(err instanceof PartyError)) log("krillion_act_failed", { room: room.code, error: String(err.stack || err) });
        socket.send({ t: "ack", cid, ok: false, status, error: err instanceof PartyError ? err.message : "Server error." });
      }
      return;
    }
  }
}

function upgrade(req, socket, head, rest) {
  const parts = rest.split("/");
  if (parts.length !== 3 || parts[0] !== "rooms" || parts[2] !== "ws") return socket.destroy();
  const ip = clientIp(req);
  const release = acceptConnection(ip);
  if (!release) {
    socket.write("HTTP/1.1 429 Too Many Requests\r\nConnection: close\r\n\r\n");
    return socket.destroy();
  }
  socket.once("close", release);
  const url = new URL(req.url, "http://x");
  wss.handleUpgrade(req, socket, head, (ws) => {
    // Before anything can refuse the seat: a bad frame during the close
    // would otherwise be an unhandled error.
    let s = null;
    ws.on("error", () => (s ? s.detach() : ws.terminate()));
    const room = rooms.get(parts[1].toUpperCase());
    if (!room) return ws.close(4404, "no room");
    const player = room.byKey(url.searchParams.get("key"));
    if (!player) return ws.close(4403, "no seat");
    s = new Socket(ws, room, player, ip);
    sockets.add(s);
    ws.on("pong", () => (s.alive = true));
    ws.on("message", (data) => onMessage(s, data));
    ws.on("close", () => s.detach());
    // The snapshot first; the change this connection makes follows as a patch.
    s.send({ t: "snap", room: snapshot(room) });
    room.connect(player, s);
  });
}

// --- upkeep --------------------------------------------------------------------

setInterval(() => {
  for (const s of sockets) {
    if (!s.alive) {
      s.ws.terminate();
      continue;
    }
    s.alive = false;
    s.ws.ping();
  }
}, HEARTBEAT_MS).unref();

setInterval(() => {
  const now = Date.now();
  for (const room of [...rooms.values()]) {
    room.sweep(now);
    if (room.closed) continue;
    const anyone = room.players.some((p) => p.connected);
    const lastSeen = Math.max(room.touchedAt, ...room.players.map((p) => p.disconnectedAt ?? now));
    if (!room.players.some((p) => !p.left)) closeRoom(room);
    else if (!anyone && now - lastSeen > EMPTY_ROOM_MS) closeRoom(room);
    else if (now - room.touchedAt > IDLE_ROOM_MS) closeRoom(room);
  }
  for (const [ip, b] of seatBuckets) if (now - b.at > 120_000) seatBuckets.delete(ip);
  if (actBuckets.size > 5000) actBuckets.clear();
}, SWEEP_MS).unref();

startPool();

export default {
  name: "krillion",
  http(req, res, rest) {
    const ip = clientIp(req);
    handle(req, res, rest, ip).catch((err) => {
      if (res.headersSent) return;
      if (err instanceof PartyError) {
        return send(res, err.status, { ok: false, error: err.message, ...err.extra });
      }
      log("krillion_http_failed", { path: rest, error: String(err.stack || err) });
      send(res, 500, { ok: false, error: "Server error." });
    });
  },
  upgrade,
  stats() {
    let players = 0;
    for (const room of rooms.values()) players += room.players.filter((p) => !p.left).length;
    return { rooms: rooms.size, players, sockets: sockets.size, categories: poolSize() };
  },
};
