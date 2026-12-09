// Name server: one region, whose master server is this process.
import { randomUUID, randomBytes, createHmac, timingSafeEqual } from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { Op, Param, Err } from "../../src/photon/codes.js";
import { StringArray } from "../../src/photon/protocol18.js";
import { address } from "./address.js";
import { connected } from "./presence.js";
import { playerName } from "./names.js";
import { log } from "../../src/log.js";
import { verifyToken } from "./accounts.js";

export const REGION = "eu";
const TOKEN_MS = 12 * 60 * 60 * 1000;

// Tokens are signed, not stored: "<userId b64url>.<expiry>[.446].<hmac>". They
// carry a player's user id from the name server to the master and game
// servers (clients send the token back, not always the id), and they keep
// working across restarts because the secret is kept on disk.
function loadSecret() {
  if (process.env.MP_TOKEN_SECRET) return Buffer.from(process.env.MP_TOKEN_SECRET);
  const file = path.resolve(process.env.MP_SECRET_FILE || ".token-secret");
  try {
    const existing = fs.readFileSync(file);
    if (existing.length >= 32) return existing;
  } catch {}
  const secret = randomBytes(32);
  try {
    fs.writeFileSync(file, secret, { mode: 0o600 });
  } catch (err) {
    log("token_secret_not_saved", { error: String(err.message || err) });
  }
  return secret;
}
const SECRET = loadSecret();

function sign(payload) {
  return createHmac("sha256", SECRET).update(payload).digest("base64url");
}

function makeToken(userId, build = BUILD_3800) {
  const payload = `${Buffer.from(userId).toString("base64url")}.${Date.now() + TOKEN_MS}${build === BUILD_446 ? ".446" : ""}`;
  return `${payload}.${sign(payload)}`;
}

// { userId, build } of a token, or null.
function readToken(token) {
  if (typeof token !== "string" || token.length > 300) return null;
  const parts = token.split(".");
  if (parts.length !== 3 && !(parts.length === 4 && parts[2] === "446")) return null;
  const payload = parts.slice(0, -1).join(".");
  const want = Buffer.from(sign(payload));
  const got = Buffer.from(parts.at(-1));
  if (want.length !== got.length || !timingSafeEqual(want, got)) return null;
  if (!(Number(parts[1]) > Date.now())) return null;
  return {
    userId: Buffer.from(parts[0], "base64url").toString(),
    build: parts.length === 4 ? BUILD_446 : BUILD_3800,
  };
}

// The game build a client is: 4.46 sends AppVersion "0.287_2.42" (and its
// chat "0.287"), 3.800 anything else. Rooms are kept apart by build, and the
// referee reads each build's own RPC list (referee.js).
export const BUILD_3800 = "3.800";
export const BUILD_446 = "4.46";
export function buildOf(appVersion) {
  return typeof appVersion === "string" && appVersion.startsWith("0.287") ? BUILD_446 : BUILD_3800;
}

// Authenticate is answered the same way on every role: who you are, and a
// token. Any AppId and version is accepted. Once per connection.
//
// A connection with ?gms=<55GMS game token> is that account's (accounts.js):
// its user id is "gms:<uuid>" and its name the handle. Nobody else can take
// a "gms:" user id, whatever they ask for.
export function authenticate(peer, opCode, params, role) {
  if (peer.state.authenticated || peer.state.authenticating) {
    return peer.respond(opCode, Err.OperationNotAllowedInCurrentState, new Map(), "Already authenticated");
  }
  peer.state.authenticating = true;
  const gms = peer.query.get("gms");
  const lookup = gms ? verifyToken(gms) : Promise.resolve(null);
  lookup.then((account) => {
    peer.state.authenticating = false;
    if (peer.closed) return;
    finishAuthenticate(peer, opCode, params, role, account);
  });
}

// 4.46's Photon Chat (friends' presence and invites, chat.js) asks the same
// name server with its own AppId and is sent to /chat. A chat user id is the
// plain 55GMS uuid, the id the game's friend list holds; it is only ever
// taken from a verified account or a chat token, never from what the client
// asks for. Guests get a throwaway id and no friends.
export const CHAT_APP_ID = "a91bc262-1acd-4909-9b09-03afb98ee202";
const reserved = (id) => id.startsWith("gms:") || id.startsWith("chat:");

function finishChat(peer, opCode, role, account, token) {
  let userId;
  if (account) userId = account.uuid;
  // Only a chat token (4.46-marked) names a chat user: an older token for a
  // "chat:" id asked for before such ids were reserved does not.
  else if (token?.build === BUILD_446 && token.userId.startsWith("chat:")) userId = token.userId.slice(5);
  else userId = `guest:${randomUUID()}`;
  peer.state.userId = userId;
  peer.state.account = account || (token && !userId.startsWith("guest:") ? { uuid: userId } : null);
  peer.state.authenticated = true;
  const out = new Map([
    [Param.UserId, userId],
    [Param.Secret, makeToken(`chat:${userId}`, BUILD_446)],
  ]);
  if (role === "ns") out.set(Param.Address, address(peer, "chat"));
  peer.respond(opCode, Err.Ok, out);
}

function finishAuthenticate(peer, opCode, params, role, account) {
  const token = readToken(params.get(Param.Token));
  if (role === "chat" || params.get(Param.ApplicationId) === CHAT_APP_ID) return finishChat(peer, opCode, role, account, token);
  const known = token?.userId;
  const asked = params.get(Param.UserId);
  // The name server and master are told the AppVersion; the game server
  // only gets the token.
  const version = params.get(Param.AppVersion);
  peer.state.build = typeof version === "string" ? buildOf(version) : token?.build || BUILD_3800;
  let userId;
  if (account) userId = `gms:${account.uuid}`;
  else if (known && !reserved(known)) userId = known;
  else if (typeof asked === "string" && asked && !reserved(asked)) userId = asked.slice(0, 64);
  else userId = randomUUID();
  peer.state.userId = userId;
  peer.state.account = account;
  peer.state.name = account ? playerName(account.handle) : playerName(peer.query.get("name"));
  peer.state.authenticated = true;
  if (role !== "ns") connected(peer);
  const out = new Map([
    [Param.UserId, userId],
    [Param.Secret, makeToken(userId, peer.state.build)],
  ]);
  // PUN takes the player's name from the name server's and master's answer.
  if (role !== "game" && peer.state.name) out.set(Param.Nickname, peer.state.name);
  if (role === "ns") {
    out.set(Param.Address, address(peer, "master"));
    out.set(Param.Cluster, "default");
  }
  peer.respond(opCode, Err.Ok, out);
}

export function nameServerOp(peer, opCode, params) {
  switch (opCode) {
    case Op.GetRegions:
      peer.respond(
        opCode,
        Err.Ok,
        new Map([
          [Param.Region, StringArray.from([REGION])],
          [Param.Address, StringArray.from([address(peer, "master")])],
        ]),
      );
      return;
    case Op.Authenticate:
    case Op.AuthenticateOnce:
      return authenticate(peer, opCode, params, "ns");
    default:
      return false;
  }
}
