// nitro.car local multiplayer server on 55GMS (/api/mp/nitro/*):
// - Speaks nitro.car's exact HTTP + WebSocket party, matchmaking and match protocol.
// - Private parties (#code), party-vs-bots and local 1v1/2v2/3v3 matches run
//   authoritatively here using the game's own 120 Hz WASM simulation (sim.js).
// - Public queue tickets wait up to 10 s (MP_NITRO_QUEUE_MS) in the 55GMS local
//   queue; if no 55GMS match forms in time, the ticket transitions to
//   `fallback: "official"` so the client shim hands it off to official
//   api.nitro.car servers through Wisp.
import crypto from "node:crypto";
import { WebSocket, WebSocketServer } from "ws";
import { acceptConnection, clientIp, rateLimiter } from "../../src/limits.js";
import { log } from "../../src/log.js";
import { MatchRoom, sendRoomJson, sendRoomRaw } from "./match.js";

const LOCAL_QUEUE_MS = Math.max(1_000, Number(process.env.MP_NITRO_QUEUE_MS) || 10_000);
const MAX_MATCHES = 80;
const MAX_PARTIES = 500;
const MAX_ACCOUNTS = 20_000;
const MAX_TICKETS = 2_000;
const MAX_PRESENCE = 20_000;
const MAX_BODY_BYTES = 32 * 1024;
const PRESENCE_TTL_MS = 35_000;
const PARTY_RECONNECT_MS = 30_000;
const TICKET_TTL_MS = 15 * 60_000;
const DEFAULT_REGION = "use";
const VALID_MODES = new Set(["1v1", "2v2", "3v3", "4v4"]);
const VALID_BOT_LEVELS = new Set(["rookie", "low", "easy", "original"]);
const VALID_BODIES = new Set(["monkey", "magna", "retro", "demon", "roadster"]);
const MODE_TEAM_SIZE = { "1v1": 1, "2v2": 2, "3v3": 3, "4v4": 4 };

const wss = new WebSocketServer({
  noServer: true,
  maxPayload: 64 * 1024,
  perMessageDeflate: false,
});

// --- state ------------------------------------------------------------------
const accountsByToken = new Map(); // token -> account
const accountsById = new Map(); // id -> account
const parties = new Map(); // roomId -> PartyRoom
const partyByCode = new Map(); // "1234" -> PartyRoom
const partyByAccount = new Map(); // accountId -> PartyRoom
const tickets = new Map(); // ticketId -> Ticket
const matches = new Map(); // matchId -> MatchRoom
const presence = new Map(); // id -> { at, activity, mode }

let connections = 0;

function randomId(prefix = "") {
  return prefix + crypto.randomUUID();
}

function randomToken() {
  return crypto.randomBytes(32).toString("base64url");
}

function cleanName(value) {
  const s = String(value ?? "")
    .replace(/[\r\n\t\x00-\x1f\x7f]/g, " ")
    .trim()
    .slice(0, 24);
  return s || "Player";
}

function cleanAppearance(app) {
  const body = VALID_BODIES.has(app?.body) ? app.body : "monkey";
  const color = typeof app?.color === "string" && /^#[0-9a-f]{6}$/i.test(app.color) ? app.color : "#ff403d";
  return { body, color };
}

function createAccount() {
  if (accountsByToken.size >= MAX_ACCOUNTS) {
    const oldest = accountsByToken.keys().next().value;
    if (oldest) {
      const acct = accountsByToken.get(oldest);
      accountsByToken.delete(oldest);
      if (acct) accountsById.delete(acct.id);
    }
  }
  const acct = {
    id: crypto.randomUUID(),
    token: randomToken(),
    createdAt: Date.now(),
    lastSeen: Date.now(),
  };
  accountsByToken.set(acct.token, acct);
  accountsById.set(acct.id, acct);
  return acct;
}

function authAccount(req) {
  const hdr = String(req.headers.authorization || "");
  const m = /^Bearer\s+(\S+)$/i.exec(hdr);
  if (!m) return null;
  const acct = accountsByToken.get(m[1]);
  if (acct) acct.lastSeen = Date.now();
  return acct || null;
}

function profileOf(acct) {
  const casualMode = { mu: 25, sigma: 25 / 3, games: 0 };
  const rankedMode = {
    season: "s1",
    policy: "nitrocar-season-v1",
    rating: 1000,
    games: 0,
    placementsRemaining: 10,
    badge: null,
  };
  return {
    id: acct.id,
    rating: 1000,
    games: 0,
    provisional: true,
    rankedAvailable: false,
    authorityRegion: DEFAULT_REGION,
    ranked: { "1v1": rankedMode, "2v2": rankedMode, "3v3": rankedMode },
    leaverPriorityDelayMs: 0,
    ratingPool: "casual",
    casual: { "1v1": casualMode, "2v2": casualMode, "3v3": casualMode, "4v4": casualMode },
  };
}

