// The queue on another 1v1.lol server. A casual search that finds no room
// here is sent to another public Photon server for the game (by default
// 1v1.lol Reloaded's, wss://ws.onecloudcdn.site/ns), so a lone 55GMS player
// still finds an opponent:
//
// - master: this connection logs in to the other name server and master
//   (Authenticate with REMOTE.name as the nickname, the name that server
//   lists us under), then passes the player's master operations through
//   unchanged. The game server address in its answers becomes
//   /api/mp/1v1/remote?ticket=…, on this host.
// - game: /api/mp/1v1/remote relays the player's game server connection to
//   that address frame for frame. Only the first Authenticate is rewritten,
//   to carry the other server's token and user id instead of ours.
// - names: there, our player is called REMOTE.name ("55gms.com"); here, every
//   other player in the room gets a random name from opponent-names.txt (the
//   same one for the whole connection), and the
//   player keeps their own name on their own screen.
//
// Build 4.46 goes to Reloaded's own 4.46 server instead (TARGETS below);
// each build only ever meets its own build there too.
//
// Connections say they come from https://55gms.com. Since about December
// 2026 both Reloaded servers ignore logins from origins other than their
// own, so the login times out (LOGIN_TIMEOUT_MS) and the player searches
// here; that is left as it is unless Reloaded lets 55GMS in.
//
// Ranked stays here (accounts only, results kept by 55GMS). Casual 1v1
// matches played there are refereed from what the relay passes through
// (remote-referee.js), so a signed-in player still gets XP, stats and battle
// pass progress for them; they are never rated.
import { randomBytes, randomInt, createHmac } from "node:crypto";
import fs from "node:fs";
import WebSocket, { WebSocketServer } from "ws";
import { Reader, Writer, Hashtable, byte } from "../../src/photon/protocol18.js";
import { MsgType, Op, Param, Err, Ev, ActorProp } from "../../src/photon/codes.js";
import { acceptConnection, clientIp, rateLimiter, MAX_MESSAGE_BYTES } from "../../src/limits.js";
import { address } from "./address.js";
import { log } from "../../src/log.js";
import { remoteReferee } from "./remote-referee.js";
import { BUILD_446 } from "./nameserver.js";

const MAGIC = 0xf3;
const SUBPROTOCOL = "GpBinaryV18";
const APP_ID = "82620531-8737-4824-8fd2-a4d29e2417d8";
const APP_VERSION = "3.800";

function remoteUrl(name, fallback) {
  const value = process.env[name] ?? fallback;
  if (!value || value === "off") return null;
  try {
    const u = new URL(value);
    return u.protocol === "wss:" || u.protocol === "ws:" ? u : null;
  } catch {
    return null;
  }
}

const URL_ = remoteUrl("MP_1V1_REMOTE_URL", "wss://ws.onecloudcdn.site/ns");
export const REMOTE = {
  enabled: Boolean(URL_),
  url: URL_?.toString() || null,
  host: URL_?.host || null,
  name: (process.env.MP_1V1_REMOTE_NAME || "55gms.com").slice(0, 32),
  region: process.env.MP_1V1_REMOTE_REGION || "us",
};

// Build 4.46 goes to 1v1.lol Reloaded's own server, which serves that build
// (its rooms are split by AppVersion, so only a 4.46 player meets theirs).
// Its name server wants the build and an anonymous player id in the URL;
// its master and game servers are on a second host.
const URL_446 = remoteUrl("MP_1V1_REMOTE_446_URL", "wss://1v1lolreloaded.com/ws/ns");
const TARGETS = {
  "3.800": REMOTE.enabled ? { url: REMOTE.url, hosts: new Set([REMOTE.host]), appId: null } : null,
  [BUILD_446]: URL_446
    ? {
        url: URL_446.toString(),
        hosts: new Set([URL_446.host, ...(process.env.MP_1V1_REMOTE_446_HOSTS ?? "ws.1v1lolreloaded.com").split(",").filter(Boolean)]),
        appId: "748df142-c087-424c-b6ca-b57f4b0db24d",
      }
    : null,
};

// Whether a player of this build can be sent to another server.
export function remoteEnabled(build) {
  return Boolean(TARGETS[build] || (!build && TARGETS["3.800"]));
}

