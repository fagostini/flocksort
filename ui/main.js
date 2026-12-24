// File names are untrusted: always textContent / properties, never innerHTML.
const { invoke, convertFileSrc } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const $ = (id) => document.getElementById(id);

// Formats the webview can display. HEIC/RAW etc. fall back to an extension badge.
const IMG = new Set(["jpg", "jpeg", "png", "gif", "webp", "bmp", "svg", "avif"]);
// Small stroke icon set (24×24). Constant strings only, so innerHTML here is safe.
const ICONS = {
  map: '<path d="M4 5h4c6 0 6 5 12 5M4 19h4c6 0 6-5 12-5M4 12h16"/>',
  folder: '<path d="M3 7.5A2.5 2.5 0 0 1 5.5 5H9l2 2h7.5A2.5 2.5 0 0 1 21 9.5v7a2.5 2.5 0 0 1-2.5 2.5h-13A2.5 2.5 0 0 1 3 16.5Z"/>',
  existing: '<path d="M3 7.5A2.5 2.5 0 0 1 5.5 5H9l2 2h7.5A2.5 2.5 0 0 1 21 9.5v7a2.5 2.5 0 0 1-2.5 2.5h-13A2.5 2.5 0 0 1 3 16.5Z"/><path d="M8 13h7m-2.5-2.5L15 13l-2.5 2.5"/>',
  new: '<path d="M3 7.5A2.5 2.5 0 0 1 5.5 5H9l2 2h7.5A2.5 2.5 0 0 1 21 9.5v7a2.5 2.5 0 0 1-2.5 2.5h-13A2.5 2.5 0 0 1 3 16.5Z"/><path d="M12 10v6m-3-3h6"/>',
  rule: '<path d="M7 3.5h10a1 1 0 0 1 1 1V21l-6-4-6 4V4.5a1 1 0 0 1 1-1Z"/>',
  type: '<rect x="4" y="4" width="7" height="7" rx="1.5"/><rect x="13" y="4" width="7" height="7" rx="1.5"/><rect x="4" y="13" width="7" height="7" rx="1.5"/><rect x="13" y="13" width="7" height="7" rx="1.5"/>',
  undo: '<path d="M9 14 4 9l5-5"/><path d="M4 9h10.5a5.5 5.5 0 0 1 0 11H11"/>',
  trash: '<path d="M4 7h16M10 11v6m4-6v6M9 7V4.5h6V7M6 7l1 12.5h10L18 7"/>',
  image: '<rect x="3.5" y="5" width="17" height="14" rx="2"/><circle cx="9" cy="10" r="1.5"/><path d="m4 17 5-4.5 4 3.5 3-2.5 4 3.5"/>',
  arrow: '<path d="M5 12h14m-6-6 6 6-6 6"/>',
  chevron: '<path d="m6 9 6 6 6-6"/>',
  left: '<path d="m15 6-6 6 6 6"/>',
  right: '<path d="m9 6 6 6-6 6"/>',
  close: '<path d="M6 6l12 12M18 6 6 18"/>',
  sparkle: '<path d="M12 3.5 13.9 9l5.6 2-5.6 2L12 18.5 10.1 13l-5.6-2 5.6-2Z"/>',
  more: '<circle cx="5.5" cy="12" r="1.2"/><circle cx="12" cy="12" r="1.2"/><circle cx="18.5" cy="12" r="1.2"/>',
};
function icon(name, cls = "") {
  const s = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  s.setAttribute("viewBox", "0 0 24 24");
  s.setAttribute("class", `icon ${cls}`);
  s.setAttribute("aria-hidden", "true");
  s.innerHTML = ICONS[name];
  return s;
}
document.querySelectorAll("[data-icon]").forEach((e) => e.replaceChildren(icon(e.dataset.icon)));

const KIND = {
  rule: { name: "Matches your rule" },
  existing: { name: "Join existing folder" },
  new: { name: "New folder" },
  type: { name: "Sort by type" },
};
const VERB = { rule: "Rule: to", existing: "Join", new: "New folder", type: "Sort into" };
const FILE_ACTIONS = [["move", "Move"], ["keep", "Keep"], ["trash", "Delete"]];
const REF_ACTIONS = [["keep", "Keep"], ["trash", "Delete"]];

let root = null;
// Backend groups + UI state: g.on (group included), g.preview, f.action / ref.action.
let groups = [];
let sel = null; // group shown in the detail pane; null = the before/after map
let rows = new Map(); // group -> its row in the list: { node, pick, sync }
let cards = []; // API of the card in the detail pane (none or one): { g, setPreview, sync, setList }
let filter = "";
let showPreviews = localStorage.getItem("previews") === "1"; // off by default

// Files the user chose to Keep at apply time, per folder: proposed again next scan, but pre-set to Keep.
// ponytail: localStorage, so it's lost if the folder is renamed or the app's data is cleared.
const keptKey = () => `kept:${root}`;
const loadKept = () => new Set(JSON.parse(localStorage.getItem(keptKey()) || "[]"));
// Folders the user chose to look inside (their contents are proposed one by one); "*" = all.
const openKey = () => `open:${root}`;
const loadOpen = () => JSON.parse(localStorage.getItem(openKey()) || "[]");
const saveOpen = (list) => localStorage.setItem(openKey(), JSON.stringify(list));

// ---------- helpers ----------
const join = (...p) => p.filter(Boolean).join("/");
const base = (p) => p.split("/").pop();
const parent = (p) => p.split("/").slice(0, -1).join("/");
const ext = (p) => { const n = base(p), i = n.lastIndexOf("."); return i > 0 ? n.slice(i + 1).toLowerCase() : ""; };
const isImg = (p) => IMG.has(ext(p));
const isPdf = (p) => ext(p) === "pdf";
// Opens in the viewer: images, and PDFs when pdftoppm can render their first page.
const viewable = (p) => isImg(p) || (isPdf(p) && tools.pdf);
// Photos that may carry a small EXIF thumbnail (fast for big folders; the only preview for HEIC/RAW).
const EXIF_IMG = new Set(["jpg", "jpeg", "tif", "tiff", "heic", "heif", "dng", "cr2", "nef", "arw", "orf", "rw2", "pef", "srw"]);
// Documents the backend can read text from (shown as a snippet).
const TEXT = new Set(["pdf", "docx", "xlsx", "pptx", "odt", "ods", "odp", "epub", "eml", "txt", "md", "csv", "tex", "rtf"]);
const hasPreview = (p) => isImg(p) || EXIF_IMG.has(ext(p)) || TEXT.has(ext(p));
const assetUrl = (rel) => convertFileSrc(`${root}/${rel}`);
const plural = (n, w) => `${n} ${w}${n === 1 ? "" : "s"}`;
const where = (dir) => dir || "top folder";

function el(tag, props = {}, ...kids) {
  const { attrs, ...rest } = props;
  const e = Object.assign(document.createElement(tag), rest);
  for (const [k, v] of Object.entries(attrs || {})) e.setAttribute(k, v);
  e.append(...kids.filter((k) => k !== null && k !== undefined));
  return e;
}

