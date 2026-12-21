// Seki UI: flows on the left, the selected flow's steps on the right. A clicked step opens its output under it.
// Anything from a flow file or a response reaches the DOM only through esc().

const $ = (sel) => document.querySelector(sel);
const ENTITIES = { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" };
const esc = (s) => String(s ?? "").replace(/[&<>"']/g, (c) => ENTITIES[c]);

const S = { project: null, env: localStorage.getItem("seki.env"), path: localStorage.getItem("seki.flow"), flow: null, error: "", run: null, sel: 0, running: false, commonFolded: true, runs: [], latest: {} };

const env = () => S.project?.environments.find((e) => e.name === S.env);
// The sidebar marks plans that do not compile for the chosen environment.
const projectURL = () => `/api/project${S.env ? `?env=${encodeURIComponent(S.env)}` : ""}`;

async function getJSON(url) {
  const res = await fetch(url);
  if (!res.ok) throw new Error(await res.text());
  return res.json();
}

async function loadProject() {
  const res = await fetch(projectURL());
  if (res.status === 404) { Object.assign(S, { project: null, view: "setup" }); return render(); }
  if (!res.ok) throw new Error(await res.text());
  S.project = await res.json();
  if (S.view === "setup") S.view = "flow";
  if (!env()) {
    S.env = S.project.environments[0]?.name;
    S.project = await getJSON(projectURL());
  }
  if (!S.project.flows.some((f) => f.path === S.path)) S.path = S.project.flows[0]?.path;
  S.machine = await getJSON("/api/machine").catch(() => []);
  await loadFlow();
}

// ---------- asked secrets ----------

const askedNames = () => (env()?.secrets || []).filter((s) => s.ask).map((s) => s.name);

// Answers to what an environment asks for when a run starts, e.g. a session token that expires.
// Kept in this page's memory only: never stored, gone on reload.
const ANSWERS = {};
const answers = () => (ANSWERS[S.env] ??= {});

function askHTML() {
  const asked = askedNames();
  if (!asked.length) return "";
  const fields = asked.map((n) => `<label class="ask-field"><span class="mono">${esc(n)}</span>
    <input class="line" type="password" autocomplete="off" data-ask="${esc(n)}" value="${esc(answers()[n] || "")}" placeholder="paste for this run"></label>`).join("");
  return `<div class="ask">${fields}<span class="hint">sent with each run on ${esc(S.env)}, kept in this page only, never saved</span></div>`;
}

// ---------- run history ----------

const q = (params) => new URLSearchParams(params).toString();
// A run of everything run all does: not one step, not a section that runs on its own.
const fullRun = (r) => r.only == null && r.section == null;
// The run a flow opens with: its newest full run, else its newest single step.
const newest = (runs) => runs.find(fullRun) || runs.find((r) => r.section == null);

// The newest run of each flow on the chosen environment, for the sidebar.
async function loadLatest() {
  const runs = await getJSON(`/api/runs?${q({ env: S.env })}`).catch(() => []);
  S.latest = {};
  for (const r of runs) if (fullRun(r) && !S.latest[r.flow]) S.latest[r.flow] = r;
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
  Object.assign(S, { flow, error, runs, run: null, stale: false, only: null, sel: -1, sectionRuns: {} });
  const opening = newest(runs);
  if (flow && opening) await showRun(opening.id).catch((e) => { S.runError = e.message; });
  if (flow) await loadSectionRuns();
  await loadLatest();
  localStorage.setItem("seki.env", S.env || "");
  localStorage.setItem("seki.flow", S.path || "");
  render();
  await loadMerge();
}

// A release opens on the project's release environment; any other plan on the one picked last.
async function openFlow(path) {
  Object.assign(S, { view: "flow", path, stage: null, merge: null });
  const release = S.project?.release_env;
  if (path.startsWith("releases/") && release && release !== S.env) {
    S.env = release;
    return loadProject();
  }
  await loadFlow();
}

// The newest run of each section that runs on its own, for its card: a full run leaves it out.
async function loadSectionRuns() {
  const f = S.flow;
  const sections = stages(f).filter((x) => x.separate);
  for (const x of sections) {
    const r = S.runs.find((r) => r.section === x.path);
    const saved = r && (await getJSON(`/api/runs/${encodeURIComponent(r.id)}`).catch(() => null));
    if (saved?.results.length === f.steps.length) S.sectionRuns[x.path] = saved;
  }
}

// ---------- merge ----------

// A PR plan ends in a merge stage when the project names the environment it must pass on.
const hasMerge = () => Boolean(S.project?.merge_env && S.flow && S.path?.startsWith("prs/"));

// The PR plan's pull request and its merge checks, from GitHub, for the merge stage.
async function loadMerge() {
  if (!hasMerge()) { S.merge = null; return; }
  const path = S.path;
  S.merge = { ...S.merge, busy: true };
  render();
  const merge = await getJSON(`/api/merge?${q({ flow: path })}`).catch((e) => ({ error: e.message }));
  if (S.path === path) { S.merge = merge; render(); }
}

async function mergePR() {
  const path = S.path;
  S.merge = { ...S.merge, busy: true, merging: true };
  render();
  const res = await fetch("/api/merge", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ flow: path }) });
  const done = res.ok ? await res.json() : { error: await res.text() };
  await loadMerge();
  if (S.path === path) { S.merge = { ...S.merge, result: done }; render(); }
}

