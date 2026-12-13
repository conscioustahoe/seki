// Seki UI: setting up a project, its settings and this machine's setup.
// Setup: with no project yet, a repo folder and a name start one.
// Settings: a form drawn from the settings' JSON Schema, so every setting seki has shows up with its
// help and default, and nothing here names one. The same settings can be edited as YAML.
// This machine: each environment's declared secrets (set or not, never their values), its database
// command, and checks that say what is not ready.
// Uses $, esc, S, render and loadProject from app.js.

// ---------- setup ----------

function renderSetup() {
  const st = (S.setup ??= { checkout: "", name: "", found: null, error: "" });
  const found = st.found
    ? `<div class="quiet small">${st.found.repo ? `GitHub: <span class="mono">${esc(st.found.repo)}</span>` : "No GitHub remote found: + PR and + release need one."}</div>` : "";
  $("#flows").innerHTML = "";
  $("#steps").innerHTML = `<div class="setup">
    <h2>Set up a project</h2>
    <p class="quiet">A project is one service repo seki runs plans for. Pick where it is checked out on this machine; you set up its environments next.</p>
    <label class="field"><span class="field-name">Repo folder</span>
      <input id="setup-checkout" class="line" placeholder="~/Workspace/my-service" value="${esc(st.checkout)}" autocomplete="off"></label>
    ${found}
    <label class="field"><span class="field-name">Name</span>
      <input id="setup-name" class="line" placeholder="${esc(st.found?.name || "my-service")}" value="${esc(st.name)}" autocomplete="off"></label>
    ${st.error ? `<div class="err">${esc(st.error)}</div>` : ""}
    <div class="row"><button class="btn primary small" data-act="setup-start">Start project</button></div></div>`;
}

async function inspectCheckout() {
  const st = S.setup;
  st.checkout = $("#setup-checkout").value.trim();
  st.name = $("#setup-name").value.trim();
  if (!st.checkout) return;
  const res = await fetch(`/api/setup?${new URLSearchParams({ checkout: st.checkout })}`);
  Object.assign(st, res.ok ? { found: await res.json(), error: "" } : { found: null, error: await res.text() });
  renderSetup();
}

async function startProject() {
  const st = S.setup;
  st.checkout = $("#setup-checkout").value.trim();
  st.name = $("#setup-name").value.trim() || st.found?.name || "";
  const res = await fetch("/api/setup", { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ checkout: st.checkout, name: st.name }) });
  if (!res.ok) { st.error = await res.text(); return renderSetup(); }
  S.setup = null;
  await loadProject();
  await openSettings();
}

// ---------- settings ----------

// S.settings: { tab, schema, form (the settings being edited), yaml, error, saved, machine, checks }.
async function openSettings(tab) {
  S.view = "settings";
  const res = await fetch("/api/settings");
  if (!res.ok) { S.settings = { tab: "project", error: await res.text() }; return render(); }
  const { settings, yaml, schema } = await res.json();
  S.settings = { tab: tab || S.settings?.tab || "project", schema, form: settings, yaml, error: "", saved: "", checks: {} };
  await loadMachine();
  render();
}

async function loadMachine() {
  const res = await fetch("/api/machine");
  S.settings.machine = res.ok ? await res.json() : [];
  S.settings.psql ??= await fetch("/api/machine/psql").then((r) => r.json()).catch(() => []);
}

const TABS = [["project", "Project"], ["machine", "This machine"], ["yaml", "YAML"]];

function renderSettings() {
  const st = S.settings || {};
  const tabs = TABS.map(([key, title]) => `<button class="tab ${st.tab === key ? "on" : ""}" data-act="set-tab" data-tab="${key}">${title}</button>`).join("");
  const body = !st.schema ? "" : st.tab === "machine" ? machineHTML() : st.tab === "yaml" ? yamlHTML() : formHTML();
  $("#steps").innerHTML = `<div class="title-row"><h2>Settings</h2><span class="mono quiet">${esc(S.project?.name)}</span></div>
    <div class="tabs">${tabs}</div>${body}
    ${st.error ? `<div class="err">${esc(st.error)}</div>` : ""}`;
}

const saveRowHTML = (hint) => `<div class="save-row"><button class="btn primary small" data-act="set-save">Save</button>
  <span class="quiet small">${esc(S.settings.saved || hint)}</span></div>`;