function setStatus(msg, isError = false) {
  $("status").textContent = msg;
  $("status").className = isError ? "error" : "";
}

/// Image when previews are on, otherwise (and for non-images) an extension badge.
function fullImg(rel) {
  const img = el("img", { src: assetUrl(rel), alt: "", loading: "lazy", decoding: "async" });
  img.onerror = () => img.replaceWith(badge(rel));
  return img;
}

// Run `load` once, when the node scrolls near the viewport, so only visible tiles cost anything.
const nearView = new IntersectionObserver((entries) => entries.forEach((e) => {
  if (e.isIntersecting) { nearView.unobserve(e.target); e.target.load(); }
}), { rootMargin: "300px" });
const whenVisible = (node, load) => { node.load = load; nearView.observe(node); return node; };

function thumbContent(rel, preview) {
  if (!preview || !hasPreview(rel)) return badge(rel);
  const x = ext(rel);
  if (EXIF_IMG.has(x)) {
    const holder = badge(rel);
    return whenVisible(holder, async () => {
      const buf = await invoke("thumb", { root, rel }).catch(() => null);
      if (!holder.isConnected) return;
      if (buf && buf.byteLength) {
        const img = el("img", { alt: "", src: URL.createObjectURL(new Blob([buf], { type: "image/jpeg" })) });
        img.onload = () => URL.revokeObjectURL(img.src);
        holder.replaceWith(img);
      } else if (isImg(rel)) holder.replaceWith(fullImg(rel));
    });
  }
  if (TEXT.has(x)) {
    const holder = badge(rel);
    return whenVisible(holder, async () => {
      // PDFs: rendered first page when pdftoppm is installed, otherwise a text snippet.
      const page = x === "pdf" && tools.pdf ? await invoke("thumb", { root, rel }).catch(() => null) : null;
      if (!holder.isConnected) return;
      if (page && page.byteLength) {
        const img = el("img", { alt: "", className: "page", src: URL.createObjectURL(new Blob([page], { type: "image/png" })) });
        img.onload = () => URL.revokeObjectURL(img.src);
        return holder.replaceWith(img);
      }
      const text = await invoke("snippet", { root, rel }).catch(() => null);
      if (text && holder.isConnected) holder.replaceWith(el("span", { className: "snippet", textContent: text, title: text }));
    });
  }
  return fullImg(rel);
}
const badge = (rel) => el("span", { className: `ext fam-${ext(rel) || "file"}`, textContent: ext(rel) || "file" });

/// Row of mutually exclusive buttons (Move / Keep / Delete).
function segmented(options, get, set, label) {
  const btns = options.map(([v, t]) => {
    const b = el("button", { type: "button", textContent: t, className: `seg-${v}` });
    b.onclick = () => set(v);
    return b;
  });
  const wrap = el("div", { className: "seg", attrs: { role: "group", "aria-label": label } }, ...btns);
  wrap.sync = (disabled) => btns.forEach((b, i) => {
    b.setAttribute("aria-pressed", String(get() === options[i][0]));
    b.disabled = disabled;
  });
  return wrap;
}

// ---------- progress ----------
const STAGE = {
  counting: "Counting files", reading: "Reading files", understanding: "Understanding meaning", grouping: "Grouping similar files",
  trashing: "Moving files to Trash", moving: "Moving files", restoring: "Restoring files", downloading: "Downloading the meaning model",
};
const UNIT = { downloading: " MB" };
const FIRST = { analyze: "counting", apply: "moving", undo: "restoring", download: "downloading" };
const ORDER = ["counting", "reading", "understanding", "grouping"];
let busyTimer;

/// job: "analyze" | "apply" | "undo". The panel shows only if the job takes > 0.4 s, so fast jobs don't flash it.
function busy(job) {
  clearTimeout(busyTimer);
  ["analyze", "pick", "apply"].forEach((id) => ($(id).disabled = !!job || (id === "analyze" && !root)));
  if (!job) {
    $("busy").hidden = true;
    return;
  }
  $("undo").disabled = true;
  $("stages").hidden = job !== "analyze";
  document.querySelector('[data-stage="understanding"]').hidden = !analyzeOpts().semantic;
  $("cancel").disabled = false;
  $("cancel").hidden = job === "download"; // fastembed's download can't be interrupted
  $("cancel").textContent = "Cancel";
  setProgress({ stage: FIRST[job], done: 0, total: 0 });
  busyTimer = setTimeout(() => ($("busy").hidden = false), 400);
}

function setProgress({ stage, done, total }) {
  const bar = $("bar");
  const n = (x) => x.toLocaleString();
  if (total) {
    bar.max = total;
    bar.value = done;
    $("busy-label").textContent = `${STAGE[stage]}: ${n(done)} of ${n(total)}${UNIT[stage] || ""}`;
    $("busy-pct").textContent = `${Math.floor((done * 100) / total)}%`;
  } else {
    bar.removeAttribute("value"); // indeterminate while the total is unknown
    $("busy-label").textContent = done ? `${STAGE[stage]}: ${n(done)} found so far` : `${STAGE[stage]}…`;
    $("busy-pct").textContent = "";
  }
  const at = ORDER.indexOf(stage);
  document.querySelectorAll("#stages li").forEach((li, i) => {
    li.className = i < at ? "done" : i === at ? "active" : "";
  });
}

listen("progress", (e) => setProgress(e.payload));

$("cancel").onclick = () => {
  invoke("cancel");
  $("cancel").disabled = true;
  $("cancel").textContent = "Stopping…";
};

// ---------- setup ----------
$("sim").oninput = () => ($("simval").value = `${Math.round($("sim").value * 100)}%`);

// ---------- advanced settings (remembered) ----------
const ADV = ["home-share", "folder-share", "year-split", "ignore"];
const ADV_DEFAULT = Object.fromEntries(ADV.map((id) => [id, $(id).defaultValue]));
const saveAdv = () => localStorage.setItem("advanced", JSON.stringify({
  ...Object.fromEntries(ADV.map((id) => [id, $(id).value])), ocr: $("ocr").checked, semantic: wantMeaning, model: $("model-pick").value }));
