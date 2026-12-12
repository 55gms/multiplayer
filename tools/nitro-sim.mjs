// Builds games/nitro/sim.js (the game's own authoritative 120 Hz simulation,
// input jitter buffer, bot AI and binary snapshot encoder) from nitro.car's
// client bundles, and copies mt9sAKpN.wasm alongside it.
//
//   node tools/nitro-sim.mjs ../assets-nitro/misc/nitro-car-game/assets
//
// Like tools/fartnership-sim.mjs, this trims the DOM/UI boot code, exports
// the server simulation classes and helpers, replaces the browser WASM fetch
// with a direct fs.readFileSync loader, and lets esbuild tree-shake everything
// the server does not reach (Three.js renderer, UI, WebAudio).
import { copyFileSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const OUT_DIR = path.join(here, "..", "games", "nitro");
const OUT_SIM = path.join(OUT_DIR, "sim.js");
const OUT_WASM = path.join(OUT_DIR, "mt9sAKpN.wasm");
const ESBUILD = "esbuild@0.28.1";

const assetsDir = process.argv[2];
if (!assetsDir) {
  console.error("usage: node tools/nitro-sim.mjs <path to nitro-car-game/assets>");
  process.exit(1);
}

const files = readdirSync(assetsDir);
const mainFile = files.find((f) => f.endsWith(".js") && readFileSync(path.join(assetsDir, f), "utf8").includes("https://api.nitro.car/matchmaking"));
const netFile = files.find((f) => f.endsWith(".js") && readFileSync(path.join(assetsDir, f), "utf8").includes("bot fallback match"));
const wasmFile = files.find((f) => f === "mt9sAKpN.wasm") || files.find((f) => f.endsWith(".wasm") && f !== "5ZzLvcXp.wasm");
if (!mainFile || !netFile || !wasmFile) {
  throw new Error(`Could not locate nitro.car bundles in ${assetsDir} (main=${mainFile}, net=${netFile}, wasm=${wasmFile})`);
}

let mainCode = readFileSync(path.join(assetsDir, mainFile), "utf8");
const netCode = readFileSync(path.join(assetsDir, netFile), "utf8");

// Strip Vite modulepreload polyfill (touches document.createElement).
const polyfillRe = /\(function\(\)\{let e=document\.createElement\(`link`\)[\s\S]*?\}\)\(\);/;
if (!polyfillRe.test(mainCode)) throw new Error("Vite modulepreload polyfill not found");
mainCode = mainCode.replace(polyfillRe, "");

// Cut before app/DOM boot (bO / region config / UI).
const cut = mainCode.indexOf(";Object.freeze(new Set(`AT.BE");
if (cut < 0) throw new Error("main bundle boot boundary not found");
mainCode = mainCode.slice(0, cut) + ";";

// Replace browser fetch() WASM compiler with a direct Node.js file loader.
const wasmLoaderRe = /async function (\w+)\(e\)\{let t=e===`nosimd`\?new URL\([\s\S]+?WebAssembly\.compile\(await e\.arrayBuffer\(\)\)\}catch\(t\)\{if\(e>=2\)throw t;await new Promise\(t=>setTimeout\(t,e\?2e3:500\)\)\}\}/;
const loaderMatch = mainCode.match(wasmLoaderRe);
if (!loaderMatch) throw new Error("WASM loader function not found");
const loaderName = loaderMatch[1];
mainCode = mainCode.replace(
  wasmLoaderRe,
  `async function ${loaderName}(){const{readFileSync}=await import("node:fs");return WebAssembly.compile(readFileSync(new URL("./mt9sAKpN.wasm",import.meta.url)));}`,
);

// Rewrite sibling chunk import (Three.js math used by bots/physics) to absolute path.
mainCode = mainCode.replace(/from"\.\/([A-Za-z0-9_.-]+\.js)"/g, (_, f) => `from${JSON.stringify(path.resolve(assetsDir, f))}`);

// Parse the main bundle's export map from its original tail so we don't hardcode
// minified internal names beyond the cross-chunk export interface.
const origMain = readFileSync(path.join(assetsDir, mainFile), "utf8");
const exportMatch = origMain.match(/export\{([^}]+)\};?\s*$/);
if (!exportMatch) throw new Error("main bundle export list not found");
const exportMap = new Map();
for (const entry of exportMatch[1].split(",")) {
  const [local, alias] = entry.trim().split(/\s+as\s+/);
  exportMap.set(alias || local, local);
}

