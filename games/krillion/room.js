// One Puffer Party room: the lobby, the game and its timers. The game's
// client renders whatever room state it is sent (docs/krillion-party.md has
// the shape); every rule below runs here.
//
// The game: players sit in a ring and the holder of the puffer names an
// answer to the category. A good answer passes the puffer on and fills the
// answerer's meter by its tier; a full meter is a spare life. Each puffer
// has a hidden fuse; whoever holds it when it pops loses a life, and a new
// category starts. Enough good answers clear a category early. The last
// player with lives wins.
import { randomBytes, randomInt } from "node:crypto";
import { dealCategory, findAnswer, TIER_RANK, TIER_SCORE } from "./pool.js";

export const CATEGORY_SWAP_MS = 1300;
export const COUNTDOWN_MS = 3000;
export const POP_FREEZE_MS = 1500;
export const MAX_PLAYERS = 16;
export const MIN_PLAYERS_TO_START = 2;
export const MAX_LIVES = 10;
export const MAX_METER_TARGET = 5000;
export const METER_TARGET_STEP = 50;
export const MAX_CHAT_LENGTH = 160;
export const DEFAULT_SETTINGS = Object.freeze({
  lives: 2,
  maxLives: 5,
  meterTarget: 600,
  minTurnMs: 8000,
  fuseMinMs: 10000,
  fuseMaxMs: 30000,
  maxPlayers: 6,
  isPrivate: false,
});
export const QUICK_PLAY_TABLES = Object.freeze({
  duel: { min: 2, max: 2, gatherMs: 0 },
  trio: { min: 3, max: 3, gatherMs: 0 },
  party: { min: 4, max: 6, gatherMs: 15000 },
  crowd: { min: 8, max: 10, gatherMs: 20000 },
});
export const ROOM_CODE_ALPHABET = "ABCDEFGHJKLMNPQRSTUVWXYZ";
const KEEP_EVENTS = 80;
const KEEP_CHAT = 60;
const MAX_ANSWER_LENGTH = 60;
const MAX_TYPING_LENGTH = 40;
const CHAT_GAP_MS = 600;
// A player whose page is gone loses a lobby seat after this; one in a game
// keeps it to the end (the puffer still pops on them).
const LOBBY_SEAT_HOLD_MS = 2 * 60 * 1000;
const THRESHOLD_MIN = 6;
const THRESHOLD_MAX = 12;

export class PartyError extends Error {
  constructor(message, status = 400, extra = {}) {
    super(message);
    this.status = status;
    this.extra = extra;
  }
}

// Printable text only, with runs of spaces closed up.
export function cleanText(text, max) {
  if (typeof text !== "string") return "";
  return text
    .replace(/[\u0000-\u001f\u007f-\u009f​-‏‪-‮⁦-⁩]/g, "")
    .replace(/\s+/g, " ")
    .trim()
    .slice(0, max);
}