// merged, ready, waiting (some check not passed), checking or failed to check.
function mergeState() {
  const m = S.merge;
  if (!m || m.busy) return "running";
  if (m.error) return "fail";
  if (m.pr.state === "MERGED") return "pass";
  return m.ready ? "ready" : "pending";
}

const MERGE_WORD = { running: "checking…", fail: "could not check", pass: "merged", ready: "ready to merge", pending: "not ready" };
const MERGE_ICON = { running: "ti-loader-2", fail: "ti-x", pass: "ti-check", ready: "ti-git-merge", pending: "ti-clock" };
function mergeCard(stage) {
  const st = mergeState();
  const checks = S.merge?.checks || [];
  const ok = checks.filter((c) => c.state === "ok").length;
  const line = st === "pending" ? `${ok} of ${checks.length} checks` : MERGE_WORD[st];
  return `<button class="stage ${st === "fail" ? "fail" : ""} ${stage.key === S.stage ? "sel" : ""}" data-act="stage" data-key="merge" title="merge the pull request">
    <span class="stage-h"><span class="stage-t">${esc(stage.title)}</span><i class="ti ${MERGE_ICON[st]} ico ${st}" title="${MERGE_WORD[st]}" aria-label="${MERGE_WORD[st]}"></i></span>
    <span class="quiet small">${line}</span>
    <span class="bar"><i class="pass" style="width:${checks.length ? Math.round((ok / checks.length) * 100) : 0}%"></i></span></button>`;
}