// --- party rooms ------------------------------------------------------------
class PartyRoom {
  constructor(region = DEFAULT_REGION) {
    this.roomId = `P-${crypto.randomBytes(13).toString("hex").toUpperCase()}`;
    this.region = region;
    this.mode = "1v1";
    this.panel = "";
    this.queueOptions = { playlist: "casual", modes: [], regions: [] };
    this.code = null;
    this.leaderId = null;
    this.members = new Map(); // accountId -> member
    this.seq = 0;
    this.activeMatch = null;
    this.closed = false;
    parties.set(this.roomId, this);
  }

  snapshot() {
    return {
      members: [...this.members.values()].map((m) => ({
        id: m.id,
        name: m.name,
        appearance: m.appearance,
        connected: m.connected,
        team: m.team,
      })),
      leaderId: this.leaderId,
      mode: this.mode,
      panel: this.panel,
      queueOptions: this.queueOptions,
      region: this.region,
      code: this.code,
      sittingOut: [],
    };
  }

  broadcast(type, data) {
    for (const m of this.members.values()) {
      if (m.ws && m.connected) sendRoomJson(m.ws, type, data);
    }
  }

  broadcastState() {
    this.broadcast("u", this.snapshot());
  }

  broadcastDirective(payload) {
    this.seq += 1;
    this.broadcast("j", { ...payload, seq: this.seq });
  }

  allocateCode() {
    if (this.code) return this.code;
    for (let i = 0; i < 64; i++) {
      const candidate = String(crypto.randomInt(0, 10000)).padStart(4, "0");
      if (!partyByCode.has(candidate)) {
        this.code = candidate;
        partyByCode.set(candidate, this);
        return candidate;
      }
    }
    throw new Error("Could not allocate a party code");
  }

  defaultTeam() {
    let blue = 0;
    let red = 0;
    for (const m of this.members.values()) {
      if (m.team === "blue") blue++;
      else red++;
    }
    return blue <= red ? "blue" : "red";
  }

  join(ws, acct, options, isReconnect = false) {
    if (this.closed) {
      sendRoomRaw(ws, { t: "r", code: 4004, message: "Party no longer exists" });
      return null;
    }

    let member = null;
    if (isReconnect) {
      for (const m of this.members.values()) {
        if (m.reconnectionToken === options?.token) {
          member = m;
          break;
        }
      }
      if (!member) {
        sendRoomRaw(ws, { t: "r", code: 4001, message: "Party session expired" });
        return null;
      }
    } else {
      if (!this.members.has(acct.id) && this.members.size >= 8) {
        sendRoomRaw(ws, { t: "r", code: 4216, message: "This party is full" });
        return null;
      }
      const existingParty = partyByAccount.get(acct.id);
      if (existingParty && existingParty !== this) {
        existingParty.removeMember(acct.id);
      }
      member = this.members.get(acct.id);
      if (!member) {
        member = {
          id: acct.id,
          name: cleanName(options?.name),
          appearance: cleanAppearance(options?.appearance),
          team: this.defaultTeam(),
          connected: true,
          ws: null,
          sessionId: crypto.randomBytes(6).toString("hex"),
          reconnectionToken: "",
          disconnectTimer: null,
        };
        member.reconnectionToken = `${member.sessionId}:${crypto.randomBytes(12).toString("hex")}`;
        this.members.set(acct.id, member);
        if (!this.leaderId) this.leaderId = acct.id;
      } else {
        member.name = cleanName(options?.name ?? member.name);
        if (options?.appearance) member.appearance = cleanAppearance(options.appearance);
      }
      partyByAccount.set(acct.id, this);
    }

    if (member.disconnectTimer) {
      clearTimeout(member.disconnectTimer);
      member.disconnectTimer = null;
    }
    if (member.ws && member.ws !== ws) {
      const old = member.ws;
      member.ws = null;
      try {
        old.close(4000, "Replaced");
      } catch {}
    }

    member.ws = ws;
    member.connected = true;

    sendRoomRaw(ws, {
      t: "6",
      roomId: this.roomId,
      sessionId: member.sessionId,
      reconnectionToken: member.reconnectionToken,
    });
    this.broadcastState();
    return member;
  }

  onDisconnect(member, ws, consented = false) {
    if (member.ws !== ws) return;
    member.ws = null;
    member.connected = false;
    if (this.closed) return;
    if (consented) {
      this.removeMember(member.id);
      return;
    }
    this.broadcastState();
    member.disconnectTimer = setTimeout(() => {
      member.disconnectTimer = null;
      if (!member.connected) this.removeMember(member.id);
    }, PARTY_RECONNECT_MS);
  }