const savedAdv = JSON.parse(localStorage.getItem("advanced") || "{}");
// What the user asked for; the box is only ticked while the chosen model is downloaded.
let wantMeaning = !!savedAdv.semantic;
for (const id of ADV) {
  if (id in savedAdv) $(id).value = savedAdv[id];
  $(id).onchange = saveAdv;
}
$("ocr").checked = !!savedAdv.ocr;
$("ocr").onchange = saveAdv;
$("adv-reset").onclick = () => {
  for (const id of ADV) $(id).value = ADV_DEFAULT[id];
  $("ocr").checked = wantMeaning = false;
  $("model-pick").value = "small";
  $("model-pick").onchange(); // also saves
};
// Optional pieces: OCR needs tesseract; PDF page previews need pdftoppm; meaning needs the model.
let tools = { ocr: null, pdf: false, models: {} };
$("model-pick").value = savedAdv.model === "large" ? "large" : "small";
const modelReady = () => !!tools.models[$("model-pick").value];
const showModelDir = (dir) => {
  $("model-where").hidden = !dir;
  $("model-where").textContent = dir ? `Model saved in ${dir}` : "";
};
// Semantic grouping: ticking the box only asks; the model downloads on an explicit click.
$("model-pick").onchange = () => {
  showModelDir(tools.models[$("model-pick").value]);
  $("model-size").textContent = $("model-pick").selectedOptions[0].textContent.replace(/ model \(([^,)]+).*/, " meaning model (about $1)");
  $("semantic").checked = wantMeaning && modelReady();
  $("model-row").hidden = !(wantMeaning && !modelReady());
  saveAdv();
};
$("semantic").onchange = () => {
  wantMeaning = $("semantic").checked;
  $("model-row").hidden = !(wantMeaning && !modelReady());
  if (!$("model-row").hidden) $("semantic").checked = false; // stays off until the model is here
  saveAdv();
};
$("model-no").onclick = () => { wantMeaning = false; $("model-row").hidden = true; saveAdv(); };
$("model-get").onclick = async () => {
  const id = $("model-pick").value; // the picker is locked meanwhile, but keep the id anyway
  const lock = (on) => [$("model-get"), $("model-no"), $("model-pick"), $("semantic")].forEach((b) => (b.disabled = on));
  lock(true);
  setStatus("");
  busy("download");
  try {
    const dir = await invoke("download_model", { model: id });
    tools.models[id] = dir;
    wantMeaning = true;
    $("model-pick").value = id;
    $("model-pick").onchange(); // ticks the box, hides the row, shows the folder, saves
    setStatus(`Meaning model ready, saved in ${dir}. Analyze now also groups files by meaning, fully offline.`);
  } catch (e) {
    setStatus(`Model download failed: ${e}`, true);
  } finally {
    lock(false);
    busy(null);
    refreshUndo();
  }
};
invoke("tools").then((t) => {
  tools = t;
  $("app-version").textContent = t.version;
  $("model-pick").onchange();
  if (t.ocr) $("ocr-label").textContent += ` · ${t.ocr.replaceAll("+", ", ")}`;
  else {
    $("ocr").checked = false;
    $("ocr").disabled = true;
    $("ocr-label").textContent = "OCR unavailable: install tesseract (and poppler for PDFs)";
  }
});
// Out-of-range or empty numbers fall back to the field's limits / default.
const advNum = (id) => {
  const e = $(id), v = Number(e.value);
  return e.value === "" || Number.isNaN(v) ? Number(ADV_DEFAULT[id]) : Math.min(Number(e.max), Math.max(Number(e.min), v));
};
const analyzeOpts = () => ({
  minSim: Number($("sim").value),
  singletons: $("single").checked,
  homeShare: advNum("home-share") / 100,
  folderShare: advNum("folder-share") / 100,
  yearSplitMin: Math.round(advNum("year-split")),
  ignore: $("ignore").value.split(",").map((s) => s.trim()).filter(Boolean),
  ocr: $("ocr").checked && !$("ocr").disabled,
  semantic: $("semantic").checked && modelReady(),
  model: $("model-pick").value,
  open: loadOpen(),
});

$("pick").onclick = async () => {
  const p = await invoke("pick_folder");
  if (!p) return;
  root = p;
  $("root-name").textContent = p.split(/[\\/]/).filter(Boolean).pop() || p;
  $("root-name").classList.remove("muted");
  $("root").textContent = p;
  $("root").title = p;
  busy(null);
  clearResults(el("div", { className: "empty" }, el("div", { className: "empty-icon" }, icon("folder")),
    el("p", {}, el("strong", { textContent: "Press Analyze to see proposals for this folder." })),
    el("p", { className: "muted", textContent: "Nothing changes until you confirm." })));
  $("analyze").textContent = "Analyze";
  refreshUndo();
};

async function refreshUndo() {
  refreshRules(); // folder-level state, refreshed whenever the folder or its contents change
  $("undo").disabled = !root || !(await invoke("can_undo", { root }));
}

// ---------- rules (saved in the folder as .flocksort-rules.json) ----------
let rules = [];
// Watch is per session and per folder: off at start, and stopped when the folder changes or no rules remain.
let watchedRoot = "";
function setWatch(on) {
  $("watch").checked = on;
  watchedRoot = on ? root : "";
  invoke("watch", { root: root || "", ignore: analyzeOpts().ignore, on }).catch((e) => setStatus(`Watch failed: ${e}`, true));
}
$("watch").onchange = () => {
  setWatch($("watch").checked);
  setStatus($("watch").checked ? "Watching: new files matching your rules will be moved here automatically." : "Stopped watching.");
};
listen("auto-moved", ({ payload }) => {
  const dropped = dropFiles(new Set(payload.files));
  report(`Watch moved ${plural(payload.moved, "new file")} by your rules. Undo puts ${payload.moved === 1 ? "it" : "them"} back.${dropped ? ` ${plural(dropped, "file")} left your proposals; your other changes are kept.` : ""}`, payload.errors);
  refreshUndo();
});

async function refreshRules() {
  rules = root ? await invoke("rules", { root }).catch(() => []) : [];
  $("rules").hidden = !rules.length;
  if (watchedRoot && (watchedRoot !== root || !rules.length)) setWatch(false);
  $("rules-list").replaceChildren(...rules.map((r, i) => {
    const forget = el("button", { type: "button", className: "small", textContent: "Forget",
      attrs: { "aria-label": `Forget rule ${r.words.join(" ")}` } });
    forget.onclick = async () => {
      await invoke("set_rules", { root, rules: rules.filter((_, j) => j !== i) }).catch((e) => setStatus(`${e}`, true));
      refreshRules();
    };
    return el("li", {}, el("span", { textContent: `${r.family} named “${r.words.join(" ")}” → ${r.target || "top folder"}` }), forget);
  }));
}

// Folders proposed as a whole, each with "Look inside"; opened folders can be closed again.
function renderFolders(closed, open) {
  const lookInside = (list) => { saveOpen(list); $("analyze").click(); };
  const all = open.includes("*");
  const opened = all
    ? [el("button", { className: "chip", textContent: "All folders ×", title: "Go back to proposing top-level folders as a whole", onclick: () => lookInside([]) })]
    : open.map((d) => el("button", { className: "chip", textContent: `${d} ×`, title: `Stop looking inside ${d}`,
        onclick: () => lookInside(open.filter((o) => o !== d && !o.startsWith(`${d}/`))) }));
  const names = Object.keys(closed);
  const items = names.map((d) => el("button", { className: "chip", title: `Propose what's inside ${d} one by one`, onclick: () => lookInside([...open, d]) },
    icon("folder"), d, el("span", { className: "chip-n", textContent: closed[d] })));
  const parts = [];
  if (names.length) parts.push(el("details", {},
    el("summary", { className: "small" }, `${plural(names.length, "folder")} kept whole, judged by everything inside. Click one to look inside it.`),
    el("div", { className: "chips" }, ...items,
      el("button", { className: "small-btn", textContent: "Look inside all", onclick: () => lookInside(["*"]) }))));
  if (opened.length) parts.push(el("div", { className: "chips small" }, el("span", { className: "muted", textContent: "Looking inside:" }), ...opened));
  $("folders").replaceChildren(...parts);
  $("folders").hidden = !parts.length;
}

