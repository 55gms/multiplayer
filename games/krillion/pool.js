// The categories Puffer Party deals: every Krillion prompt 55GMS has kept
// (its daily prompts and the free Unlimited and pack games), with each
// prompt's whole answer table. 55GMS fetches them from krillion.io; this
// server only reads 55GMS's copy, so no player ever reaches krillion.io.
import { callGms, gmsEnabled } from "../../src/gms.js";
import { log } from "../../src/log.js";

const REFRESH_MS = 30 * 60 * 1000;
const RETRY_MS = 30 * 1000;
const FETCH_MS = 60 * 1000;
export const TIERS = ["plankton", "tooclever", "schooler", "rare", "deepcut", "krillion"];
export const TIER_SCORE = { plankton: 10, tooclever: 15, schooler: 30, rare: 60, deepcut: 85, krillion: 100 };
export const TIER_RANK = Object.fromEntries(TIERS.map((tier, i) => [tier, i]));

// The same as 55GMS's (services/krillion.js): "Mr. Peabody & Sherman" and
// "mr peabody and sherman" are one answer.
export function normalize(text) {
  return String(text)
    .normalize("NFKD")
    .replace(/[̀-ͯ]/g, "")
    .toLowerCase()
    .replace(/&/g, " and ")
    .replace(/[^\p{L}\p{N}]+/gu, " ")
    .trim();
}

// The game's own categoryKey: players send the keys of categories they have
// seen, so a room deals them something new.
export function categoryKey(text) {
  const t = text.trim().toLowerCase().replace(/\s+/g, " ");
  let h = 0x811c9dc5;
  for (let i = 0; i < t.length; i++) {
    h ^= t.charCodeAt(i);
    h = Math.imul(h, 0x1000193);
  }
  return (h >>> 0).toString(36);
}

function indexPrompt(raw) {
  if (!raw || typeof raw.text !== "string" || !Array.isArray(raw.answers)) return null;
  const answers = [];
  const keys = new Map();
  for (const item of raw.answers) {
    if (!item || typeof item.answer !== "string" || !Object.hasOwn(TIER_SCORE, item.tier)) continue;
    const entry = { answer: item.answer, tier: item.tier };
    const at = answers.push(entry) - 1;
    for (const name of [item.answer, ...(Array.isArray(item.aliases) ? item.aliases : [])]) {
      const key = normalize(name);
      if (!key) continue;
      const known = keys.get(key);
      if (known === undefined || TIER_RANK[answers[known].tier] < TIER_RANK[entry.tier]) keys.set(key, at);
    }
  }
  // A category that runs dry before it clears is no fun.
  if (answers.length < 12) return null;
  return { text: raw.text, key: categoryKey(raw.text), answers, keys };
}

let prompts = [];
let version = null;
let timer = null;

async function refresh() {
  timer = null;
  let next = REFRESH_MS;
  try {
    const { status, body } = await callGms(`/api/krillion/internal/pool${version ? `?version=${encodeURIComponent(version)}` : ""}`, undefined, FETCH_MS);
    if (status !== 200) throw new Error(`HTTP ${status}`);
    if (body.version !== version) {
      if (!Array.isArray(body.prompts)) throw new Error("no prompts");
      const indexed = body.prompts.map(indexPrompt).filter(Boolean);
      if (!indexed.length) throw new Error("no usable prompts");
      prompts = indexed;
      version = String(body.version);
      log("krillion_pool", { prompts: prompts.length, version });
    }
  } catch (err) {
    log("krillion_pool_failed", { error: String(err.message || err) });
    if (!prompts.length) next = RETRY_MS;
  }
  timer = setTimeout(refresh, next);
  timer.unref?.();
}

export function startPool() {
  if (!gmsEnabled) {
    log("krillion_pool_off", { reason: "MP_SHARED_SECRET is not set" });
    return;
  }
  if (!timer) refresh();
}

export const poolSize = () => prompts.length;

// A category for a room: one nobody at the table has seen if there is one,
// else the one seen least, never one this game has already dealt.
export function dealCategory(seenBy, dealt) {
  if (!prompts.length) return null;
  const fresh = prompts.filter((p) => !dealt.has(p.key));
  const choices = fresh.length ? fresh : prompts;
  let best = [];
  let bestSeen = Infinity;
  for (const p of choices) {
    let seen = 0;
    for (const set of seenBy) if (set.has(p.key)) seen++;
    if (seen < bestSeen) {
      bestSeen = seen;
      best = [p];
    } else if (seen === bestSeen) best.push(p);
  }
  return best[Math.floor(Math.random() * best.length)];
}

// The answer table's entry for what a player typed, or null.
// As typed, without a leading "the", or as the singular or plural of a listed
// answer (the daily prompts' answers come without aliases); the same as
// 55GMS's lookupKey.
function lookupKey(keys, key) {
  const forms = key.startsWith("the ") ? [key, key.slice(4)] : [key];
  for (const form of forms) if (keys.has(form)) return keys.get(form);
  for (const form of forms) {
    if (form.length < 4) continue;
    const other = form.endsWith("es")
      ? [form.slice(0, -1), form.slice(0, -2)]
      : form.endsWith("s")
        ? [form.slice(0, -1)]
        : [`${form}s`, `${form}es`];
    for (const o of other) if (keys.has(o)) return keys.get(o);
  }
  return undefined;
}

export function findAnswer(prompt, text) {
  const key = normalize(text);
  if (!key) return null;
  const at = lookupKey(prompt.keys, key);
  return at === undefined ? null : { index: at, ...prompt.answers[at] };
}
