import { randomInt } from "node:crypto";
import { WebSocketServer } from "ws";
import { acceptConnection, clientIp, MAX_CONNECTIONS_PER_IP, rateLimiter } from "../../src/limits.js";
import { TICK, STROKE_SECONDS, rack, canPlace, startShot, step, finishShot } from "./table.js";

const wss = new WebSocketServer({ noServer: true, maxPayload: 1024 });
const privateRooms = new Map();
const alphabet = "ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
// Leave the last eight shared slots per address available to other games.
const POOL_IP_LIMIT = MAX_CONNECTIONS_PER_IP - 8;
// Each paired table can run one physics simulation at a time.
const MAX_MATCHES = 64;
let quick = null;
let matches = 0;

function send(ws, message) {
  if (ws.readyState !== ws.OPEN) return;
  if (ws.bufferedAmount > 65536) return ws.terminate();
  ws.send(JSON.stringify(message));
}

function end(ws, message) {
  send(ws, { t: "end", message });
  ws.close();
}

function roomCode() {
  let code;
  do {
    code = Array.from({ length: 6 }, () => alphabet[randomInt(alphabet.length)]).join("");
  } while (privateRooms.has(code));
  return code;
}

class Table {
  constructor(host, code) {
    this.players = [host];
    host.table = this;
    this.code = code;
    this.seq = 0;
    this.expire();
  }

  expire() {
    clearTimeout(this.timeout);
    this.timeout = setTimeout(() => this.close("Table closed after three minutes of inactivity."), 180_000);
  }

  close(message) {
    if (quick === this) quick = null;
    if (this.code) privateRooms.delete(this.code);
    clearTimeout(this.timeout);
    clearInterval(this.timer);
    if (this.players.length === 2) matches--;
    for (const ws of this.players) {
      ws.table = null;
      if (ws.readyState === ws.OPEN) end(ws, message);
    }
    this.players = [];
  }

  join(ws) {
    if (this.players[0].readyState !== ws.OPEN) return end(ws, "The host left. Try another table.");
    if (this.code) privateRooms.delete(this.code);
    this.code = null;
    if (quick === this) quick = null;
    ws.table = this;
    this.players.push(ws);
    matches++;
    this.reset(0);
  }

  reset(breaker) {
    this.breaker = breaker;
    this.balls = rack();
    this.groups = [null, null];
    this.rematch = null;
    this.publish({ player: breaker, phase: "aim", reason: "Break" });
  }

  publish(turn) {
    this.turn = turn;
    this.seq++;
    this.expire();
    this.players.forEach((ws, seat) => send(ws, {
      t: "state", seat, seq: this.seq, balls: this.balls, groups: this.groups, ...turn,
    }));
  }

  action(ws, m) {
    if (!this.turn || m.seq !== this.seq) return;
    const { player, phase } = this.turn;
    const other = this.players.find(p => p !== ws);
    if (phase === "over") {
      if (m.t !== "rematch" || ws === this.rematch) return;
      if (this.rematch) return this.reset(1 - this.breaker);
      this.rematch = ws;
      return send(other, { t: "rematch" });
    }
    if (this.players[player] !== ws || phase === "rolling") return;
    if (phase === "place") {
      if (m.t !== "place" || !Number.isFinite(m.x) || !Number.isFinite(m.y) || !canPlace(this.balls, m)) return;
      Object.assign(this.balls[0], { x: m.x, y: m.y });
      return this.publish({ player, phase: "aim", reason: "Cue ball placed" });
    }
    if (!Number.isFinite(m.angle) || !Number.isInteger(m.power) || m.power < 5 || m.power > 100) return;
    // Clients without a spin picker still play center-ball shots.
    const { angle, power, spin = { side: 0, top: 0 } } = m;
    if (!Number.isFinite(spin?.side) || !Number.isFinite(spin?.top) ||
        Math.hypot(spin.side, spin.top) > 1.000001) return;
    const contact = { side: spin.side, top: spin.top };
    if (m.t === "aim") {
      const now = Date.now();
      if (now < this.nextAim) return;
      this.nextAim = now + 50;
      return send(other, { t: "aim", angle, power, spin: contact });
    }
    if (m.t !== "shoot") return;
    // The idle deadline only applies while waiting for a player. publish()
    // starts a fresh deadline once the balls settle.
    clearTimeout(this.timeout);
    this.turn.phase = "rolling";
    const shot = startShot(this.balls, this.groups[player], angle, power, contact);
    for (const p of this.players) send(p, { t: "shot", angle, power, spin: contact });
    // Clients animate the same input. Only this simulation decides the next
    // turn, and the snapshot replaces any drift or missed frames.
    // Leave both screens time to animate the cue before the first tick.
    let windup = Math.round(STROKE_SECONDS / TICK);
    this.timer = setInterval(() => {
      for (let i = 0; i < 6; i++) {
        if (windup > 0) { windup--; continue; }
        if (step(this.balls, TICK, shot, silent)) continue;
        clearInterval(this.timer);
        this.publish(finishShot(this.balls, this.groups, player, shot));
        break;
      }
    }, TICK * 6000);
  }
}

function silent() {}

function enter(ws, m) {
  if (matches >= MAX_MATCHES) return end(ws, "All pool tables are busy. Try again shortly.");
  if (m.t === "quick") {
    if (quick) return quick.join(ws);
    quick = new Table(ws, null);
    send(ws, { t: "waiting" });
  } else if (m.t === "host") {
    const code = roomCode();
    privateRooms.set(code, new Table(ws, code));
    send(ws, { t: "waiting", code });
  } else if (m.t === "join") {
    const room = privateRooms.get(m.code);
    if (!room) return end(ws, "Room not found or already full.");
    room.join(ws);
  } else end(ws, "Choose a match type.");
}

function connect(ws) {
  const limiter = rateLimiter();
  const timeout = setTimeout(() => ws.terminate(), 10000);
  ws.alive = true;
  ws.on("pong", () => (ws.alive = true));
  ws.on("error", () => ws.terminate());
  ws.on("close", () => {
    clearTimeout(timeout);
    ws.table?.close("Your opponent left the table.");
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
    if (ws.table) ws.table.action(ws, m);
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
    return { connections: wss.clients.size, matches, waiting: privateRooms.size + Number(!!quick) };
  },
};