function clearResults(message) {
  $("folders").hidden = true;
  groups = [];
  cards = [];
  filter = "";
  sel = null;
  rows = new Map();
  $("list").replaceChildren();
  ["summary", "review", "tools", "map", "actionbar"].forEach((id) => ($(id).hidden = true));
  $("groups").replaceChildren(...(message ? [message] : []));
}

$("analyze").onclick = async () => {
  clearResults();
  setStatus("");
  busy("analyze");
  try {
    const opts = analyzeOpts();
    const res = await invoke("analyze", { root, opts });
    const closed = await invoke("folders", { root, ignore: opts.ignore, open: opts.open }).catch(() => ({}));
    const kept = loadKept();
    groups = res.map((g) => {
      const files = g.files.map((f) => ({ ...f, action: kept.has(f.src) ? "keep" : "move" }));
      const allKept = files.every((f) => f.action === "keep");
      return {
        ...g,
        on: !allKept,
        wasKept: allKept, // skipped last time: listed apart, below the real proposals
        files,
        already: g.already.map((src) => ({ src, action: "keep" })),
      };
    });
    // kept groups last, so new proposals come first
    groups.sort((a, b) => a.on === b.on ? 0 : a.on ? -1 : 1);
    $("analyze").textContent = "Analyze again";
    if (groups.length) render();
    else clearResults(el("div", { className: "empty" }, el("div", { className: "empty-icon" }, icon("sparkle")),
      el("p", {}, el("strong", { textContent: "Nothing to reorganise here." })),
      el("p", { className: "muted", textContent: "Try a looser grouping setting, or look inside a folder." })));
    renderFolders(closed, opts.open);
    const n = groups.reduce((t, g) => t + g.files.filter((f) => kept.has(f.src)).length, 0);
    if (n) setStatus(`${plural(n, "file")} you kept last time ${n === 1 ? "is" : "are"} set to Keep.`);
  } catch (e) {
    if (e === "cancelled") setStatus("Scan cancelled. Nothing was changed.");
    else setStatus(`Analysis failed: ${e}`, true);
  } finally {
    busy(null);
    refreshUndo();
  }
};

// ---------- group editing: move files between groups, merge, split ----------
let dragged = null; // { from: group, src } while a tile is being dragged

function rerender() {
  const list = $("list").scrollTop, detail = $("detail").scrollTop;
  render();
  $("list").scrollTop = list;
  $("detail").scrollTop = detail;
}

function moveFiles(from, srcs, to) {
  const moving = from.files.filter((f) => srcs.includes(f.src));
  if (!moving.length || from === to) return;
  from.files = from.files.filter((f) => !srcs.includes(f.src));
  to.files.push(...moving.map((f) => ({ ...f, sub: "", action: "move" })));
  for (const f of moving) if (from.dirs?.[f.src]) {
    to.dirs = { ...to.dirs, [f.src]: from.dirs[f.src] };
    to.rule_words = []; // rules match file names, never whole folders
  }
  to.on = true;
  if (!from.files.length) {
    groups.splice(groups.indexOf(from), 1);
    if (sel === from) sel = to;
  }
  rerender();
  setStatus(`${plural(moving.length, "file")} moved to “${to.label}”.`);
}

/// Files that watch just moved leave the proposals; everything else the user set stays. Returns how many left.
function dropFiles(gone) {
  const count = () => groups.reduce((n, g) => n + g.files.length + g.already.length, 0);
  const before = count();
  for (const g of groups) {
    g.files = g.files.filter((f) => !gone.has(f.src));
    g.already = g.already.filter((f) => !gone.has(f.src));
  }
  const dropped = before - count();
  if (!dropped) return 0;
  // these two show the old proposals: reopen them for the current ones
  if ($("confirm").open) $("confirm").close("");
  if ($("viewer").open) $("viewer").close();
  groups = groups.filter((g) => g.files.length);
  if (!groups.includes(sel)) sel = null;
  if (groups.length) rerender();
  else clearResults();
  return dropped;
}

function splitOff(from, srcs) {
  const label = `${from.label} 2`;
  const g = { ...from, label, kind: "new", score: 0, reason: `Split from “${from.label}” by you`,
    target: join(parent(from.target), label), files: [], already: [], on: true };
  groups.splice(groups.indexOf(from) + 1, 0, g);
  moveFiles(from, srcs, g);
}

// <select> listing the other groups; options are built on focus so big reviews stay light.
function groupPicker(g, label, extra, onPick) {
  const s = el("select", { className: "regroup", attrs: { "aria-label": label } }, el("option", { value: "", textContent: label }));
  s.onfocus = () => {
    s.replaceChildren(el("option", { value: "", textContent: label }),
      ...groups.map((o, i) => o === g ? null : el("option", { value: String(i), textContent: o.label })).filter(Boolean),
      ...extra.map(([v, t]) => el("option", { value: v, textContent: t })));
  };
  s.onchange = () => s.value && onPick(s.value);
  return s;
}

// ---------- review ----------
function render() {
  renderChips();
  const fresh = groups.filter((g) => !g.wasKept), old = groups.filter((g) => g.wasKept);
  rows = new Map(groups.map((g) => [g, listRow(g)]));
  const nodes = (gs) => gs.map((g) => rows.get(g).node);
  $("list").replaceChildren(...nodes(fresh), ...(old.length ? [el("details", { className: "skipped-groups", open: old.includes(sel) },
    el("summary", {}, `${plural(old.length, "group")} you skipped last time`), ...nodes(old))] : []));
  syncGlobalPreview();
  syncGlobalView();
  ["summary", "review", "actionbar"].forEach((id) => ($(id).hidden = false));
  applyFilter(); // also fills the detail pane
}

/// Show a group in the detail pane, or the before/after map (null).
function select(g) {
  sel = g;
  setStatus("");
  showDetail();
  $("detail").scrollTop = 0;
}

function showDetail() {
  cards = [];
  $("groups").replaceChildren(...(sel ? [renderCard(sel)] : []));
  $("tools").hidden = !sel;
  $("map").hidden = !!sel;
  $("overview").setAttribute("aria-current", String(!sel));
  rows.forEach((r, g) => r.pick.setAttribute("aria-current", String(g === sel)));
  updateTotals();
}
$("overview").onclick = () => select(null);

function setIncluded(g, on) {
  g.on = on;
  // re-including a remembered-Keep group: a group with nothing to move would be pointless
  if (on && g.files.every((f) => f.action === "keep")) g.files.forEach((f) => (f.action = "move"));
  if (sel === g) return cards[0].sync();
  rows.get(g).sync();
  updateTotals();
}

