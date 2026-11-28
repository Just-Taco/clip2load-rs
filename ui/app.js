"use strict";

// ------------------------------------------------------------------ bridge
const TAURI = window.__TAURI__;
const invoke = (cmd, args) => TAURI.core.invoke(cmd, args);
const listen = (ev, fn) => TAURI.event.listen(ev, fn);

const $ = (id) => document.getElementById(id);
const esc = (s) =>
  String(s ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]);
const plural = (n, one, many = one + "s") => `${Number(n).toLocaleString()} ${n === 1 ? one : many}`;
const icon = (id, cls = "size-4", extra = 'fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"') =>
  `<svg viewBox="0 0 24 24" class="${cls}" ${extra}><use href="#i-${id}"/></svg>`;

function humanSize(b) {
  const u = ["B", "KB", "MB", "GB"];
  let i = 0;
  while (b >= 1024 && i < u.length - 1) { b /= 1024; i++; }
  return i === 0 ? `${b} B` : `${b.toFixed(1)} ${u[i]}`;
}
function fmtDate(ms) {
  if (!ms) return "";
  const d = new Date(ms);
  const now = new Date();
  const time = d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  if (d.toDateString() === now.toDateString()) return `Today ${time}`;
  const y = new Date(now); y.setDate(now.getDate() - 1);
  if (d.toDateString() === y.toDateString()) return `Yesterday ${time}`;
  return d.toLocaleDateString([], { day: "numeric", month: "short", year: d.getFullYear() === now.getFullYear() ? undefined : "numeric" }) + ` ${time}`;
}
function fmtSession(name) {
  const m = /^(\d{4})-(\d{2})-(\d{2})_(\d{2})-(\d{2})-(\d{2})/.exec(name);
  if (!m) return name;
  const d = new Date(+m[1], +m[2] - 1, +m[3], +m[4], +m[5], +m[6]);
  return d.toLocaleString([], { dateStyle: "medium", timeStyle: "short" });
}

// ------------------------------------------------------------------- state
const S = {
  dir: "", dirExists: true, isDefaultDir: true,
  clips: [],
  selected: new Set(),
  lastClicked: null,
  scans: new Map(),     // path -> { resources: [...], error }
  scanning: new Set(),
  fixed: new Map(),     // path -> patches (this session)
  failed: new Map(),    // path -> error
  blocked: [],
  coverage: new Map(),  // name -> { covered, exact, rule }
  settings: { caseInsensitive: false, textFill: false, replacement: "REMOVED" },
  busy: null,           // { label, done, total }
  backupsDir: "",
  log: [],
  unseenErrors: 0,
};

// ---------------------------------------------------------------------- log
function log(level, text) {
  const time = new Date().toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit" });
  S.log.push({ time, level, text });
  if (S.log.length > 3000) S.log.splice(0, 500);
  if (level === "error" && !$("dlgLog").open) { S.unseenErrors++; }
  renderLogDot();
  if ($("dlgLog").open) renderLog();
}
function renderLogDot() { $("logDot").classList.toggle("hidden", S.unseenErrors === 0); }
function renderLog() {
  const tag = { info: "text-neutral-500", ok: "text-neutral-200", warn: "text-neutral-300", error: "text-red-400" };
  const mark = { info: "·", ok: "✓", warn: "!", error: "✕" };
  $("logList").innerHTML = S.log.length
    ? S.log.map((l) => `<div class="flex gap-3"><span class="text-neutral-600">${l.time}</span><span class="w-3 ${tag[l.level]}">${mark[l.level]}</span><span class="${l.level === "error" ? "text-red-300" : "text-neutral-300"} break-all">${esc(l.text)}</span></div>`).join("")
    : `<div class="py-10 text-center font-sans text-neutral-600">Nothing yet.</div>`;
  $("logList").scrollTop = $("logList").scrollHeight;
}

let toastTimer;
function toast(text) {
  const t = $("toast");
  t.textContent = text;
  t.classList.remove("hidden");
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => t.classList.add("hidden"), 2600);
}

function confirmBox({ title, body, ok }) {
  const d = $("dlgConfirm");
  $("confirmTitle").textContent = title;
  $("confirmBody").innerHTML = body;
  $("confirmOk").textContent = ok;
  d.returnValue = "";
  d.showModal();
  return new Promise((res) => d.addEventListener("close", () => res(d.returnValue === "ok"), { once: true }));
}

// --------------------------------------------------------------- derived
function visibleClips() {
  const f = $("clipFilter").value.trim().toLowerCase();
  return f ? S.clips.filter((c) => c.name.toLowerCase().includes(f)) : S.clips;
}
function selectedClips() { return S.clips.filter((c) => S.selected.has(c.path)); }