  removeMember(accountId) {
    const member = this.members.get(accountId);
    if (!member) return;
    clearTimeout(member.disconnectTimer);
    member.disconnectTimer = null;
    this.members.delete(accountId);
    if (partyByAccount.get(accountId) === this) partyByAccount.delete(accountId);
    if (this.members.size === 0) {
      this.close();
      return;
    }
    if (this.leaderId === accountId) {
      const next = [...this.members.values()].find((m) => m.connected) || this.members.values().next().value;
      this.leaderId = next?.id || null;
    }
    this.broadcastState();
  }

  handleMessage(member, msg) {
    if (this.closed || !msg || typeof msg !== "object") return;
    if (msg.t === "H") {
      return sendRoomRaw(member.ws, { t: "f", at: msg.at });
    }
    if (msg.t === "1") {
      const ws = member.ws;
      this.onDisconnect(member, ws, true);
      try {
        ws?.close(4000, "consented");
      } catch {}
      return;
    }
    if (msg.t !== "t") return;

    if (msg.type === "u") {
      return sendRoomJson(member.ws, "u", this.snapshot());
    }
    if (msg.type === "m") {
      return sendRoomJson(member.ws, "J", msg.data);
    }
    // Client-shim relay for coordinating multi-player party fallback onto official servers.
    if (msg.type === "gms_fallback") {
      if (member.id !== this.leaderId) return;
      for (const m of this.members.values()) {
        if (m.id !== member.id && m.ws && m.connected) {
          sendRoomJson(m.ws, "gms_fallback", msg.data);
        }
      }
      return;
    }
    if (msg.type === "e" && msg.data && typeof msg.data === "object") {
      this.handleRequest(member, msg.data);
    }
  }

  handleRequest(member, req) {
    const id = req.id;
    const ok = (result) => sendRoomJson(member.ws, "q", result === undefined ? { id } : { id, result });
    const fail = (error) => sendRoomJson(member.ws, "q", { id, error: String(error) });
    const isLeader = member.id === this.leaderId;

    try {
      switch (req.type) {
        case "d": {
          const code = this.allocateCode();
          this.broadcastState();
          return ok(code);
        }
        case "U": {
          member.appearance = cleanAppearance(req.appearance);
          this.broadcastState();
          return ok();
        }
        case "b": {
          member.name = cleanName(req.name);
          this.broadcastState();
          return ok();
        }
        case "i": {
          if (!isLeader) return fail("Only the party leader can choose this");
          if (!VALID_MODES.has(req.mode)) return fail("Unknown mode");
          this.mode = req.mode;
          this.broadcastState();
          return ok();
        }
        case "l": {
          if (!isLeader) return fail("Only the party leader can choose this");
          this.panel = req.panel === "private-match" ? "private-match" : "";
          this.broadcastState();
          return ok();
        }
        case "X": {
          if (!isLeader) return fail("Only the party leader can choose this");
          const opts = req.options && typeof req.options === "object" ? req.options : {};
          this.queueOptions = {
            playlist: opts.playlist === "ranked" ? "ranked" : "casual",
            modes: Array.isArray(opts.modes) ? opts.modes.filter((m) => VALID_MODES.has(m)) : [],
            regions: Array.isArray(opts.regions) ? opts.regions.map(String).slice(0, 8) : [],
          };
          this.broadcastState();
          return ok();
        }
        case "R": {
          if (!isLeader) return fail("Only the party leader can choose this");
          if (typeof req.region === "string" && /^[a-z]{2,8}$/.test(req.region)) {
            this.region = req.region;
          }
          this.broadcastState();
          return ok();
        }
        case "P": {
          if (!isLeader) return fail("Only the party leader can choose this");
          const target = this.members.get(req.memberId);
          if (!target) return fail("Player not in party");
          if (req.team !== "blue" && req.team !== "red") return fail("Invalid team");
          target.team = req.team;
          this.broadcastState();
          return ok();
        }
        case "G": {
          if (!isLeader) return fail("Only the party leader can choose this");
          if (req.memberId === this.leaderId) return fail("Cannot remove the party leader");
          const target = this.members.get(req.memberId);
          if (!target) return ok();
          const targetWs = target.ws;
          this.removeMember(target.id);
          try {
            targetWs?.close(4217, "Removed by party leader");
          } catch {}
          return ok();
        }
        case "Z": {
          if (!isLeader) return fail("Only the party leader can start matchmaking");
          const ticketId = typeof req.ticketId === "string" ? req.ticketId : "";
          if (!ticketId) return fail("Missing ticket");
          this.broadcastState();
          this.broadcastDirective({ type: "Z", ticketId });
          return ok();
        }
        case "c": {
          if (!isLeader) return fail("Only the party leader can start a private match");
          const match = this.startPrivateMatch();
          this.activeMatch = match;
          this.broadcastDirective({ type: "Q", assignment: match.assignment() });
          return ok();
        }
        case "S": {
          if (!isLeader) return fail("Only the party leader can start a bots match");
          const level = VALID_BOT_LEVELS.has(req.level) ? req.level : "easy";
          const match = this.startPartyBotsMatch(level);
          this.activeMatch = match;
          this.broadcastDirective({ type: "Q", assignment: match.assignment() });
          return ok();
        }
        case "7": {
          if (!isLeader) return fail("Only the party leader can cancel");
          if (req.end && this.activeMatch && !this.activeMatch.closed) {
            this.activeMatch.end("The party leader ended the match.");
            this.activeMatch = null;
          }
          this.broadcastDirective({ type: "7" });
          return ok();
        }
        default:
          return ok();
      }
    } catch (err) {
      return fail(err?.message || "Party request failed");
    }
  }