function yamlHTML() {
  return `<p class="quiet">The same settings as text. Saving checks every plan still compiles; nothing is saved if one does not.</p>
    <textarea id="settings-yaml" class="settings-text" spellcheck="false">${esc(S.settings.yaml)}</textarea>${saveRowHTML("")}`;
}

async function saveSettings() {
  const st = S.settings;
  const body = st.tab === "yaml" ? $("#settings-yaml").value : JSON.stringify(st.form);
  const res = await fetch("/api/settings", { method: "PUT", headers: { "content-type": "text/plain" }, body });
  const msg = await res.text();
  if (!res.ok) { Object.assign(st, { error: msg, saved: "" }); if (st.tab === "yaml") st.yaml = body; return render(); }
  await loadProject();
  await openSettings();
  S.settings.saved = msg;
  render();
}

// ---------- the form, drawn from the schema ----------

const defs = () => S.settings.schema.$defs || {};

// A schema with its $ref followed and an optional (nullable) wrapper taken off.
function resolve(schema) {
  if (schema === true || !schema) return { any: true };
  let s = schema;
  if (s.anyOf) {
    const inner = s.anyOf.find((x) => x.type !== "null");
    s = { ...inner, description: s.description, nullable: true };
  }
  if (s.$ref) s = { ...defs()[s.$ref.split("/").pop()], description: s.description || defs()[s.$ref.split("/").pop()].description, nullable: s.nullable, default: s.default };
  if (Array.isArray(s.type)) s = { ...s, type: s.type.find((t) => t !== "null"), nullable: true };
  return s;
}

function kindOf(s) {
  if (s.any) return "any";
  if (s.oneOf && s.oneOf.every((o) => "const" in o)) return "choice";
  if (s.properties) return "object";
  if (s.type === "object") {
    const v = s.additionalProperties;
    if (v === true || !v) return "any";
    const inner = resolve(v);
    if (inner.type === "string") return "pairs";
    if (inner.type === "array" && resolve(inner.items).type === "string") return "lists";
    return "entries";
  }
  if (s.type === "array") {
    const items = resolve(s.items);
    if (items.any) return "any";
    return items.type === "string" ? "words" : "items";
  }
  return s.type || "any";
}

const ACRONYMS = { api: "API", url: "URL", pr: "PR", id: "ID" };
const label = (key) => {
  const words = key.split("_").map((w) => ACRONYMS[w] || w);
  return words.join(" ").replace(/^./, (c) => c.toUpperCase());
};
const help = (s) => (s.description ? `<div class="help">${esc(s.description.replace(/\n/g, " "))}</div>` : "");
const pathAttr = (path) => esc(JSON.stringify(path));

// A blank value of schema s, with each required field there.
function blank(s) {
  s = resolve(s);
  const kind = kindOf(s);
  if (kind === "object") return Object.fromEntries((s.required || []).map((k) => [k, blank(s.properties[k])]));
  if (["pairs", "lists", "entries"].includes(kind)) return {};
  if (["items", "words"].includes(kind)) return [];
  if (kind === "boolean") return false;
  return s.default ?? "";
}

// Sections of the form: plain settings first under the project, then each larger one on its own.
const SECTION_TITLES = { environments: "Environments", auth: "Sign-ins", release: "Release template", resource_kinds: "Resource names" };

function formHTML() {
  const root = S.settings.schema;
  const form = S.settings.form;
  const keys = Object.keys(root.properties);
  const big = (k) => !["string", "boolean", "number", "integer", "choice"].includes(kindOf(resolve(root.properties[k])));
  const plain = keys.filter((k) => !big(k)).map((k) => fieldHTML(k, root.properties[k], form[k], [k], (root.required || []).includes(k))).join("");
  const sections = keys.filter(big).map((k) => {
    const s = resolve(root.properties[k]);
    return `<section class="form-section"><h3 class="section-h">${esc(SECTION_TITLES[k] || label(k))}</h3>${help(s)}${valueHTML(k, s, form[k], [k])}</section>`;
  }).join("");
  return `<section class="form-section"><h3 class="section-h">Project</h3>${plain}</section>${sections}
    ${saveRowHTML("Saving checks every plan still compiles; nothing is saved if one does not.")}`;
}