/// One line in the list: include box, name, count and destination. Files can be dropped on it.
function listRow(g) {
  const box = el("input", { type: "checkbox", attrs: { "aria-label": `Include group ${g.label}` } });
  box.onchange = () => setIncluded(g, box.checked);
  const count = el("span", { className: "muted small" });
  const to = el("span", { className: "row-to small" });
  const pick = el("button", { type: "button", className: "row-pick", onclick: () => select(g) },
    el("span", { className: "row-top" }, el("span", { className: "row-name", textContent: g.label, title: g.label }), count), to);
  const node = el("div", { className: `row kind-${g.kind}` }, box, pick);
  node.dataset.kind = g.kind;
  node.ondragover = (e) => {
    if (!dragged || dragged.from === g) return;
    e.preventDefault();
    e.dataTransfer.dropEffect = "move";
    node.classList.add("drop");
  };
  node.ondragleave = (e) => { if (!node.contains(e.relatedTarget)) node.classList.remove("drop"); };
  node.ondrop = (e) => {
    e.preventDefault();
    node.classList.remove("drop");
    if (dragged) moveFiles(dragged.from, [dragged.src], g);
  };
  const sync = () => {
    box.checked = g.on;
    node.classList.toggle("off", !g.on);
    const n = g.files.filter((f) => f.action === "move").length;
    const w = Object.keys(g.dirs || {}).length ? "item" : "file"; // whole folders count as one item
    count.textContent = n === g.files.length ? plural(n, w) : `${n} of ${plural(g.files.length, w)}`;
    to.textContent = g.on ? `${VERB[g.kind]} ${where(g.target)}` : "Skipped";
    to.title = where(g.target);
  };
  sync();
  return { node, pick, sync };
}

// ⋯ menus close on any click outside them
document.addEventListener("click", (e) => document.querySelectorAll("details.menu[open]").forEach((m) => {
  if (!m.contains(e.target)) m.open = false;
}));

function renderChips() {
  const count = (k) => groups.filter((g) => !k || g.kind === k).length;
  const chip = (k, label) => {
    const n = count(k);
    if (k && !n) return null;
    const b = el("button", { className: `chip ${k ? `kind-${k}` : ""}`, attrs: { "aria-pressed": String(filter === k) } },
      label, el("span", { className: "chip-n", textContent: n }));
    b.onclick = () => { filter = k; renderChips(); applyFilter(); };
    return b;
  };
  $("chips").replaceChildren(...[chip("", "All"), ...Object.entries(KIND).map(([k, v]) => chip(k, v.name))].filter(Boolean));
}

function applyFilter() {
  const hides = (g) => filter !== "" && g.kind !== filter;
  rows.forEach((r, g) => (r.node.hidden = hides(g)));
  if (sel && hides(sel)) sel = null;
  showDetail();
}

// Previews and Grid/List are global only: one place to set them, not one per card.
function syncGlobalPreview() { $("previews").setAttribute("aria-checked", String(showPreviews)); }
const MANY_PREVIEWS = 500; // ponytail: fixed guess, tune if real folders say otherwise
function setAllPreviews(on) {
  showPreviews = on;
  localStorage.setItem("previews", on ? "1" : "0");
  cards.forEach((c) => c.setPreview(on));
  syncGlobalPreview();
}
$("previews").onclick = () => {
  const on = $("previews").getAttribute("aria-checked") !== "true";
  const n = on ? groups.flatMap((g) => [...g.files, ...g.already]).filter((x) => hasPreview(x.src)).length : 0;
  if (n <= MANY_PREVIEWS) return setAllPreviews(on);
  $("many-previews-text").textContent = `This will show previews for ${plural(n, "file")}.`;
  $("many-previews").returnValue = "";
  $("many-previews").showModal();
};
const globalView = segmented([["list", "List"], ["grid", "Grid"]],
  () => (localStorage.getItem("view") === "grid" ? "grid" : "list"),
  (v) => { localStorage.setItem("view", v); cards.forEach((c) => c.setList(v === "list")); syncGlobalView(); }, "Layout for all groups");
$("view-all").replaceWith(globalView);
function syncGlobalView() { globalView.sync(false); }
syncGlobalView();
$("many-previews").onclose = () => { if ($("many-previews").returnValue === "ok") setAllPreviews(true); };