  startPrivateMatch() {
    if (matches.size >= MAX_MATCHES) throw new Error("Server is busy. Try again shortly.");
    const connected = [...this.members.values()].filter((m) => m.connected);
    const blues = connected.filter((m) => m.team === "blue");
    const reds = connected.filter((m) => m.team === "red");
    if (!blues.length || !reds.length) {
      throw new Error("Each team needs a connected player.");
    }

    const balanced = blues.length === reds.length && blues.length <= 4;
    let mode;
    let roster;
    let names;
    let appearances;
    let activeSeats = null;
    let seatTeams = null;

    if (balanced) {
      const size = blues.length;
      mode = `${size}v${size}`;
      roster = [];
      names = [];
      appearances = [];
      for (let i = 0; i < size; i++) {
        roster.push(blues[i].id, reds[i].id);
        names.push(blues[i].name, reds[i].name);
        appearances.push(blues[i].appearance, reds[i].appearance);
      }
    } else {
      mode = "4v4";
      roster = Array(8).fill(null);
      names = Array(8).fill(null);
      appearances = Array(8).fill(null);
      activeSeats = Array(8).fill(false);
      seatTeams = Array(8).fill(0);
      let idx = 0;
      for (const b of blues.slice(0, 7)) {
        roster[idx] = b.id;
        names[idx] = b.name;
        appearances[idx] = b.appearance;
        activeSeats[idx] = true;
        seatTeams[idx] = 0;
        idx++;
      }
      for (const r of reds.slice(0, 8 - idx)) {
        roster[idx] = r.id;
        names[idx] = r.name;
        appearances[idx] = r.appearance;
        activeSeats[idx] = true;
        seatTeams[idx] = 1;
        idx++;
      }
      for (let i = idx; i < 8; i++) seatTeams[i] = i % 2;
    }

    const room = createMatchRoom({
      mode,
      playlist: "private",
      region: this.region,
      roster,
      teams: [blues.map((m) => m.id), reds.map((m) => m.id)],
      names,
      appearances,
      activeSeats,
      seatTeams,
    });
    return room;
  }

  startPartyBotsMatch(level) {
    if (matches.size >= MAX_MATCHES) throw new Error("Server is busy. Try again shortly.");
    const connected = [...this.members.values()].filter((m) => m.connected);
    const teamSize = Math.min(Math.max(connected.length, 2), 4);
    const mode = `${teamSize}v${teamSize}`;
    const playerCount = teamSize * 2;
    const roster = Array(playerCount).fill(null);
    const names = Array(playerCount).fill(null);
    const appearances = Array(playerCount).fill(null);
    const botLevels = Array(playerCount).fill(null);
    const blueIds = [];
    const redIds = [];

    for (let i = 0; i < teamSize; i++) {
      const seat = i * 2;
      const m = connected[i];
      if (m) {
        roster[seat] = m.id;
        names[seat] = m.name;
        appearances[seat] = m.appearance;
        blueIds.push(m.id);
      } else {
        const botId = `bot-${crypto.randomBytes(6).toString("hex")}`;
        roster[seat] = botId;
        botLevels[seat] = level;
        blueIds.push(botId);
      }
      const oppSeat = i * 2 + 1;
      const oppBotId = `bot-${crypto.randomBytes(6).toString("hex")}`;
      roster[oppSeat] = oppBotId;
      botLevels[oppSeat] = level;
      redIds.push(oppBotId);
    }

    return createMatchRoom({
      mode,
      playlist: "private",
      region: this.region,
      roster,
      teams: [blueIds, redIds],
      names,
      appearances,
      botLevels,
      botsMeta: { level },
    });
  }

