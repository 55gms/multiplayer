// Photon Chat for 1v1.lol 4.46, at /api/mp/1v1/chat: the part the game uses
// for friends. A player sets an online status, lists the friends it wants to
// hear about, and sends private messages: party invites, and the friend
// request, accept, reject and remove notices (the requests themselves go
// through 55GMS). Friends are 55GMS's (accounts.js friendsOf): a status
// reaches only accepted friends who asked for it, and a private message
// goes only to a friend or someone with a pending request either way, as
// 55GMS said within the last minute (so a reject or remove notice still
// arrives just after the request is gone). Public channels are not kept.
import { Err } from "../../src/photon/codes.js";
import { num } from "../../src/photon/protocol18.js";
import { authenticate } from "./nameserver.js";
import { friendsOf } from "./accounts.js";

const Op = { SendPrivate: 3, UpdateStatus: 5, AddFriends: 6, RemoveFriends: 7, Authenticate: 230 };
const P = { Message: 3, Sender: 5, MsgId: 8, Status: 10, Friends: 11, SkipMessage: 12, UserId: 225 };
const Ev = { PrivateMessage: 2, StatusUpdate: 4 };
const OFFLINE = 0;
const MAX_FRIENDS = 500;
const MAX_MESSAGE_BYTES = 4096;

const peersOf = new Map(); // uuid -> Set<peer> with a status set
const status = new Map(); // uuid -> { code, message (raw bytes or undefined) }
const watchers = new Set(); // peers that listed friends (peer.state.watching)
let nextMsgId = 1;

const uuidOf = (peer) => peer.state.account?.uuid || null;

function statusEvent(sender, s) {
  const params = new Map([
    [P.Sender, sender],
    [P.Status, s.code],
  ]);
  return [params, s.message ? new Map([[P.Message, s.message]]) : null];
}

// Everyone online who asked for `uuid`'s status and is its friend.
function tellWatchers(uuid) {
  const s = status.get(uuid) || { code: OFFLINE };
  const [params, raw] = statusEvent(uuid, s);
  for (const peer of watchers) if (peer.state.watching.has(uuid)) peer.event(Ev.StatusUpdate, params, raw);
}

function online(peer) {
  const uuid = uuidOf(peer);
  let set = peersOf.get(uuid);
  if (set?.has(peer)) return;
  if (!set) peersOf.set(uuid, (set = new Set()));
  set.add(peer);
  peer.once("close", () => {
    set.delete(peer);
    if (set.size || peersOf.get(uuid) !== set) return;
    peersOf.delete(uuid);
    status.delete(uuid);
    tellWatchers(uuid);
  });
}

function stringList(value) {
  return Array.isArray(value) ? value.filter((v) => typeof v === "string").slice(0, MAX_FRIENDS) : [];
}

async function addFriends(peer, opCode, params) {
  const uuid = uuidOf(peer);
  const asked = stringList(params.get(P.Friends));
  const { friends } = uuid ? await friendsOf(uuid, true) : { friends: new Set() };
  if (peer.closed) return;
  if (!peer.state.watching) {
    peer.state.watching = new Set();
    watchers.add(peer);
    peer.once("close", () => watchers.delete(peer));
  }
  const added = asked.filter((f) => friends.has(f) && !peer.state.watching.has(f));
  for (const f of added) peer.state.watching.add(f);
  peer.respond(opCode, Err.Ok);
  for (const f of added) {
    const s = status.get(f);
    if (s) peer.event(Ev.StatusUpdate, ...statusEvent(f, s));
  }
}

// The game's friend ID field drops dashes, so a typed friend's id can come
// without them (as 55GMS accepts it); they are put back.
function dashed(id) {
  const m = /^([0-9a-f]{8})([0-9a-f]{4})([0-9a-f]{4})([0-9a-f]{4})([0-9a-f]{12})$/i.exec(id);
  return m ? m.slice(1).join("-").toLowerCase() : id;
}

async function sendPrivate(peer, opCode, params, rawParams, buf) {
  const uuid = uuidOf(peer);
  const asked = params.get(P.UserId);
  const target = typeof asked === "string" ? dashed(asked) : null;
  const message = rawParams.get(P.Message);
  if (!uuid || typeof target !== "string" || !message || buf.length > MAX_MESSAGE_BYTES) {
    return peer.respond(opCode, Err.OperationNotAllowedInCurrentState, new Map(), "Not allowed");
  }
  let { related } = await friendsOf(uuid);
  if (!related.has(target)) ({ related } = await friendsOf(uuid, true));
  if (peer.closed) return;
  if (!related.has(target)) return peer.respond(opCode, Err.OperationNotAllowedInCurrentState, new Map(), "Not a friend");
  const msgId = nextMsgId++ % 0x7fffffff;
  peer.respond(opCode, Err.Ok, new Map([[P.MsgId, msgId]]));
  const out = new Map([
    [P.Sender, uuid],
    [P.UserId, target],
    [P.MsgId, msgId],
  ]);
  const raw = new Map([[P.Message, message]]);
  // The sender's own clients get it too, as Photon does (they show it in the
  // conversation with the target).
  for (const p of new Set([...(peersOf.get(target) || []), ...(peersOf.get(uuid) || [])])) p.event(Ev.PrivateMessage, out, raw);
}

export function chatOp(peer, opCode, params, rawParams, buf) {
  if (opCode === Op.Authenticate) return authenticate(peer, opCode, params, "chat");
  if (!peer.state.authenticated) {
    return peer.respond(opCode, Err.OperationNotAllowedInCurrentState, new Map(), "Not authenticated");
  }
  switch (opCode) {
    case Op.UpdateStatus: {
      const uuid = uuidOf(peer);
      if (!uuid) return peer.respond(opCode, Err.Ok);
      const code = num(params.get(P.Status));
      if (!Number.isInteger(code)) return peer.respond(opCode, Err.InvalidOperation, new Map(), "Bad status");
      const skip = params.get(P.SkipMessage) === true;
      const message = rawParams.get(P.Message);
      const before = status.get(uuid);
      status.set(uuid, { code, message: skip ? before?.message : message && buf.length <= MAX_MESSAGE_BYTES ? message : undefined });
      online(peer);
      peer.respond(opCode, Err.Ok);
      return tellWatchers(uuid);
    }
    case Op.AddFriends:
      addFriends(peer, opCode, params).catch(() => peer.respond(opCode, Err.InternalServerError));
      return;
    case Op.RemoveFriends:
      for (const f of stringList(params.get(P.Friends))) peer.state.watching?.delete(f);
      return peer.respond(opCode, Err.Ok);
    case Op.SendPrivate:
      sendPrivate(peer, opCode, params, rawParams, buf).catch(() => peer.respond(opCode, Err.InternalServerError));
      return;
    default:
      return false;
  }
}
