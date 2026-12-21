// 55GMS accounts for Last Stop Blackjack. The page gets a game token from
// 55GMS (/api/blackjack/token) and sends it in its first message; 55GMS, on
// the same box, says whose it is and keeps the chips. Every chip an account
// stakes is taken by 55GMS (/internal/bet) before the cards go out, and every
// payout is credited by 55GMS (/internal/settle): this server never decides
// an account's balance, it only shows what 55GMS last answered.
import { callGms, gmsEnabled } from "../../src/gms.js";
import { log } from "../../src/log.js";

export const accountsEnabled = gmsEnabled;

const VERIFY_MS = 3000;
const BET_MS = 4000;
const SETTLE_MS = 8000;
// A settle that fails is sent again after these waits, then given up (and logged).
const SETTLE_RETRY_MS = [1000, 3000, 10_000, 30_000, 60_000];

const call = (path, body, timeout) => callGms(`/api/blackjack/internal/${path}`, body, timeout);
const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms).unref?.());
const error = (err) => String(err?.message || err);

const text = (value, max) => (typeof value === "string" ? value.slice(0, max) : null);
const strings = (value) => (Array.isArray(value) ? value.filter((v) => typeof v === "string").map((v) => v.slice(0, 40)) : []);
const count = (value) => (Number.isFinite(Number(value)) ? Math.floor(Number(value)) : null);

// The parts of /internal/verify's profile the tables use.
function account(body) {
  if (typeof body?.uuid !== "string" || !body.uuid) return null;
  const equipped = body.equipped && typeof body.equipped === "object" ? body.equipped : {};
  return {
    uuid: body.uuid,
    handle: String(body.handle || "").slice(0, 16),
    chips: count(body.chips) ?? 0,
    stops: strings(body.stops),
    avatar: text(equipped.avatar, 40),
    back: text(equipped.back, 40),
    title: text(equipped.title, 40),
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
    log("blackjack_verify_failed", { status });
    return null;
  } catch (err) {
    log("blackjack_verify_failed", { error: error(err) });
    return null;
  }
}

// Takes `amount` chips from an account for one stake. 55GMS applies each
// source once, so asking again after a lost answer is safe; it is asked twice
// before giving up. { chips } when 55GMS took them, { refused: true, chips? }
// when it would not (409 chips: balance short), { unknown: true } when it
// never answered: the stake is then not played, and voided with 55GMS in the
// background in case it was taken after all.
export async function placeBet(uuid, source, amount) {
  if (!accountsEnabled) return { unknown: true };
  let last = "";
  for (let attempt = 0; attempt < 2; attempt++) {
    try {
      const { status, body } = await call("bet", { uuid, source, amount }, BET_MS);
      if (status === 200 && count(body.chips) !== null) return { chips: count(body.chips) };
      if (status >= 400 && status < 500 && status !== 403 && status !== 429) {
        if (status !== 409) log("blackjack_bet_refused", { uuid, source, amount, status, error: String(body?.error || "") });
        return { refused: true, chips: count(body?.chips) };
      }
      last = `HTTP ${status}`;
    } catch (err) {
      last = error(err);
    }
  }
  log("blackjack_bet_unknown", { uuid, source, amount, error: last });
  voidStake(uuid, source);
  return { unknown: true };
}

// Gives back a stake that may have been taken without the answer arriving.
// 55GMS voids each source once (and reports whether there was one to void);
// 409 settled means that round was already paid, which is final. Retried
// like settle, then logged as dropped so it can be put right by hand.
async function voidStake(uuid, source) {
  for (let attempt = 0; ; attempt++) {
    let reason;
    try {
      const { status, body } = await call("void", { uuid, source }, SETTLE_MS);
      if (status === 200) {
        if (body?.voided) log("blackjack_void_applied", { uuid, source, chips: count(body.chips) });
        return;
      }
      reason = `HTTP ${status}`;
      if (status >= 400 && status < 500 && status !== 403 && status !== 429) {
        log("blackjack_void_refused", { uuid, source, status, error: String(body?.error || "") });
        return;
      }
    } catch (err) {
      reason = error(err);
    }
    if (attempt >= SETTLE_RETRY_MS.length) {
      log("blackjack_void_dropped", { uuid, source, error: reason });
      return;
    }
    log("blackjack_void_failed", { uuid, source, error: reason, retryMs: SETTLE_RETRY_MS[attempt] });
    await wait(SETTLE_RETRY_MS[attempt]);
  }
}

// Credits one round to an account: 55GMS's answer
// { chips, peak, stops, newStops, achievements, profile }, or null if it never
// took it. Retried in the background with growing waits; each failure is
// logged with the whole request, so a lost payout can be put right by hand.
export async function settle(body) {
  if (!accountsEnabled) return null;
  for (let attempt = 0; ; attempt++) {
    let reason;
    try {
      const { status, body: answer } = await call("settle", body, SETTLE_MS);
      if (status === 200) return answer;
      reason = `HTTP ${status}`;
      // A request 55GMS will never accept (409 staked: more than the bets it
      // took for the round) is final: logged, not sent again.
      if (status >= 400 && status < 500 && status !== 403 && status !== 429) {
        log("blackjack_settle_refused", { ...body, status, error: String(answer?.error || "") });
        return null;
      }
    } catch (err) {
      reason = error(err);
    }
    if (attempt >= SETTLE_RETRY_MS.length) {
      log("blackjack_settle_dropped", { ...body, error: reason });
      return null;
    }
    log("blackjack_settle_failed", { source: body.source, uuid: body.uuid, error: reason, retryMs: SETTLE_RETRY_MS[attempt] });
    await wait(SETTLE_RETRY_MS[attempt]);
  }
}

// The Express prize for a race an account won: { chips, prize, achievements }
// (prize is 0 past the daily cap), or null. 55GMS applies each source once.
export async function racePrize(uuid, source) {
  if (!accountsEnabled) return null;
  for (let attempt = 0; attempt < 3; attempt++) {
    try {
      const { status, body } = await call("race", { uuid, source }, SETTLE_MS);
      if (status === 200) return body;
      if (status >= 400 && status < 500 && status !== 403 && status !== 429) {
        log("blackjack_race_refused", { uuid, source, status, error: String(body?.error || "") });
        return null;
      }
      log("blackjack_race_failed", { uuid, source, error: `HTTP ${status}` });
    } catch (err) {
      log("blackjack_race_failed", { uuid, source, error: error(err) });
    }
    await wait(1000 * 3 ** attempt);
  }
  log("blackjack_race_dropped", { uuid, source });
  return null;
}