// One named field: its label, its input and its help.
function fieldHTML(key, schema, value, path, required) {
  const s = resolve(schema);
  const kind = kindOf(s);
  if (kind === "object" && (s.nullable || !required) && value == null) {
    return `<div class="field"><span class="field-name">${esc(label(key))}</span><button class="link" data-act="set-add-object" data-path="${pathAttr(path)}">+ add</button>${help(s)}</div>`;
  }
  const remove = kind === "object" && !required ? `<button class="link" data-act="set-remove" data-path="${pathAttr(path)}">remove</button>` : "";
  const inline = ["string", "number", "integer", "boolean", "choice", "words"].includes(kind);
  return `<div class="field ${inline ? "" : "nested"}"><span class="field-name">${esc(label(key))}${required ? "" : ""}</span>${remove}
    ${valueHTML(key, s, value, path, required)}${help(s)}</div>`;
}

function valueHTML(key, s, value, path, required) {
  const at = pathAttr(path);
  switch (kindOf(s)) {
    case "boolean":
      return `<input type="checkbox" data-f="${at}" data-t="bool" ${value ?? s.default ? "checked" : ""}>`;
    case "choice": {
      const opts = s.oneOf.map((o) => `<option value="${esc(o.const)}" title="${esc(o.description || "")}" ${value === o.const ? "selected" : ""}>${esc(o.const)}${o.description ? ` — ${esc(o.description)}` : ""}</option>`).join("");
      return `<select class="line" data-f="${at}" data-t="choice"><option value="">default</option>${opts}</select>`;
    }
    case "words":
      return `<input class="line" data-f="${at}" data-t="words" value="${esc((value || []).join(", "))}" placeholder="comma separated">`;
    case "object":
      return `<div class="obj">${Object.entries(s.properties).map(([k, p]) => fieldHTML(k, p, value?.[k], [...path, k], (s.required || []).includes(k))).join("")}</div>`;
    case "items": {
      const items = (value || []).map((item, i) => `<div class="card"><div class="card-h"><b>${esc(item?.name || `${label(key)} ${i + 1}`)}</b>
        <button class="link" data-act="set-remove" data-path="${pathAttr([...path, i])}">remove</button></div>${valueHTML(key, resolve(s.items), item, [...path, i])}</div>`).join("");
      return `${items}<button class="link add-item" data-act="set-add-item" data-path="${at}">+ add ${esc(singular(key))}</button>`;
    }
    case "pairs":
    case "lists":
    case "entries": {
      const kind = kindOf(s);
      const inner = resolve(s.additionalProperties);
      const rows = Object.entries(value || {}).map(([k, v]) => {
        const keyInput = `<input class="line key" data-key="${at}" data-old="${esc(k)}" value="${esc(k)}" placeholder="name">`;
        const del = `<button class="link" data-act="set-remove" data-path="${pathAttr([...path, k])}">remove</button>`;
        if (kind === "entries") return `<div class="card"><div class="card-h">${keyInput}${del}</div>${valueHTML(k, inner, v, [...path, k])}</div>`;
        const t = kind === "pairs" ? "str" : "words";
        const shown = kind === "pairs" ? v : (v || []).join(", ");
        return `<div class="pair">${keyInput}<input class="line" data-f="${pathAttr([...path, k])}" data-t="${t}" value="${esc(shown)}" placeholder="${kind === "pairs" ? "value" : "comma separated"}">${del}</div>`;
      }).join("");
      return `${rows}<button class="link add-item" data-act="set-add-entry" data-path="${at}">+ add</button>`;
    }
    case "any": {
      const text = value == null || (Array.isArray(value) && !value.length) || (typeof value === "object" && !Object.keys(value).length) ? "" : jsyaml.dump(value).trimEnd();
      return `<textarea class="yaml-box" rows="${Math.max(2, text.split("\n").length)}" data-f="${at}" data-t="yaml" spellcheck="false" placeholder="YAML">${esc(text)}</textarea>`;
    }
    default:
      return `<input class="line" data-f="${at}" data-t="str" value="${esc(value ?? "")}" placeholder="${esc(s.default ?? "")}" ${required ? "required" : ""}>`;
  }
}

const singular = (key) => ({ environments: "environment", secrets: "secret", resources: "resource" })[key] || key.replace(/s$/, "");

// The schema at path, for adding to what is there.
function schemaAt(path) {
  let s = resolve(S.settings.schema);
  for (const step of path) {
    const kind = kindOf(s);
    if (kind === "object") s = resolve(s.properties[step]);
    else if (kind === "items") s = resolve(s.items);
    else s = resolve(s.additionalProperties);
  }
  return s;
}

