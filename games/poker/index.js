import { WebSocketServer } from "ws";
import { acceptConnection, clientIp, MAX_CONNECTIONS_PER_IP, rateLimiter } from "../../src/limits.js";
import { random } from "./hands.js";
import { SEATS, Table } from "./table.js";

const wss = new WebSocketServer({ noServer: true, maxPayload: 1024 });
const CLOCK_MS = 20_000;
const MAX_TABLES = 100;
// Leave the last eight shared slots per address available to other games.
const POKER_IP_LIMIT = MAX_CONNECTIONS_PER_IP - 8;
const ALPHABET = "ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const FIRST = ["Lucky", "Quiet", "Bold", "Sleepy", "Swift", "Golden", "Sly", "Happy", "Mellow", "Brave", "Velvet", "Foggy"];
const SECOND = ["Otter", "Fox", "Heron", "Badger", "Lynx", "Moose", "Gecko", "Raven", "Panda", "Koala", "Bison", "Finch"];

const rooms = new Set();
const codes = new Map();

function send(ws, message) {
  if (ws.readyState !== ws.OPEN) return;
  if (ws.bufferedAmount > 65536) return ws.terminate();
  ws.send(JSON.stringify(message));
}

function end(ws, message) {
  send(ws, { t: "end", message });
  ws.close();
}

// Strangers get a made-up name. Only people who share a code see typed ones.
function typedName(value) {
  return typeof value === "string" ? value.replace(/[^\p{L}\p{N} _.'-]/gu, "").trim().slice(0, 12) : "";
}

function freeName(room, wanted) {
  const taken = new Set([...room.table.seats, ...room.table.queue].map((p) => p?.name));
  if (wanted) {
    let name = wanted;
    for (let i = 2; taken.has(name); i++) name = `${wanted} ${i}`;
    return name;
  }
  let name;
  do name = `${FIRST[random(FIRST.length)]} ${SECOND[random(SECOND.length)]}`;
  while (taken.has(name));
  return name;
}

class Room {
  constructor(code, bots) {
    this.code = code;
    this.members = new Set();
    this.table = new Table({
      clock: CLOCK_MS,
      bots,
      update: () => this.publish(),
      kick: (player, message) => {
        const { ws } = player;
        this.remove(ws);
        end(ws, message);
      },
    });
    rooms.add(this);
    if (code) codes.set(code, this);
  }

  // The longest-seated member of a private table runs it.
  get host() {
    return this.code ? this.members.values().next().value : null;
  }

  add(ws, name) {
    ws.room = this;
    ws.player = Object.assign(Table.player(freeName(this, name)), { ws });
    this.members.add(ws);
    this.table.join(ws.player);
  }

  remove(ws) {
    if (!this.members.delete(ws)) return;
    ws.room = null;
    this.table.leave(ws.player);
    if (this.members.size) return;
    this.table.close();
    rooms.delete(this);
    if (this.code) codes.delete(this.code);
  }

  publish() {
    for (const ws of this.members)
      send(ws, { t: "state", code: this.code, host: ws === this.host, ...this.table.view(ws.player) });
  }

  message(ws, m) {
    const { table } = this;
    if (m.t === "act") {
      if (m.turn !== table.turn || table.seats[table.toAct] !== ws.player) return;
      ws.player.misses = 0;
      table.act(ws.player, { a: m.a, to: m.to });
    } else if (m.t === "rebuy") table.rebuy(ws.player);
    else if (m.t === "bots" && ws === this.host) table.setBots(m.on === true);
  }
}

function newCode() {
  let code;
  do code = Array.from({ length: 6 }, () => ALPHABET[random(ALPHABET.length)]).join("");
  while (codes.has(code));
  return code;
}

function enter(ws, m) {
  if (m.t === "join") {
    const room = codes.get(m.code);
    if (!room) return end(ws, "No table has that code. Check it with your friend.");
    if (room.members.size >= SEATS) return end(ws, "That table is full.");
    return room.add(ws, typedName(m.name));
  }
  if (m.t !== "quick" && m.t !== "host") return end(ws, "Choose how to play.");
  if (m.t === "quick") {
    // The busiest public table with a seat a person could take.
    const open = [...rooms]
      .filter((room) => !room.code && room.members.size < SEATS)
      .sort((a, b) => b.members.size - a.members.size)[0];
    if (open) return open.add(ws);
  }
  if (rooms.size >= MAX_TABLES) return end(ws, "All the tables are busy. Try again shortly.");
  if (m.t === "quick") new Room(null, true).add(ws);
  else new Room(newCode(), m.bots === true).add(ws, typedName(m.name));
}

function connect(ws) {
  const limiter = rateLimiter();
  const timeout = setTimeout(() => ws.terminate(), 10_000);
  ws.alive = true;
  ws.on("pong", () => (ws.alive = true));
  ws.on("error", () => ws.terminate());
  ws.on("close", () => {
    clearTimeout(timeout);
    ws.room?.remove(ws);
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
    if (ws.room) ws.room.message(ws, m);
    else enter(ws, m);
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
}, 20_000).unref();

export default {
  name: "poker",
  upgrade(req, socket, head, rest) {
    if (rest !== "ws") return socket.destroy();
    const release = acceptConnection(clientIp(req), POKER_IP_LIMIT);
    if (!release) return socket.destroy();
    socket.once("close", release);
    wss.handleUpgrade(req, socket, head, connect);
  },
  stats() {
    return { connections: wss.clients.size, tables: rooms.size };
  },
};