function renderCard(g) {
  const k = KIND[g.kind];
  const card = el("article", { className: `card kind-${g.kind}` });
  const sw = el("button", { className: "switch", type: "button", attrs: { role: "switch", "aria-label": `Include group ${g.label}` } },
    el("span", { className: "knob" }));
  const swLabel = el("span", { className: "switch-label small" });
  const pct = Math.round((g.score || 0) * 100);
  const kindIcon = el("span", { className: "kind-icon", attrs: { "aria-hidden": "true" } }, icon(g.kind));

  const moveCount = el("strong");
  const trashNote = el("span", { className: "trash-note" });
  const sources = [...new Set(g.files.map((f) => parent(f.src)))];
  const from = sources.length === 1 ? where(sources[0]) : `${sources.length} folders`;
  const target = el("input", { type: "text", className: "target", value: g.target, spellcheck: false, placeholder: "top folder",
    attrs: { "aria-label": `Destination folder for ${g.label}` } });
  const onTarget = () => {
    g.target = target.value.trim();
    sync();
  };
  target.oninput = onTarget;
  const browse = el("button", { type: "button", className: "ghost icon-btn", title: "Pick the destination folder",
    attrs: { "aria-label": `Pick the destination folder for ${g.label}` } }, icon("folder"));
  browse.onclick = async () => {
    try {
      const rel = await invoke("pick_target", { root, current: g.target });
      if (rel === null) return;
      target.value = rel;
      onTarget();
    } catch (e) {
      setStatus(String(e), true);
    }
  };
  const line = el("p", { className: "small" }, moveCount, el("span", { className: "muted", textContent: ` from ${from}` }), trashNote);
  const destination = el("div", { className: "destination" },
    el("span", { className: "small muted", textContent: "Destination folder" }), el("div", { className: "target-box" }, target, browse));

  // Rarely used card actions live in one ⋯ menu.
  // folders can't be deleted here (see tile), so "Delete" leaves them as they are
  const setAll = (a) => { g.files.forEach((f) => { if (a !== "trash" || !g.dirs?.[f.src]) f.action = a; }); sync(); };
  let remember = null;
  if (g.kind !== "rule" && g.rule_words.length) { // offered when the files share name words (what the rule will match)
    const box = el("input", { type: "checkbox", checked: !!g.remember });
    box.onchange = () => { g.remember = box.checked; };
    remember = el("label", { className: "remember small" }, box,
      el("span", { textContent: `Remember: always propose ${g.family.toLowerCase()} named like “${g.rule_words.join(" ")}” here` }));
  }
  const menu = el("details", { className: "menu" },
    el("summary", { className: "ghost icon-btn", title: "More actions", attrs: { "aria-label": `More actions for ${g.label}` } }, icon("more")),
    el("div", { className: "menu-pop" },
      el("div", { className: "tool" }, el("span", { className: "muted small", textContent: "Set all files to" }),
        el("div", { className: "btn-group", attrs: { role: "group", "aria-label": `Set all files in ${g.label}` } },
          ...FILE_ACTIONS.map(([a, t]) => { const b = el("button", { type: "button", className: `small-btn set-${a}`, textContent: t }); b.onclick = () => setAll(a); return b; }))),
      groups.length > 1 ? groupPicker(g, "Merge into…", [], (v) => moveFiles(g, g.files.map((f) => f.src), groups[Number(v)])) : null,
      remember));

  const header = el("header", {}, kindIcon,
    el("div", { className: "title" }, el("h2", { textContent: g.label }),
      el("p", { className: "muted small", textContent: [k.name, g.family, pct ? `${pct}% similar` : null].filter(Boolean).join(" · ") }),
      g.reason ? el("p", { className: "muted small", textContent: g.reason }) : null, line),
    menu, el("label", { className: "include" }, swLabel, sw));

  const setList = (on) => { g.list = on; card.classList.toggle("list", on); };
  setList(localStorage.getItem("view") !== "grid");

  // image viewer list: files to move first, then those already in the destination
  const viewItems = [
    ...g.files.filter((f) => viewable(f.src)).map((item) => ({ item, ref: false })),
    ...g.already.filter((r) => viewable(r.src)).map((item) => ({ item, ref: true })),
  ];
  const openAt = (src) => openViewer(g, viewItems, viewItems.findIndex((v) => v.item.src === src), sync);

  // tiles only say what differs from the header: their own source folder, a non-Move action
  const oneSource = sources.length === 1 ? sources[0] : null;
  const tiles = [...g.files.map((f) => tile(g, f, false, openAt, sync, oneSource)), ...g.already.map((r) => tile(g, r, true, openAt, sync))];
  const moveTiles = tiles.filter((t) => !t.ref);
  const refTiles = tiles.filter((t) => t.ref);
  const already = refTiles.length
    ? el("section", { className: "already" },
        el("h4", { className: "small muted", textContent: `Already in ${where(g.target)}`, title: "For comparison: you can delete duplicates here" }),
        el("div", { className: "tiles compact" }, ...refTiles.map((t) => t.node)))
    : null;

  // files already set to Keep (usually remembered from last time) fold away, so the ones moving stand out
  const kept = moveTiles.filter((t) => t.item.action === "keep"), active = moveTiles.filter((t) => t.item.action !== "keep");
  const keptBox = kept.length
    ? el("details", { className: "kept", open: !active.length },
        el("summary", { className: "small muted" }, `${plural(kept.length, "file")} kept where ${kept.length === 1 ? "it is" : "they are"}`),
        el("div", { className: "tiles" }, ...kept.map((t) => t.node)))
    : null;
  const body = el("div", { className: "card-body" }, active.length ? el("div", { className: "tiles" }, ...active.map((t) => t.node)) : null, keptBox, already);
  card.append(header, destination, body);

  function sync() {
    const n = g.files.filter((f) => f.action === "move").length;
    const del = [...g.files, ...g.already].filter((x) => x.action === "trash").length;
    card.classList.toggle("off", !g.on);
    sw.setAttribute("aria-checked", String(g.on));
    swLabel.textContent = g.on ? "Included" : "Skipped";
    const w = Object.keys(g.dirs || {}).length ? "item" : "file"; // whole folders count as one item
    moveCount.textContent = n === g.files.length ? plural(n, w) : `${n} of ${plural(g.files.length, w)}`;
    trashNote.textContent = g.on && del ? ` · delete ${del}` : "";
    tiles.forEach((t) => t.sync());
    rows.get(g)?.sync();
    updateTotals();
  }
  function setPreview(on) {
    g.preview = on;
    tiles.forEach((t) => t.fill());
  }
  sw.onclick = () => setIncluded(g, !g.on);
  cards.push({ g, setPreview, sync, setList });
  setPreview(showPreviews);
  sync();
  return card;
}

/// One file. `ref` = already in the destination (Keep/Delete only), otherwise Move/Keep/Delete.
function tile(g, item, ref, openAt, cardSync, oneSource) {
  const name = base(item.src);
  const inside = g.dirs?.[item.src]; // whole folder: number of files in it
  const img = !inside && viewable(item.src);
  const thumb = img
    ? el("button", { className: "thumb", type: "button", title: "Open preview", attrs: { "aria-label": `Preview ${name}` } })
    : el("div", { className: "thumb" });
  if (img) thumb.onclick = () => openAt(item.src);

  const dest = el("span", { className: "tile-dest small" });
  // ponytail: folders can't be deleted from here (Move/Keep only); delete their files after looking inside
  const opts = (ref ? REF_ACTIONS : FILE_ACTIONS).filter(([a]) => !inside || a !== "trash");
  const seg = segmented(opts, () => item.action, (a) => { item.action = a; cardSync(); }, `What to do with ${name}`);

  const meta = el("div", { className: "tile-meta" }, el("span", { className: "tile-name", textContent: name, title: item.src }));
  if (!ref && oneSource == null) meta.append(el("span", { className: "tile-from small muted", textContent: `from ${where(parent(item.src))}` }));
  meta.append(dest);
  if (inside) meta.append(el("button", { type: "button", className: "small-btn look-inside", textContent: `Look inside (${plural(inside, "file")})`,
    title: "Propose this folder's contents one by one instead of the whole folder",
    onclick: () => { saveOpen([...loadOpen().filter((o) => o !== "*"), item.src]); $("analyze").click(); } }));
  if (!ref) meta.append(groupPicker(g, "Group…", [["new", "New group"]],
    (v) => (v === "new" ? splitOff(g, [item.src]) : moveFiles(g, [item.src], groups[Number(v)]))));
  const node = el("div", { className: `tile ${ref ? "ref" : ""}` }, thumb, meta, opts.length > 1 ? seg : null);
  if (!ref) {
    node.draggable = true;
    node.title = "Drag onto another group to move it there";
    node.ondragstart = (e) => { dragged = { from: g, src: item.src }; e.dataTransfer.setData("text/plain", item.src); e.dataTransfer.effectAllowed = "move"; };
    node.ondragend = () => { dragged = null; document.querySelectorAll(".row.drop").forEach((c) => c.classList.remove("drop")); };
  }

  return {
    node,
    item,
    ref,
    fill: () => thumb.replaceChildren(inside ? el("span", { className: "ext folder-badge" }, icon("folder"), String(inside)) : thumbContent(item.src, g.preview)),
    sync() {
      node.dataset.action = g.on ? item.action : "keep";
      seg.sync(!g.on);
      // empty when it just follows the group: the header already says where
      dest.textContent = {
        move: item.sub ? `→ ${where(join(g.target, item.sub))}` : "",
        keep: ref ? "" : "Stays where it is",
        trash: "→ Trash",
      }[item.action];
    },
  };
}

const setShown = (on) => () => {
  groups.forEach((g) => {
    if (filter && g.kind !== filter) return;
    g.on = on;
    g.files.forEach((f) => (f.action = on ? "move" : "keep"));
    g.already.forEach((r) => (r.action = "keep"));
  });
  render();
};
$("inc-all").onclick = setShown(true);
$("skip-all").onclick = setShown(false);