/** Resources referenced by the selected clips, merged. */
function aggregate() {
  const rank = { map: 0, assets: 1, script: 2 };
  const out = new Map();
  for (const c of selectedClips()) {
    const sc = S.scans.get(c.path);
    if (!sc) continue;
    for (const r of sc.resources) {
      const e = out.get(r.name);
      if (!e) out.set(r.name, { name: r.name, kind: r.kind, clips: 1, files: r.files });
      else {
        e.clips++;
        e.files = Math.max(e.files, r.files);
        if (rank[r.kind] < rank[e.kind]) e.kind = r.kind;
      }
    }
  }
  return [...out.values()].sort((a, b) => rank[a.kind] - rank[b.kind] || a.name.localeCompare(b.name));
}
const isCovered = (name) => S.coverage.get(name)?.covered ?? false;

// ---------------------------------------------------------------- render
function render() {
  renderClips();
  renderResources();
  renderRules();
  renderAction();
}

function renderDir() {
  $("dirPath").textContent = "‎" + S.dir; // keep the end of the path visible (rtl) without flipping it
  $("dirPath").title = S.dir;
  $("dirLabel").textContent = S.isDefaultDir ? "GTA V clips folder" : "Clips folder";
}

function clipStatus(c) {
  if (S.scanning.has(c.path)) return `<span class="pill border-neutral-800 text-neutral-500"><span class="spinner"></span>Checking</span>`;
  if (S.failed.has(c.path)) return `<span class="pill border-red-500/40 text-red-300" title="${esc(S.failed.get(c.path))}">Error</span>`;
  const sc = S.scans.get(c.path);
  if (sc?.error) return `<span class="pill border-red-500/40 text-red-300" title="${esc(sc.error)}">Can't read</span>`;
  if (!sc) return "";
  const maps = sc.resources.filter((r) => r.kind === "map").length;
  if (maps === 0 && S.fixed.has(c.path)) return `<span class="pill border-white bg-white text-black">${icon("check", "size-3", 'fill="none" stroke="currentColor" stroke-width="3" stroke-linecap="round" stroke-linejoin="round"')}Fixed</span>`;
  if (maps === 0) return `<span class="pill border-neutral-800 text-neutral-500" title="No server map references found. This clip should already open in story mode.">No server maps</span>`;
  return `<span class="pill border-neutral-600 text-neutral-200" title="This clip uses ${plural(maps, "server map")}. Fix it to make it load.">${icon("map", "size-3")}${plural(maps, "server map")}</span>`;
}

function renderClips() {
  const list = visibleClips();
  const box = $("clipList");
  if (!S.dirExists && S.clips.length === 0) {
    box.innerHTML = emptyState("folder", "Clips folder not found",
      S.isDefaultDir
        ? "GTA V's clips folder doesn't exist on this PC yet. Pick the folder where your <span class='kbd'>.clip</span> files are."
        : "This folder doesn't exist any more. Pick another one.",
      `<button class="btn" data-act="pick-folder">Choose folder…</button>${S.isDefaultDir ? "" : `<button class="btn-ghost" data-act="default-folder">Use GTA V default</button>`}`);
  } else if (S.clips.length === 0) {
    box.innerHTML = emptyState("film", "No clips here",
      "Save a clip in the Rockstar Editor, or choose the folder you copied your clips into.",
      `<button class="btn" data-act="pick-folder">Choose folder…</button>`);
  } else if (list.length === 0) {
    box.innerHTML = `<div class="py-10 text-center text-xs text-neutral-600">No clips match “${esc($("clipFilter").value)}”.</div>`;
  } else {
    box.innerHTML = list.map((c, i) => {
      const sel = S.selected.has(c.path);
      return `<div data-idx="${i}" class="clip group flex cursor-pointer items-center gap-3 rounded-lg px-2.5 py-2 ${sel ? "bg-neutral-800/70" : "hover:bg-neutral-900"}">
        <input type="checkbox" tabindex="-1" ${sel ? "checked" : ""} class="pointer-events-none">
        <div class="min-w-0 flex-1">
          <div class="truncate text-[13px] ${sel ? "text-white" : "text-neutral-300"}" title="${esc(c.path)}">${esc(c.name.replace(/\.clip$/i, ""))}</div>
          <div class="text-[11px] text-neutral-500">${esc(fmtDate(c.modified))} · ${humanSize(c.size)}</div>
        </div>
        ${clipStatus(c)}
      </div>`;
    }).join("");
  }
  const n = S.selected.size;
  $("clipCount").textContent = S.clips.length
    ? `${n ? `${n} of ` : ""}${plural(S.clips.length, "clip")}${n ? " selected" : ""}`
    : "";
  $("btnSelAll").disabled = list.length === 0;
  $("btnSelNone").disabled = n === 0;
  setStep("step1", n > 0);
}

