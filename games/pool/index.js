// 8 Ball Pool at /api/mp/pool/ws: JSON over WebSocket, one message per
// object with its type in `t`. The first message picks the table: quick, host
// and join (two people), rival (the league, accounts only) or stays (Winner
// Stays). See README.md in this folder.
import { WebSocketServer } from "ws";
import { acceptConnection, clientIp, MAX_CONNECTIONS_PER_IP, rateLimiter } from "../../src/limits.js";
import { log } from "../../src/log.js";
import { accountsEnabled, verifyToken } from "./accounts.js";
import { RIVALS, rivalById } from "./league.js";
import { RivalTable } from "./rival.js";
import { StaysTable } from "./stays.js";
import { DuelTable, end, person, randomCode, send } from "./tables.js";

const wss = new WebSocketServer({ noServer: true, maxPayload: 1024 });
// Leave the last eight shared slots per address available to other games.
const POOL_IP_LIMIT = MAX_CONNECTIONS_PER_IP - 8;
// Each table runs at most one physics simulation at a time.
const MAX_TABLES = 128;
const ENTRIES = new Set(["quick", "host", "join", "rival", "stays"]);

const tables = new Set();
const codes = new Map(); // private duels and private Winner Stays rooms
const rivals = new Map(); // account uuid -> its league table
let quick = null;

function newCode() {
  let code;
  do code = randomCode(6);
  while (codes.has(code));
  return code;
}

function track(table) {
  tables.add(table);
  if (table.code) codes.set(table.code, table);
  return table;
}

function closed(table) {
  tables.delete(table);
  if (quick === table) quick = null;
  if (table.code && codes.get(table.code) === table) codes.delete(table.code);
  if (table.rival && rivals.get(table.uuid) === table) rivals.delete(table.uuid);
}

const full = () => tables.size >= MAX_TABLES;
const busy = (ws) => end(ws, "All pool tables are busy. Try again shortly.");
const codeOf = (value) => (typeof value === "string" ? value.trim().toUpperCase() : "");

// The first message. A token makes the player an account, checked with 55GMS
// before they sit down; without one they play as a guest, as before.
async function enter(ws, m) {
  if (!ENTRIES.has(m.t)) return end(ws, "Choose a match type.");
  if (m.t === "rival" && !accountsEnabled) return end(ws, "League games online are off right now. Play on this device.");
  let account = null;
  const token = m.token !== undefined && m.token !== null && m.token !== "";
  if (m.t === "rival" && !token) return end(ws, "Sign in to play the league online.");
  if (token && accountsEnabled) {
    ws.entering = true;
    const answer = await verifyToken(m.token);
    ws.entering = false;
    if (ws.readyState !== ws.OPEN) return;
    if (answer?.invalid) return end(ws, "Your sign-in has run out. Reload the page to sign in again.");
    if (!answer) return end(ws, "55GMS is not answering. Try again in a moment.");
    account = answer.account;
  }
  const uuid = account?.uuid;
  const p = person(ws, account);

  if (m.t === "rival") {
    const rival = rivalById(m.rival);
    if (!rival) return end(ws, "That rival is not in the league.");
    if (!account.open.includes(rival.id)) {
      const before = RIVALS[RIVALS.indexOf(rival) - 1];
      return end(ws, before ? `Beat ${before.name} to open ${rival.room}.` : `${rival.room} is closed.`);
    }
    const existing = rivals.get(uuid);
    if (existing && !existing.closed) {
      if (existing.rival.id === rival.id) return existing.attach(ws, account);
      existing.close("You started another game.");
    }
    if (full()) return busy(ws);
    const table = track(new RivalTable({ rival, player: p, onClose: closed }));
    rivals.set(uuid, table);
    return;
  }

  if (m.t === "stays") {
    let room;
    if (m.host === true) {
      if (full()) return busy(ws);
      room = track(new StaysTable({ code: newCode(), onClose: closed }));
    } else if (m.code !== undefined && m.code !== null && m.code !== "") {
      room = codes.get(codeOf(m.code));
      if (!room || room.mode !== "stays" || room.closed) return end(ws, "No Winner Stays table has that code.");
      if (!room.canJoin(uuid)) return end(ws, uuid && room.people.some((q) => q.account?.uuid === uuid) ? "You are already at that table." : "That table is full.");
    } else {
      // The busiest public room with space.
      room = [...tables]
        .filter((t) => t.mode === "stays" && !t.code && t.canJoin(uuid))
        .sort((a, b) => b.people.length - a.people.length)[0];
      if (!room) {
        if (full()) return busy(ws);
        room = track(new StaysTable({ onClose: closed }));
      }
    }
    return room.add(p);
  }

  if (m.t === "join") {
    const table = codes.get(codeOf(m.code));
    if (!table || table.mode !== "duel" || table.paired || table.closed) return end(ws, "Room not found or already full.");
    const host = table.seats[0];
    if (host?.ws?.readyState !== ws.OPEN) return end(ws, "The host left. Try another table.");
    if (uuid && host.account?.uuid === uuid) return end(ws, "That is your own table.");
    codes.delete(table.code);
    table.code = null;
    return table.join(p);
  }

  if (m.t === "quick" && quick && !quick.closed) {
    const host = quick.seats[0];
    if (host?.ws?.readyState === ws.OPEN && !(uuid && host.account?.uuid === uuid)) {
      const table = quick;
      quick = null;
      return table.join(p);
    }
    if (host?.ws?.readyState === ws.OPEN) return end(ws, "You are already looking for a match in another tab.");
    quick.close("The table closed.");
  }
  if (full()) return busy(ws);
  const code = m.t === "host" ? newCode() : null;
  const table = track(new DuelTable({ host: p, code, onClose: closed }));
  if (m.t === "quick") quick = table;
  send(ws, code ? { t: "waiting", code } : { t: "waiting" });
}

function connect(ws) {
  const limiter = rateLimiter();
  const timeout = setTimeout(() => ws.terminate(), 10000);
  ws.alive = true;
  ws.on("pong", () => (ws.alive = true));
  ws.on("error", () => ws.terminate());
  ws.on("close", () => {
    clearTimeout(timeout);
    try {
      ws.table?.remove(ws);
    } catch (err) {
      log("pool_error", { where: "close", error: String(err?.stack || err) });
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
      if (ws.table) ws.table.message(ws, m);
      else if (!ws.entered) {
        ws.entered = true;
        enter(ws, m).catch((err) => {
          log("pool_error", { where: "enter", error: String(err?.stack || err) });
          end(ws, "Something went wrong. Try again.");
        });
      }
    } catch (err) {
      log("pool_error", { where: "message", error: String(err?.stack || err) });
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
}, 20000).unref();

export default {
  name: "pool",
  upgrade(req, socket, head, rest) {
    if (rest !== "ws") return socket.destroy();
    const release = acceptConnection(clientIp(req), POOL_IP_LIMIT);
    if (!release) return socket.destroy();
    socket.once("close", release);
    wss.handleUpgrade(req, socket, head, connect);
  },
  stats() {
    const count = { duels: 0, rivals: 0, stays: 0, waiting: 0 };
    for (const table of tables) {
      if (table.mode === "duel") count[table.paired ? "duels" : "waiting"]++;
      else if (table.mode === "rival") count.rivals++;
      else count.stays++;
    }
    return { connections: wss.clients.size, ...count };
  },
};
