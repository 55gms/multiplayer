// Last Stop Blackjack at /api/mp/blackjack/ws: JSON over WebSocket, one
// message per object with its type in `t`. See README.md in this folder.
import { WebSocketServer } from "ws";
import { acceptConnection, clientIp, MAX_CONNECTIONS_PER_IP, rateLimiter } from "../../src/limits.js";
import { log } from "../../src/log.js";
import { accountsEnabled, verifyToken } from "./accounts.js";
import { end, randomCode, Room } from "./room.js";
import { STOPS } from "./table.js";

const wss = new WebSocketServer({ noServer: true, maxPayload: 1024 });
const MAX_TABLES = 200;
// Leave the last eight shared slots per address available to other games.
const IP_LIMIT = MAX_CONNECTIONS_PER_IP - 8;

const rooms = new Set();
const codes = new Map();

// Strangers get a made-up name. Only people who share a code see typed ones.
function typedName(value) {
  return typeof value === "string" ? value.replace(/[^\p{L}\p{N} _.'-]/gu, "").trim().slice(0, 12) : "";
}

function newCode() {
  let code;
  do code = randomCode(6);
  while (codes.has(code));
  return code;
}

function newRoom(options) {
  const room = new Room({
    ...options,
    onClose: (closed) => {
      rooms.delete(closed);
      if (closed.code && codes.get(closed.code) === closed) codes.delete(closed.code);
    },
  });
  rooms.add(room);
  if (room.code) codes.set(room.code, room);
  return room;
}

// Whether a player may sit at a stop: accounts at the stops their peak has
// opened, guests only at the first.
const opened = (account, stop) => (account ? account.stops.includes(stop.id) : stop.id === "platform");

// The first message picks the table. A token makes the player an account,
// checked with 55GMS before they sit down.
async function enter(ws, m) {
  if (!["solo", "quick", "host", "join", "race"].includes(m.t)) return end(ws, "Choose how to play.");
  let account = null;
  if (m.token !== undefined && m.token !== null && m.token !== "" && accountsEnabled) {
    ws.entering = true;
    const answer = await verifyToken(m.token);
    ws.entering = false;
    if (ws.readyState !== ws.OPEN) return;
    if (answer?.invalid) return end(ws, "Your sign-in has run out. Reload the page to sign in again.");
    if (!answer) return end(ws, "The ticket office is not answering. Try again in a moment.");
    account = answer.account;
  }
  const uuid = account?.uuid;
  const name = typedName(m.name);

  if (m.t === "join") {
    const room = typeof m.code === "string" ? codes.get(m.code.trim().toUpperCase()) : null;
    if (!room || room.closed) return end(ws, "No table has that code. Check it with your friend.");
    if (room.mode === "race" && room.phase !== "waiting") return end(ws, "That Express has already left the station.");
    if (room.mode === "table" && !opened(account, room.stop)) return end(ws, `You have not reached ${room.stop.name} yet.`);
    if (uuid && room.seats.some((s) => s?.account?.uuid === uuid)) return end(ws, "You are already at that table.");
    if (!room.canJoin(uuid)) return end(ws, "That table is full.");
    return room.add(ws, { name, account });
  }

  if (m.t === "race" || (m.t === "host" && m.race === true)) {
    if (m.t === "race") {
      // The fullest public race still waiting at the platform.
      const open = [...rooms]
        .filter((room) => room.mode === "race" && !room.code && room.canJoin(uuid))
        .sort((a, b) => b.people.length - a.people.length)[0];
      if (open) return open.add(ws, { account });
    }
    if (rooms.size >= MAX_TABLES) return end(ws, "Every carriage is full. Try again shortly.");
    const room = newRoom({ mode: "race", code: m.t === "host" ? newCode() : null });
    return room.add(ws, { name: m.t === "host" ? name : "", account });
  }

  const stop = STOPS.find((s) => s.id === m.stop);
  if (!stop) return end(ws, "That stop is not on the line.");
  if (!opened(account, stop)) return end(ws, account ? `You have not reached ${stop.name} yet.` : "Sign in to ride past the platform.");

  if (m.t === "solo") {
    if (!account) return end(ws, "Sign in to keep your chips on a solo table.");
    if (rooms.size >= MAX_TABLES) return end(ws, "Every carriage is full. Try again shortly.");
    return newRoom({ mode: "solo", stop }).add(ws, { account });
  }
  if (m.t === "quick") {
    // The busiest public table at the stop with a free seat.
    const open = [...rooms]
      .filter((room) => room.mode === "table" && !room.code && room.stop.id === stop.id && room.canJoin(uuid))
      .sort((a, b) => b.people.length - a.people.length)[0];
    if (open) return open.add(ws, { account });
  }
  if (rooms.size >= MAX_TABLES) return end(ws, "Every carriage is full. Try again shortly.");
  const code = m.t === "host" ? newCode() : null;
  newRoom({ mode: "table", stop, code }).add(ws, { name: code ? name : "", account });
}

function connect(ws) {
  const limiter = rateLimiter();
  const timeout = setTimeout(() => ws.terminate(), 10_000);
  ws.alive = true;
  ws.on("pong", () => (ws.alive = true));
  ws.on("error", () => ws.terminate());
  ws.on("close", () => {
    clearTimeout(timeout);
    try {
      ws.room?.remove(ws);
    } catch (err) {
      log("blackjack_error", { where: "close", error: String(err?.stack || err) });
    }
  });
  ws.on("message", (data, binary) => {
    if (ws.readyState !== ws.OPEN) return;
    if (binary || !limiter.allow()) return ws.terminate();
    let m;
    try {
      m = JSON.parse(String(data));
    } catch {
      return ws.terminate();
    }
    if (!m || typeof m.t !== "string") return ws.terminate();
    clearTimeout(timeout);
    if (ws.entering) return;
    try {
      if (ws.room) ws.room.message(ws, m);
      else if (!ws.entered) {
        ws.entered = true;
        enter(ws, m).catch((err) => {
          log("blackjack_error", { where: "enter", error: String(err?.stack || err) });
          end(ws, "Something went wrong at the ticket office. Try again.");
        });
      }
    } catch (err) {
      log("blackjack_error", { where: "message", error: String(err?.stack || err) });
    }
  });
}

setInterval(() => {
  for (const ws of wss.clients) {
    if (!ws.alive) ws.terminate();
    else {
      ws.alive = false;
      ws.ping();
    }
  }
  const now = Date.now();
  for (const room of rooms) room.guard("sweep", () => room.sweep(now));
}, 20_000).unref();

export default {
  name: "blackjack",
  upgrade(req, socket, head, rest) {
    if (rest !== "ws") return socket.destroy();
    const release = acceptConnection(clientIp(req), IP_LIMIT);
    if (!release) return socket.destroy();
    socket.once("close", release);
    wss.handleUpgrade(req, socket, head, connect);
  },
  stats() {
    let races = 0;
    for (const room of rooms) if (room.mode === "race") races++;
    return { connections: wss.clients.size, tables: rooms.size - races, races };
  },
};