function targetOf(build) {
  return TARGETS[build] || (!build ? TARGETS["3.800"] : null);
}

// The anonymous id Reloaded's name server asks for: stable for a player
// while this process runs, and never their 55GMS id.
const GAID_KEY = randomBytes(32);
function gaidOf(peer) {
  const id = String(peer.state.userId || peer.id);
  return `fbanon:${createHmac("sha256", GAID_KEY).update(id).digest("base64url").slice(0, 28)}`;
}

const CONNECT_TIMEOUT_MS = 10_000;
// How long a login waits for its answer. Logins that work answer within
// about 4 s; the other server sometimes never answers, and the player waits
// this long before searching here instead.
const LOGIN_TIMEOUT_MS = 5_000;
const PING_MS = 5_000;
const HEARTBEAT_MS = 20_000;
const MAX_BUFFERED = 1024 * 1024;
const MAX_PENDING = 64;
const TICKET_MS = 2 * 60_000;
const MAX_TICKETS = 5000;

export const remoteStats = { masters: 0, games: 0 };

// The other server only ever hands out addresses on its own hosts; anything
// else is refused, so this never dials somewhere a client picked.
function allowed(addr, hosts) {
  try {
    const u = new URL(addr);
    return (u.protocol === "wss:" || u.protocol === "ws:") && hosts.has(u.host);
  } catch {
    return false;
  }
}

function connect(url) {
  return new WebSocket(url, [SUBPROTOCOL], {
    origin: "https://55gms.com",
    maxPayload: MAX_MESSAGE_BYTES,
    perMessageDeflate: false,
    handshakeTimeout: CONNECT_TIMEOUT_MS,
  });
}

function opBytes(opCode, params, raw = null) {
  return new Writer().byte(MAGIC).byte(MsgType.Operation).byte(opCode).params(params, raw).finish();
}

// One operation response's parts, or null for any other message.
function readResponse(buf) {
  if (buf.length < 6 || buf[0] !== MAGIC || buf[1] !== MsgType.OperationResponse) return null;
  const r = new Reader(buf, 5);
  const debug = r.value();
  const start = r.pos;
  const params = r.params();
  const raw = new Reader(buf, start).rawParams();
  return { opCode: buf[2], rc: buf.readInt16LE(3), debug, params, raw };
}

function toBuffer(data) {
  return data instanceof Buffer ? data : Buffer.concat(Array.isArray(data) ? data : [Buffer.from(data)]);
}

// Sends one operation on a fresh socket and resolves with its response.
function ask(ws, opCode, params) {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => done(new Error(`no answer to op ${opCode}`)), LOGIN_TIMEOUT_MS);
    function done(err, value) {
      clearTimeout(timer);
      ws.off("message", onMessage);
      ws.off("close", onClose);
      ws.off("error", onClose);
      err ? reject(err) : resolve(value);
    }
    function onMessage(data) {
      const res = readResponse(toBuffer(data));
      if (res && res.opCode === opCode) done(null, res);
    }
    function onClose(err) {
      done(err instanceof Error ? err : new Error("closed"));
    }
    ws.on("message", onMessage);
    ws.once("close", onClose);
    ws.once("error", onClose);
    const send = () => ws.send(opBytes(opCode, params));
    if (ws.readyState === WebSocket.OPEN) send();
    else ws.once("open", send);
  });
}

// --- tickets: a game server address and the login it needs --------------

const tickets = new Map(); // id -> { address, hosts, build, token, userId, account, at }

function issueTicket(entry) {
  const now = Date.now();
  for (const [id, t] of tickets) if (now - t.at > TICKET_MS || tickets.size >= MAX_TICKETS) tickets.delete(id);
  const id = randomBytes(18).toString("base64url");
  tickets.set(id, { ...entry, at: now });
  return id;
}

function ticket(id) {
  const t = typeof id === "string" ? tickets.get(id) : null;
  if (!t || Date.now() - t.at > TICKET_MS) return null;
  return t;
}

// --- master ---------------------------------------------------------------