// The merge stage's detail: the pull request, each check, and the button that merges it.
function mergeHTML() {
  const m = S.merge;
  if (!m || (m.busy && !m.pr)) return `<div class="merge quiet small">checking the pull request…</div>`;
  if (m.error) return `<div class="merge"><div class="err">${esc(m.error)}</div><button class="btn soft small" data-act="merge-check">Check again</button></div>`;
  const pr = m.pr;
  const result = m.result?.error ? `<div class="err">${esc(m.result.error)}</div>`
    : m.result ? `<ul class="merge-done">${m.result.done.map((d) => `<li>${esc(d)}</li>`).join("")}</ul>` : "";
  const merged = pr.state === "MERGED";
  const action = merged ? `<span class="quiet small">merged into ${esc(pr.base)}</span>`
    : `<button class="btn primary small" data-act="merge" ${m.ready && !m.busy ? "" : "disabled"}>${m.merging ? "merging…" : `Squash and merge into ${esc(pr.base)}`}</button>`;
  return `<div class="merge">
    <div><a href="${esc(pr.url)}" target="_blank" rel="noopener">#${esc(pr.number)}</a> ${esc(pr.title)} <span class="quiet">→ ${esc(pr.base)}</span></div>
    ${checksHTML(m.checks)}
    <div class="row">${action}<button class="btn soft small" data-act="merge-check" ${m.busy ? "disabled" : ""}>Check again</button></div>${result}</div>`;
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

const runPickerHTML = () => S.runs.some((r) => r.section == null)
  ? `<select id="runs" class="runs" title="runs of this flow on ${esc(S.env)}, newest first" ${S.running ? "disabled" : ""}>${S.runs.filter((r) => r.section == null).map(runOption).join("")}</select>` : "";

// ---------- render ----------

function render() {
  document.body.classList.toggle("protected", !!env()?.protected);
  document.body.classList.toggle("setup", S.view === "setup");
  if (S.view === "setup") return renderSetup();
  $("#project").textContent = S.project?.name || "";
  const envs = S.project?.environments || [];
  $("#env").innerHTML = envs.length
    ? envs.map((e) => `<option ${e.name === S.env ? "selected" : ""}>${esc(e.name)}</option>`).join("")
    : `<option selected disabled>no environments</option>`;
  $("#env").disabled = S.running || !envs.length;
  $("#resources").classList.toggle("on", S.view === "resources");
  $("#settings").classList.toggle("on", S.view === "settings");
  renderFlows();
  if (S.view === "resources") renderResources();
  else if (S.view === "settings") renderSettings();
  else renderSteps();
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
  const secrets = S.machine?.find((m) => m.env === S.env) || {};
  const have = new Set((secrets.secrets || []).filter((x) => x.set).map((x) => x.name));
  const resources = e?.resources || [];
  const where = `<span class="mono">${esc(secrets.file || "")}</span>`;
  const askedList = askedNames();
  const asked = askedList.length ? ` ${askedList.map((n) => `<span class="mono">${esc(n)}</span>`).join(", ")} is asked for each time a run starts and is never saved.` : "";
  const intro = `<p class="quiet">What <b>${esc(S.env)}</b> has to test with. Those marked existing were there before seki: use them, never change them. Credentials are secrets, listed by name: their values live in ${where} on each machine, so set any marked missing on the settings page.${asked}</p>
    ${secrets.error ? `<div class="err">${esc(secrets.error)}</div>` : ""}`;
  const groups = resourceKinds(resources).map(([kind, title]) => {
    const rows = resources.filter((r) => r.kind === kind);
    return rows.length ? `<h3 class="section-h">${esc(title)}</h3>${rows.map((r) => resourceHTML(r, have, askedList)).join("")}` : "";
  }).join("");
  const empty = `<div class="empty">Nothing listed for ${esc(S.env)}. Add resources to it on the <button class="link" data-act="settings">settings</button> page.</div>`;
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
        ${f.error ? '<span class="n">broken</span>' : ""}<span class="name">${esc(f.name)}</span>${lastRunDot(f.path)}</div>`).join("");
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
// A section whose flow names no stage goes in the column of the section before it.
function stages(f) {
  const list = [];
  let column = "";
  f.steps.forEach((s, i) => {
    const key = stageKey(f, i);
    let stage = list.find((x) => x.key === key);
    if (!stage) {
      const own = key !== "cleanup" && key !== "plan";
      const title = own ? f.blocks[+key].title : key === "cleanup" ? "Cleanup" : "Plan";
      const separate = own && f.blocks[+key].separate;
      if (own && !separate) column = f.blocks[+key].stage || column;
      const where = separate ? f.blocks[+key].stage || title : own ? column : null;
      list.push((stage = { key, title, path: own ? f.blocks[+key].path : f.path, column: where, separate, steps: [] }));
    }
    stage.steps.push(i);
  });
  return list;
}

// The run a stage's results come from: its own newest run for one that runs on its own.
const runOf = (stage) => (stage?.separate ? S.sectionRuns?.[stage.path] : S.run);

// A stage's state from its steps' results: waiting, running and failed come first.
function stageState(stage) {
  const run = runOf(stage);
  const sts = stage.steps.map((i) => run?.results[i]?.status || "pending");
  for (const st of ["waiting", "running", "fail"]) if (sts.includes(st)) return st;
  if (sts.every((st) => st === "skipped")) return run ? "skipped" : "pending";
  if (sts.every((st) => st === "pass" || st === "skipped")) return "pass";
  return sts.some((st) => st !== "pending") ? "running" : "pending";
}

const STAGE_WORD = { pending: "not run", waiting: "waiting for you", running: "running", fail: "failed", pass: "passed", skipped: "skipped" };
const STAGE_ICON = { pending: "ti-clock", waiting: "ti-hand-stop", running: "ti-loader-2", fail: "ti-x", pass: "ti-check", skipped: "ti-player-skip-forward" };
// A stage's card. One that runs on its own has its own ▶ and says when it last ran.
function stageCard(stage) {
  const run = runOf(stage);
  const st = stageState(stage);
  const done = stage.steps.filter((i) => ["pass", "fail", "skipped"].includes(run?.results[i]?.status)).length;
  const failed = stage.steps.filter((i) => run?.results[i]?.status === "fail").length;
  const n = stage.steps.length;
  const line = run ? `${done} of ${n}${failed ? ` · ${failed} failed` : ""}${stage.separate ? ` · ${when(run.started_at)}` : ""}` : `${n} step${n === 1 ? "" : "s"}`;
  const play = stage.separate
    ? `<button class="play" data-act="run-section" data-path="${esc(stage.path)}" ${S.running ? "disabled" : ""} title="run ${esc(stage.title)} on ${esc(S.env)}, on its own">▶</button>` : "";
  return `<div class="stage ${st} ${stage.key === S.stage ? "sel" : ""}" role="button" tabindex="0" data-act="stage" data-key="${esc(stage.key)}" title="${esc(stage.path)}">
    <span class="stage-h">${play}<span class="stage-t">${esc(stage.title)}</span><i class="ti ${STAGE_ICON[st]} ico ${st}" title="${STAGE_WORD[st]}" aria-label="${STAGE_WORD[st]}"></i></span>
    <span class="quiet small">${line}</span>
    <span class="bar"><i class="${st}" style="width:${n ? Math.round((done / n) * 100) : 0}%"></i></span></div>`;
}

// The board's columns, in run order: each flow's `stage`. The plan gate goes in the first column,
// cleanup in the last.
function columns(list) {
  const cols = [];
  for (const stage of list.filter((x) => x.column != null && !x.separate)) {
    const col = cols.find((c) => c.name === stage.column) || (cols.push({ name: stage.column, stages: [] }), cols[cols.length - 1]);
    col.stages.push(stage);
  }
  if (!cols.length) cols.push({ name: "", stages: [] });
  list.filter((x) => x.key === "plan").forEach((x) => cols[0].stages.unshift(x));
  list.filter((x) => x.key === "cleanup" || x.key === "merge").forEach((x) => cols[cols.length - 1].stages.push(x));
  return cols;
}

// The stage to show: the one picked, else one waiting, failed or running, else the first run all runs.
function shownStage(list) {
  const pick = list.find((x) => x.key === S.stage);
  if (pick) return pick;
  return ["waiting", "fail", "running"].map((st) => list.find((x) => stageState(x) === st)).find(Boolean) || list.find((x) => !x.separate) || list[0];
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
  if (hasMerge() && !S.stale) list.push({ key: "merge", title: "Merge", path: f.path, column: null, steps: [] });
  const board = list.length > 1;
  const shown = board ? shownStage(list) : null;
  const run = runOf(shown);
  const indexes = shown ? shown.steps : f.steps.map((_, i) => i);
  // A step of a stage that runs on its own runs with that stage, not on its own.
  const playable = !S.running && !S.stale && !shown?.separate;
  const steps = indexes.map((i) => {
    const s = f.steps[i];
    const r = run?.results[i];
    const st = r?.status || "pending";
    return `<div class="step ${i === S.sel ? "sel" : ""}" data-act="step" data-i="${i}">
      <div class="step-h"><button class="play" data-act="run" data-i="${i}" ${playable ? "" : "disabled"} title="${S.stale ? "this is the flow as it was: run all for the current one" : shown?.separate ? "runs with its stage" : "run this step"}">▶</button><span class="num">${i + 1}</span><span class="kind ${s.kind}">${s.kind}</span><span>${esc(s.name)}</span>
        <span class="spacer"></span><span class="st ${st}">${run ? st.replace("waiting", "waiting for approval") : ""}</span></div>
      <div class="step-b">${stepDetail(s, r)} ${block(f, s).path !== f.path ? `<span class="quiet">· ${esc(block(f, s).path)}</span>` : ""}</div>
      ${st === "skipped" && r?.skip ? `<div class="step-b quiet">${esc(skipText(r.skip, i))}</div>` : ""}${st === "waiting" ? waitHTML(f, s, i, run.id) : ""}
      ${i === S.sel ? outputHTML(s, r) : ""}</div>`;
  }).join("");
  // Top to bottom in the order things happen: what runs on its own, then the run, then after it.
  const separate = list.filter((x) => x.separate);
  const before = separate.length ? `<div class="before"><div class="col-h">${esc(separate[0].column)} · runs on its own, before run all</div>
    <div class="before-cards">${separate.map(stageCard).join("")}</div></div>` : "";
  const runnable = f.steps.some((s) => !f.blocks[sectionOf(f, s.block)]?.separate);
  const play = `<button class="play all" data-act="run" ${S.running || !runnable ? "disabled" : ""} title="run every step on ${esc(S.env)}${separate.length ? `, except ${esc(separate[0].column)}` : ""}">${S.running && !S.runningSection ? "running…" : "▶ run all"}</button>`;
  const runBar = `<div class="run-bar">${play}${runPickerHTML()}${askHTML()}</div>`;
  const cols = board ? columns(list) : [];
  const boardHTML = board ? `<div class="board" style="grid-template-columns: repeat(${cols.length}, minmax(0, 1fr))">${cols.map((c) => `<div class="col"><div class="col-h">${esc(c.name)}</div>${c.stages.map((x) => (x.key === "merge" ? mergeCard(x) : stageCard(x))).join("")}</div>`).join("")}</div>` : "";
  const detail = board ? `<div class="stage-detail"><div class="stage-detail-h">${esc(shown.title)} ${shown.key === "merge" ? `<span class="quiet">once it passes on ${esc(S.project.merge_env)}</span>` : `<span class="mono quiet">${esc(shown.path)}.yaml</span>`}</div>` : "";
  const body = `${detail}${shown?.key === "merge" ? mergeHTML() : steps || '<div class="empty">no steps</div>'}${board ? "</div>" : ""}`;
  // A stage that runs on its own shows its steps under its own row, where its ▶ was pressed.
  const err = S.runError ? `<div class="err">${esc(S.runError)}</div>` : "";
  const page = shown?.separate ? [before, body, runBar, err, sum, boardHTML] : [before, runBar, err, sum, boardHTML, body];
  $("#steps").innerHTML = `<div class="title-row"><h2>${esc(f.name)}</h2><span class="mono quiet">${esc(f.path)}.yaml</span></div>${page.join("")}`;
}

// A gate waiting for a decision: what approving lets through, and the three choices.
function waitHTML(f, s, i, runId) {
  const writes = s.covers.filter((j) => f.steps[j].kind === "http" ? f.steps[j].method !== "GET" : (f.steps[j].kind === "run" && !f.steps[j].reads) || f.steps[j].kind === "workflow" || (f.steps[j].kind === "report" && f.steps[j].slack));
  const list = s.scope === "write" ? "" : `<ul class="covers">${writes.map((j) => `<li><span class="num">${j + 1}</span>${esc(f.steps[j].name)}</li>`).join("")}</ul>`;
  const skip = `skip ${s.covers.length} step${s.covers.length === 1 ? "" : "s"}`;
  return `<div class="wait"><div class="wait-row">waiting for approval${writes.length > 1 ? ` · ${writes.length} writes` : ""}<span class="spacer"></span>
      <button class="link" data-act="decide" data-run="${esc(runId)}" data-i="${i}" data-decision="reject" title="stop the run here">reject</button>
      <button class="btn soft small" data-act="decide" data-run="${esc(runId)}" data-i="${i}" data-decision="skip" title="leave out what this gate covers and go on">${skip}</button>
      <button class="btn primary small" data-act="decide" data-run="${esc(runId)}" data-i="${i}" data-decision="approve">Approve</button></div>${list}</div>`;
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
  if (s.kind === "run") return `${o.output ? `<button class="link copy-out" data-act="copy" data-text="${esc(o.output)}">copy</button>` : ""}<pre class="raw term">${esc(o.output || "(no output)")}</pre>`;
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

// Run every step, only one, one section that runs on its own, or resume the run on screen. A single
// step reuses what earlier runs captured and keeps their results on screen. A resumed run comes back
// with its earlier results. A section's run shows on its own card and leaves the run on screen alone.
async function run(only, resume, section) {
  S.running = true;
  S.runError = "";
  S.runningSection = section || null;
  if (section) {
    S.stage = stages(S.flow).find((x) => x.path === section)?.key;
    S.sel = -1;
    S.follow = false;
  } else {
    S.only = only;
    if (only == null && !resume) S.run = null;
    if (only == null) Object.assign(S, { follow: true, stage: null });
  }
  render();
  try {
    const body = section ? { flow: S.path, env: S.env, section, answers: answers() }
      : resume ? { flow: S.path, env: S.env, resume, answers: answers() }
      : { flow: S.path, env: S.env, only, captured: only == null ? {} : S.run?.captured || {}, answers: answers() };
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
  S.runningSection = null;
  if (S.run?.id || section) {
    S.runs = await getJSON(`/api/runs?${q({ flow: S.path, env: S.env })}`).catch(() => S.runs);
    await loadLatest();
  }
  render();
  if (only == null && !section) await loadMerge();
}

function onEvent(ev) {
  const section = S.runningSection;
  if (ev.type === "started" && section) S.sectionRuns[section] = ev.run;
  else if (ev.type === "started") {
    const old = S.only != null && S.run;
    S.flow = ev.run.flow;
    S.stale = false;
    S.run = old ? { ...ev.run, results: ev.run.results.map((r, i) => old.results[i] || r) } : ev.run;
  }
  const target = section ? S.sectionRuns[section] : S.run;
  if (ev.type === "step") {
    target.results[ev.index] = ev.result;
    target.captured = ev.captured;
    if (ev.result.status !== "pending" && ev.result.status !== "skipped") S.sel = ev.index;
    const st = ev.result.status;
    if (!section && (st === "waiting" || st === "fail" || (st === "running" && S.follow))) S.stage = stageKey(S.flow, ev.index);
  }
  if (ev.type === "done") Object.assign(target, { status: ev.status, finished_at: ev.finished_at, file: ev.file });
  render();
}

// ---------- events ----------

document.addEventListener("click", async (e) => {
  const el = e.target.closest("[data-act]");
  if (!el) return;
  const act = el.dataset.act;
  if (act === "flow" && !S.running) await openFlow(el.dataset.path);
  if (act === "resources") { S.view = S.view === "resources" ? "flow" : "resources"; render(); }
  if (act === "settings") { if (S.view === "settings") { S.view = "flow"; render(); } else await openSettings(); }
  if (act === "copy") {
    e.stopPropagation();
    await navigator.clipboard.writeText(el.dataset.text);
    el.textContent = "copied";
    setTimeout(() => { el.textContent = "copy"; }, 1200);
  }
  if (act === "run") { e.stopPropagation(); return run(el.dataset.i == null ? null : +el.dataset.i); }
  if (act === "resume") { e.stopPropagation(); return run(null, S.run.id); }
  if (act === "run-section") { e.stopPropagation(); return run(null, null, el.dataset.path); }
  if (act === "stage") { S.stage = el.dataset.key; S.follow = false; S.sel = -1; render(); }
  if (act === "step") { S.sel = S.sel === +el.dataset.i ? -1 : +el.dataset.i; render(); }
  if (act === "add") openAdd(el.dataset.kind);
  if (act === "add-cancel") { Object.assign(S, { adding: false, addError: "" }); renderFlows(); }
  if (act === "draft") await draftPlan();
  if (act === "merge") await mergePR();
  if (act === "merge-check") await loadMerge();
  if (act === "fold") { S.commonFolded = !S.commonFolded; renderFlows(); }
  if (act === "decide") {
    e.stopPropagation();
    await fetch(`/api/runs/${encodeURIComponent(el.dataset.run)}/approve`, {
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
});
document.addEventListener("keydown", (e) => {
  if (e.key === "Enter" && e.target.matches?.('[role="button"][data-act]')) e.target.click();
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
