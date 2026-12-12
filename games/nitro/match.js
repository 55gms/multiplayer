// Authoritative match room for nitro.car, stepping the game's own 120 Hz
// WASM simulation (sim.js) at 60 ticks/s and speaking its room protocol.
import crypto from "node:crypto";
import { WebSocket } from "ws";
import { log } from "../../src/log.js";
import {
  BOT_CAR_PREFS,
  BUFFER_MODES,
  DEFAULT_BUFFER_MODE,
  DEFAULT_CAR_PREFS,
  MatchServer,
  attachBots,
  createBots,
  createSim,
  getMode,
  normalizeCarPreferences,
  normalizeSeatTeams,
} from "./sim.js";

const TICK_MS = 1000 / 60;
const MATCH_DURATION_S = 180;
const READY_GRACE_MS = 4_000;
const JOIN_TIMEOUT_MS = 30_000;
const RECONNECT_MS = 30_000;
const FINISH_LINGER_MS = 60_000;
const MAX_BUFFERED = 512 * 1024;

const encoder = new TextEncoder();
const decoder = new TextDecoder("utf-8", { fatal: true });

export function packBinaryMessage(type, payload) {
  const typeBytes = encoder.encode(String(type));
  const data =
    payload instanceof Uint8Array
      ? payload
      : payload instanceof ArrayBuffer
        ? new Uint8Array(payload)
        : new Uint8Array(payload.buffer, payload.byteOffset, payload.byteLength);
  const out = new Uint8Array(1 + typeBytes.length + data.length);
  out[0] = typeBytes.length;
  out.set(typeBytes, 1);
  out.set(data, 1 + typeBytes.length);
  return out;
}

export function unpackBinaryMessage(raw) {
  const data =
    raw instanceof Uint8Array
      ? raw
      : raw instanceof ArrayBuffer
        ? new Uint8Array(raw)
        : ArrayBuffer.isView(raw)
          ? new Uint8Array(raw.buffer, raw.byteOffset, raw.byteLength)
          : null;
  if (!data || data.length < 1 || data.length < 1 + data[0]) return null;
  try {
    return {
      type: decoder.decode(data.subarray(1, 1 + data[0])),
      data: data.subarray(1 + data[0]),
    };
  } catch {
    return null;
  }
}

export function sendRoomJson(ws, type, data) {
  if (!ws || ws.readyState !== WebSocket.OPEN) return;
  if (ws.bufferedAmount > MAX_BUFFERED) return;
  ws.send(JSON.stringify(data === undefined ? { t: "t", type } : { t: "t", type, data }));
}

export function sendRoomRaw(ws, obj) {
  if (!ws || ws.readyState !== WebSocket.OPEN) return;
  ws.send(JSON.stringify(obj));
}

function randomHex(len) {
  return crypto.randomBytes(Math.ceil(len / 2)).toString("hex").slice(0, len);
}

const BOT_COLORS = ["#4096e6", "#ff403d"];
const BOT_BODIES = ["monkey", "magna", "retro", "demon", "roadster"];
const BOT_NAMES = ["Turbo", "Boost", "Apex", "Drift", "Nitro", "Spark", "Bolt", "Dash"];

function sanitizeAppearance(app) {
  const body = BOT_BODIES.includes(app?.body) ? app.body : "monkey";
  const color = typeof app?.color === "string" && /^#[0-9a-f]{6}$/i.test(app.color) ? app.color : "#ff403d";
  return { body, color };
}