function emptyState(ic, title, body, actions = "") {
  return `<div class="flex h-full flex-col items-center justify-center gap-2 px-6 py-10 text-center">
    <div class="mb-1 flex size-10 items-center justify-center rounded-xl border border-neutral-800 text-neutral-400">${icon(ic, "size-5")}</div>
    <div class="text-[13px] font-medium text-neutral-200">${title}</div>
    <div class="max-w-xs text-xs leading-relaxed text-neutral-500">${body}</div>
    ${actions ? `<div class="mt-2 flex gap-2">${actions}</div>` : ""}
  </div>`;
}

function setStep(id, done) { $(id).classList.toggle("step-done", done); }

function renderResources() {
  const sel = selectedClips();
  const pending = sel.some((c) => S.scanning.has(c.path) || !S.scans.has(c.path));
  const all = aggregate();
  const maps = all.filter((r) => r.kind === "map");
  const others = all.length - maps.length;
  const showOther = $("showOther").checked;
  const f = $("resFilter").value.trim().toLowerCase();
  const rows = (showOther ? all : maps).filter((r) => !f || r.name.toLowerCase().includes(f));

  const empty = $("resEmpty"), main = $("resMain");
  let emptyHtml = null;
  if (sel.length === 0) {
    emptyHtml = emptyState("arrow-left", "Start by picking clips",
      "Tick one or more clips on the left. They're checked for FiveM server maps, which then show up here.");
  } else if (pending && all.length === 0) {
    emptyHtml = `<div class="flex items-center gap-2 text-xs text-neutral-400"><span class="spinner"></span>Looking inside ${plural(sel.length, "clip")}…</div>`;
  } else if (all.length === 0) {
    emptyHtml = emptyState("check", "Nothing to remove",
      `${sel.length === 1 ? "This clip doesn't" : "These clips don't"} reference any FiveM server resources, so ${sel.length === 1 ? "it" : "they"} should open in story mode as they are.`);
  } else if (maps.length === 0 && !showOther) {
    emptyHtml = emptyState("check", "No server maps left",
      `${sel.length === 1 ? "This clip" : "These clips"} should now open in story mode. ${plural(others, "other server file")} remain${others === 1 ? "s" : ""}; they usually don't stop a clip loading.`,
      `<button class="btn" data-act="show-other">Show them anyway</button>`);
  }
  if (emptyHtml !== null) {
    empty.innerHTML = emptyHtml;
    empty.classList.remove("hidden"); empty.classList.add("flex");
    main.classList.add("hidden"); main.classList.remove("flex");
    setStep("step2", S.blocked.length > 0 && sel.length > 0);
    return;
  }
  empty.classList.add("hidden"); empty.classList.remove("flex");
  main.classList.remove("hidden"); main.classList.add("flex");

  $("otherCount").textContent = others ? `(${others})` : "";
  const unticked = rows.filter((r) => !isCovered(r.name)).length;
  $("btnResAllLabel").textContent = unticked ? `Tick all (${unticked})` : "Tick all";
  $("btnResAll").disabled = unticked === 0;
  $("btnResNone").disabled = !rows.some((r) => S.coverage.get(r.name)?.exact);

  const kindLabel = { map: "Map", assets: "Assets", script: "Script" };
  const kindTitle = {
    map: "Map data (.ymap, .ytyp, collisions). This is what usually stops a clip loading.",
    assets: "Streamed props, vehicles, peds or textures.",
    script: "Server scripts only. Rarely matters for loading.",
  };
  $("resList").innerHTML = rows.length
    ? rows.map((r) => {
        const cov = S.coverage.get(r.name) || {};
        const viaRule = cov.covered && !cov.exact;
        return `<label data-res="${esc(r.name)}" class="grid cursor-pointer grid-cols-[28px_1fr_90px_80px_70px] items-center border-b border-neutral-900 px-2 py-1.5 hover:bg-neutral-900/70 ${viaRule ? "cursor-default" : ""}" ${viaRule ? `title="Already removed by the rule “${esc(cov.rule)}” in your list"` : ""}>
          <input type="checkbox" ${cov.covered ? "checked" : ""} ${viaRule ? "disabled" : ""}>
          <span class="truncate font-mono text-[12.5px] ${cov.covered ? "text-white" : "text-neutral-400"}">${esc(r.name)}${viaRule ? ` <span class="font-sans text-[11px] text-neutral-500">via ${esc(cov.rule)}</span>` : ""}</span>
          <span title="${kindTitle[r.kind]}" class="text-xs ${r.kind === "map" ? "text-neutral-300" : "text-neutral-500"}">${kindLabel[r.kind]}</span>
          <span class="text-right text-xs text-neutral-400 tabular-nums">${r.clips}/${sel.length}</span>
          <span class="text-right text-xs text-neutral-500 tabular-nums">${r.files}</span>
        </label>`;
      }).join("")
    : `<div class="py-8 text-center text-xs text-neutral-600">${f ? `Nothing matches “${esc(f)}”.` : `No map resources. Turn on “Also show non-map files” to see the other ${others}.`}</div>`;

  setStep("step2", maps.length > 0 && maps.every((r) => isCovered(r.name)));
}