// Logs in to the other server's name server and master for this player.
// Resolves with { send(buf), close() }; the master's messages go to the
// player from then on. Rejects if either login fails.
export async function openRemoteMaster(peer) {
  const build = peer.state.build;
  const target = targetOf(build);
  if (!target) throw new Error("no remote server for this build");
  const appId = target.appId || (typeof peer.state.appId === "string" ? peer.state.appId : APP_ID);
  const appVersion = typeof peer.state.appVersion === "string" ? peer.state.appVersion : APP_VERSION;
  const login = new Map([
    [Param.ApplicationId, appId],
    [Param.AppVersion, appVersion],
    [Param.Nickname, REMOTE.name],
  ]);

  const nsUrl = new URL(target.url);
  if (build === BUILD_446) {
    nsUrl.searchParams.set("bv", BUILD_446);
    nsUrl.searchParams.set("gaid", gaidOf(peer));
  }
  const ns = connect(nsUrl.toString());
  ns.on("error", () => {});
  let auth;
  try {
    auth = await ask(ns, Op.Authenticate, new Map([...login, [Param.Region, REMOTE.region]]));
  } finally {
    ns.terminate();
  }
  const masterAddress = auth.params.get(Param.Address);
  if (auth.rc !== Err.Ok || !allowed(masterAddress, target.hosts)) throw new Error(`name server refused (${auth.rc} ${auth.debug || ""})`);

  const master = connect(masterAddress);
  master.on("error", () => {});
  let session;
  try {
    session = await ask(master, Op.Authenticate, new Map([...login, [Param.Token, auth.params.get(Param.Token)]]));
  } catch (err) {
    master.terminate();
    throw err;
  }
  if (session.rc !== Err.Ok || peer.closed) {
    master.terminate();
    throw new Error(`master refused (${session.rc} ${session.debug || ""})`);
  }

  const state = {
    token: session.params.get(Param.Token) ?? auth.params.get(Param.Token),
    userId: session.params.get(Param.UserId) ?? auth.params.get(Param.UserId),
  };
  remoteStats.masters++;
  log("remote_master", { peer: peer.id, master: masterAddress });

  const ping = setInterval(() => {
    if (master.readyState !== WebSocket.OPEN) return;
    const w = new Writer(32).byte(MAGIC).byte(MsgType.InternalOperationRequest).byte(Op.Ping);
    master.send(w.params(new Map([[1, Date.now() % 2 ** 31 | 0]])).finish());
  }, PING_MS);

  let closed = false;
  function close() {
    if (closed) return;
    closed = true;
    clearInterval(ping);
    remoteStats.masters--;
    if (master.readyState === WebSocket.OPEN || master.readyState === WebSocket.CONNECTING) master.close();
    if (!peer.closed) peer.close();
  }

  master.on("message", (data) => {
    const buf = toBuffer(data);
    if (buf.length < 2 || buf[0] !== MAGIC) return;
    const type = buf[1];
    if (type === MsgType.Event) return peer.sendBytes(buf);
    if (type === MsgType.DisconnectReason) return close();
    if (type !== MsgType.OperationResponse) return; // init and ping answers are ours
    const res = readResponse(buf);
    if (!res) return;
    if (typeof res.params.get(Param.Token) === "string") state.token = res.params.get(Param.Token);
    const gameAddress = res.params.get(Param.Address);
    if (res.rc !== Err.Ok || typeof gameAddress !== "string") return peer.sendBytes(buf);
    if (!allowed(gameAddress, target.hosts)) {
      log("remote_bad_address", { peer: peer.id, op: res.opCode });
      return peer.respond(res.opCode, Err.InternalServerError);
    }
    const id = issueTicket({ address: gameAddress, hosts: target.hosts, build, token: state.token, userId: state.userId, account: peer.state.account || null });
    res.raw.delete(Param.Address);
    log("remote_room", { peer: peer.id, op: res.opCode, room: res.params.get(Param.RoomName) });
    peer.respond(res.opCode, res.rc, new Map([[Param.Address, `${address(peer, "remote")}?ticket=${id}`]]), res.debug, res.raw);
  });
  master.on("close", close);
  peer.once("close", close);

  return {
    send(buf) {
      if (master.readyState !== WebSocket.OPEN) return;
      if (master.bufferedAmount > MAX_BUFFERED) return close();
      master.send(buf);
    },
    close,
  };
}

// --- game server relay ----------------------------------------------------

// --- names ----------------------------------------------------------------

const NAME_KEY = byte(ActorProp.PlayerName);