function getAt(path) { return path.reduce((v, k) => v?.[k], S.settings.form); }
// Set the value at path, making the maps and lists on the way; undefined takes it out.
function setAt(path, value) {
  const key = path[path.length - 1];
  const up = path.slice(0, -1);
  if (value === undefined) {
    const parent = getAt(up);
    if (parent) Array.isArray(parent) ? parent.splice(key, 1) : delete parent[key];
    return;
  }
  ensure(up, typeof key === "number" ? [] : {})[key] = value;
}
// The value at path, made empty first if it is not there: a list or a map, as empty says.
function ensure(path, empty) {
  let v = S.settings.form;
  path.forEach((k, i) => { v[k] ??= i === path.length - 1 ? empty : typeof path[i + 1] === "number" ? [] : {}; v = v[k]; });
  return v;
}

// What an input holds, as the setting's value. Empty optional values are left out.
function inputValue(el) {
  const t = el.dataset.t;
  if (t === "bool") return el.checked || undefined;
  if (t === "words") { const w = el.value.split(",").map((x) => x.trim()).filter(Boolean); return w.length ? w : undefined; }
  if (t === "yaml") return el.value.trim() ? jsyaml.load(el.value) : undefined;
  return el.value === "" && !el.required ? undefined : el.value;
}

function onFormInput(el) {
  const path = JSON.parse(el.dataset.f);
  try {
    setAt(path, inputValue(el));
    el.classList.remove("invalid");
  } catch (e) {
    el.classList.add("invalid");
    el.title = e.message;
  }
}

// A map key renamed in place, keeping the order of the map.
function onKeyRename(el) {
  const path = JSON.parse(el.dataset.key);
  const map = getAt(path);
  const old = el.dataset.old, now = el.value.trim();
  if (!now || now === old || now in map) return;
  setAt(path, Object.fromEntries(Object.entries(map).map(([k, v]) => [k === old ? now : k, v])));
  el.dataset.old = now;
  render();
}

// ---------- this machine ----------

const SECRET_STATE = (s) => (s.ask ? ["asked", "asked when a run starts, never saved"] : s.set ? ["set", "set on this machine"] : ["missing", "not set on this machine"]);
const CHECK_ICON = { ok: "ti-check", fail: "ti-x", unset: "ti-minus" };

function checksHTML(list) {
  if (!list) return "";
  if (list === "busy") return `<div class="quiet small">checking…</div>`;
  return `<div class="checks">${list.map((c) => `<div class="check ${c.state}"><i class="ti ${CHECK_ICON[c.state]}"></i><b>${esc(c.name)}</b><span>${esc(c.detail)}</span></div>`).join("")}</div>`;
}

function machineHTML() {
  const st = S.settings;
  const github = `<section class="form-section"><h3 class="section-h">GitHub</h3>
    <div class="help">+ PR, + release and workflow steps use the gh tool's own sign-in.</div>
    <div class="row"><button class="btn soft small" data-act="set-check" data-env="">Check</button></div>${checksHTML(st.checks[""])}</section>`;
  if (!st.machine.length) return `${github}<div class="empty">No environments yet: add one on the Project tab and save.</div>`;
  const envs = st.machine.map((m) => {
    const secrets = m.secrets.map((s) => {
      const [word, title] = SECRET_STATE(s);
      const input = s.ask ? "" : `<input class="line" type="password" autocomplete="off" data-secret="${esc(m.env)}" data-name="${esc(s.name)}" placeholder="${s.set ? "set: type to replace" : "value"}">
        <button class="btn soft small" data-act="set-secret" data-env="${esc(m.env)}" data-name="${esc(s.name)}">Save</button>
        ${s.set ? `<button class="link" data-act="set-secret-clear" data-env="${esc(m.env)}" data-name="${esc(s.name)}">clear</button>` : ""}`;
      return `<div class="secret-row"><span class="chip ${word}" title="${title}">${word}</span><span class="mono">${esc(s.name)}</span>${input}
        ${s.about ? `<div class="help">${esc(s.about)}</div>` : ""}</div>`;
    }).join("") || `<div class="help">None declared. Add them to this environment's secrets on the Project tab.</div>`;
    return `<section class="form-section"><h3 class="section-h">${esc(m.env)}</h3>
      <div class="field nested"><span class="field-name">Secrets</span>${secrets}
        <div class="help">Values go in <span class="mono">${esc(m.file)}</span> on this machine and are never shown again.</div>
        ${m.error ? `<div class="err">${esc(m.error)}</div>` : ""}</div>
      <div class="field"><span class="field-name">Database command</span>
        <input class="line mono" list="psql-commands" data-database="${esc(m.env)}" value="${esc(m.database || "")}" placeholder="how you start psql in a terminal, e.g. psql -h localhost">
        <button class="btn soft small" data-act="set-database" data-env="${esc(m.env)}">Save</button>
        <div class="help">How you start psql for ${esc(m.env)} in a terminal: a command or one of your shell aliases${st.psql?.length ? ` (${st.psql.map(esc).join(", ")})` : ""}. Seki runs it through your shell and sets the flags it needs. Without one, sql steps are skipped here.</div></div>
      <div class="row"><button class="btn soft small" data-act="set-check" data-env="${esc(m.env)}">Check ${esc(m.env)}</button></div>${checksHTML(st.checks[m.env])}</section>`;
  }).join("");
  const options = (st.psql || []).map((n) => `<option value="${esc(n)}">`).join("");
  return `${github}${envs}<datalist id="psql-commands">${options}</datalist>`;
}