function renderRules() {
  $("ruleCount").textContent = S.blocked.length;
  $("btnExport").disabled = S.blocked.length === 0;
  $("btnClear").disabled = S.blocked.length === 0;
  $("ruleChips").innerHTML = S.blocked.length
    ? S.blocked.map((b) => `<span class="inline-flex h-6 items-center gap-1 rounded-md border border-neutral-800 bg-neutral-900 pr-1 pl-2 font-mono text-xs text-neutral-200">${esc(b)}<button data-rm="${esc(b)}" class="rounded p-0.5 text-neutral-500 hover:bg-neutral-700 hover:text-white" title="Remove from list">${icon("x", "size-3")}</button></span>`).join("")
    : `<span class="text-xs text-neutral-600">The list is empty. Tick resources above, or type a name.</span>`;
}

function renderAction() {
  const sel = selectedClips();
  const rules = S.blocked.length;
  const busy = !!S.busy;
  const missing = aggregate().filter((r) => r.kind === "map" && !isCovered(r.name)).length;

  let summary;
  if (sel.length === 0) summary = "Pick at least one clip in step 1.";
  else if (rules === 0) summary = "Tick at least one resource to remove in step 2.";
  else summary = `${plural(sel.length, "clip")} selected · ${plural(rules, "rule")} on your removal list. Each changed clip is backed up before it's patched.`;
  $("actionSummary").textContent = summary;

  const warn = $("actionWarn");
  if (sel.length && rules && missing) {
    warn.innerHTML = `${icon("alert", "size-3.5 shrink-0")}${plural(missing, "server map")} in these clips ${missing === 1 ? "isn't" : "aren't"} ticked, so the clip may still not load.`;
    warn.classList.remove("hidden"); warn.classList.add("flex");
  } else {
    warn.classList.add("hidden"); warn.classList.remove("flex");
  }

  const ready = sel.length > 0 && rules > 0 && !busy;
  $("btnFix").disabled = !ready;
  $("btnPreview").disabled = !ready;
  $("btnFixLabel").textContent = sel.length ? `Fix ${plural(sel.length, "clip")}` : "Fix clips";

  $("progress").classList.toggle("hidden", !busy);
  if (busy) {
    $("progressLabel").textContent = S.busy.label;
    $("progressCount").textContent = S.busy.total ? `${S.busy.done} / ${S.busy.total}` : "";
    $("progressBar").style.width = S.busy.total ? `${(100 * S.busy.done) / S.busy.total}%` : "0%";
  }
}

// ----------------------------------------------------------------- clips
async function loadClips(list) {
  const data = list ?? (await invoke("list_clips"));
  S.dir = data.dir;
  S.dirExists = data.dirExists;
  S.isDefaultDir = data.isDefaultDir;
  S.clips = data.clips;
  const paths = new Set(S.clips.map((c) => c.path));
  for (const p of [...S.selected]) if (!paths.has(p)) S.selected.delete(p);
  renderDir();
  render();
  queueScan();
}

let scanTimer;
function queueScan() {
  clearTimeout(scanTimer);
  scanTimer = setTimeout(scanSelected, 120);
}
async function scanSelected(force = false) {
  const todo = selectedClips().map((c) => c.path).filter((p) => !S.scanning.has(p) && (force || !S.scans.has(p)));
  if (!todo.length) return refreshCoverage();
  todo.forEach((p) => S.scanning.add(p));
  render();
  try {
    const t0 = performance.now();
    const res = await invoke("scan_clips", { paths: todo });
    for (const r of res) {
      S.scans.set(r.path, { resources: r.resources, error: r.error });
      if (r.error) log("error", `Couldn't read ${r.path}: ${r.error}`);
    }
    log("info", `Checked ${plural(todo.length, "clip")} in ${Math.round(performance.now() - t0)} ms`);
  } catch (e) {
    log("error", `Scan failed: ${e}`);
  } finally {
    todo.forEach((p) => S.scanning.delete(p));
  }
  await refreshCoverage();
}

async function refreshCoverage() {
  const names = aggregate().map((r) => r.name);
  if (names.length) {
    const cov = await invoke("coverage", { names });
    names.forEach((n, i) => S.coverage.set(n, cov[i]));
  }
  render();
}

function selectRange(idx, additive, range) {
  const list = visibleClips();
  const c = list[idx];
  if (!c) return;
  if (range && S.lastClicked !== null) {
    const [a, b] = [Math.min(S.lastClicked, idx), Math.max(S.lastClicked, idx)];
    for (let i = a; i <= b; i++) S.selected.add(list[i].path);
  } else if (S.selected.has(c.path)) {
    S.selected.delete(c.path);
  } else {
    S.selected.add(c.path);
  }
  S.lastClicked = idx;
  render();
  queueScan();
}