  close() {
    if (this.closed) return;
    this.closed = true;
    parties.delete(this.roomId);
    if (this.code && partyByCode.get(this.code) === this) {
      partyByCode.delete(this.code);
    }
    for (const m of this.members.values()) {
      clearTimeout(m.disconnectTimer);
      if (partyByAccount.get(m.id) === this) partyByAccount.delete(m.id);
    }
    this.members.clear();
  }
}

function createMatchRoom(opts) {
  const room = new MatchRoom({
    ...opts,
    onDone: (r) => {
      if (matches.get(r.id) === r) matches.delete(r.id);
    },
  });
  matches.set(room.id, room);
  return room;
}

// --- 10-second local matchmaking queue --------------------------------------
function ticketView(t) {
  const waitingPlayers = [...tickets.values()]
    .filter((x) => x.status === "queued" && !x.fallback)
    .reduce((n, x) => n + x.members.length, 0);
  const playingPlayers = [...matches.values()].reduce((n, r) => n + r.connectedHumanCount(), 0);
  return {
    id: t.id,
    status: t.status,
    mode: t.mode,
    modes: t.modes,
    playlist: t.playlist,
    estimate: t.status === "queued" ? { medianMs: 3000, p95Ms: 10000, samples: 1 } : null,
    region: t.region,
    members: t.members,
    elapsedMs: t.queuedAt ? Math.max(0, Date.now() - t.queuedAt) : 0,
    priorityDelayMs: t.fallback ? 10_000 : 0,
    attempts: t.attempts,
    playingPlayers: t.status === "queued" ? playingPlayers : null,
    waitingPlayers: t.status === "queued" ? waitingPlayers : null,
    message: t.message || "",
    assignment: t.assignment || null,
    ...(t.fallback ? { fallback: t.fallback, fallbackAt: t.fallbackAt } : {}),
  };
}

function pushTicketToMembers(t) {
  const view = ticketView(t);
  const sent = new Set();
  for (const id of t.members) {
    const party = partyByAccount.get(id);
    const member = party?.members.get(id);
    if (member?.ws && member.connected && !sent.has(member.ws)) {
      sent.add(member.ws);
      sendRoomJson(member.ws, "o", view);
    }
  }
}

function cancelTicket(t) {
  clearTimeout(t.fallbackTimer);
  t.fallbackTimer = null;
  clearTimeout(t.ttlTimer);
  t.ttlTimer = null;
  if (t.status === "pending" || t.status === "queued") {
    t.status = "cancelled";
  }
  tickets.delete(t.id);
}

function enterLocalQueue(t) {
  if (t.status !== "pending" && t.status !== "queued") return;
  t.status = "queued";
  t.queuedAt = Date.now();
  pushTicketToMembers(t);

  if (tryMatchLocal(t)) return;

  t.fallbackTimer = setTimeout(() => {
    t.fallbackTimer = null;
    if (t.status !== "queued" || t.fallback || !tickets.has(t.id)) return;
    t.fallback = "official";
    t.fallbackAt = Date.now();
    log("nitro_queue_fallback", { ticket: t.id, mode: t.mode, members: t.members.length });
    pushTicketToMembers(t);
  }, LOCAL_QUEUE_MS);
}

// Greedy subset pack: pick queued local tickets that sum to exactly `target` players.
function pickTeam(pool, target) {
  const chosen = [];
  function dfs(start, rem) {
    if (rem === 0) return true;
    for (let i = start; i < pool.length; i++) {
      const size = pool[i].members.length;
      if (size <= rem) {
        chosen.push(pool[i]);
        if (dfs(i + 1, rem - size)) return true;
        chosen.pop();
      }
    }
    return false;
  }
  return dfs(0, target) ? chosen : null;
}

function tryMatchLocal(trigger) {
  if (matches.size >= MAX_MATCHES) return false;
  const candidateModes = trigger.modes.length ? trigger.modes : [trigger.mode];

  for (const mode of candidateModes) {
    const teamSize = MODE_TEAM_SIZE[mode];
    if (!teamSize) continue;
    if (trigger.members.length > teamSize) continue;

    const others = [...tickets.values()].filter(
      (x) =>
        x !== trigger &&
        x.status === "queued" &&
        !x.fallback &&
        x.playlist === trigger.playlist &&
        x.modes.includes(mode) &&
        x.members.length <= teamSize,
    );
    if (!others.length) continue;

    // Put trigger on team A, fill rest of team A, then fill team B.
    const restA = pickTeam(others, teamSize - trigger.members.length);
    if (!restA) continue;
    const teamA = [trigger, ...restA];
    const used = new Set(teamA);
    const remaining = others.filter((x) => !used.has(x));
    const teamB = pickTeam(remaining, teamSize);
    if (!teamB) continue;

    const blueMembers = teamA.flatMap((x) => x.members);
    const redMembers = teamB.flatMap((x) => x.members);
    const roster = [];
    const names = [];
    const appearances = [];
    for (let i = 0; i < teamSize; i++) {
      for (const accountId of [blueMembers[i], redMembers[i]]) {
        roster.push(accountId);
        const party = partyByAccount.get(accountId);
        const member = party?.members.get(accountId);
        names.push(member?.name || "Player");
        appearances.push(member?.appearance || null);
      }
    }

    const room = createMatchRoom({
      mode,
      playlist: trigger.playlist,
      region: trigger.region,
      build: trigger.build,
      roster,
      teams: [blueMembers, redMembers],
      names,
      appearances,
    });

    const assignment = room.assignment();
    const matched = [...teamA, ...teamB];
    for (const t of matched) {
      clearTimeout(t.fallbackTimer);
      t.fallbackTimer = null;
      t.status = "joining";
      t.mode = mode;
      t.assignment = assignment;
      pushTicketToMembers(t);
    }
    log("nitro_local_match", { match: room.id, mode, players: roster.length });
    return true;
  }
  return false;
}

