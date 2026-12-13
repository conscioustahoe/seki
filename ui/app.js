// Seki UI: flows on the left, the selected flow's steps on the right. A clicked step opens its output under it.
// Anything from a flow file or a response reaches the DOM only through esc().

const $ = (sel) => document.querySelector(sel);
const ENTITIES = { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" };
const esc = (s) => String(s ?? "").replace(/[&<>"']/g, (c) => ENTITIES[c]);

const S = { project: null, env: localStorage.getItem("seki.env"), path: localStorage.getItem("seki.flow"), flow: null, error: "", run: null, sel: 0, running: false, commonFolded: true, runs: [], latest: {} };

const env = () => S.project?.environments.find((e) => e.name === S.env);
// Step counts in the sidebar are for the chosen environment.
const projectURL = () => `/api/project${S.env ? `?env=${encodeURIComponent(S.env)}` : ""}`;

async function getJSON(url) {
  const res = await fetch(url);
  if (!res.ok) throw new Error(await res.text());
  return res.json();
}

async function loadProject() {
  S.project = await getJSON(projectURL());
  if (!env()) {
    S.env = S.project.environments[0]?.name;
    S.project = await getJSON(projectURL());
  }
  if (!S.project.flows.some((f) => f.path === S.path)) S.path = S.project.flows[0]?.path;
  await loadFlow();
}

// ---------- asked secrets ----------

// Answers to what an environment asks for when a run starts, e.g. a session token that expires.
// Kept in this page's memory only: never stored, gone on reload.
const ANSWERS = {};
const answers = () => (ANSWERS[S.env] ??= {});

function askHTML() {
  const asked = env()?.ask || [];
  if (!asked.length) return "";
  const fields = asked.map((n) => `<label class="ask-field"><span class="mono">${esc(n)}</span>
    <input class="line" type="password" autocomplete="off" data-ask="${esc(n)}" value="${esc(answers()[n] || "")}" placeholder="paste for this run"></label>`).join("");
  return `<div class="ask">${fields}<div class="hint">Sent with each run on ${esc(S.env)}, kept in this page only and never saved. Gone on reload.</div></div>`;
}

// ---------- run history ----------

const q = (params) => new URLSearchParams(params).toString();
// The run a flow opens with: its newest run of every step, else its newest single step.
const newest = (runs) => runs.find((r) => r.only == null) || runs[0];

// The newest run of each flow on the chosen environment, for the sidebar.
async function loadLatest() {
  const runs = await getJSON(`/api/runs?${q({ env: S.env })}`).catch(() => []);
  S.latest = {};
  for (const r of runs) if (r.only == null && !S.latest[r.flow]) S.latest[r.flow] = r;
}

// Runs saved before flows had blocks name each step's file in `from`: make each file a section.
function withBlocks(f) {
  if (f.blocks) return;
  const files = [...new Set(f.steps.map((s) => s.from || f.path))];
  f.blocks = [{ path: f.path, title: f.name, parent: null }, ...files.map((path) => ({ path, title: path, parent: 0 }))];
  f.steps.forEach((s) => { s.block = files.indexOf(s.from || f.path) + 1; });
}

// Show a saved run. Its steps are the flow as it was then; if the flow has changed since, those
// are shown, and it cannot be resumed.
async function showRun(id) {
  const saved = await getJSON(`/api/runs/${encodeURIComponent(id)}`);
  withBlocks(saved.flow);
  const names = (f) => f.steps.map((s) => s.name).join("\n");
  const stale = !S.flow || names(S.flow) !== names(saved.flow);
  Object.assign(S, { run: saved, stale, only: saved.only ?? null, sel: -1 });
  if (stale) {
    // Runs saved before flows named their stage take it from the flow file as it is now.
    const now = S.flow;
    saved.flow.blocks.forEach((b) => { b.stage ??= now?.blocks?.find((c) => c.path === b.path)?.stage; });
    S.flow = saved.flow;
  }
}

async function loadFlow() {
  let flow = null, error = "", runs = [];
  if (S.path && S.env) {
    try { flow = await getJSON(`/api/flow?${q({ path: S.path, env: S.env })}`); }
    catch (e) { error = e.message; }
    runs = await getJSON(`/api/runs?${q({ flow: S.path, env: S.env })}`).catch(() => []);
  }
  if (S.running) return; // a run started while this was loading: its own steps win
  Object.assign(S, { flow, error, runs, run: null, stale: false, only: null, sel: -1 });
  if (flow && runs.length) await showRun(newest(runs).id).catch((e) => { S.runError = e.message; });
  await loadLatest();
  localStorage.setItem("seki.env", S.env || "");
  localStorage.setItem("seki.flow", S.path || "");
  render();
}

const when = (secs) => new Date(secs * 1000).toLocaleString(undefined, { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
const took = (r) => {
  if (!r.finished_at) return "";
  const s = r.finished_at - r.started_at;
  return s < 60 ? `${s}s` : `${Math.floor(s / 60)}m ${s % 60}s`;
};
// A run left running that this seki is not running was cut off: seki stopped before it ended.
const cutOff = (r) => r.status === "running" && !r.live && !(S.running && r.id === S.run?.id);
const RUN_WORD = { pass: "passed", fail: "failed", running: "running", waiting: "running" };
const runWord = (r) => (cutOff(r) ? "cut off" : RUN_WORD[r.status] || r.status);

function runOption(r) {
  const counts = [["passed", r.passed], ["failed", r.failed], ["skipped", r.skipped]].filter(([, n]) => n).map(([w, n]) => `${n} ${w}`).join(", ");
  const what = r.only != null ? `step ${r.only + 1} only · ` : "";
  return `<option value="${esc(r.id)}" ${r.id === S.run?.id ? "selected" : ""}>${esc(when(r.started_at))} · ${what}${esc(runWord(r))}${counts ? ` · ${counts}` : ""}</option>`;
}

const runPickerHTML = () => S.runs.length
  ? `<select id="runs" class="runs" title="runs of this flow on ${esc(S.env)}, newest first" ${S.running ? "disabled" : ""}>${S.runs.map(runOption).join("")}</select>` : "";

// ---------- render ----------

function render() {
  document.body.classList.toggle("protected", !!env()?.protected);
  $("#project").textContent = S.project?.name || "";
  $("#env").innerHTML = (S.project?.environments || []).map((e) => `<option ${e.name === S.env ? "selected" : ""}>${esc(e.name)}</option>`).join("");
  $("#env").disabled = S.running;
  $("#resources").classList.toggle("on", S.view === "resources");
  $("#settings").classList.toggle("on", S.view === "settings");
  renderFlows();
  if (S.view === "resources") renderResources();
  else if (S.view === "settings") renderSettings();
  else renderSteps();
}

// ---------- settings ----------

// The project's settings as YAML. What is typed stays in S.settings until saved, so a re-render
// (e.g. when the window gets focus) keeps it.
async function openSettings() {
  S.view = "settings";
  const res = await fetch("/api/settings");
  S.settings = { text: await res.text(), error: res.ok ? "" : "could not read the settings", saved: "" };
  render();
}

function renderSettings() {
  const st = S.settings || { text: "" };
  $("#steps").innerHTML = `<div class="title-row"><h2>Settings</h2><span class="mono quiet">${esc(S.project?.name)}</span></div>
    <p class="quiet">Environments, logins, the release template and resource names, as YAML. Saving checks every plan still compiles; nothing is saved if one does not. See docs/reference.md for each setting.</p>
    <textarea id="settings-text" class="settings-text" spellcheck="false">${esc(st.text)}</textarea>
    ${st.error ? `<div class="err">${esc(st.error)}</div>` : ""}
    <div class="row"><button class="btn primary small" data-act="save-settings">Save</button><span class="quiet small">${esc(st.saved || "")}</span></div>`;
}

async function saveSettings() {
  const text = $("#settings-text").value;
  const res = await fetch("/api/settings", { method: "PUT", headers: { "content-type": "text/plain" }, body: text });
  const msg = await res.text();
  S.settings = { text, error: res.ok ? "" : msg, saved: res.ok ? msg : "" };
  if (res.ok) await loadProject();
  else render();
}

// ---------- resources ----------

// The kinds resources have, in order: those the project names first, then the rest as they come.
function resourceKinds(resources) {
  const names = S.project?.resource_kinds || {};
  const kinds = [...new Set([...Object.keys(names), ...resources.map((r) => r.kind)])];
  return kinds.map((kind) => [kind, names[kind] || kind]);
}

// What was set up on the chosen environment, so anyone can find and reuse it. Secrets show by name,
// marked by whether this machine has them; their values never reach the page.
function renderResources() {
  const e = env();
  const secrets = S.project?.secrets?.[S.env] || {};
  const have = new Set(secrets.names || []);
  const resources = e?.resources || [];
  const where = `<span class="mono">${esc(secrets.file || "")}</span>`;
  const asked = e?.ask?.length ? ` ${e.ask.map((n) => `<span class="mono">${esc(n)}</span>`).join(", ")} is asked for each time a run starts and is never saved.` : "";
  const intro = `<p class="quiet">What <b>${esc(S.env)}</b> has to test with. Those marked existing were there before seki: use them, never change them. Credentials are secrets, listed by name: their values live in ${where} on each machine, so ask a teammate for any marked missing.${asked}</p>
    ${secrets.error ? `<div class="err">${esc(secrets.error)}</div>` : ""}`;
  const groups = resourceKinds(resources).map(([kind, title]) => {
    const rows = resources.filter((r) => r.kind === kind);
    return rows.length ? `<h3 class="section-h">${esc(title)}</h3>${rows.map((r) => resourceHTML(r, have, e.ask || [])).join("")}` : "";
  }).join("");
  const empty = `<div class="empty">Nothing listed for ${esc(S.env)}. Add a <span class="mono">resources:</span> list under it with <span class="mono">seki project put</span>.</div>`;
  $("#steps").innerHTML = `<div class="title-row"><h2>Resources</h2><span class="mono quiet">project settings · ${esc(S.env)}</span></div>${intro}${groups || empty}`;
}

// A secret is set in this machine's env file, asked for when a run starts, or missing.
function secretChip(name, have, asked) {
  if (asked.includes(name)) return `<span class="chip" title="asked for when a run starts, never saved">? ${esc(name)}</span>`;
  const ok = have.has(name);
  return `<span class="chip ${ok ? "ok" : "bad"}" title="${ok ? "set on this machine" : "missing on this machine"}">${ok ? "✓" : "✕"} ${esc(name)}</span>`;
}

function resourceHTML(r, have, asked) {
  const secrets = (r.secrets || []).map((n) => secretChip(n, have, asked)).join("");
  const varChip = r.var ? `<span class="chip" title="flows use this id as {{${esc(r.var)}}}">{{${esc(r.var)}}}</span>` : "";
  const existing = r.existing ? `<span class="chip existing" title="there before seki: flows use it, nothing may change it">existing</span>` : "";
  return `<div class="resource">
    <div class="resource-h"><span class="name">${esc(r.name)}</span>${existing}${varChip}${secrets}</div>
    <div class="resource-id"><span class="mono">${esc(r.id)}</span><button class="link" data-act="copy" data-text="${esc(r.id)}">copy</button></div>
    ${r.note ? `<div class="quiet small">${esc(r.note)}</div>` : ""}</div>`;
}

// Drafting a plan from GitHub: a release from its tag (empty for the latest), or a PR from its number.
// seki asks gh and writes the plan. S.adding is the group whose form is open.
const ADD = {
  releases: { placeholder: "tag, e.g. v0.0.216", hint: "Leave empty for the latest release on GitHub.", url: "/api/releases", body: (v) => ({ tag: v }) },
  prs: { placeholder: "PR number, e.g. 2051", hint: "The PR's title comes from GitHub.", url: "/api/prs", body: (v) => ({ number: Number(v) }) },
};

const addFormHTML = () => {
  const form = ADD[S.adding];
  return `<div class="add-form">
  <input id="add-input" placeholder="${form.placeholder}" autocomplete="off" ${S.addBusy ? "disabled" : ""}>
  <div class="hint">${form.hint}</div>
  ${S.addError ? `<div class="err">${esc(S.addError)}</div>` : ""}
  <div class="row"><button class="btn soft" data-act="draft" ${S.addBusy ? "disabled" : ""}>${S.addBusy ? "drafting…" : "draft plan"}</button>
    <button class="link" data-act="add-cancel">cancel</button></div></div>`;
};

function openAdd(kind) {
  Object.assign(S, { adding: S.adding === kind ? false : kind, addError: "" });
  renderFlows();
  $("#add-input")?.focus();
}

async function draftPlan() {
  const value = $("#add-input").value.trim();
  const form = ADD[S.adding];
  Object.assign(S, { addBusy: true, addError: "" });
  renderFlows();
  const res = await fetch(form.url, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(form.body(value)) });
  S.addBusy = false;
  if (!res.ok) {
    S.addError = await res.text();
    renderFlows();
    $("#add-input").value = value;
    return;
  }
  Object.assign(S, { adding: false, addError: "", view: "flow", path: (await res.json()).path });
  await loadProject();
}

// Releases and pull requests are what gets run. Common holds the checks they share and starts folded.
function renderFlows() {
  const group = (kind, title, foldable, extra = "") => {
    const flows = (S.project?.flows || []).filter((f) => f.path.startsWith(kind + "/"));
    const folded = foldable && S.commonFolded && !flows.some((f) => f.path === S.path);
    const head = foldable
      ? `<div class="tag-row" data-act="fold">${title}<span class="caret">${folded ? "▸" : "▾"}</span><span class="quiet">${flows.length}</span></div>`
      : `<div class="tag-row">${title}<span class="spacer"></span>${extra}</div>`;
    if (folded) return head;
    const form = kind === S.adding ? addFormHTML() : "";
    const rows = flows.map((f) => `
      <div class="flow-row ${f.path === S.path ? "sel" : ""} ${f.error ? "broken" : ""}" data-act="flow" data-path="${esc(f.path)}" title="${esc(f.error || f.path)}">
        <span class="n">${f.error ? "broken" : `${f.steps} step${f.steps === 1 ? "" : "s"}`}</span><span class="name">${esc(f.name)}</span>${lastRunDot(f.path)}</div>`).join("");
    return head + form + (rows || '<div class="quiet flow-row">none</div>');
  };
  const add = (kind, word, what) => `<button class="link add" data-act="add" data-kind="${kind}" title="draft a ${what} plan from GitHub">+ ${word}</button>`;
  $("#flows").innerHTML = group("releases", "Releases", false, add("releases", "release", "release"))
    + group("prs", "Pull requests", false, add("prs", "PR", "pull request")) + group("common", "Common", true);
}

// How the flow's newest run on the chosen environment went.
function lastRunDot(path) {
  const r = S.latest[path];
  if (!r) return "";
  const word = runWord(r);
  return `<span class="dot ${word.replace(" ", "-")}" title="last run on ${esc(S.env)}: ${esc(word)}, ${esc(when(r.started_at))}"></span>`;
}

// Flow structure: every step comes from a block (a flow file); the blocks under the root are sections.
const block = (f, s) => f.blocks[s.block];
function sectionOf(f, b) {
  while (f.blocks[b].parent != null && f.blocks[b].parent !== 0) b = f.blocks[b].parent;
  return b;
}

const GATE_SCOPE = { plan: "seki asks once for the whole run", section: "seki asks once for this section", write: "added for a protected env" };

// Why a step did not run, in words.
function skipText(skip, i) {
  if (!skip) return "";
  const at = (i) => `step ${i + 1}`;
  if (skip.cause === "gate") return skip.gate === i ? "skipped here: what it covers was left out" : `skipped at ${at(skip.gate)}`;
  if (skip.cause === "missing") return `needs {{${skip.name}}} from ${at(skip.step)}, which did not capture it`;
  if (skip.cause === "section_failed") return `${at(skip.step)} in this section failed`;
  if (skip.cause === "stopped") return `the run stopped at ${at(skip.step)}`;
  if (skip.cause === "unapproved") return `its gate, ${at(skip.gate)}, did not pass`;
  if (skip.cause === "flow_not_started") return "cleanup: its flow never started, so there is nothing to clean up";
  if (skip.cause === "flow_passed") return "cleanup only for failures: its flow passed";
  if (skip.cause === "done") return `nothing to undo: {{${skip.name}}} was captured`;
  if (skip.cause === "run_failed") return "not reported: a step before it failed";
  if (skip.cause === "no_database") return `no database access on ${S.run?.env || S.env}: it has no psql command`;
  return skip.cause;
}

const cleanupTag = (s) => {
  const c = s.finally;
  if (!c) return "";
  const unless = c.unless?.length ? `, unless ${c.unless.map((n) => `{{${n}}}`).join(" or ")} was captured` : "";
  return `<span class="auto">cleanup${c.when === "failed" ? " if its flow fails" : ""}${esc(unless)} · </span>`;
};

// r is the step's result so far: a gate shows its message with the values captured by then.
function stepDetail(s, r) {
  return cleanupTag(s) + stepBody(s, r);
}

function stepBody(s, r) {
  if (s.kind === "http") return `<span class="mono">${esc(s.method)} ${esc(s.path)}</span>`;
  if (s.kind === "sql") return `<span class="mono">${esc(s.query)}</span>`;
  if (s.kind === "report") return `<span class="mono">${s.slack ? `Slack webhook \${${esc(s.slack)}}` : "written here, to post"}</span>`;
  if (s.kind === "workflow") return `<span class="mono">GitHub Actions ${esc(s.file)} ${esc(Object.entries(s.inputs || {}).map(([k, v]) => `${k}=${v}`).join(" "))}</span>`;
  if (s.kind === "run") return `<span class="mono">$ ${esc(s.command)}</span>${s.envs ? ` <span class="quiet">· ${esc(s.envs.join(", "))} only</span>` : ""}`;
  const scope = GATE_SCOPE[s.scope];
  return `${scope ? `<span class="auto">${scope} · </span>` : ""}${esc(r?.output?.message || s.message)}`;
}

// Stages: the cards of the board, one per section, in run order. Steps of the flow itself go in
// a "plan" stage (its gate) or, for its finally, a "cleanup" one.
const stageKey = (f, i) => {
  const s = f.steps[i];
  const b = sectionOf(f, s.block);
  if (b !== 0) return String(b);
  const guardsCleanup = s.kind === "approve" && s.covers?.length && s.covers.every((j) => f.steps[j].finally);
  return s.finally || guardsCleanup ? "cleanup" : "plan";
};
function stages(f) {
  const list = [];
  f.steps.forEach((s, i) => {
    const key = stageKey(f, i);
    let stage = list.find((x) => x.key === key);
    if (!stage) {
      const own = key !== "cleanup" && key !== "plan";
      const title = own ? f.blocks[+key].title : key === "cleanup" ? "Cleanup" : "Plan";
      list.push((stage = { key, title, path: own ? f.blocks[+key].path : f.path, column: own ? f.blocks[+key].stage || title : null, steps: [] }));
    }
    stage.steps.push(i);
  });
  return list;
}

// A stage's state from its steps' results: waiting, running and failed come first.
function stageState(stage) {
  const sts = stage.steps.map((i) => S.run?.results[i]?.status || "pending");
  for (const st of ["waiting", "running", "fail"]) if (sts.includes(st)) return st;
  if (sts.every((st) => st === "skipped")) return S.run ? "skipped" : "pending";
  if (sts.every((st) => st === "pass" || st === "skipped")) return "pass";
  return sts.some((st) => st !== "pending") ? "running" : "pending";
}

const STAGE_WORD = { pending: "not run", waiting: "waiting for you", running: "running", fail: "failed", pass: "passed", skipped: "skipped" };
const STAGE_ICON = { pending: "ti-clock", waiting: "ti-hand-stop", running: "ti-loader-2", fail: "ti-x", pass: "ti-check", skipped: "ti-player-skip-forward" };
function stageCard(stage) {
  const st = stageState(stage);
  const done = stage.steps.filter((i) => ["pass", "fail", "skipped"].includes(S.run?.results[i]?.status)).length;
  const failed = stage.steps.filter((i) => S.run?.results[i]?.status === "fail").length;
  const n = stage.steps.length;
  return `<button class="stage ${st} ${stage.key === S.stage ? "sel" : ""}" data-act="stage" data-key="${esc(stage.key)}" title="${esc(stage.path)}">
    <span class="stage-h"><span class="stage-t">${esc(stage.title)}</span><i class="ti ${STAGE_ICON[st]} ico ${st}" title="${STAGE_WORD[st]}" aria-label="${STAGE_WORD[st]}"></i></span>
    <span class="quiet small">${S.run ? `${done} of ${n}${failed ? ` · ${failed} failed` : ""}` : `${n} step${n === 1 ? "" : "s"}`}</span>
    <span class="bar"><i class="${st}" style="width:${n ? Math.round((done / n) * 100) : 0}%"></i></span></button>`;
}

// The board's columns, in run order: each flow's `stage`. The plan gate goes in the first column,
// cleanup in the last.
function columns(list) {
  const cols = [];
  for (const stage of list.filter((x) => x.column)) {
    const col = cols.find((c) => c.name === stage.column) || (cols.push({ name: stage.column, stages: [] }), cols[cols.length - 1]);
    col.stages.push(stage);
  }
  if (!cols.length) cols.push({ name: "", stages: [] });
  list.filter((x) => x.key === "plan").forEach((x) => cols[0].stages.unshift(x));
  list.filter((x) => x.key === "cleanup").forEach((x) => cols[cols.length - 1].stages.push(x));
  return cols;
}

// The stage to show: the one picked, else one waiting, failed or running, else the first.
function shownStage(list) {
  const pick = list.find((x) => x.key === S.stage);
  if (pick) return pick;
  return ["waiting", "fail", "running"].map((st) => list.find((x) => stageState(x) === st)).find(Boolean) || list[0];
}

// What to do next when no flow is shown: add an environment, then a plan, then pick one.
function emptyText() {
  if (!S.project?.environments.length) return `No environments yet. Add one on the <button class="link" data-act="settings">settings</button> page.`;
  if (!S.project.flows.length) return "No plans yet. Draft one with + release or + PR.";
  return "pick a flow";
}

function renderSteps() {
  const f = S.flow;
  if (!f) { $("#steps").innerHTML = S.error ? `<div class="err">${esc(S.error)}</div>` : `<div class="empty">${emptyText()}</div>`; return; }
  const sum = runSumHTML();
  const list = stages(f);
  const board = list.length > 1;
  const shown = board ? shownStage(list) : null;
  const indexes = shown ? shown.steps : f.steps.map((_, i) => i);
  const steps = indexes.map((i) => {
    const s = f.steps[i];
    const r = S.run?.results[i];
    const st = r?.status || "pending";
    return `<div class="step ${i === S.sel ? "sel" : ""}" data-act="step" data-i="${i}">
      <div class="step-h"><button class="play" data-act="run" data-i="${i}" ${S.running || S.stale ? "disabled" : ""} title="${S.stale ? "this is the flow as it was: run all for the current one" : "run this step"}">▶</button><span class="num">${i + 1}</span><span class="kind ${s.kind}">${s.kind}</span><span>${esc(s.name)}</span>
        <span class="spacer"></span><span class="st ${st}">${S.run ? st.replace("waiting", "waiting for approval") : ""}</span></div>
      <div class="step-b">${stepDetail(s, r)} ${block(f, s).path !== f.path ? `<span class="quiet">· ${esc(block(f, s).path)}</span>` : ""}</div>
      ${st === "skipped" && r?.skip ? `<div class="step-b quiet">${esc(skipText(r.skip, i))}</div>` : ""}${st === "waiting" ? waitHTML(f, s, i) : ""}
      ${i === S.sel ? outputHTML(s, r) : ""}</div>`;
  }).join("");
  const play = `<button class="play all" data-act="run" ${S.running || !f.steps.length ? "disabled" : ""} title="run every step on ${esc(S.env)}">${S.running ? "running…" : "▶ run all"}</button>`;
  const cols = board ? columns(list) : [];
  const boardHTML = board ? `<div class="board" style="grid-template-columns: repeat(${cols.length}, minmax(0, 1fr))">${cols.map((c) => `<div class="col"><div class="col-h">${esc(c.name)}</div>${c.stages.map(stageCard).join("")}</div>`).join("")}</div>
    <div class="stage-detail"><div class="stage-detail-h">${esc(shown.title)} <span class="mono quiet">${esc(shown.path)}.yaml</span></div>` : "";
  $("#steps").innerHTML = `<div class="title-row"><h2>${esc(f.name)}</h2>${play}${runPickerHTML()}<span class="mono quiet">${esc(f.path)}.yaml</span></div>${askHTML()}${S.runError ? `<div class="err">${esc(S.runError)}</div>` : ""}${sum}${boardHTML}${steps || '<div class="empty">no steps</div>'}${board ? "</div>" : ""}`;
}

// A gate waiting for a decision: what approving lets through, and the three choices.
function waitHTML(f, s, i) {
  const writes = s.covers.filter((j) => f.steps[j].kind === "http" ? f.steps[j].method !== "GET" : ["run", "workflow"].includes(f.steps[j].kind) || (f.steps[j].kind === "report" && f.steps[j].slack));
  const list = s.scope === "write" ? "" : `<ul class="covers">${writes.map((j) => `<li><span class="num">${j + 1}</span>${esc(f.steps[j].name)}</li>`).join("")}</ul>`;
  const skip = `skip ${s.covers.length} step${s.covers.length === 1 ? "" : "s"}`;
  return `<div class="wait"><div class="wait-row">waiting for approval${writes.length > 1 ? ` · ${writes.length} writes` : ""}<span class="spacer"></span>
      <button class="link" data-act="decide" data-i="${i}" data-decision="reject" title="stop the run here">reject</button>
      <button class="btn soft small" data-act="decide" data-i="${i}" data-decision="skip" title="leave out what this gate covers and go on">${skip}</button>
      <button class="btn primary small" data-act="decide" data-i="${i}" data-decision="approve">Approve</button></div>${list}</div>`;
}

// How the run on screen went: when, how long, what it did, and Resume when it can go on.
function runSumHTML() {
  const r = S.run;
  if (!r || (r.status === "running" && !cutOff(r))) return "";
  const word = runWord(r);
  const resumable = (r.status === "fail" || cutOff(r)) && S.only == null && !S.stale;
  const resume = resumable ? `<button class="btn soft small" data-act="resume" title="redo what did not pass, keep the rest; writes send the same idempotency keys">Resume</button>` : "";
  const stale = S.stale ? `<div class="quiet small">The flow has changed since this run: these are its steps as they were then.</div>` : "";
  const time = `${when(r.started_at)}${took(r) ? `, took ${took(r)}` : ""}`;
  return `<div class="run-sum ${cutOff(r) ? "fail" : r.status}">${S.only != null ? `step ${S.only + 1} ` : ""}${esc(word)} on ${esc(r.env)}${countsHTML()}
      ${resume} · <span class="quiet">${esc(time)}</span> · <span class="mono quiet" title="${esc(r.file || "")}">${esc(r.id)}</span>${stale}${capsHTML()}</div>`;
}

const countsHTML = () => {
  const n = (st) => S.run.results.filter((r) => r.status === st).length;
  return ["pass", "fail", "skipped"].filter((st) => n(st)).map((st) => ` · ${n(st)} ${st === "pass" ? "passed" : st === "fail" ? "failed" : "skipped"}`).join("");
};

const capsHTML = () => {
  const caps = Object.entries(S.run?.captured || {});
  if (!caps.length) return "";
  const chips = caps.map(([k, v]) => `<span class="chip" title="${esc(v)}">${esc(k)} = ${esc(v.length > 30 ? v.slice(0, 30) + "…" : v)}</span>`).join("");
  return `<details class="caps-fold" ${S.capsOpen ? "open" : ""}><summary class="quiet">${caps.length} values captured</summary><div class="caps">${chips}</div></details>`;
};

// Commands show their output as text. HTTP shows the request line then the body. SQL shows the rows.
function outputBody(s, o) {
  if (s.kind === "run") return `<pre class="raw term">${esc(o.output || "(no output)")}</pre>`;
  if (s.kind === "report") return `${o.slack ? `<div class="mono quiet small">Slack: ${esc(o.slack)}</div>` : ""}<pre class="raw">${esc(o.output)}</pre>`;
  if (s.kind === "workflow") return `<div class="mono quiet small">${esc(o.conclusion)} · <a href="${esc(o.run)}" target="_blank" rel="noopener">${esc(o.run)}</a></div><pre class="raw term">${esc(o.output || "(no log)")}</pre>`;
  if (s.kind === "http") return `<div class="mono quiet small">${esc(o.request)} → ${esc(o.status)}</div><pre class="raw">${esc(JSON.stringify(o.body, null, 2))}</pre>`;
  if (s.kind === "sql") return `<pre class="raw">${esc(JSON.stringify(o.rows, null, 2))}</pre>`;
  return o.message ? `<div class="quiet small">${esc(o.message)}</div>` : "";
}

// What a step expects and, once run, what it got. data-act="keep" stops clicks in here from closing the step.
function outputHTML(s, r) {
  const expect = JSON.stringify({ ...s.expect, ...(Object.keys(s.captures).length ? { captures: s.captures } : {}) }, null, 2);
  const checks = (r?.checks || []).map((c) => `<div class="check ${c[0] === "✓" ? "ok" : "bad"}">${esc(c)}</div>`).join("");
  return `<div class="out" data-act="keep">
    ${checks}${r?.error ? `<div class="err">${esc(r.error)}</div>` : ""}
    ${r?.output != null ? outputBody(s, r.output) : ""}
    ${expect !== "{}" && !checks ? `<div class="quiet small">expects</div><pre class="raw">${esc(expect)}</pre>` : ""}</div>`;
}

// ---------- running ----------

// Run every step, only one, or resume the run on screen. A single step reuses what earlier runs captured
// and keeps their results on screen. A resumed run comes back with its earlier results.
async function run(only, resume) {
  S.running = true;
  S.runError = "";
  S.only = only;
  if (only == null && !resume) S.run = null;
  if (only == null) Object.assign(S, { follow: true, stage: null });
  render();
  try {
    const body = resume ? { flow: S.path, env: S.env, resume, answers: answers() } : { flow: S.path, env: S.env, only, captured: only == null ? {} : S.run?.captured || {}, answers: answers() };
    const res = await fetch("/api/runs", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) });
    if (!res.ok) throw new Error(await res.text());
    const reader = res.body.getReader();
    const decoder = new TextDecoder();
    let buffer = "";
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      buffer += decoder.decode(value, { stream: true });
      const chunks = buffer.split("\n\n");
      buffer = chunks.pop();
      for (const chunk of chunks) {
        const line = chunk.split("\n").find((l) => l.startsWith("data:"));
        if (line) onEvent(JSON.parse(line.slice(5)));
      }
    }
  } catch (e) {
    S.runError = e.message;
  }
  S.running = false;
  if (S.run?.id) {
    S.runs = await getJSON(`/api/runs?${q({ flow: S.path, env: S.env })}`).catch(() => S.runs);
    await loadLatest();
  }
  render();
}

function onEvent(ev) {
  if (ev.type === "started") {
    const old = S.only != null && S.run;
    S.flow = ev.run.flow;
    S.stale = false;
    S.run = old ? { ...ev.run, results: ev.run.results.map((r, i) => old.results[i] || r) } : ev.run;
  }
  if (ev.type === "step") {
    S.run.results[ev.index] = ev.result;
    S.run.captured = ev.captured;
    if (ev.result.status !== "pending" && ev.result.status !== "skipped") S.sel = ev.index;
    const st = ev.result.status;
    if (st === "waiting" || st === "fail" || (st === "running" && S.follow)) S.stage = stageKey(S.flow, ev.index);
  }
  if (ev.type === "done") Object.assign(S.run, { status: ev.status, finished_at: ev.finished_at, file: ev.file });
  render();
}

// ---------- events ----------

document.addEventListener("click", async (e) => {
  const el = e.target.closest("[data-act]");
  if (!el) return;
  const act = el.dataset.act;
  if (act === "flow" && !S.running) { Object.assign(S, { view: "flow", path: el.dataset.path, stage: null }); await loadFlow(); }
  if (act === "resources") { S.view = S.view === "resources" ? "flow" : "resources"; render(); }
  if (act === "settings") { if (S.view === "settings") { S.view = "flow"; render(); } else await openSettings(); }
  if (act === "save-settings") await saveSettings();
  if (act === "copy") {
    e.stopPropagation();
    await navigator.clipboard.writeText(el.dataset.text);
    el.textContent = "copied";
    setTimeout(() => { el.textContent = "copy"; }, 1200);
  }
  if (act === "run") { e.stopPropagation(); return run(el.dataset.i == null ? null : +el.dataset.i); }
  if (act === "resume") { e.stopPropagation(); return run(null, S.run.id); }
  if (act === "stage") { S.stage = el.dataset.key; S.follow = false; S.sel = -1; render(); }
  if (act === "step") { S.sel = S.sel === +el.dataset.i ? -1 : +el.dataset.i; render(); }
  if (act === "add") openAdd(el.dataset.kind);
  if (act === "add-cancel") { Object.assign(S, { adding: false, addError: "" }); renderFlows(); }
  if (act === "draft") await draftPlan();
  if (act === "fold") { S.commonFolded = !S.commonFolded; renderFlows(); }
  if (act === "decide") {
    e.stopPropagation();
    await fetch(`/api/runs/${encodeURIComponent(S.run.id)}/approve`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ index: +el.dataset.i, decision: el.dataset.decision }),
    });
  }
});
document.addEventListener("toggle", (e) => {
  if (e.target.classList?.contains("caps-fold")) S.capsOpen = e.target.open;
}, true);
document.addEventListener("input", (e) => {
  if (e.target.dataset.ask) answers()[e.target.dataset.ask] = e.target.value;
  if (e.target.id === "settings-text") S.settings.text = e.target.value;
});
document.addEventListener("keydown", (e) => {
  if (e.target.id === "add-input" && e.key === "Enter") draftPlan();
  if (e.target.id === "add-input" && e.key === "Escape") { S.adding = false; renderFlows(); }
});
$("#env").addEventListener("change", async (e) => { S.env = e.target.value; await loadProject(); });
document.addEventListener("change", async (e) => {
  if (e.target.id !== "runs" || S.running) return;
  S.flow = await getJSON(`/api/flow?${q({ path: S.path, env: S.env })}`).catch(() => S.flow);
  await showRun(e.target.value).catch((err) => { S.runError = err.message; });
  render();
});
// Flow files change on disk while seki runs. A finished run stays on screen until another flow is picked.
window.addEventListener("focus", async () => {
  if (S.running) return;
  if (!S.run) return loadProject().catch(() => {});
  S.project = await getJSON(projectURL()).catch(() => S.project);
  await loadLatest();
  render();
});

loadProject().catch((e) => { $("#steps").innerHTML = `<div class="err">${esc(e.message)}</div>`; });