// ---------- totals & apply ----------
function selected() {
  const on = groups.filter((g) => g.on);
  return {
    moves: on.flatMap((g) => g.files.filter((f) => f.action === "move").map((f) => ({ src: f.src, dir: join(g.target, f.sub) }))),
    trash: on.flatMap((g) => [...g.files, ...g.already].filter((x) => x.action === "trash").map((x) => x.src)),
  };
}

// "item" once whole folders are among the proposals: a folder counts as one.
const itemWord = () => (groups.some((g) => Object.keys(g.dirs || {}).length) ? "item" : "file");

function updateTotals() {
  const { moves, trash } = selected();
  const dirs = new Set(moves.map((m) => m.dir)).size;
  const parts = [];
  if (moves.length) parts.push(el("span", {}, el("strong", { textContent: plural(moves.length, itemWord()) }), ` will be moved into ${plural(dirs, "folder")}`));
  if (trash.length) parts.push(el("span", { className: "danger" }, el("strong", { textContent: plural(trash.length, "file") }), " will be deleted (to Trash)"));
  $("totals").replaceChildren(...(parts.length ? parts.flatMap((p, i) => (i ? [" · ", p] : [p])) : [el("span", { className: "muted", textContent: "Nothing selected" })]));
  $("apply").disabled = !moves.length && !trash.length;
  refreshMap();
}

// ---------- before/after map ----------
// Debounced: one render fires many syncs, and the map asks the backend which folders are new.
let mapTimer, mapRun = 0;
function refreshMap() {
  clearTimeout(mapTimer);
  const run = ++mapRun; // also drops an answer still on its way
  if (sel || !groups.length) return;
  mapTimer = setTimeout(async () => {
    const flows = mapFlows();
    const missing = new Set(await invoke("missing_dirs", { root, dirs: flows.filter((f) => !f.trash).map((f) => f.dir) }).catch(() => []));
    if (run !== mapRun) return;
    $("map").replaceChildren(
      el("div", { className: "map-head" }, el("h2", { textContent: "Now" }), el("h2", { textContent: "After" })),
      ...(flows.length ? flows.map((f) => flowRow(f, missing.has(f.dir))) : [el("p", { className: "muted", textContent: "Nothing selected: every file stays where it is." })]));
  }, 60);
}

/// One flow per destination: the included groups feeding it. Files to delete flow into the Trash, last.
function mapFlows() {
  const flows = new Map(), bin = [];
  for (const g of groups) {
    if (!g.on || (filter && g.kind !== filter)) continue;
    const moving = g.files.filter((f) => f.action === "move");
    if (moving.length) {
      const dir = g.target.trim();
      if (!flows.has(dir)) flows.set(dir, { dir, parts: [] });
      flows.get(dir).parts.push({ g, files: moving });
    }
    const trashed = [...g.files, ...g.already].filter((x) => x.action === "trash");
    if (trashed.length) bin.push({ g, files: trashed });
  }
  return [...flows.values(), ...(bin.length ? [{ trash: true, parts: bin }] : [])];
}

const LINE = 20, PAD = 8, GAP = 6, CARD = 64; // px, shared by the bands and the shapes joining them to the folder
/// File bands on the left, funnelling into one folder on the right.
function flowRow({ dir, trash, parts }, isNew) {
  const total = parts.reduce((t, p) => t + p.files.length, 0);
  const bands = parts.map((p) => {
    const shown = p.files.length <= 4 ? p.files : p.files.slice(0, 3); // never "1 more"
    return { ...p, shown, more: p.files.length - shown.length, kind: trash ? "trash" : p.g.kind,
      h: 2 * PAD + LINE * (1 + shown.length + (p.files.length > shown.length ? 1 : 0)) };
  });
  const left = bands.reduce((t, b) => t + b.h, 0) + GAP * (bands.length - 1);
  const height = Math.max(left, CARD), top = (height - CARD) / 2;
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  svg.setAttribute("viewBox", `0 0 100 ${height}`);
  svg.setAttribute("preserveAspectRatio", "none");
  svg.setAttribute("aria-hidden", "true");
  let y = (height - left) / 2, at = top;
  for (const b of bands) {
    const share = (CARD * b.files.length) / total;
    const path = document.createElementNS("http://www.w3.org/2000/svg", "path");
    path.setAttribute("class", `kind-${b.kind}`);
    path.setAttribute("d", `M0 ${y}C50 ${y} 50 ${at} 100 ${at}V${at + share}C50 ${at + share} 50 ${y + b.h} 0 ${y + b.h}Z`);
    svg.append(path);
    y += b.h + GAP;
    at += share;
  }
  const word = parts.some((p) => p.files.some((f) => p.g.dirs?.[f.src])) ? "item" : "file";
  const subs = new Set(parts.flatMap((p) => p.files.map((f) => f.sub).filter(Boolean))).size;
  const note = trash ? `${plural(total, "file")} deleted`
    : `${plural(total, word)} moved in${subs ? `, across ${plural(subs, "subfolder")}` : ""}`;
  const row = el("div", { className: "flow" },
    el("div", { className: "bands" }, ...bands.map((b) => el("button", { type: "button", className: `band kind-${b.kind}`, title: `Review ${b.g.label}`,
      onclick: () => { select(b.g); const r = rows.get(b.g); r.node.closest("details")?.setAttribute("open", ""); r.pick.focus(); } },
      el("strong", { textContent: b.g.label }),
      ...b.shown.map((f) => el("span", { textContent: base(f.src), title: f.src })),
      b.more ? el("span", { className: "muted", textContent: `and ${b.more} more` }) : null))),
    svg,
    el("div", { className: `flow-to kind-${trash ? "trash" : parts[0].g.kind}` }, icon(trash ? "trash" : isNew ? "new" : "folder"),
      el("div", {}, el("strong", { textContent: trash ? "Trash" : where(dir), title: trash ? "" : where(dir) }), el("span", { className: "muted small", textContent: note })),
      isNew ? el("span", { className: "tag new-tag", textContent: "new" }) : null));
  row.style.height = `${height}px`;
  return row;
}

/// Affected folders as an indented tree: files in (+) and out (−) per folder, "new" if it will be created.
async function changeTree(moves, trash) {
  const delta = new Map(); // dir -> [in, out]
  const bump = (d, i) => { const v = delta.get(d) || [0, 0]; v[i]++; delta.set(d, v); };
  moves.forEach((m) => { bump(m.dir, 0); bump(parent(m.src), 1); });
  trash.forEach((t) => bump(parent(t), 1));
  const dirs = new Set();
  for (const d of delta.keys()) for (let p = d; ; p = parent(p)) { dirs.add(p); if (!p) break; }
  const missing = new Set(await invoke("missing_dirs", { root, dirs: [...dirs] }).catch(() => []));
  const key = (d) => d.split("/").join("\u0001"); // sort children right after their parent
  return [...dirs].sort((a, b) => (key(a) < key(b) ? -1 : key(a) > key(b) ? 1 : 0)).map((d) => {
    const [i, o] = delta.get(d) || [0, 0];
    const isNew = missing.has(d);
    return el("li", { className: `tree-row${i || o ? "" : " untouched"}`, style: `padding-left:${12 + (d ? d.split("/").length : 0) * 18}px` },
      el("span", { className: "path with-icon" }, icon(isNew ? "new" : "folder"), d ? base(d) : $("root-name").textContent,
        isNew ? el("span", { className: "tag new-tag", textContent: "new" }) : null),
      el("span", { className: "delta small" },
        i ? el("span", { className: "plus", textContent: `+${i}`, title: `${plural(i, "file")} moved in` }) : null,
        o ? el("span", { className: "minus", textContent: `\u2212${o}`, title: `${plural(o, "file")} moved out or deleted` }) : null));
  });
}

