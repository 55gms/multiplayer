// 55GMS accounts for Puffer Party. The party page gets a token from 55GMS
// (/api/krillion/party/token): an account's scoped token when the player is
// signed in, "guest" otherwise. 55GMS says whose an account token is, keeps
// ratings, and is told each rated game's places.
import { callGms, gmsEnabled } from "../../src/gms.js";
import { log } from "../../src/log.js";

const VERIFY_MS = 2000;
const CACHE_MS = 60 * 1000;
const QUEUE_MAX = 500;
export const GUEST_TOKEN = "guest";

export const accountsEnabled = gmsEnabled;

const call = (path, body, timeout) => callGms(`/api/krillion/internal/${path}`, body, timeout);
const cache = new Map(); // token -> { account, until }, oldest first
const CACHE_MAX = 10000;

function remember(token, account) {
  cache.delete(token);
  cache.set(token, { account, until: Date.now() + CACHE_MS });
  while (cache.size > CACHE_MAX) cache.delete(cache.keys().next().value);
}

// Expired entries go even when nobody asks for them again.
setInterval(() => {
  const now = Date.now();
  for (const [token, hit] of cache) if (hit.until <= now) cache.delete(token);
}, CACHE_MS).unref?.();

// { uuid, handle, rating } for an account token; null for a guest; undefined
// for a token 55GMS does not know (expired, or from another server), which
// the page answers by fetching a new one. 55GMS being unreachable makes
// everyone a guest rather than locking them out.
export async function identify(token) {
  if (typeof token !== "string" || !token || token === GUEST_TOKEN || token.length > 1000) return null;
  if (!accountsEnabled) return null;
  const hit = cache.get(token);
  if (hit && hit.until > Date.now()) return hit.account;
  try {
    const { status, body } = await call("verify", { token }, VERIFY_MS);
    if (status === 404) {
      remember(token, undefined);
      return undefined;
    }
    if (status !== 200 || typeof body.uuid !== "string") return null;
    const account = { uuid: body.uuid, handle: String(body.handle || "").slice(0, 16), rating: Number(body.rating) || 1200 };
    remember(token, account);
    return account;
  } catch (err) {
    log("krillion_verify_failed", { error: String(err.message || err) });
    return null;
  }
}

// The /rating panel: { rating, games, wins, peak, recent: [{ gameId, delta }] }.
export async function ratingOf(uuid) {
  if (!accountsEnabled) return null;
  try {
    const { status, body } = await call("rating", { uuid }, VERIFY_MS);
    return status === 200 && body && typeof body.rating === "number" ? body : null;
  } catch {
    return null;
  }
}

// Rated results wait here until 55GMS has them (it applies each gameId once).
// onApplied gets 55GMS's answer: { players: { uuid: { rating, delta } } }.
// Keep the current result outside the queue through both sending and backoff
// so new results can only evict work that has not been attempted.
const queue = [];
let sending = null;
let flushing = false;
let timer = null;
let backoff = 1000;

export function postGame(result, onApplied) {
  if (!accountsEnabled) return;
  if (queue.length + Number(sending !== null) >= QUEUE_MAX) {
    log("krillion_game_dropped", { gameId: queue.shift().result.gameId });
  }
  queue.push({ result, onApplied });
  flushSoon(0);
}

function flushSoon(delay) {
  if (timer || flushing) return;
  timer = setTimeout(flush, delay);
  timer.unref?.();
}

async function flush() {
  timer = null;
  if (flushing) return;
  flushing = true;
  try {
    while (sending || queue.length) {
      sending ??= queue.shift();
      const { result, onApplied } = sending;
      let response;
      try {
        response = await call("game", result, 10000);
        if (response.status >= 500 || response.status === 403) throw new Error(`HTTP ${response.status}`);
      } catch (err) {
        log("krillion_game_post_failed", { gameId: result.gameId, error: String(err.message || err), retryMs: backoff });
        break;
      }
      const { status, body } = response;
      sending = null;
      backoff = 1000;
      log("krillion_game_posted", { gameId: result.gameId, status });
      if (status === 200 && body?.players) {
        try {
          onApplied?.(body.players);
        } catch {}
      }
    }
  } finally {
    flushing = false;
    if (sending) {
      flushSoon(backoff);
      backoff = Math.min(backoff * 2, 60000);
    }
  }
}