// Names for the other server's players, from opponent-names.txt.
const OPPONENT_NAMES = (() => {
  try {
    const list = fs
      .readFileSync(new URL("./opponent-names.txt", import.meta.url), "utf8")
      .split("\n")
      .map((line) => line.trim())
      .filter((line) => line && !line.startsWith("#"))
      .map((line) => line.slice(0, 16));
    if (list.length) return list;
  } catch (err) {
    log("opponent_names_missing", { error: String(err.message || err) });
  }
  return ["Player"];
})();

// One name per other player for the whole connection, none used twice while
// the list lasts.
function opponentName(names, actorNr) {
  let name = names.opponents.get(actorNr);
  if (name) return name;
  const used = new Set(names.opponents.values());
  const free = OPPONENT_NAMES.filter((n) => !used.has(n));
  const pool = free.length ? free : OPPONENT_NAMES;
  name = pool[randomInt(pool.length)];
  names.opponents.set(actorNr, name);
  return name;
}

// A copy of a player's properties with the name set to `name`; null when
// they carry no name.
function renamed(props, name) {
  if (typeof name !== "string" || !(props instanceof Hashtable) || !props.has(NAME_KEY)) return null;
  const out = new Hashtable([...props]);
  out.set(NAME_KEY, name);
  return out;
}

// Re-encodes one message with some parameters replaced, the rest as they came.
function rebuild(buf, type, code, start, replaced, head = null) {
  const raw = new Reader(buf, start).rawParams();
  for (const k of replaced.keys()) raw.delete(k);
  const w = new Writer(buf.length + 64).byte(MAGIC).byte(type).byte(code);
  if (head) head(w);
  return Buffer.from(w.params(replaced, raw).finish());
}

// The player's own name on the way out: REMOTE.name. Joining or creating
// the room carries it, and so does setting it later. Remembers their own
// name so it can be put back on the way in.
function nameOut(buf, names) {
  if (buf.length < 4 || buf[1] !== MsgType.Operation) return buf;
  const op = buf[2];
  if (op !== Op.JoinGame && op !== Op.CreateGame && op !== Op.SetProperties) return buf;
  const params = new Reader(buf, 3).params();
  const key = op === Op.SetProperties ? Param.Properties : Param.PlayerProperties;
  if (op === Op.SetProperties && !params.get(Param.ActorNr)) return buf; // room properties
  const props = params.get(key);
  const own = props instanceof Hashtable ? props.get(NAME_KEY) : null;
  if (typeof own === "string") names.own = own;
  const out = renamed(props, REMOTE.name);
  return out ? rebuild(buf, MsgType.Operation, op, 3, new Map([[key, out]])) : buf;
}

// Names on the way in: the player's own back to theirs, everyone else's a random one.
function nameIn(buf, names) {
  if (buf.length < 4) return buf;
  const type = buf[1];
  const nameFor = (actorNr) => (actorNr === names.actorNr ? names.own : opponentName(names, actorNr));
  if (type === MsgType.OperationResponse && (buf[2] === Op.JoinGame || buf[2] === Op.CreateGame || buf[2] === Op.JoinRandomGame)) {
    const r = new Reader(buf, 5);
    const debug = r.value();
    const start = r.pos;
    const params = new Reader(buf, start).params();
    if (typeof params.get(Param.ActorNr) === "number") names.actorNr = params.get(Param.ActorNr);
    const actors = params.get(Param.PlayerProperties);
    if (!(actors instanceof Hashtable)) return buf;
    const out = new Hashtable();
    for (const [nr, props] of actors) out.set(nr, renamed(props, nameFor(typeof nr === "number" ? nr : nr?.v)) || props);
    const rc = buf.readInt16LE(3);
    return rebuild(buf, type, buf[2], start, new Map([[Param.PlayerProperties, out]]), (w) => w.short(rc).value(debug));
  }
  if (type !== MsgType.Event) return buf;
  const code = buf[2];
  if (code !== Ev.Join && code !== Ev.PropertiesChanged) return buf;
  const params = new Reader(buf, 3).params();
  const key = code === Ev.Join ? Param.PlayerProperties : Param.Properties;
  const actorNr = code === Ev.Join ? params.get(Param.ActorNr) : params.get(Param.TargetActorNr);
  if (typeof actorNr !== "number" || actorNr === 0) return buf;
  const out = renamed(params.get(key), nameFor(actorNr));
  return out ? rebuild(buf, MsgType.Event, code, 3, new Map([[key, out]])) : buf;
}