// --- HTTP helpers -----------------------------------------------------------
function corsHeaders(extra = {}) {
  return {
    "access-control-allow-origin": "*",
    "access-control-allow-headers": "authorization, content-type",
    "access-control-allow-methods": "GET, POST, DELETE, OPTIONS",
    "cache-control": "no-store",
    ...extra,
  };
}

function sendJson(res, status, body) {
  res.writeHead(status, corsHeaders({ "content-type": "application/json; charset=utf-8" }));
  res.end(JSON.stringify(body));
}

function readJsonBody(req) {
  return new Promise((resolve, reject) => {
    const chunks = [];
    let total = 0;
    req.on("data", (chunk) => {
      total += chunk.length;
      if (total > MAX_BODY_BYTES) {
        req.destroy();
        reject(Object.assign(new Error("Body too large"), { status: 413 }));
        return;
      }
      chunks.push(chunk);
    });
    req.on("end", () => {
      const raw = Buffer.concat(chunks).toString("utf8").trim();
      if (!raw) return resolve({});
      try {
        resolve(JSON.parse(raw));
      } catch {
        reject(Object.assign(new Error("Invalid JSON"), { status: 400 }));
      }
    });
    req.on("error", reject);
  });
}

function prunePresence(now) {
  for (const [id, entry] of presence) {
    if (now - entry.at > PRESENCE_TTL_MS) presence.delete(id);
  }
}