export class MatchRoom {
  constructor({
    id,
    mode = "1v1",
    playlist = "casual",
    region = "use",
    build = "",
    roster,
    teams,
    names,
    appearances,
    activeSeats = null,
    seatTeams = null,
    botLevels = null,
    botsMeta = null,
    onDone = () => {},
  }) {
    this.id = id || `gms-${randomHex(24)}`;
    this.room = `M-${randomHex(32).toUpperCase()}`;
    this.rules = getMode(mode);
    this.playlist = playlist;
    this.region = region;
    this.build = build;
    this.roster = roster.slice(0, this.rules.playerCount);
    while (this.roster.length < this.rules.playerCount) this.roster.push(null);
    this.teams = teams;
    this.activeSeats =
      Array.isArray(activeSeats) && activeSeats.length === this.rules.playerCount
        ? activeSeats.map(Boolean)
        : this.roster.map(Boolean);
    this.seatTeams = seatTeams ? normalizeSeatTeams(seatTeams, this.rules.playerCount) : null;
    this.botLevels = Array.isArray(botLevels) ? botLevels.slice(0, this.rules.playerCount) : null;
    this.botsMeta = botsMeta || null;
    this.onDone = onDone;

    this.names = Array.from({ length: this.rules.playerCount }, (_, i) => {
      if (this.botLevels?.[i]) return `${BOT_NAMES[i % BOT_NAMES.length]} (Bot)`;
      return names?.[i] || null;
    });
    this.appearances = Array.from({ length: this.rules.playerCount }, (_, i) => {
      if (appearances?.[i]) return sanitizeAppearance(appearances[i]);
      return { body: BOT_BODIES[i % BOT_BODIES.length], color: BOT_COLORS[i % 2] };
    });

    this.seats = Array.from({ length: this.rules.playerCount }, (_, seat) => ({
      seat,
      accountId: this.roster[seat] || null,
      isBot: Boolean(this.botLevels?.[seat]),
      active: this.activeSeats[seat],
      ws: null,
      sessionId: null,
      reconnectionToken: null,
      bufferMode: DEFAULT_BUFFER_MODE,
      carPreferences: { ...DEFAULT_CAR_PREFS },
      hello: false,
      ready: false,
      left: false,
      disconnectTimer: null,
    }));

    this.status = "joining";
    this.result = null;
    this.closed = false;
    this.sim = null;
    this.server = null;
    this.botHandle = null;
    this.bots = null;
    this.starting = false;
    this.loopTimer = null;
    this.readyTimer = null;
    this.lingerTimer = null;
    this.nextTickAt = 0;
    this.lastStatsFrame = -Infinity;
    this.createdAt = Date.now();
    this.joinDeadline = this.createdAt + JOIN_TIMEOUT_MS;
    this.joinTimer = setTimeout(() => {
      if (!this.closed && this.status === "joining" && !this.connectedHumanCount()) {
        this.end("Match cancelled before players joined.");
      }
    }, JOIN_TIMEOUT_MS);
  }

  assignment() {
    return {
      id: this.id,
      room: this.room,
      mode: this.rules.id,
      playlist: this.playlist,
      region: this.region,
      build: this.build,
      roster: this.roster,
      teams: this.teams,
      status: this.status,
      joinDeadline: this.joinDeadline,
      result: this.result,
      message: "",
      ...(this.botsMeta ? { bots: this.botsMeta } : {}),
    };
  }

  humanSeats() {
    return this.seats.filter((s) => s.active && !s.isBot && s.accountId);
  }

  connectedHumanCount() {
    return this.seats.filter((s) => s.ws && s.ws.readyState === WebSocket.OPEN).length;
  }

  findSeatByAccount(accountId) {
    return this.seats.find((s) => s.active && !s.isBot && s.accountId === accountId) || null;
  }

  findSeatByToken(token) {
    if (typeof token !== "string" || !token) return null;
    return this.seats.find((s) => s.reconnectionToken === token) || null;
  }