$("apply").onclick = async () => {
  const { moves, trash } = selected();
  $("confirm-title").textContent = trash.length ? (moves.length ? `Move and delete these ${itemWord()}s?` : "Delete these files?") : `Move these ${itemWord()}s?`;
  $("confirm-text").textContent = moves.length ? `${plural(moves.length, itemWord())} will be moved. Folders after the change (+ in, \u2212 out):` : "";
  $("confirm-list").hidden = !moves.length;
  $("confirm-list").replaceChildren(...(moves.length ? await changeTree(moves, trash) : []));
  $("confirm-trash").hidden = !trash.length;
  $("confirm-trash-title").replaceChildren(icon("trash"), `${plural(trash.length, "file")} will be moved to the system Trash:`);
  const shown = trash.slice(0, 15).map((t) => el("li", { className: "path", textContent: t }));
  if (trash.length > 15) shown.push(el("li", { className: "muted", textContent: `…and ${trash.length - 15} more` }));
  $("confirm-trash-list").replaceChildren(...shown);
  $("confirm-ok").textContent = trash.length ? (moves.length ? "Move & delete" : "Delete files") : "Move files";
  $("confirm-ok").className = trash.length ? "danger-btn" : "primary";
  $("confirm").returnValue = "";
  $("confirm").showModal();
};

$("confirm").onclose = async () => {
  if ($("confirm").returnValue !== "ok") return;
  const { moves, trash } = selected();
  rememberKept();
  setStatus("");
  busy("apply");
  try {
    const newRules = groups.filter((g) => g.on && g.remember && g.files.some((f) => f.action === "move"))
      .map((g) => ({ words: g.rule_words, family: g.family, target: g.target.trim() }));
    const r = await invoke("apply", { root, moves, trash });
    if (newRules.length) {
      await invoke("set_rules", { root, rules: [...rules, ...newRules] })
        .catch((e) => setStatus(`Could not save the rule: ${e}`, true));
      refreshRules();
    }
    const word = itemWord(); // before clearResults empties the groups
    clearResults();
    const done = [r.moved && `moved ${plural(r.moved, word)}`, r.trashed && `sent ${plural(r.trashed, "file")} to the Trash`].filter(Boolean).join(" and ") || "nothing changed";
    const tail = [
      r.moved ? "Undo puts moved files back" : null,
      r.trashed ? "deleted files can be restored from your system Trash" : null,
    ].filter(Boolean).join("; ");
    report(`${r.cancelled ? "Stopped early: " : ""}${done[0].toUpperCase()}${done.slice(1)}.${tail ? ` ${tail[0].toUpperCase()}${tail.slice(1)}.` : ""}`, r.errors);
  } catch (e) {
    setStatus(`Apply failed: ${e}`, true);
  }
  busy(null);
  refreshUndo();
};

$("undo").onclick = async () => {
  setStatus("");
  busy("undo");
  try {
    const r = await invoke("undo_last", { root });
    clearResults();
    const rest = r.cancelled ? ' Stopped early: click "Undo last apply" again to restore the rest.' : "";
    report(`Restored ${plural(r.moved, "file")} to ${r.moved === 1 ? "its" : "their"} original location.${rest}`, r.errors);
  } catch (e) {
    setStatus(`Undo failed: ${e}`, true);
  }
  busy(null);
  refreshUndo();
};

/// Remember files left on Keep (in included groups, or in groups switched off); forget those now moving.
function rememberKept() {
  const kept = loadKept();
  for (const g of groups) for (const f of g.files) {
    if (!g.on || f.action === "keep") kept.add(f.src);
    else kept.delete(f.src);
  }
  localStorage.setItem(keptKey(), JSON.stringify([...kept]));
}

function report(msg, errors) {
  setStatus(errors.length ? `${msg} ${plural(errors.length, "problem")}:` : msg, errors.length > 0);
  if (errors.length) $("groups").append(el("ul", { className: "errors" }, ...errors.map((e) => el("li", { textContent: e }))));
}

// ---------- image viewer ----------
// Always shows the full image: opening it is an explicit request, whatever the preview setting.
let V = null; // { g, items, i, sync }

function openViewer(g, items, i, sync) {
  V = { g, items, i: Math.max(0, i), sync };
  showViewer();
  $("viewer").showModal();
}

function showViewer() {
  const { item, ref } = V.items[V.i];
  const name = base(item.src);
  const vimg = $("v-img");
  if (vimg.src.startsWith("blob:")) URL.revokeObjectURL(vimg.src);
  vimg.alt = name;
  if (!isPdf(item.src)) vimg.src = assetUrl(item.src);
  else {
    // PDF: first page, rendered large (the tile thumbnail is only 320px).
    vimg.removeAttribute("src");
    const want = item.src;
    invoke("thumb", { root, rel: want, size: 1800 }).then((buf) => {
      if (V?.items[V.i]?.item.src === want && buf?.byteLength) vimg.src = URL.createObjectURL(new Blob([buf], { type: "image/png" }));
    }, () => {});
  }
  $("v-name").textContent = name;
  $("v-pos").textContent = `${V.i + 1} / ${V.items.length} · ${V.g.label}`;
  $("v-path").textContent = ref
    ? `${item.src} (already in the destination)`
    : `${item.src}  →  ${join(V.g.target, item.sub, name)}`;
  const seg = segmented(ref ? REF_ACTIONS : FILE_ACTIONS, () => item.action,
    (a) => { item.action = a; V.sync(); showViewer(); }, `What to do with ${name}`);
  seg.sync(!V.g.on);
  $("v-actions").replaceChildren(seg);
  $("v-prev").disabled = V.items.length < 2;
  $("v-next").disabled = V.items.length < 2;
}

const step = (d) => { V.i = (V.i + d + V.items.length) % V.items.length; showViewer(); };
$("v-prev").onclick = () => step(-1);
$("v-next").onclick = () => step(1);
$("v-close").onclick = () => $("viewer").close();
$("viewer").addEventListener("keydown", (e) => {
  if (e.key === "ArrowLeft") step(-1);
  if (e.key === "ArrowRight") step(1);
});
$("viewer").addEventListener("click", (e) => { if (e.target === $("viewer")) $("viewer").close(); }); // backdrop