function rename(fn, buf, names) {
  try {
    return fn(buf, names);
  } catch (err) {
    log("remote_rename_error", { error: String(err.message || err) });
    return buf;
  }
}

// The player's first Authenticate, with the other server's login in place of ours.
function rewriteAuth(buf, t) {
  if (buf.length < 4 || buf[0] !== MAGIC || buf[1] !== MsgType.Operation) return null;
  const opCode = buf[2];
  if (opCode !== Op.Authenticate && opCode !== Op.AuthenticateOnce) return null;
  const raw = new Reader(buf, 3).rawParams();
  raw.delete(Param.Token);
  raw.delete(Param.UserId);
  const params = new Map([[Param.Token, t.token]]);
  if (typeof t.userId === "string") params.set(Param.UserId, t.userId);
  return Buffer.from(opBytes(opCode, params, raw));
}

const relays = new Set();

function relay(client, t, ip) {
  const limiter = rateLimiter();
  const pending = [];
  let alive = true;
  let done = false;
  let authed = false;
  const names = { own: null, actorNr: null, opponents: new Map() };
  const watch = remoteReferee(t.account, t.build);
  const upstream = connect(t.address);
  remoteStats.games++;

  const entry = {
    heartbeat() {
      if (!alive) return end();
      alive = false;
      client.ping();
    },
  };
  relays.add(entry);

  function end() {
    if (done) return;
    done = true;
    watch?.end();
    relays.delete(entry);
    remoteStats.games--;
    for (const ws of [client, upstream]) {
      if (ws.readyState === WebSocket.OPEN) ws.close();
      else if (ws.readyState === WebSocket.CONNECTING) ws.terminate();
    }
  }

  function forward(to, data) {
    if (to.readyState !== WebSocket.OPEN) return;
    if (to.bufferedAmount > MAX_BUFFERED) return end();
    to.send(data, { binary: true });
  }

  function fromClient(data) {
    let buf = toBuffer(data);
    if (!authed) {
      const rewritten = rewriteAuth(buf, t);
      if (rewritten) {
        authed = true;
        buf = rewritten;
      }
    }
    watch?.out(buf);
    forward(upstream, rename(nameOut, buf, names));
  }

  client.on("pong", () => (alive = true));
  client.on("message", (data) => {
    if (!limiter.allow()) {
      log("rate_close", { game: "1v1-remote", ip });
      return end();
    }
    if (upstream.readyState === WebSocket.OPEN) return fromClient(data);
    if (pending.length >= MAX_PENDING) return end();
    pending.push(data);
  });
  client.on("close", end);
  client.on("error", end);

  upstream.on("open", () => {
    for (const data of pending.splice(0)) fromClient(data);
  });
  upstream.on("message", (data) => {
    const buf = toBuffer(data);
    watch?.in(buf);
    forward(client, rename(nameIn, buf, names));
  });
  upstream.on("unexpected-response", (_, res) => {
    log("remote_refused", { status: res.statusCode });
    end();
  });
  upstream.on("close", end);
  upstream.on("error", (err) => {
    log("remote_error", { error: String(err.message || err) });
    end();
  });
}

const wss = new WebSocketServer({
  noServer: true,
  maxPayload: MAX_MESSAGE_BYTES,
  perMessageDeflate: false,
  handleProtocols: (protocols) => (protocols.has(SUBPROTOCOL) ? SUBPROTOCOL : false),
});

setInterval(() => {
  for (const r of relays) r.heartbeat();
}, HEARTBEAT_MS).unref();

export function remoteGameUpgrade(req, socket, head) {
  const t = ticket(new URL(req.url || "/", "http://x").searchParams.get("ticket"));
  if (!t || !allowed(t.address, t.hosts)) return socket.destroy();
  const ip = clientIp(req);
  const release = acceptConnection(ip);
  if (!release) {
    socket.write("HTTP/1.1 429 Too Many Requests\r\nConnection: close\r\n\r\n");
    return socket.destroy();
  }
  socket.once("close", release);
  wss.handleUpgrade(req, socket, head, (ws) => relay(ws, t, ip));
}