async function putMachine(url, body) {
  const res = await fetch(url, { method: "PUT", headers: { "content-type": "text/plain" }, body });
  S.settings.error = res.ok ? "" : await res.text();
  await loadMachine();
  render();
}

const secretURL = (env, name) => `/api/machine/${encodeURIComponent(env)}/secrets/${encodeURIComponent(name)}`;

async function runCheck(env) {
  S.settings.checks[env] = "busy";
  render();
  const res = await fetch(env ? `/api/checks/${encodeURIComponent(env)}` : "/api/checks");
  S.settings.checks[env] = res.ok ? await res.json() : [{ name: "Check", state: "fail", detail: await res.text() }];
  render();
}

// ---------- events ----------

document.addEventListener("click", async (e) => {
  const el = e.target.closest("[data-act]");
  if (!el) return;
  const act = el.dataset.act;
  const path = el.dataset.path ? JSON.parse(el.dataset.path) : null;
  if (act === "setup-start") await startProject();
  if (act === "set-tab") { S.settings.tab = el.dataset.tab; S.settings.saved = ""; render(); }
  if (act === "set-save") await saveSettings();
  if (act === "set-remove") { setAt(path, undefined); render(); }
  if (act === "set-add-object") { setAt(path, blank(schemaAt(path))); render(); }
  if (act === "set-add-item") { ensure(path, []).push(blank(schemaAt(path).items)); render(); }
  if (act === "set-add-entry") {
    const map = ensure(path, {});
    let key = "new", n = 1;
    while (key in map) key = `new${++n}`;
    map[key] = blank(schemaAt([...path, key]));
    render();
  }
  if (act === "set-secret") {
    const input = document.querySelector(`[data-secret="${CSS.escape(el.dataset.env)}"][data-name="${CSS.escape(el.dataset.name)}"]`);
    if (input.value.trim()) await putMachine(secretURL(el.dataset.env, el.dataset.name), input.value);
  }
  if (act === "set-secret-clear") await putMachine(secretURL(el.dataset.env, el.dataset.name), "");
  if (act === "set-database") {
    const input = document.querySelector(`[data-database="${CSS.escape(el.dataset.env)}"]`);
    await putMachine(`/api/machine/${encodeURIComponent(el.dataset.env)}/database`, input.value);
  }
  if (act === "set-check") await runCheck(el.dataset.env);
});

document.addEventListener("input", (e) => {
  if (e.target.dataset.f) onFormInput(e.target);
  if (e.target.id === "settings-yaml") S.settings.yaml = e.target.value;
});

document.addEventListener("change", (e) => {
  if (e.target.dataset.key) onKeyRename(e.target);
  if (e.target.dataset.f && ["choice", "bool"].includes(e.target.dataset.t)) onFormInput(e.target);
  if (e.target.id === "setup-checkout") inspectCheckout();
});

document.addEventListener("keydown", (e) => {
  if (e.key === "Enter" && ["setup-checkout", "setup-name"].includes(e.target.id)) startProject();
});
