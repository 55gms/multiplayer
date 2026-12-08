import { spawn } from "node:child_process";
import { once } from "node:events";
import { createServer } from "node:net";
import { fileURLToPath } from "node:url";
import { setTimeout as delay } from "node:timers/promises";
import WebSocket from "ws";

const root = fileURLToPath(new URL("../../", import.meta.url));
const rustBinary = process.env.MP_RUST_BIN || fileURLToPath(new URL("../../rust/app/target/debug/app", import.meta.url));
const active = new Map();

async function freePort() {
  const server = createServer();
  server.listen({ host: "127.0.0.1", port: 0 });
  await once(server, "listening");
  const { port } = server.address();
  await new Promise((resolve, reject) => server.close((error) => error ? reject(error) : resolve()));
  return port;
}

async function start(command, args, overrides) {
  const port = await freePort();
  const base = `http://127.0.0.1:${port}`;
  const env = { ...process.env };
  for (const name of Object.keys(env)) {
    if (name.startsWith("RUST_ANYTHING_")) delete env[name];
  }
  Object.assign(env, {
    MP_SHARED_SECRET: "",
    MP_TOKEN_SECRET: "local-parity-photon-test-secret",
    MP_1V1_REMOTE_URL: "off",
    MP_SK_REMOTE: "off",
    MP_DEBUG: "0",
    ...overrides,
    HOST: "127.0.0.1",
    PORT: String(port),
  });
  const child = spawn(command, args, { cwd: root, env, stdio: ["ignore", "pipe", "pipe"] });
  active.set(base, new Set());
  let details = "";
  for (const output of [child.stdout, child.stderr]) {
    output.on("data", (chunk) => { details = (details + chunk).slice(-4096); });
  }
  let failure;
  const exited = new Promise((resolve) => {
    child.once("error", (error) => { failure = error; resolve(); });
    child.once("exit", () => resolve());
  });
  async function stop() {
    for (const socket of active.get(base) ?? []) socket.terminate();
    active.delete(base);
    if (!child.pid || child.exitCode !== null || child.signalCode !== null) return;
    child.kill("SIGTERM");
    const timeout = delay(1000, false, { ref: false });
    if (!(await Promise.race([exited.then(() => true), timeout]))) {
      child.kill("SIGKILL");
      await exited;
    }
  }
  try {
    for (let attempts = 0; attempts < 100; attempts++) {
      if (failure) throw failure;
      if (child.exitCode !== null || child.signalCode !== null) {
        throw new Error(`${command} exited while starting\n${details}`);
      }
      try {
        const response = await fetch(`${base}/api/mp/health`, { signal: AbortSignal.timeout(250) });
        if (response.ok && (await response.json()).ok) return { base, stop };
      } catch {}
      await delay(25);
    }
    throw new Error(`${command} never became ready\n${details}`);
  } catch (error) {
    await stop();
    throw error;
  }
}

export async function withServers(_t, run, env = {}) {
  const children = await Promise.allSettled([
    start(process.execPath, ["."], env),
    start(rustBinary, [], env),
  ]);
  try {
    const [js, rust] = children.map((entry) => {
      if (entry.status === "rejected") throw entry.reason;
      return entry.value.base;
    });
    return await run({ js, rust });
  } finally {
    await Promise.allSettled(children.filter((child) => child.status === "fulfilled").map((child) => child.value.stop()));
  }
}

export async function open(base, path, protocols) {
  const url = new URL(path, base);
  url.protocol = "ws:";
  const ws = new WebSocket(url, protocols, { handshakeTimeout: 3000, perMessageDeflate: false });
  const clients = active.get(base);
  clients?.add(ws);
  const messages = [];
  let waiter;
  let disconnected;
  const closed = new Promise((resolve) => {
    ws.once("close", (code, reason) => {
      clients?.delete(ws);
      disconnected = { code, reason: String(reason) };
      waiter?.reject(new Error(`WebSocket ${path} closed with ${code} ${reason}`));
      resolve(disconnected);
    });
  });
  ws.on("error", (error) => waiter?.reject(error));
  ws.on("message", (data, binary) => {
    const frame = { data: Buffer.from(data), binary };
    if (waiter?.accept(frame)) return;
    messages.push(frame);
    if (messages.length > 2048) messages.shift();
  });
  try {
    await once(ws, "open");
  } catch (error) {
    ws.terminate();
    throw error;
  }

  function next(predicate = () => true, timeoutMs = 3000) {
    const index = messages.findIndex(predicate);
    if (index >= 0) return Promise.resolve(messages.splice(index, 1)[0]);
    if (disconnected) return Promise.reject(new Error(`WebSocket ${path} closed with ${disconnected.code}`));
    if (waiter) throw new Error("Only one frame can be awaited at a time on a socket");
    return new Promise((resolve, reject) => {
      const finish = (handler, value) => {
        clearTimeout(timer);
        waiter = undefined;
        handler(value);
      };
      const timer = setTimeout(() => finish(reject, new Error(`No matching frame from ${path} in ${timeoutMs} ms`)), timeoutMs);
      waiter = {
        accept(frame) {
          try {
            if (!predicate(frame)) return false;
          } catch (error) {
            finish(reject, error);
            return true;
          }
          finish(resolve, frame);
          return true;
        },
        reject(error) { finish(reject, error); },
      };
    });
  }

  return {
    send(data) { ws.send(data); },
    sendJson(value) { ws.send(JSON.stringify(value)); },
    next,
    async json(predicate = () => true, timeoutMs) {
      const frame = await next(({ data, binary }) => !binary && predicate(JSON.parse(data)), timeoutMs);
      return JSON.parse(frame.data);
    },
    close() { ws.close(); },
    closed(timeoutMs = 3000) {
      return Promise.race([
        closed,
        delay(timeoutMs, undefined, { ref: false }).then(() => { throw new Error(`WebSocket ${path} did not close`); }),
      ]);
    },
  };
}