  attach(ws, account, options, isReconnect = false) {
    if (this.closed) {
      sendRoomRaw(ws, { t: "r", code: 4004, message: "Match has ended" });
      return ws.close(4004, "Match has ended");
    }

    const seat = isReconnect ? this.findSeatByToken(options?.token) : this.findSeatByAccount(account?.id);
    if (!seat) {
      sendRoomRaw(ws, { t: "r", code: 4001, message: "Not a player in this match" });
      return ws.close(4001, "Not authorized");
    }

    if (seat.disconnectTimer) {
      clearTimeout(seat.disconnectTimer);
      seat.disconnectTimer = null;
    }

    if (seat.ws && seat.ws !== ws) {
      const old = seat.ws;
      seat.ws = null;
      try {
        old.close(4000, "Replaced");
      } catch {}
    }

    seat.ws = ws;
    seat.left = false;
    if (!isReconnect) {
      seat.sessionId = randomHex(10);
      seat.reconnectionToken = `${seat.sessionId}:${randomHex(16)}`;
      if (options?.appearance) this.appearances[seat.seat] = sanitizeAppearance(options.appearance);
      if (typeof options?.name === "string" && options.name.trim()) {
        this.names[seat.seat] = options.name.trim().slice(0, 24);
      }
    }

    sendRoomRaw(ws, {
      t: "6",
      roomId: this.id,
      sessionId: seat.sessionId,
      reconnectionToken: seat.reconnectionToken,
    });

    this.broadcastAppearances();
    return seat;
  }

  broadcastAppearances() {
    const payload = { type: "N", appearances: this.appearances, names: this.names };
    for (const s of this.seats) {
      if (s.ws) sendRoomJson(s.ws, "8", payload);
    }
  }

  broadcast8(msg, excludeSeat = -1) {
    for (const s of this.seats) {
      if (s.ws && s.seat !== excludeSeat) sendRoomJson(s.ws, "8", msg);
    }
  }

  onJsonMessage(seat, msg) {
    if (this.closed || !msg || typeof msg !== "object") return;

    if (msg.t === "H") {
      return sendRoomRaw(seat.ws, { t: "f", at: msg.at });
    }
    if (msg.t === "1") {
      this.handleLeave(seat, true);
      try {
        seat.ws?.close(4000, "consented");
      } catch {}
      return;
    }
    if (msg.t !== "t" || msg.type !== "8") return;

    const data = msg.data;
    if (!data || typeof data !== "object") return;

    switch (data.type) {
      case "w": {
        seat.hello = true;
        seat.bufferMode = BUFFER_MODES.includes(data.bufferMode) ? data.bufferMode : DEFAULT_BUFFER_MODE;
        seat.carPreferences = normalizeCarPreferences(data.carPreferences, DEFAULT_CAR_PREFS);
        sendRoomJson(seat.ws, "8", { type: "N", appearances: this.appearances, names: this.names });
        sendRoomJson(seat.ws, "8", {
          type: "F",
          player: seat.seat,
          room: this.room,
          mode: this.rules.id,
          playerCount: this.rules.playerCount,
          reconnectMs: RECONNECT_MS,
        });
        if (this.server) {
          this.sendStartToSeat(seat);
        }
        return;
      }
      case "x": {
        seat.hello = true;
        seat.ready = true;
        this.server?.reconnected(seat.seat);
        sendRoomJson(seat.ws, "8", { type: "N", appearances: this.appearances, names: this.names });
        sendRoomJson(seat.ws, "8", {
          type: "E",
          mode: this.rules.id,
          playerCount: this.rules.playerCount,
          player: seat.seat,
          room: this.room,
          frame: this.server?.frame ?? 0,
        });
        if (this.server) {
          this.sendStartToSeat(seat);
        }
        return;
      }
      case "B": {
        seat.ready = true;
        if (this.server) {
          this.sendStartToSeat(seat);
          return;
        }
        this.maybeStart();
        return;
      }
      case "0": {
        sendRoomJson(seat.ws, "8", { type: "C", sentAt: data.sentAt });
        return;
      }
      case "p": {
        this.broadcast8({ type: "p", player: seat.seat, car: data.car }, seat.seat);
        return;
      }
      case "5":
      case "L":
      case "D":
        return;
    }
  }

