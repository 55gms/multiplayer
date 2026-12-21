// 55GMS accounts for 8 Ball Pool. The page gets a game token from 55GMS
// (/api/pool/token) and sends it in its first message; 55GMS, on the same box,
// says whose it is (/internal/verify). When a game with an account in it ends,
// this server reports what happened (/internal/result) and 55GMS decides the
// coins, the ladder and the achievements: nothing here pays anyone.
import { callGms, gmsEnabled } from "../../src/gms.js";
import { log } from "../../src/log.js";

export const accountsEnabled = gmsEnabled;

const VERIFY_MS = 3000;
const RESULT_MS = 8000;
// A result that fails is sent again after these waits, then given up (and logged).
const RESULT_RETRY_MS = [1000, 3000, 10_000, 30_000, 60_000];
const SLOTS = ["cue", "felt", "balls", "cat", "title"];

const call = (path, body, timeout) => callGms(`/api/pool/internal/${path}`, body, timeout);
const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms).unref?.());
const error = (err) => String(err?.message || err);
const strings = (value) => (Array.isArray(value) ? value.filter((v) => typeof v === "string").map((v) => v.slice(0, 40)) : []);

// What the other players are shown of an account: its equipped items by slot.
function looks(equipped) {
  const source = equipped && typeof equipped === "object" ? equipped : {};
  return Object.fromEntries(SLOTS.map((slot) => [slot, typeof source[slot] === "string" ? source[slot].slice(0, 40) : null]));
}

// The parts of /internal/verify's profile the tables use.
function account(body) {
  if (typeof body?.uuid !== "string" || !body.uuid) return null;
  return {
    uuid: body.uuid,
    handle: String(body.handle || "").slice(0, 16),
    open: strings(body.open),
    looks: looks(body.equipped),
  };
}

// { account } for a game token, { invalid: true } when 55GMS does not know it
// (expired, signed out), or null when that cannot be told: accounts are off on
// this server (no shared secret) or 55GMS did not answer.
export async function verifyToken(token) {
  if (!accountsEnabled) return null;
  if (typeof token !== "string" || !token || token.length > 1000) return { invalid: true };
  try {
    const { status, body } = await call("verify", { token }, VERIFY_MS);
    if (status === 200 && account(body)) return { account: account(body) };
    if (status === 404) return { invalid: true };
    log("pool_verify_failed", { status });
    return null;
  } catch (err) {
    log("pool_verify_failed", { error: error(err) });
    return null;
  }
}

// Reports one finished game for one account:
// { uuid, source, kind, rival?, won, opponentAccount, events, runOut, streak }.
// 55GMS applies each source once, so sending it again is safe. Resolves to
// 55GMS's answer { coins, paid, beaten, open, newRival, achievements, profile },
// or null if it never took it. A refusal (409 locked, any other 4xx but 403
// and 429) is final; everything else is retried with growing waits. Either
// way the whole request is logged, so a lost result can be put right by hand.
export async function reportResult(body) {
  if (!accountsEnabled) return null;
  for (let attempt = 0; ; attempt++) {
    let reason;
    try {
      const { status, body: answer } = await call("result", body, RESULT_MS);
      if (status === 200) return answer;
      reason = `HTTP ${status}`;
      if (status >= 400 && status < 500 && status !== 403 && status !== 429) {
        log("pool_result_refused", { ...body, status, error: String(answer?.error || "") });
        return null;
      }
    } catch (err) {
      reason = error(err);
    }
    if (attempt >= RESULT_RETRY_MS.length) {
      log("pool_result_dropped", { ...body, error: reason });
      return null;
    }
    log("pool_result_failed", { source: body.source, uuid: body.uuid, error: reason, retryMs: RESULT_RETRY_MS[attempt] });
    await wait(RESULT_RETRY_MS[attempt]);
  }
}