// Parse C6462qav.js's import list from the main bundle.
const netImportMatch = netCode.match(/import\{([^}]+)\}from"\.\/[^"]+"/);
if (!netImportMatch) throw new Error("net chunk import list not found");
const netImports = new Map();
for (const entry of netImportMatch[1].split(",")) {
  const [imported, local] = entry.trim().split(/\s+as\s+/);
  netImports.set(imported, local || imported);
}

// Also find OD (normalizeSeatTeams), which is internal to mainCode.
const odMatch = mainCode.match(/function ([\w$]+)\(e,t\)\{if\(e==null\)return null;if\(!Array\.isArray\(e\)\|\|e\.length!==t/);
if (!odMatch) throw new Error("normalizeSeatTeams helper not found");

const neededAliases = ["A", "B", "F", "I", "J", "L", "M", "N", "P", "R", "X", "Y", "f", "g", "h", "k", "m", "p", "w", "z"];
const mainExports = neededAliases.map((alias) => {
  const local = exportMap.get(alias);
  if (!local) throw new Error(`missing main export alias ${alias}`);
  return `${local} as ${alias}`;
});
mainExports.push(`${odMatch[1]} as _seatTeams`);
mainCode += `\nexport{${mainExports.join(",")}};\n`;

// Slice the server simulation classes (attachBots, InputBuffer, MatchServer) from the net chunk.
const heStart = netCode.indexOf("function he(");
const yeEnd = netCode.indexOf(",ye=Object.freeze");
if (heStart < 0 || yeEnd < 0 || yeEnd <= heStart) throw new Error("server simulation classes not found in net chunk");

const serverAliases = ["A", "F", "I", "J", "L", "M", "N", "P", "X", "Y", "f", "k", "m", "p"];
const importSpecs = serverAliases.map((alias) => `${alias} as ${netImports.get(alias)}`);
const netEntry =
  `import{${importSpecs.join(",")}}from"./main.mjs";\n` +
  netCode.slice(heStart, yeEnd) +
  `;\nexport{ve as MatchServer,he as attachBots};\n` +
  `export{h as createSim,w as createBots,g as getMode,_seatTeams as normalizeSeatTeams,B as normalizeCarPreferences,z as DEFAULT_CAR_PREFS,R as BOT_CAR_PREFS,A as BUFFER_MODES,k as DEFAULT_BUFFER_MODE}from"./main.mjs";\n`;

const dir = mkdtempSync(path.join(tmpdir(), "nitro-sim-"));
try {
  writeFileSync(path.join(dir, "main.mjs"), mainCode);
  writeFileSync(path.join(dir, "entry.mjs"), netEntry);
  const built = execFileSync(
    "npx",
    [
      "--yes",
      ESBUILD,
      path.join(dir, "entry.mjs"),
      "--bundle",
      "--format=esm",
      "--platform=node",
      "--tree-shaking=true",
      "--legal-comments=none",
    ],
    { maxBuffer: 64 * 1024 * 1024 },
  ).toString();
  const header =
    `// Generated by tools/nitro-sim.mjs from nitro.car's ${mainFile} and ${netFile}.\n` +
    `// The game's own authoritative simulation; do not edit by hand.\n`;
  writeFileSync(OUT_SIM, header + built);
  copyFileSync(path.join(assetsDir, wasmFile), OUT_WASM);
  console.log(`wrote ${OUT_SIM} (${Math.round(built.length / 1024)} KiB) and ${OUT_WASM}`);
} finally {
  rmSync(dir, { recursive: true, force: true });
}