// ----------------------------------------------------------------- rules
function setBlocked(list) {
  S.blocked = list;
  return refreshCoverage();
}
async function addRules(names, source = "") {
  const r = await invoke("add_rules", { names });
  const err = $("ruleError");
  if (r.errors.length) {
    err.textContent = r.errors.join(" · ");
    err.classList.remove("hidden");
    r.errors.forEach((e) => log("warn", e));
  } else {
    err.classList.add("hidden");
  }
  if (r.added) log("ok", `Added ${plural(r.added, "rule")} to the removal list${source}`);
  await setBlocked(r.blocked);
  return r;
}
async function removeRules(names) {
  try {
    const list = await invoke("remove_rules", { names });
    log("info", `Removed ${names.length === 1 ? `“${names[0]}”` : plural(names.length, "rule")} from the list`);
    await setBlocked(list);
  } catch (e) { log("error", String(e)); }
}

// ------------------------------------------------------------------ patch
async function runPatch(dryRun) {
  const files = selectedClips().map((c) => c.path);
  if (!files.length || !S.blocked.length || S.busy) return;
  S.busy = { label: dryRun ? "Previewing…" : "Fixing clips…", done: 0, total: files.length };
  $("result").classList.add("hidden");
  renderAction();
  log("info", `${dryRun ? "Previewing" : "Fixing"} ${plural(files.length, "clip")} with ${plural(S.blocked.length, "rule")}…`);
  try {
    const r = await invoke("patch", { paths: files, dryRun });
    for (const f of r.files) {
      if (f.error) { S.failed.set(f.path, f.error); log("error", `${f.name}: ${f.error}`); continue; }
      S.failed.delete(f.path);
      if (f.patches) log("ok", `${f.name}: ${dryRun ? "would remove" : "removed"} ${plural(f.patches, "reference")} from ${plural(f.perRule.length, "resource")}`);
      else log("info", `${f.name}: nothing to remove`);
      if (!dryRun && f.patches) S.fixed.set(f.path, f.patches);
    }
    log(r.errors ? "warn" : "ok", `${dryRun ? "Preview" : "Done"}: ${r.patched}/${r.total} clips, ${plural(r.totalPatches, "reference")} in ${r.millis} ms${r.backupDir ? ` · backup: ${r.backupDir}` : ""}`);
    showResult(r);
    if (!dryRun && r.patched) await scanSelected(true);
  } catch (e) {
    log("error", `Fix failed: ${e}`);
    showResultError(String(e));
  } finally {
    S.busy = null;
    render();
  }
}

let lastResult = null;
function showResult(r) {
  lastResult = r;
  const box = $("result");
  const secs = (r.millis / 1000).toFixed(r.millis < 1000 ? 2 : 1);
  let headline, sub;
  if (r.dryRun) {
    headline = r.patched
      ? `Preview: ${plural(r.patched, "clip")} would be fixed (${plural(r.totalPatches, "reference")})`
      : "Preview: nothing in these clips matches your list";
    sub = "Nothing was written. Click Fix to apply it.";
  } else if (r.patched) {
    headline = `${plural(r.patched, "clip")} fixed: ${plural(r.totalPatches, "reference")} removed`;
    sub = `Done in ${secs} s. Originals are in Backups. Open the clip in the Rockstar Editor to check it.`;
  } else {
    headline = "No clip needed changes";
    sub = "None of your rules appear in the selected clips. They may already be fixed.";
  }
  const err = r.errors ? `<div class="mt-1 text-xs text-red-400">${plural(r.errors, "clip")} failed. See Activity.</div>` : "";
  box.innerHTML = `<div class="flex items-center gap-3 rounded-lg border ${r.dryRun ? "border-neutral-800" : "border-neutral-700 bg-neutral-900"} px-3.5 py-3">
    <div class="flex size-7 shrink-0 items-center justify-center rounded-full ${r.dryRun || !r.patched ? "border border-neutral-700 text-neutral-300" : "bg-white text-black"}">${icon(r.dryRun ? "eye" : "check", "size-3.5", 'fill="none" stroke="currentColor" stroke-width="2.5" stroke-linecap="round" stroke-linejoin="round"')}</div>
    <div class="min-w-0 flex-1"><div class="text-[13px] font-medium">${headline}</div><div class="text-xs text-neutral-500">${sub}</div>${err}</div>
    <button class="btn" data-act="details">Details</button>
    ${!r.dryRun && r.backupDir ? `<button class="btn" data-act="undo" title="Restore the original clips from this backup">${icon("undo", "size-3.5")}Undo</button>` : ""}
    <button class="btn-ghost px-1.5" data-act="dismiss" title="Hide">${icon("x", "size-4")}</button>
  </div>`;
  box.classList.remove("hidden");
}
function showResultError(msg) {
  const box = $("result");
  box.innerHTML = `<div class="rounded-lg border border-red-500/30 px-3.5 py-3 text-xs text-red-300">${esc(msg)}</div>`;
  box.classList.remove("hidden");
}

