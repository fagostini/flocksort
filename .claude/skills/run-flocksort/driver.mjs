#!/usr/bin/env node
// Drive the Flocksort Tauri app through tauri-driver (W3C WebDriver over HTTP). No npm deps.
// One command per invocation; the WebDriver session id is kept in a state file between calls.
//
//   node driver.mjs up                 start tauri-driver + app session (needs $DISPLAY)
//   node driver.mjs root <dir>         set the folder to organise (bypasses the native folder dialog)
//   node driver.mjs click <css>        click first element matching selector
//   node driver.mjs wait <css> [ms]    wait until a visible element matches (default 15000 ms)
//   node driver.mjs text <css>         print innerText of first match
//   node driver.mjs eval <js>          run JS in the page; use `return` to print a value (JSON)
//   node driver.mjs ss <file.png>      screenshot of the app window
//   node driver.mjs down               end session, stop tauri-driver
import { spawn } from "node:child_process";
import { existsSync, readFileSync, writeFileSync, rmSync, openSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve, dirname } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const UNIT = resolve(HERE, "../../..");
const APP = process.env.FLOCKSORT_APP || join(UNIT, "src-tauri/target/release/flocksort");
const PORT = 4444;
const BASE = `http://127.0.0.1:${PORT}`;
const STATE = join(tmpdir(), "flocksort-driver.json");
const ELEM = "element-6066-11e4-a52e-4f735466cecf";

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const state = () => (existsSync(STATE) ? JSON.parse(readFileSync(STATE, "utf8")) : {});

async function wd(method, path, body) {
  const r = await fetch(BASE + path, { method, headers: { "content-type": "application/json" }, body: body && JSON.stringify(body) });
  const j = await r.json().catch(() => ({}));
  if (!r.ok) throw new Error(`${method} ${path}: ${j.value?.error || r.status} ${j.value?.message || ""}`);
  return j.value;
}
const sid = () => {
  const s = state().session;
  if (!s) throw new Error("no session: run `up` first");
  return `/session/${s}`;
};
const exec = (script, args = []) => wd("POST", `${sid()}/execute/sync`, { script, args });
const find = (css) => wd("POST", `${sid()}/element`, { using: "css selector", value: css }).then((e) => e[ELEM]);

const cmds = {
  async up() {
    if (!process.env.DISPLAY) throw new Error("DISPLAY not set: start Xvfb first (see SKILL.md)");
    if (!existsSync(APP)) throw new Error(`app binary missing: ${APP} (cargo build --release in src-tauri)`);
    const log = openSync(join(tmpdir(), "flocksort-tauri-driver.log"), "a");
    const td = spawn("tauri-driver", ["--port", String(PORT)], { detached: true, stdio: ["ignore", log, log] });
    td.unref();
    for (let i = 0; ; i++) {
      try { await fetch(`${BASE}/status`); break; } catch { if (i > 50) throw new Error("tauri-driver did not start"); await sleep(200); }
    }
    const s = await wd("POST", "/session", { capabilities: { alwaysMatch: { "tauri:options": { application: APP } } } });
    writeFileSync(STATE, JSON.stringify({ session: s.sessionId, pid: td.pid }));
    await cmds.wait("#analyze");
    console.log(`session ${s.sessionId}`);
  },
  async root(dir) {
    // pick_folder opens a native GTK dialog WebDriver can't reach; set the page state it would set.
    // Image previews stay off: the asset-protocol scope is only granted by the real dialog.
    const abs = resolve(dir);
    await exec(`root = arguments[0];
      $("root-name").textContent = root.split("/").filter(Boolean).pop();
      $("root-name").classList.remove("muted");
      $("root").textContent = root;
      busy(null); clearResults(); return refreshUndo();`, [abs]);
    console.log(abs);
  },
  async click(css) { await wd("POST", `${sid()}/element/${await find(css)}/click`, {}); },
  async wait(css, ms = "15000") {
    const end = Date.now() + Number(ms);
    while (Date.now() < end) {
      const ok = await exec(`const e = document.querySelector(arguments[0]); return !!e && !!(e.offsetWidth || e.offsetHeight || e.getClientRects().length);`, [css]);
      if (ok) return;
      await sleep(150);
    }
    throw new Error(`timeout waiting for ${css}`);
  },
  async text(css) { console.log(await exec(`return document.querySelector(arguments[0])?.innerText ?? null`, [css])); },
  async eval(js) { const v = await exec(js); if (v !== null && v !== undefined) console.log(JSON.stringify(v, null, 2)); },
  async ss(file) {
    writeFileSync(file, Buffer.from(await wd("GET", `${sid()}/screenshot`), "base64"));
    console.log(resolve(file));
  },
  async down() {
    const { session, pid } = state();
    if (session) await wd("DELETE", `/session/${session}`).catch(() => {});
    if (pid) try { process.kill(-pid); } catch { try { process.kill(pid); } catch {} }
    rmSync(STATE, { force: true });
  },
};

const [cmd, ...args] = process.argv.slice(2);
if (!cmds[cmd]) {
  console.error(readFileSync(fileURLToPath(import.meta.url), "utf8").split("\n").slice(1, 13).join("\n"));
  process.exit(2);
}
cmds[cmd](...args).catch((e) => { console.error(String(e.message || e)); process.exit(1); });