async function handleHttp(req, res, rest) {
  const path = rest.split("?")[0].replace(/^\/+|\/+$/g, "");

  if (req.method === "OPTIONS") {
    res.writeHead(204, corsHeaders());
    return res.end();
  }

  // GET /regions
  if (req.method === "GET" && path === "regions") {
    return sendJson(res, 200, {
      region: DEFAULT_REGION,
      regions: { [DEFAULT_REGION]: `/r/${DEFAULT_REGION}` },
      consent: "notice",
    });
  }

  // GET /r/:region/health
  const healthMatch = /^r\/([a-z]{2,8})\/health$/.exec(path);
  if (req.method === "GET" && healthMatch) {
    return sendJson(res, 200, { ok: true, region: healthMatch[1] });
  }

  // POST /presence
  if (req.method === "POST" && path === "presence") {
    const body = await readJsonBody(req).catch(() => ({}));
    const now = Date.now();
    prunePresence(now);
    const id = typeof body?.id === "string" && body.id.length <= 64 ? body.id : "";
    if (id) {
      if (body.activity === "leave") presence.delete(id);
      else if (presence.size < MAX_PRESENCE || presence.has(id)) {
        presence.set(id, {
          at: now,
          activity: String(body.activity || "menu").slice(0, 16),
          mode: typeof body.mode === "string" ? body.mode.slice(0, 16) : null,
        });
      }
    }
    const modes = {};
    for (const entry of presence.values()) {
      if (entry.mode) modes[entry.mode] = (modes[entry.mode] || 0) + 1;
    }
    return sendJson(res, 200, {
      online: Math.max(presence.size, connections),
      matches: matches.size,
      modes,
    });
  }

  // POST /errors, /rec, /cross-game -> no-op
  if (path === "errors" || path === "rec" || path === "cross-game" || path === "cross-game/click") {
    res.writeHead(204, corsHeaders());
    return res.end();
  }

  // Matchmaking API: /matchmaking/... or /r/:region/matchmaking/...
  const mmMatch = /^(?:r\/[a-z]{2,8}\/)?matchmaking\/(.+)$/.exec(path);
  if (mmMatch) {
    const mmPath = mmMatch[1];

    if (req.method === "POST" && mmPath === "accounts") {
      const acct = createAccount();
      return sendJson(res, 201, { id: acct.id, token: acct.token });
    }

    const acct = authAccount(req);
    if (!acct) return sendJson(res, 401, { error: "Unauthorized" });

    if (req.method === "GET" && mmPath === "me") {
      return sendJson(res, 200, profileOf(acct));
    }

    // POST /matchmaking/tickets
    if (req.method === "POST" && mmPath === "tickets") {
      if (tickets.size >= MAX_TICKETS) {
        return sendJson(res, 503, { error: "Queue is busy. Try again shortly." });
      }
      const body = await readJsonBody(req);
      const mode = VALID_MODES.has(body.mode) ? body.mode : "1v1";
      const modes = Array.isArray(body.modes) ? body.modes.filter((m) => VALID_MODES.has(m)) : [mode];
      if (!modes.includes(mode)) modes.unshift(mode);
      const members =
        Array.isArray(body.members) && body.members.length
          ? [...new Set(body.members.map(String))].slice(0, 4)
          : [acct.id];
      if (!members.includes(acct.id)) members.unshift(acct.id);

      // Cancel any stale active ticket for this leader.
      for (const existing of [...tickets.values()]) {
        if (existing.members.includes(acct.id) && (existing.status === "pending" || existing.status === "queued")) {
          cancelTicket(existing);
        }
      }

      const ticket = {
        id: randomId("gms_"),
        leaderId: acct.id,
        members,
        accepted: new Set([acct.id]),
        mode,
        modes,
        playlist: body.playlist === "ranked" ? "ranked" : "casual",
        region: typeof body.region === "string" && /^[a-z]{2,8}$/.test(body.region) ? body.region : DEFAULT_REGION,
        build: typeof body.build === "string" ? body.build.slice(0, 64) : "",
        status: members.length === 1 ? "queued" : "pending",
        queuedAt: 0,
        attempts: 0,
        assignment: null,
        message: "",
        fallback: null,
        fallbackAt: 0,
        fallbackTimer: null,
        ttlTimer: null,
      };
      tickets.set(ticket.id, ticket);
      ticket.ttlTimer = setTimeout(() => cancelTicket(ticket), TICKET_TTL_MS);

      if (ticket.status === "queued") {
        enterLocalQueue(ticket);
      }
      return sendJson(res, 201, ticketView(ticket));
    }

    // POST /matchmaking/tickets/:id/accept
    const acceptMatch = /^tickets\/([^/]+)\/accept$/.exec(mmPath);
    if (req.method === "POST" && acceptMatch) {
      const ticket = tickets.get(acceptMatch[1]);
      if (!ticket) return sendJson(res, 404, { error: "Ticket not found" });
      if (!ticket.members.includes(acct.id)) return sendJson(res, 403, { error: "Not in ticket" });
      ticket.accepted.add(acct.id);
      if (ticket.status === "pending" && ticket.members.every((id) => ticket.accepted.has(id))) {
        enterLocalQueue(ticket);
      }
      return sendJson(res, 200, ticketView(ticket));
    }

    // GET / DELETE /matchmaking/tickets/:id
    const ticketMatch = /^tickets\/([^/]+)$/.exec(mmPath);
    if (ticketMatch) {
      const ticket = tickets.get(ticketMatch[1]);
      if (!ticket) return sendJson(res, 404, { error: "Ticket not found" });
      if (!ticket.members.includes(acct.id)) return sendJson(res, 403, { error: "Not in ticket" });
      if (req.method === "GET") {
        return sendJson(res, 200, ticketView(ticket));
      }
      if (req.method === "DELETE") {
        cancelTicket(ticket);
        return sendJson(res, 200, { ok: true });
      }
    }

    // GET /matchmaking/matches/:id/result
    const resultMatch = /^matches\/([^/]+)\/result$/.exec(mmPath);
    if (req.method === "GET" && resultMatch) {
      const room = matches.get(resultMatch[1]);
      if (!room) return sendJson(res, 200, { status: "settled", result: null });
      return sendJson(res, 200, { status: room.status, result: room.result });
    }

    // POST /matchmaking/matches/:id/leave
    const leaveMatch = /^matches\/([^/]+)\/leave$/.exec(mmPath);
    if (req.method === "POST" && leaveMatch) {
      const room = matches.get(leaveMatch[1]);
      if (room) {
        const seat = room.findSeatByAccount(acct.id);
        if (seat) room.handleLeave(seat, true);
      }
      return sendJson(res, 200, { ok: true, status: "settled" });
    }
  }

  return sendJson(res, 404, { error: "not found" });
}