  onBinaryMessage(seat, raw) {
    if (this.closed || this.status !== "playing" || !this.server) return;
    const msg = unpackBinaryMessage(raw);
    if (!msg || msg.type !== "y") return;
    try {
      this.server.receive(seat.seat, msg.data, performance.now());
    } catch {}
  }

  onDisconnect(seat, ws) {
    if (seat.ws !== ws) return;
    seat.ws = null;
    if (this.closed) return;
    if (seat.left) {
      this.checkEmpty();
      return;
    }
    seat.disconnectTimer = setTimeout(() => {
      seat.disconnectTimer = null;
      if (!seat.ws && !this.closed) this.handleLeave(seat, false);
    }, RECONNECT_MS);
    this.checkEmpty();
  }

  handleLeave(seat, consented) {
    if (seat.left) return;
    seat.left = true;
    if (seat.disconnectTimer) {
      clearTimeout(seat.disconnectTimer);
      seat.disconnectTimer = null;
    }
    if (consented) seat.ws = null;
    if (this.status === "playing") {
      this.broadcast8({ type: "V", player: seat.seat }, seat.seat);
    }
    this.checkEmpty();
  }

  checkEmpty() {
    if (this.closed) return;
    const anyOpen = this.seats.some((s) => s.ws && s.ws.readyState === WebSocket.OPEN);
    if (anyOpen) return;
    if (this.status === "settled") {
      this.close();
      return;
    }
    const anyPendingReconnect = this.seats.some((s) => s.disconnectTimer !== null);
    if (!anyPendingReconnect && this.status === "playing") {
      this.end("All players left the match.");
    }
  }

  maybeStart() {
    if (this.closed || this.starting || this.server) return;
    const humans = this.humanSeats();
    const allReady = humans.length > 0 && humans.every((s) => s.ready);
    if (allReady) {
      clearTimeout(this.readyTimer);
      this.readyTimer = null;
      this.start().catch((err) => {
        log("nitro_match_start_error", { match: this.id, error: String(err?.message || err) });
        this.end("Could not start match simulation.");
      });
      return;
    }
    if (!this.readyTimer && humans.some((s) => s.ready)) {
      this.readyTimer = setTimeout(() => {
        this.readyTimer = null;
        if (!this.closed && !this.starting && !this.server && this.connectedHumanCount() > 0) {
          this.start().catch((err) => {
            log("nitro_match_start_error", { match: this.id, error: String(err?.message || err) });
            this.end("Could not start match simulation.");
          });
        }
      }, READY_GRACE_MS);
    }
  }

  startPayload() {
    return {
      type: "z",
      mode: this.rules.id,
      duration: MATCH_DURATION_S,
      kickoffSeed: this.kickoffSeed,
      playerCount: this.rules.playerCount,
      activeSeats: this.activeSeats,
      ...(this.seatTeams ? { seatTeams: this.seatTeams } : {}),
      players: this.seats.map((s) => ({
        player: s.seat,
        team: this.seatTeams ? this.seatTeams[s.seat] : s.seat % 2,
        carPreferences: s.isBot ? BOT_CAR_PREFS : s.carPreferences,
      })),
    };
  }

  sendStartToSeat(seat) {
    if (!seat.ws || !this.server) return;
    sendRoomJson(seat.ws, "8", this.startPayload());
  }

