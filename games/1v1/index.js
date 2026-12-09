// 1v1.lol (JustPlay.LOL, build 3.800, PUN 2): Photon name, master and game
// servers at /api/mp/1v1/{ns,master,game}, 4.46's Photon Chat at
// /api/mp/1v1/chat (friends, chat.js), and /api/mp/1v1/remote, the relay
// to another server's game server (remote.js).
import { photonUpgrade, traffic } from "../../src/photon/peer.js";
import { Err } from "../../src/photon/codes.js";
import { Hashtable, Raw, Typed, num } from "../../src/photon/protocol18.js";
import { log } from "../../src/log.js";
import { nameServerOp } from "./nameserver.js";
import { masterOp } from "./master.js";
import { gameOp } from "./game.js";
import { chatOp } from "./chat.js";
import { registry } from "./rooms.js";
import { paramSummary } from "./master.js";
import { queueSize } from "./accounts.js";
import { remoteGameUpgrade, remoteStats } from "./remote.js";

const DEBUG = process.env.MP_DEBUG === "1";
// Every RPC (event 200) with its arguments in full, for recording what a
// build sends (docs/1v1-match-events.md). Off in production.
const DEBUG_RPC = process.env.MP_DEBUG_RPC === "1";

function deep(v) {
  if (v instanceof Hashtable) {
    const out = {};
    for (const [k, x] of v) out[k instanceof Typed ? `${k.type}:${k.v}` : String(k)] = deep(x);
    return out;
  }
  if (v instanceof Typed) return typeof v.v === "bigint" ? String(v.v) : v.v;
  if (v instanceof Raw) return `raw:${Buffer.from(v.bytes).toString("hex")}`;
  if (v instanceof Uint8Array) return `bytes:${Buffer.from(v).toString("hex")}`;
  if (Array.isArray(v)) return v.map(deep);
  if (v && typeof v === "object") return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, deep(x)]));
  return typeof v === "bigint" ? String(v) : v;
}

const roles = {
  ns: nameServerOp,
  master: masterOp,
  game: gameOp,
  chat: chatOp,
};

function attach(role, handle) {
  return photonUpgrade((peer) => {
    peer.state.role = role;
    peer.on("op", (opCode, params, rawParams, buf) => {
      if (DEBUG && !(role === "game" && opCode === 253 && [201, 206].includes(params.get(244)?.v ?? params.get(244)))) {
        log("op", { role, peer: peer.id, actor: peer.state.actor?.actorNr, op: opCode, params: paramSummary(params) });
      }
      if (DEBUG_RPC && role === "game" && opCode === 253 && num(params.get(244)) === 200) {
        log("rpc", { actor: peer.state.actor?.actorNr, data: deep(params.get(245)) });
      }
      try {
        if (handle(peer, opCode, params, rawParams, buf) === false) {
          log("unknown_op", { role, op: opCode, params: [...params.keys()] });
          peer.respond(opCode, Err.InvalidOperation, new Map(), `Operation ${opCode} not supported`);
        }
      } catch (err) {
        log("op_error", { role, op: opCode, error: String(err.stack || err) });
        peer.respond(opCode, Err.InternalServerError);
      }
    });
  });
}

const upgrades = Object.fromEntries(Object.entries(roles).map(([role, handle]) => [role, attach(role, handle)]));

export default {
  name: "1v1",
  upgrade(req, socket, head, rest) {
    const role = rest.split("/")[0];
    if (role === "remote") return remoteGameUpgrade(req, socket, head);
    const upgrade = Object.hasOwn(upgrades, role) ? upgrades[role] : null;
    if (!upgrade) return socket.destroy();
    upgrade(req, socket, head);
  },
  // Stand-ins for the game's dead Firebase functions that it cannot do
  // without. userSettings/time drives the daily mode rotation; the original
  // answered with the date as a JSON string.
  http(req, res, rest) {
    // Region ping (PUN on WebGL times an HTTP GET to the region's host):
    // an empty 200 is a successful ping.
    if (rest === "ping") {
      res.writeHead(200, { "content-type": "text/plain", "access-control-allow-origin": "*", "cache-control": "no-store" });
      return res.end();
    }
    if (rest === "time" && (req.method === "GET" || req.method === "POST" || req.method === "OPTIONS")) {
      res.writeHead(200, {
        "content-type": "application/json; charset=utf-8",
        "access-control-allow-origin": "*",
        "access-control-allow-headers": "*",
        "cache-control": "no-store",
      });
      return res.end(req.method === "OPTIONS" ? "" : JSON.stringify(new Date().toUTCString()));
    }
    res.writeHead(404, { "content-type": "application/json" });
    res.end('{"error":"not found"}');
  },
  stats() {
    return { peers: traffic.peers, rooms: registry.count(), players: registry.players(), bytesIn: traffic.bytesIn, bytesOut: traffic.bytesOut, resultsQueued: queueSize(), remote: { ...remoteStats } };
  },
};