function showDetails(r) {
  $("detailsTitle").textContent = r.dryRun ? "Preview details" : "What was changed";
  $("detailsBody").innerHTML = r.files.map((f) => `
    <div class="border-b border-neutral-900 py-3 last:border-0">
      <div class="flex items-center gap-2">
        <span class="min-w-0 flex-1 truncate text-[13px] font-medium" title="${esc(f.path)}">${esc(f.name)}</span>
        ${f.error ? `<span class="pill border-red-500/40 text-red-300">Error</span>` : f.patches ? `<span class="pill border-neutral-600 text-neutral-200">${plural(f.patches, "reference")}</span>` : `<span class="pill border-neutral-800 text-neutral-500">No changes</span>`}
      </div>
      ${f.error ? `<div class="mt-1 text-xs text-red-300">${esc(f.error)}</div>` : ""}
      ${f.perRule.length ? `<div class="mt-2 flex flex-wrap gap-1.5">${f.perRule.map(([k, v]) => `<span class="rounded-md border border-neutral-800 bg-neutral-900 px-1.5 py-0.5 font-mono text-[11px] text-neutral-300">${esc(k)} <span class="text-neutral-500">×${v}</span></span>`).join("")}</div>` : ""}
    </div>`).join("") || `<div class="py-8 text-center text-xs text-neutral-600">No files.</div>`;
  $("dlgDetails").showModal();
}

// ---------------------------------------------------------------- backups
let backups = [];
async function openBackups() {
  backups = await invoke("list_backups");
  renderBackups();
  if (!$("dlgBackups").open) $("dlgBackups").showModal();
}
function renderBackups() {
  $("backupList").innerHTML = backups.length
    ? backups.map((s, si) => `
      <div class="rounded-xl border border-neutral-800">
        <div class="flex items-center gap-2 border-b border-neutral-800/80 px-4 py-3">
          <div class="min-w-0 flex-1">
            <div class="text-[13px] font-medium">${esc(fmtSession(s.name))}</div>
            <div class="text-xs text-neutral-500">${plural(s.files.length, "clip")} · ${humanSize(s.totalBytes)}</div>
          </div>
          <button class="btn" data-open-dir="${esc(s.dir)}" title="Open in Explorer">${icon("folder", "size-3.5")}</button>
          <button class="btn" data-restore-all="${si}" ${s.files.length ? "" : "disabled"}>${icon("undo", "size-3.5")}Restore all</button>
        </div>
        ${s.files.map((f, fi) => `
          <div class="flex items-center gap-2 px-4 py-2">
            <div class="min-w-0 flex-1">
              <div class="truncate text-xs text-neutral-200">${esc(f.fileName)}</div>
              <div class="truncate text-[11px] text-neutral-600" title="${esc(f.originalPath || "")}">${f.originalPath ? `→ ${esc(f.originalPath)}` : "→ current clips folder (made by clip2load 1.0)"}</div>
            </div>
            <span class="text-[11px] text-neutral-600">${humanSize(f.size)}</span>
            <button class="btn-ghost" data-restore="${si}:${fi}">Restore</button>
          </div>`).join("")}
      </div>`).join("")
    : emptyState("archive", "No backups yet", "Whenever a clip is fixed, its original is copied here first.");
}
async function restoreFiles(files, label) {
  const ok = await confirmBox({
    title: `Restore ${label}?`,
    body: `The current version of ${files.length === 1 ? "this clip" : `these ${files.length} clips`} will be replaced by the backed-up original. The backup itself is kept.`,
    ok: "Restore",
  });
  if (!ok) return;
  try {
    const res = await invoke("restore", { files });
    let good = 0;
    for (const r of res) {
      if (r.error) log("error", `Restore ${r.file}: ${r.error}`);
      else { good++; log("ok", `Restored ${r.file} → ${r.target}`); }
    }
    toast(`Restored ${plural(good, "clip")}`);
    for (const f of files) { S.fixed.delete(f.originalPath); }
    if (lastResult && files.some((f) => lastResult.files.some((x) => x.path === f.originalPath))) {
      lastResult = null;
      $("result").classList.add("hidden");
    }
    await loadClips();
    await scanSelected(true);
  } catch (e) { log("error", `Restore failed: ${e}`); }
}

// ---------------------------------------------------------------- settings
function readSettingsUi() {
  S.settings = {
    caseInsensitive: $("optCase").checked,
    textFill: $("optText").checked,
    replacement: $("optReplacement").value || "REMOVED",
  };
  $("optReplacement").disabled = !S.settings.textFill;
  $("optReplacement").classList.toggle("opacity-40", !S.settings.textFill);
}
async function saveSettings() {
  readSettingsUi();
  await invoke("save_settings", { settings: S.settings });
  await refreshCoverage();
}