export function normalizeName(name) {
  if (typeof name !== "string") return null;
  const t = name.replace(/\s+/g, " ").trim().slice(0, 16);
  return t.length < 2 || !/^[\p{L}\p{N} _.'-]+$/u.test(t) ? null : t;
}

export function cleanCharacter(character) {
  return typeof character === "string" && /^[a-z0-9-]{1,32}$/.test(character) ? character : "krill";
}

const newId = () => randomBytes(9).toString("base64url");
const newKey = () => randomBytes(24).toString("base64url");
const jsonEqual = (a, b) => JSON.stringify(a) === JSON.stringify(b);

export class Room {
  constructor({ code, hooks, settings = {}, queue = null, rated = false }) {
    this.code = code;
    this.hooks = hooks; // { broadcast(room), gameOver(room, result), closed(room) }
    this.settings = { ...DEFAULT_SETTINGS, ...settings };
    this.queue = queue;
    this.rated = rated;
    this.phase = "lobby";
    this.players = []; // in seat order
    this.hostId = null;
    this.holderId = null;
    this.holderSince = null;
    this.category = null; // { index, text, threshold, accepted }
    this.prompt = null;
    this.used = new Set(); // answer indexes used in this category
    this.dealt = new Set(); // category keys dealt this game
    this.bombEndsAt = null;
    this.countdownEndsAt = null;
    this.gatherEndsAt = null;
    this.winnerId = null;
    this.gameNumber = 1;
    this.gameId = null;
    this.startedAt = null;
    this.chatEnabled = true;
    this.events = [];
    this.chat = [];
    this.seq = 0;
    this.chatId = 0;
    this.version = 1;
    this.bans = new Set(); // account uuids, and addresses of guests
    this.lobbySince = Date.now();
    this.touchedAt = Date.now();
    this.timer = null;
    this.timerAt = null;
    this.closed = false;
    this.event({ kind: "lobby" });
    this.say(null, `room ${code} opened`);
  }

  // --- state helpers -----------------------------------------------------

  event(e) {
    const entry = { ...e, seq: ++this.seq, at: Date.now() };
    this.events.push(entry);
    if (this.events.length > KEEP_EVENTS) this.events.splice(0, this.events.length - KEEP_EVENTS);
    return entry;
  }

  say(playerId, text, name = "") {
    this.chat.push({ id: ++this.chatId, at: Date.now(), playerId, name, text });
    if (this.chat.length > KEEP_CHAT) this.chat.splice(0, this.chat.length - KEEP_CHAT);
  }

  changed() {
    this.version++;
    this.touchedAt = Date.now();
    this.hooks.broadcast(this);
  }

  player(id) {
    return this.players.find((p) => p.id === id) || null;
  }

  byKey(key) {
    return (typeof key === "string" && this.players.find((p) => p.key === key && !p.left)) || null;
  }

  seated() {
    return this.players.filter((p) => !p.left && !p.observer);
  }

  alive() {
    return this.players.filter((p) => p.alive);
  }

  // Players who will be dealt in when the next game starts.
  ready() {
    return this.players.filter((p) => !p.left && !p.observer && p.ready && p.connected);
  }

  get maxPlayers() {
    return this.queue ? QUICK_PLAY_TABLES[this.queue].max : this.settings.maxPlayers;
  }

  hasRoom() {
    return this.seated().length < this.maxPlayers;
  }

  // What every client is sent. Nothing secret (keys, addresses) is in it.
  view() {
    const out = {
      code: this.code,
      version: this.version,
      phase: this.phase,
      settings: { ...this.settings, maxPlayers: this.maxPlayers },
      hostId: this.hostId,
      players: this.players.map((p) => this.viewPlayer(p)),
      holderId: this.holderId,
      holderSince: this.holderSince,
      category: this.category ? { ...this.category } : null,
      countdownEndsAt: this.countdownEndsAt,
      winnerId: this.winnerId,
      gameNumber: this.gameNumber,
      gameId: this.gameId,
      chatEnabled: this.chatEnabled,
      events: this.events.slice(),
      chat: this.chat.slice(),
      now: Date.now(),
    };
    if (this.queue) {
      out.queue = this.queue;
      out.rated = this.rated;
      out.gatherEndsAt = this.gatherEndsAt;
    }
    return out;
  }

  viewPlayer(p) {
    const v = {
      id: p.id,
      name: p.name,
      character: p.character,
      seat: p.seat,
      isHost: p.id === this.hostId,
      connected: p.connected,
      lives: p.lives,
      meter: p.meter,
      alive: p.alive,
      answers: p.answers,
      pops: p.pops,
      best: p.best,
      typing: p.typing,
      lastAnswer: p.lastAnswer,
      place: p.place,
      autoJoin: p.autoJoin,
      ready: p.ready,
    };
    if (p.observer) v.observer = true;
    if (p.chatMuted) v.chatMuted = true;
    if (this.rated && p.rating !== undefined) {
      v.rating = p.rating;
      if (p.ratingDelta !== undefined) v.ratingDelta = p.ratingDelta;
    }
    return v;
  }

  listing() {
    const out = {
      code: this.code,
      hostName: this.player(this.hostId)?.name || "",
      players: this.seated().length,
      maxPlayers: this.maxPlayers,
      phase: this.phase === "countdown" ? "round" : this.phase,
    };
    if (this.queue) {
      out.queue = this.queue;
      out.rated = this.rated;
      out.rating = this.averageRating();
      out.lobbySince = this.lobbySince;
    }
    return out;
  }

  averageRating() {
    const rated = this.seated().filter((p) => typeof p.rating === "number");
    if (!rated.length) return 1200;
    return Math.round(rated.reduce((sum, p) => sum + p.rating, 0) / rated.length);
  }

  // --- seats ---------------------------------------------------------------

  // A new seat. The caller has checked bans, names and rated access.
  addPlayer({ name, character, account, ip, seen }) {
    if (this.players.filter((p) => !p.left).length >= MAX_PLAYERS * 2) throw new PartyError("This room is full.", 403);
    const observer = !this.hasRoom();
    if (observer && this.rated) throw new PartyError("This room is full.", 403);
    const inGame = this.phase !== "lobby";
    const p = {
      id: newId(),
      key: newKey(),
      name,
      character,
      account: account || null,
      ip,
      seen: seen || new Set(),
      seat: this.players.length ? Math.max(...this.players.map((x) => x.seat)) + 1 : 0,
      connected: false,
      sockets: new Set(),
      disconnectedAt: Date.now(),
      lives: 0,
      meter: 0,
      alive: false,
      answers: 0,
      pops: 0,
      best: null,
      typing: null,
      lastAnswer: null,
      place: null,
      autoJoin: false,
      // In the lobby everyone seated is in; mid-game, a newcomer waits for the next one.
      ready: !observer,
      observer,
      chatMuted: false,
      left: false,
      lastChatAt: 0,
    };
    if (this.rated && account) p.rating = account.rating;
    if (!inGame && p.ready) p.lives = this.settings.lives;
    this.players.push(p);
    if (!this.hostId || !this.player(this.hostId) || this.player(this.hostId).left) this.hostId = p.id;
    this.event({ kind: "join", playerId: p.id });
    this.say(null, `${name} joined`);
    this.lobbyChanged();
    this.changed();
    return p;
  }

  connect(p, socket) {
    p.sockets.add(socket);
    if (!p.connected) {
      p.connected = true;
      p.disconnectedAt = null;
      this.lobbyChanged();
      this.changed();
    }
  }

  disconnect(p, socket) {
    p.sockets.delete(socket);
    if (p.sockets.size || !p.connected) return;
    p.connected = false;
    p.disconnectedAt = Date.now();
    if (p.id === this.holderId) p.typing = null;
    this.lobbyChanged();
    this.changed();
  }

  // Gives up a seat: the player's own "leave", the host's remove or ban, or a
  // lobby seat left empty too long. In a game a player still in it is out.
  dropPlayer(p, { message = null, silent = false } = {}) {
    if (p.left) return;
    const wasHolder = this.phase === "round" && p.id === this.holderId;
    if (p.alive && this.phase === "round") {
      p.place = this.alive().length;
      p.alive = false;
      p.lives = 0;
      p.typing = null;
      this.event({ kind: "out", playerId: p.id, place: p.place });
    }
    p.left = true;
    p.connected = false;
    p.key = null;
    // The host's remove or ban tells the page why; leaving just closes.
    for (const socket of p.sockets) (message ? socket.removed(message) : socket.left());
    p.sockets.clear();
    // Places stay on the board until the next lobby; anyone else goes now.
    if (p.place === null || this.phase === "lobby") this.players = this.players.filter((x) => x !== p);
    if (!silent) this.say(null, `${p.name} left`);
    if (p.id === this.hostId) this.pickHost();
    if (this.phase === "round") {
      if (this.alive().length <= 1) this.finish();
      else if (wasHolder) this.handTo(this.nextAlive(p), Date.now());
    } else if (this.phase === "countdown" && this.ready().length < MIN_PLAYERS_TO_START) {
      this.toLobby();
    }
    this.lobbyChanged();
    this.changed();
    if (!this.players.some((x) => !x.left)) this.hooks.closed(this);
  }

  pickHost() {
    const candidates = this.players.filter((p) => !p.left && !p.observer);
    const next =
      candidates.find((p) => p.connected && p.ready) || candidates.find((p) => p.connected) || candidates[0] || null;
    this.hostId = next ? next.id : null;
  }

  // --- the game ------------------------------------------------------------

  // Queue rooms start on their own once enough players are in.
  lobbyChanged() {
    if (this.phase !== "lobby" || !this.queue) return;
    // Observers take seats that open up.
    for (const p of this.players) {
      if (p.observer && !p.left && this.seated().length < this.maxPlayers) {
        p.observer = false;
        p.ready = true;
        p.lives = this.settings.lives;
      }
    }
    const table = QUICK_PLAY_TABLES[this.queue];
    const n = this.ready().length;
    if (n >= table.max || (n >= table.min && table.gatherMs === 0)) {
      this.gatherEndsAt = null;
      this.startCountdown();
    } else if (n >= table.min) {
      if (this.gatherEndsAt === null) {
        this.gatherEndsAt = Date.now() + table.gatherMs;
        this.schedule();
      }
    } else if (this.gatherEndsAt !== null) {
      this.gatherEndsAt = null;
      this.schedule();
    }
  }

  startCountdown() {
    if (this.phase !== "lobby" || this.ready().length < MIN_PLAYERS_TO_START) return false;
    this.phase = "countdown";
    this.gatherEndsAt = null;
    this.countdownEndsAt = Date.now() + COUNTDOWN_MS;
    this.event({ kind: "countdown", endsAt: this.countdownEndsAt });
    this.schedule();
    return true;
  }

  start() {
    const playing = this.ready();
    // A quick play table that lost players in the countdown gathers again.
    const min = this.queue ? QUICK_PLAY_TABLES[this.queue].min : MIN_PLAYERS_TO_START;
    if (playing.length < min) return this.toLobby();
    const now = Date.now();
    for (const p of this.players) {
      const inGame = playing.includes(p);
      Object.assign(p, {
        alive: inGame,
        lives: inGame ? this.settings.lives : 0,
        meter: 0,
        answers: 0,
        pops: 0,
        best: null,
        typing: null,
        lastAnswer: null,
        place: null,
        ready: false,
      });
      delete p.ratingDelta;
    }
    this.phase = "round";
    this.countdownEndsAt = null;
    this.winnerId = null;
    this.startedAt = now;
    this.gameId = `party:${this.code}:${this.gameNumber}:${now.toString(36)}`;
    this.dealt = new Set();
    this.category = null;
    const first = playing[randomInt(playing.length)];
    this.holderId = first.id;
    this.holderSince = now;
    this.event({ kind: "start", holderId: first.id });
    this.newCategory("start", now);
    this.ratedPlayers = this.rated ? playing.map((p) => p.id) : null;
  }

  newCategory(why, holderSince) {
    const prompt = dealCategory(
      this.alive().map((p) => p.seen),
      this.dealt,
    );
    if (!prompt) {
      // The pool is gone (55GMS never answered); nothing can be played.
      this.say(null, "no categories are available right now");
      this.toLobby();
      return;
    }
    this.prompt = prompt;
    this.dealt.add(prompt.key);
    for (const p of this.alive()) p.seen.add(prompt.key);
    this.used = new Set();
    const index = (this.category?.index ?? 0) + 1;
    const threshold = Math.max(THRESHOLD_MIN, Math.min(THRESHOLD_MAX, Math.floor(prompt.answers.length / 10)));
    this.category = { index, text: prompt.text, threshold, accepted: 0 };
    this.holderSince = holderSince;
    const { fuseMinMs, fuseMaxMs } = this.settings;
    this.bombEndsAt = holderSince + fuseMinMs + randomInt(Math.max(1, fuseMaxMs - fuseMinMs + 1));
    this.event({ kind: "category", why, index, holderId: this.holderId });
    this.schedule();
  }

  // The puffer goes to a player, who can answer from `since` on.
  handTo(p, since) {
    for (const x of this.players) if (x.id === this.holderId) x.typing = null;
    this.holderId = p ? p.id : null;
    this.holderSince = since;
    this.schedule();
  }

  nextAlive(after) {
    const ring = this.players;
    const at = ring.indexOf(after);
    for (let i = 1; i <= ring.length; i++) {
      const p = ring[(at + i) % ring.length];
      if (p.alive) return p;
    }
    return null;
  }

  submit(p, text) {
    if (this.phase !== "round" || p.id !== this.holderId || !p.alive) {
      throw new PartyError("It isn't your turn.", 409);
    }
    if (Date.now() < this.holderSince) throw new PartyError("Hold on.", 409);
    const typed = cleanText(text, MAX_ANSWER_LENGTH);
    if (!typed) throw new PartyError("Type an answer.");
    const found = findAnswer(this.prompt, typed);
    const why = !found ? "miss" : this.used.has(found.index) ? "repeat" : null;
    if (why) {
      p.typing = "";
      this.event({ kind: "reject", playerId: p.id, text: typed, why });
      this.changed();
      return { accepted: false, why };
    }
    this.used.add(found.index);
    const now = Date.now();
    const to = this.nextAlive(p);
    p.answers++;
    p.meter += TIER_SCORE[found.tier];
    if (!p.best || TIER_RANK[found.tier] > TIER_RANK[p.best]) p.best = found.tier;
    p.lastAnswer = { text: found.answer, tier: found.tier };
    p.typing = null;
    this.event({ kind: "pass", from: p.id, to: to.id, answer: found.answer, tier: found.tier });
    const { meterTarget, maxLives } = this.settings;
    if (p.meter >= meterTarget && p.lives < maxLives) {
      p.lives++;
      p.meter -= meterTarget;
      this.event({ kind: "spare", playerId: p.id, lives: p.lives });
    }
    p.meter = Math.min(meterTarget, p.meter);
    this.category.accepted++;
    this.handTo(to, now);
    if (this.category.accepted >= this.category.threshold) this.newCategory("cleared", now + CATEGORY_SWAP_MS);
    this.changed();
    return { accepted: true, tier: found.tier, answer: found.answer };
  }

  typing(p, text) {
    if (this.phase !== "round" || p.id !== this.holderId) return;
    const t = cleanText(text, MAX_TYPING_LENGTH);
    if (t === p.typing) return;
    p.typing = t;
    this.changed();
  }

  pop() {
    const p = this.player(this.holderId);
    if (!p) return this.finish();
    p.lives = Math.max(0, p.lives - 1);
    p.pops++;
    p.typing = null;
    this.event({ kind: "pop", playerId: p.id, livesLeft: p.lives });
    if (p.lives === 0) {
      p.place = this.alive().length;
      p.alive = false;
      this.event({ kind: "out", playerId: p.id, place: p.place });
    }
    if (this.alive().length <= 1) return this.finish();
    this.handTo(this.nextAlive(p), Date.now() + POP_FREEZE_MS);
    this.newCategory("pop", this.holderSince);
  }

  finish() {
    const left = this.alive();
    const winner = left.length === 1 ? left[0] : null;
    if (winner) {
      winner.place = 1;
      winner.typing = null;
    }
    this.phase = "over";
    this.holderId = null;
    this.holderSince = null;
    this.bombEndsAt = null;
    this.winnerId = winner ? winner.id : null;
    this.event({ kind: "win", playerId: winner ? winner.id : null });
    if (winner) this.say(null, `${winner.name} is the last one floating`);
    // Who keeps their place for the next game: auto-joiners and anyone who
    // came in while this one was on.
    // (start() cleared everyone dealt in; a newcomer's ready is still set.)
    for (const p of this.players) p.ready = !p.left && !p.observer && (p.autoJoin || p.ready);
    this.schedule();
    this.hooks.gameOver(this, this.result());
  }

  result() {
    const ids = this.ratedPlayers;
    if (!ids) return null;
    const players = ids
      .map((id) => this.player(id))
      .filter((p) => p && p.account && p.place !== null)
      .map((p) => ({ uuid: p.account.uuid, place: p.place }));
    if (players.length < MIN_PLAYERS_TO_START) return null;
    return { gameId: this.gameId, queue: this.queue, players };
  }

  // 55GMS's answer to a rated game: new ratings and changes, shown at "over".
  applyRatings(byUuid) {
    let touched = false;
    for (const p of this.players) {
      const r = p.account && byUuid[p.account.uuid];
      if (!r || typeof r.rating !== "number") continue;
      p.rating = r.rating;
      p.ratingDelta = Math.round(Number(r.delta) || 0);
      p.account.rating = r.rating;
      touched = true;
    }
    if (touched && !this.closed) this.changed();
  }

  toLobby() {
    this.phase = "lobby";
    this.gameNumber++;
    this.holderId = null;
    this.holderSince = null;
    this.category = null;
    this.prompt = null;
    this.countdownEndsAt = null;
    this.gatherEndsAt = null;
    this.bombEndsAt = null;
    this.winnerId = null;
    this.lobbySince = Date.now();
    this.players = this.players.filter((p) => !p.left);
    for (const p of this.players) {
      Object.assign(p, {
        alive: false,
        lives: p.ready ? this.settings.lives : 0,
        meter: 0,
        answers: 0,
        pops: 0,
        best: null,
        typing: null,
        lastAnswer: null,
        place: null,
      });
    }
    if (!this.player(this.hostId)?.ready) {
      const ready = this.players.find((p) => p.ready && !p.observer);
      if (ready) this.hostId = ready.id;
    }
    this.event({ kind: "lobby" });
    this.lobbyChanged();
    this.schedule();
  }

  // --- timers --------------------------------------------------------------

  // One timer per room, set for whatever happens next.
  schedule() {
    let at = null;
    if (this.phase === "countdown") at = this.countdownEndsAt;
    else if (this.phase === "round" && this.holderSince !== null) {
      at = Math.max(this.bombEndsAt, this.holderSince + this.settings.minTurnMs);
    } else if (this.phase === "lobby" && this.gatherEndsAt !== null) at = this.gatherEndsAt;
    if (at === this.timerAt) return;
    if (this.timer) clearTimeout(this.timer);
    this.timer = null;
    this.timerAt = at;
    if (at === null || this.closed) return;
    this.timer = setTimeout(() => this.tick(), Math.max(0, at - Date.now()));
  }

  tick() {
    this.timer = null;
    this.timerAt = null;
    if (this.closed) return;
    const now = Date.now();
    if (this.phase === "countdown" && now >= this.countdownEndsAt) this.start();
    else if (this.phase === "round" && this.holderSince !== null) {
      if (now >= Math.max(this.bombEndsAt, this.holderSince + this.settings.minTurnMs)) this.pop();
    } else if (this.phase === "lobby" && this.gatherEndsAt !== null && now >= this.gatherEndsAt) {
      this.gatherEndsAt = null;
      if (this.ready().length >= QUICK_PLAY_TABLES[this.queue].min) this.startCountdown();
    }
    this.schedule();
    this.changed();
  }

  // Called every few seconds: seats left empty in the lobby, a host who is gone.
  sweep(now) {
    let touched = false;
    for (const p of [...this.players]) {
      if (p.left || p.connected || p.disconnectedAt === null) continue;
      const idle = now - p.disconnectedAt;
      if ((this.phase === "lobby" || this.phase === "over") && idle > LOBBY_SEAT_HOLD_MS) {
        this.dropPlayer(p, { silent: false });
        touched = true;
      }
    }
    const host = this.player(this.hostId);
    if (host && !host.connected && this.players.some((p) => p.connected && !p.left && !p.observer)) {
      this.pickHost();
      touched = true;
    }
    if (touched && !this.closed) this.changed();
  }

  close() {
    this.closed = true;
    if (this.timer) clearTimeout(this.timer);
    this.timer = null;
  }

  // --- actions -------------------------------------------------------------

  // One action from a seated player. Returns { submit? } or throws PartyError.
  act(p, action) {
    const type = action?.type;
    const isHost = p.id === this.hostId;
    switch (type) {
      case "ping":
        return {};
      case "typing":
        this.typing(p, action.text);
        return {};
      case "submit":
        return { submit: this.submit(p, action.text) };
      case "start":
        if (!isHost) throw new PartyError("Only the host can start the game.", 403);
        if (this.queue) throw new PartyError("This table starts on its own.", 409);
        if (this.phase !== "lobby") throw new PartyError("The game has already started.", 409);
        if (!this.startCountdown()) throw new PartyError(`At least ${MIN_PLAYERS_TO_START} players are needed.`, 409);
        this.changed();
        return {};
      case "again":
        if (p.observer) {
          if (!this.hasRoom()) throw new PartyError("This room is full.", 403);
          p.observer = false;
        }
        p.ready = true;
        if (this.phase === "over") this.toLobby();
        else if (this.phase === "lobby") p.lives = this.settings.lives;
        this.lobbyChanged();
        this.changed();
        return {};
      case "auto-join":
        p.autoJoin = action.enabled === true;
        if ((this.phase === "lobby" || this.phase === "over") && !p.observer) {
          p.ready = p.autoJoin;
          if (this.phase === "lobby") p.lives = p.ready ? this.settings.lives : 0;
        }
        this.lobbyChanged();
        this.changed();
        return {};
      case "settings":
        if (!isHost) throw new PartyError("Only the host can change the settings.", 403);
        this.changeSettings(action.settings);
        this.changed();
        return {};
      case "chat":
        this.chatFrom(p, action.text);
        this.changed();
        return {};
      case "chat-enabled":
        if (!isHost) throw new PartyError("Only the host can turn chat off.", 403);
        this.chatEnabled = action.enabled !== false;
        this.say(null, this.chatEnabled ? "chat is on" : "the host turned chat off");
        this.changed();
        return {};
      case "moderate":
        this.moderate(p, action);
        return {};
      case "report":
        this.hooks.report?.(this, p, action);
        return {};
      case "leave":
        this.dropPlayer(p);
        return {};
      default:
        throw new PartyError("Unknown action.");
    }
  }

  changeSettings(patch) {
    if (!patch || typeof patch !== "object") throw new PartyError("Bad settings.");
    const s = { ...this.settings };
    const int = (v) => (Number.isInteger(v) ? v : null);
    if ("isPrivate" in patch) s.isPrivate = patch.isPrivate === true;
    const gameFields = ["lives", "maxLives", "minTurnMs", "meterTarget", "maxPlayers"];
    if (gameFields.some((k) => k in patch)) {
      if (this.queue) throw new PartyError("Quick play tables keep their settings.", 409);
      if (this.phase !== "lobby") throw new PartyError("Change the settings in the lobby.", 409);
    }
    if ("maxLives" in patch) {
      const v = int(patch.maxLives);
      if (v === null || v < 1 || v > MAX_LIVES) throw new PartyError("Bad heart cap.");
      s.maxLives = v;
      s.lives = Math.min(s.lives, v);
    }
    if ("lives" in patch) {
      const v = int(patch.lives);
      if (v === null || v < 1 || v > s.maxLives) throw new PartyError("Bad lives.");
      s.lives = v;
    }
    if ("minTurnMs" in patch) {
      const v = int(patch.minTurnMs);
      if (v === null || v < 3000 || v > 15000 || v % 1000) throw new PartyError("Bad turn time.");
      s.minTurnMs = v;
    }
    if ("meterTarget" in patch) {
      const v = int(patch.meterTarget);
      if (v === null || v < METER_TARGET_STEP || v > MAX_METER_TARGET || v % METER_TARGET_STEP) {
        throw new PartyError("Bad points per heart.");
      }
      s.meterTarget = v;
    }
    if ("maxPlayers" in patch) {
      const v = int(patch.maxPlayers);
      if (v === null || v < Math.max(MIN_PLAYERS_TO_START, this.seated().length) || v > MAX_PLAYERS) {
        throw new PartyError("Bad seat count.");
      }
      s.maxPlayers = v;
    }
    this.settings = s;
    if (this.phase === "lobby") for (const p of this.players) p.lives = p.ready && !p.observer ? s.lives : 0;
  }

  chatFrom(p, text) {
    if (!this.chatEnabled) throw new PartyError("The host has turned chat off.", 403);
    if (p.chatMuted) throw new PartyError("The host has muted you in this room.", 403);
    const t = cleanText(text, MAX_CHAT_LENGTH);
    if (!t) throw new PartyError("Say something.");
    const now = Date.now();
    if (now - p.lastChatAt < CHAT_GAP_MS) throw new PartyError("Slow down a little.", 429);
    p.lastChatAt = now;
    this.say(p.id, t, p.name);
  }

  moderate(host, action) {
    if (host.id !== this.hostId) throw new PartyError("Only the host can do that.", 403);
    const target = this.player(action.playerId);
    if (!target || target.left || target === host) throw new PartyError("That player isn't here.", 404);
    switch (action.action) {
      case "mute":
      case "unmute":
        target.chatMuted = action.action === "mute";
        this.changed();
        return;
      case "ban":
      case "remove":
        break;
      default:
        throw new PartyError("Unknown action.");
    }
    // A rated game's places are the players' own: nobody is removed from one
    // once its countdown has started.
    const playing =
      (this.phase === "countdown" && target.ready) || (this.phase === "round" && target.alive);
    if (this.rated && playing) throw new PartyError("Not during a rated game.", 409);
    if (action.action === "ban") this.bans.add(target.account ? `u:${target.account.uuid}` : `ip:${target.ip}`);
    this.say(null, `${target.name} was removed`);
    this.dropPlayer(target, {
      message: action.action === "ban" ? "The host banned you from this room." : "The host removed you from this room.",
      silent: true,
    });
  }

  isBanned(account, ip) {
    return this.bans.has(account ? `u:${account.uuid}` : `ip:${ip}`);
  }
}

// The fields of a view that differ from the last one sent, in the game's
// patch format; null when the client should get a whole snapshot instead.
export function diffViews(prev, next) {
  if (!prev || prev.code !== next.code) return null;
  const patch = { base: prev.version, v: next.version, now: next.now };
  const set = {};
  for (const key of Object.keys(next)) {
    if (key === "players" || key === "events" || key === "chat" || key === "version" || key === "now") continue;
    if (!jsonEqual(prev[key], next[key])) set[key] = next[key];
  }
  for (const key of Object.keys(prev)) if (!(key in next)) set[key] = undefined;
  if (Object.keys(set).length) patch.set = set;
  const before = new Map(prev.players.map((p) => [p.id, p]));
  const changed = next.players.filter((p) => !jsonEqual(before.get(p.id), p));
  const ids = new Set(next.players.map((p) => p.id));
  const drop = prev.players.filter((p) => !ids.has(p.id)).map((p) => p.id);
  if (changed.length) patch.players = changed;
  if (drop.length) patch.drop = drop;
  const lastEvent = prev.events.at(-1)?.seq ?? 0;
  const newEvents = next.events.filter((e) => e.seq > lastEvent);
  if (newEvents.length) {
    patch.events = newEvents;
    patch.eventsLength = next.events.length;
  }
  const lastChat = prev.chat.at(-1)?.id ?? 0;
  const newChat = next.chat.filter((c) => c.id > lastChat);
  if (newChat.length) {
    patch.chat = newChat;
    patch.chatLength = next.chat.length;
  }
  return patch;
}