// --- WebSocket routing ------------------------------------------------------
function handleRoomSocket(ws, kind, roomKey, region, ip) {
  const limiter = rateLimiter();
  let joined = false;
  let party = null;
  let member = null;
  let match = null;
  let seat = null;

  const authTimer = setTimeout(() => {
    if (!joined) {
      sendRoomRaw(ws, { t: "r", code: 4002, message: "Admission timed out" });
      ws.close(4002, "Admission timed out");
    }
  }, 15_000);

  ws.on("error", () => ws.terminate());
  ws.on("close", () => {
    clearTimeout(authTimer);
    if (party && member) party.onDisconnect(member, ws, false);
    if (match && seat) match.onDisconnect(seat, ws);
  });

  ws.on("message", (raw, isBinary) => {
    if (!limiter.allow()) {
      log("rate_close", { game: "nitro", kind, ip });
      return ws.close(1008, "rate");
    }

    if (isBinary) {
      if (joined && match && seat) match.onBinaryMessage(seat, raw);
      return;
    }

    let msg;
    try {
      msg = JSON.parse(raw.toString("utf8"));
    } catch {
      return;
    }

    if (!joined) {
      clearTimeout(authTimer);
      const isReconnect = msg?.t === "g";
      const isJoin = msg?.t === "a";
      if (!isJoin && !isReconnect) {
        sendRoomRaw(ws, { t: "r", code: 4000, message: "Invalid handshake" });
        return ws.close(4000, "Invalid handshake");
      }

      if (kind === "party") {
        let target = null;
        if (roomKey === "create") {
          if (parties.size >= MAX_PARTIES) {
            sendRoomRaw(ws, { t: "r", code: 4008, message: "Server full" });
            return ws.close(4008, "Server full");
          }
          target = new PartyRoom(region);
        } else if (roomKey.startsWith("C-")) {
          target = partyByCode.get(roomKey.slice(2)) || null;
          if (!target) {
            sendRoomRaw(ws, { t: "r", code: 4004, message: "No party found with that code" });
            return ws.close(4004, "Party not found");
          }
        } else {
          target = parties.get(roomKey) || null;
          if (!target) {
            sendRoomRaw(ws, { t: "r", code: 4004, message: "Party connection expired" });
            return ws.close(4004, "Party not found");
          }
        }

        const acct = isReconnect ? null : accountsByToken.get(msg.options?.credential);
        if (!isReconnect && !acct) {
          sendRoomRaw(ws, { t: "r", code: 4001, message: "Invalid credential" });
          return ws.close(4001, "Invalid credential");
        }

        const m = target.join(ws, acct, isReconnect ? msg : msg.options, isReconnect);
        if (!m) return ws.close(4004, "Could not join party");
        party = target;
        member = m;
        joined = true;
        return;
      }

      if (kind === "match") {
        const target = matches.get(roomKey) || matches.get(msg.options?.matchId);
        if (!target) {
          sendRoomRaw(ws, { t: "r", code: 4004, message: "Match not found" });
          return ws.close(4004, "Match not found");
        }
        const acct = isReconnect ? null : accountsByToken.get(msg.options?.credential);
        if (!isReconnect && !acct) {
          sendRoomRaw(ws, { t: "r", code: 4001, message: "Invalid credential" });
          return ws.close(4001, "Invalid credential");
        }
        const s = target.attach(ws, acct, isReconnect ? msg : msg.options, isReconnect);
        if (!s) return;
        match = target;
        seat = s;
        joined = true;
        return;
      }
      return;
    }

    if (party && member) party.handleMessage(member, msg);
    else if (match && seat) match.onJsonMessage(seat, msg);
  });
}

export default {
  http(req, res, rest) {
    handleHttp(req, res, rest).catch((err) => {
      const status = Number.isInteger(err?.status) ? err.status : 500;
      if (!res.headersSent) sendJson(res, status, { error: err?.message || "server error" });
    });
  },
  upgrade(req, socket, head, rest) {
    const clean = rest.split("?")[0].replace(/^\/+|\/+$/g, "");
    const m = /^(?:r\/([a-z]{2,8})\/)?rooms\/(party|match)\/([^/]+)$/.exec(clean);
    if (!m) return socket.destroy();
    const region = m[1] || DEFAULT_REGION;
    const kind = m[2];
    const roomKey = decodeURIComponent(m[3]);
    const ip = clientIp(req);
    const release = acceptConnection(ip);
    if (!release) {
      socket.end("HTTP/1.1 429 Too Many Requests\r\nConnection: close\r\n\r\n");
      return;
    }
    connections++;
    socket.once("close", () => {
      connections--;
      release();
    });
    wss.handleUpgrade(req, socket, head, (ws) => handleRoomSocket(ws, kind, roomKey, region, ip));
  },
  stats() {
    let queued = 0;
    for (const t of tickets.values()) {
      if (t.status === "queued" && !t.fallback) queued++;
    }
    return {
      connections,
      parties: parties.size,
      matches: matches.size,
      queued,
    };
  },
};