// ----------------------------------------------------------------- wiring
function wire() {
  document.addEventListener("contextmenu", (e) => { if (!e.target.closest("input")) e.preventDefault(); });

  document.addEventListener("click", (e) => {
    const l = e.target.closest("[data-link]");
    if (l) invoke("open_link", { target: l.dataset.link });
  });
  document.querySelectorAll("[data-open]").forEach((b) => b.addEventListener("click", () => $(b.dataset.open).showModal()));
  document.querySelectorAll("dialog").forEach((d) => {
    d.addEventListener("click", (e) => {
      if (e.target.closest("[data-close]")) d.close();
      else if (e.target === d) d.close(); // backdrop
    });
  });

  $("introClose").onclick = () => { $("intro").classList.add("hidden"); localStorage.setItem("introHidden", "1"); };

  $("btnFolder").onclick = pickFolder;
  $("btnRefresh").onclick = async () => { await loadClips(); toast("Clip list reloaded"); };
  $("clipFilter").oninput = () => { S.lastClicked = null; renderClips(); };
  $("btnSelAll").onclick = () => { visibleClips().forEach((c) => S.selected.add(c.path)); render(); queueScan(); };
  $("btnSelNone").onclick = () => { S.selected.clear(); render(); };

  $("clipList").addEventListener("click", (e) => {
    const act = e.target.closest("[data-act]");
    if (act) return onAct(act.dataset.act);
    const row = e.target.closest(".clip");
    if (row) selectRange(+row.dataset.idx, e.ctrlKey, e.shiftKey);
  });
  $("clipList").addEventListener("mousedown", (e) => { if (e.shiftKey) e.preventDefault(); });
  $("resEmpty").addEventListener("click", (e) => { const a = e.target.closest("[data-act]"); if (a) onAct(a.dataset.act); });

  $("resFilter").oninput = renderResources;
  $("showOther").onchange = renderResources;
  $("resList").addEventListener("change", async (e) => {
    const row = e.target.closest("[data-res]");
    if (!row) return;
    const name = row.dataset.res;
    if (e.target.checked) await addRules([name]);
    else await removeRules([name]);
  });
  $("btnResAll").onclick = async () => {
    const f = $("resFilter").value.trim().toLowerCase();
    const rows = aggregate().filter((r) => ($("showOther").checked || r.kind === "map") && (!f || r.name.toLowerCase().includes(f)));
    const names = rows.filter((r) => !isCovered(r.name)).map((r) => r.name);
    if (names.length) await addRules(names);
  };
  $("btnResNone").onclick = async () => {
    const f = $("resFilter").value.trim().toLowerCase();
    const names = aggregate()
      .filter((r) => ($("showOther").checked || r.kind === "map") && (!f || r.name.toLowerCase().includes(f)))
      .filter((r) => S.coverage.get(r.name)?.exact).map((r) => r.name);
    if (names.length) await removeRules(names);
  };

  $("ruleForm").onsubmit = async (e) => {
    e.preventDefault();
    const v = $("ruleInput").value.trim();
    if (!v) return;
    const r = await addRules([v]);
    if (!r.errors.length) $("ruleInput").value = "";
  };
  $("ruleChips").addEventListener("click", (e) => { const b = e.target.closest("[data-rm]"); if (b) removeRules([b.dataset.rm]); });
  $("btnImport").onclick = async () => {
    try {
      const r = await invoke("import_rules");
      if (r) { await setBlocked(r.blocked); toast(`Imported ${plural(r.added, "new rule")}`); log("ok", `Imported ${plural(r.added, "new rule")}`); r.errors.forEach((x) => log("warn", x)); }
    } catch (e) { log("error", `Import failed: ${e}`); toast("Import failed"); }
  };
  $("btnExport").onclick = async () => {
    try { const p = await invoke("export_rules"); if (p) { toast("List exported"); log("ok", `Exported list to ${p}`); } }
    catch (e) { log("error", `Export failed: ${e}`); }
  };
  $("btnClear").onclick = async () => {
    if (await confirmBox({ title: "Clear the removal list?", body: `All ${plural(S.blocked.length, "rule")} will be deleted from the saved list. Clips that are already fixed stay fixed.`, ok: "Clear list" })) {
      await setBlocked(await invoke("clear_rules"));
      log("info", "Cleared the removal list");
    }
  };

  $("btnFix").onclick = () => runPatch(false);
  $("btnPreview").onclick = () => runPatch(true);
  $("result").addEventListener("click", (e) => { const a = e.target.closest("[data-act]"); if (a) onAct(a.dataset.act); });

  $("optCase").onchange = saveSettings;
  $("optText").onchange = saveSettings;
  $("optReplacement").onchange = saveSettings;
  document.addEventListener("click", (e) => { const adv = $("advanced"); if (adv.open && !adv.contains(e.target)) adv.open = false; });

  $("btnBackups").onclick = openBackups;
  $("btnOpenBackups").onclick = () => invoke("reveal", { path: S.backupsDir });
  $("backupList").addEventListener("click", (e) => {
    const t = e.target.closest("button");
    if (!t) return;
    if (t.dataset.openDir) invoke("reveal", { path: t.dataset.openDir });
    if (t.dataset.restoreAll) { const s = backups[+t.dataset.restoreAll]; restoreFiles(s.files, `${plural(s.files.length, "clip")} from ${fmtSession(s.name)}`); }
    if (t.dataset.restore) { const [si, fi] = t.dataset.restore.split(":").map(Number); const f = backups[si].files[fi]; restoreFiles([f], f.fileName); }
  });
  $("dlgConfirm").addEventListener("close", () => { if ($("dlgBackups").open) openBackups(); });

  $("btnLog").onclick = () => { S.unseenErrors = 0; renderLogDot(); renderLog(); $("dlgLog").showModal(); };
  $("btnCopyLog").onclick = async () => {
    await navigator.clipboard.writeText(S.log.map((l) => `${l.time} [${l.level}] ${l.text}`).join("\n"));
    toast("Activity copied");
  };
  $("btnClearLog").onclick = () => { S.log = []; renderLog(); };

  document.addEventListener("keydown", (e) => {
    if (e.target.closest("input, textarea") || document.querySelector("dialog[open]")) return;
    if (e.ctrlKey && e.key.toLowerCase() === "a") { e.preventDefault(); $("btnSelAll").click(); }
    if (e.key === "Escape") { S.selected.clear(); render(); }
    if (e.key === "F5") { e.preventDefault(); loadClips(); }
  });

  // drag & drop (handled natively by Tauri so we get real paths)
  const ov = $("dropOverlay");
  listen("tauri://drag-enter", () => { ov.classList.remove("hidden"); ov.classList.add("flex"); });
  listen("tauri://drag-leave", () => { ov.classList.add("hidden"); ov.classList.remove("flex"); });
  listen("tauri://drag-drop", async (e) => {
    ov.classList.add("hidden"); ov.classList.remove("flex");
    const paths = e.payload?.paths || [];
    if (!paths.length) return;
    const before = new Set(S.clips.map((c) => c.path));
    const list = await invoke("add_dropped", { paths });
    for (const p of paths) if (list.clips.some((c) => c.path === p)) S.selected.add(p);
    await loadClips(list);
    const added = list.clips.filter((c) => !before.has(c.path)).length;
    log("info", `Dropped ${plural(paths.length, "item")} (${plural(added, "new clip")})`);
    toast(added ? `Added ${plural(added, "clip")}` : "Clips folder updated");
  });

  listen("patch-progress", (e) => {
    if (!S.busy) return;
    S.busy.done = e.payload.done;
    S.busy.total = e.payload.total;
    renderAction();
  });
}