  async start() {
    if (this.closed || this.starting || this.server) return;
    this.starting = true;
    clearTimeout(this.joinTimer);
    this.joinTimer = null;

    const sim = await createSim({ playerCount: this.rules.playerCount });
    if (this.closed) {
      sim?.dispose?.();
      return;
    }

    let bots = null;
    if (this.botLevels?.some(Boolean)) {
      bots = createBots();
      await bots.ready();
      if (this.closed) {
        sim?.dispose?.();
        bots?.reset?.();
        return;
      }
    }

    this.sim = sim;
    this.bots = bots;
    this.kickoffSeed = crypto.randomBytes(4).readUInt32LE(0) || 1;
    const carPrefs = this.seats.map((s) => (s.isBot ? { ...BOT_CAR_PREFS } : { ...s.carPreferences }));
    const bufferModes = this.seats.map((s) => (s.isBot ? undefined : s.bufferMode));

    this.server = new MatchServer(sim, {
      mode: this.rules.id,
      duration: MATCH_DURATION_S,
      activeSeats: this.activeSeats,
      seatTeams: this.seatTeams,
      kickoffSeed: this.kickoffSeed,
      carPreferences: carPrefs,
      bufferModes,
    });

    if (bots && this.botLevels) {
      this.botHandle = attachBots(this.server, bots, this.botLevels);
    }

    this.status = "playing";
    this.starting = false;
    this.lastStatsFrame = -Infinity;

    this.broadcastAppearances();
    this.broadcast8(this.startPayload());

    this.nextTickAt = performance.now();
    this.loop();
  }

  loop() {
    this.loopTimer = null;
    if (this.closed || this.status !== "playing") return;
    const now = performance.now();
    if (now >= this.nextTickAt) {
      this.nextTickAt = Math.max(this.nextTickAt + TICK_MS, now - TICK_MS);
      this.step(now);
    }
    if (!this.closed && this.status === "playing") {
      this.loopTimer = setTimeout(() => this.loop(), Math.max(1, this.nextTickAt - performance.now()));
    }
  }

  step(now) {
    let out;
    try {
      out = this.server.tick(now);
    } catch (err) {
      log("nitro_sim_error", { match: this.id, error: String(err?.message || err) });
      return this.end("Match simulation failed.");
    }

    if (this.botHandle && out.events.length) {
      this.botHandle.events(out.events);
    }

    for (const s of this.seats) {
      if (!s.ws || s.ws.readyState !== WebSocket.OPEN) continue;
      const packet = out.packets[s.seat];
      if (packet && s.ws.bufferedAmount <= MAX_BUFFERED) {
        s.ws.send(packBinaryMessage("k", packet));
      }
    }

    if (out.rules.length) {
      this.broadcast8({ type: "4", events: out.rules });
    }

    for (const adj of out.adjustments) {
      const s = this.seats[adj.seat];
      if (s?.ws) sendRoomJson(s.ws, "8", { type: "W", frames: adj.frames });
    }

    if (out.rules.length || this.server.frame - this.lastStatsFrame >= 120) {
      this.lastStatsFrame = this.server.frame;
      this.broadcast8({ type: "s", stats: this.server.match.stats, frame: this.server.frame });
    }

    if (this.server.finished) {
      this.finish();
    }
  }

  finish() {
    if (this.closed || this.status === "settled") return;
    clearTimeout(this.loopTimer);
    this.loopTimer = null;
    this.status = "settled";
    this.result = {
      winner: this.server?.match?.winner ?? "draw",
      score: this.server?.match?.score?.slice() ?? [0, 0],
      overtime: Boolean(this.server?.match?.overtime),
    };
    this.lingerTimer = setTimeout(() => this.close(), FINISH_LINGER_MS);
  }

  end(message = "The match ended.") {
    if (this.closed) return;
    this.status = "settled";
    this.broadcast8({ type: "K", message });
    for (const s of this.seats) {
      if (s.ws && s.ws.readyState === WebSocket.OPEN) {
        try {
          s.ws.close(1000, message);
        } catch {}
      }
    }
    this.close();
  }

  close() {
    if (this.closed) return;
    this.closed = true;
    clearTimeout(this.loopTimer);
    clearTimeout(this.readyTimer);
    clearTimeout(this.joinTimer);
    clearTimeout(this.lingerTimer);
    for (const s of this.seats) {
      clearTimeout(s.disconnectTimer);
      s.disconnectTimer = null;
      s.ws = null;
    }
    try {
      this.sim?.dispose?.();
    } catch {}
    try {
      this.bots?.reset?.();
    } catch {}
    this.sim = null;
    this.server = null;
    this.bots = null;
    this.botHandle = null;
    this.onDone(this);
  }
}