async function pickFolder() {
  try {
    const list = await invoke("choose_folder");
    if (list) { S.selected.clear(); log("info", `Clips folder: ${list.dir}`); await loadClips(list); }
  } catch (e) { log("error", `Couldn't open the folder picker: ${e}`); }
}
async function onAct(act) {
  if (act === "pick-folder") return pickFolder();
  if (act === "show-other") { $("showOther").checked = true; return renderResources(); }
  if (act === "default-folder") { S.selected.clear(); return loadClips(await invoke("use_default_folder")); }
  if (act === "details" && lastResult) return showDetails(lastResult);
  if (act === "dismiss") return $("result").classList.add("hidden");
  if (act === "undo" && lastResult?.backupDir) {
    const sessions = await invoke("list_backups");
    const s = sessions.find((x) => x.dir === lastResult.backupDir);
    if (!s || !s.files.length) return toast("Backup not found");
    await restoreFiles(s.files, `the ${plural(s.files.length, "clip")} you just fixed`);
  }
}

// ------------------------------------------------------------------- start
async function start() {
  wire();
  const init = await invoke("init");
  $("version").textContent = `v${init.version}`;
  S.blocked = init.blocked;
  S.backupsDir = init.backupsDir;
  S.settings = init.settings;
  $("optCase").checked = init.settings.caseInsensitive;
  $("optText").checked = init.settings.textFill;
  $("optReplacement").value = init.settings.replacement;
  readSettingsUi();
  init.log.forEach((l) => log("info", l));
  if (!localStorage.getItem("introHidden")) $("intro").classList.remove("hidden");
  if (!S.blocked.length) $("rulesBox").open = false;
  await loadClips();
  log("info", `Found ${plural(S.clips.length, "clip")} in ${S.dir}`);
}

start().catch((e) => {
  document.body.insertAdjacentHTML("beforeend", `<pre class="fixed inset-x-4 bottom-4 rounded-lg border border-red-500/40 bg-neutral-950 p-3 text-xs text-red-300">${esc(e?.stack || e)}</pre>`);
});
