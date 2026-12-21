// Flow files: how a flow and the flows it includes or uses become a flat list of steps for one
// environment. Every flow file a step came from is a block; the blocks right under the flow you run
// are its sections.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::gate::{add_gates, Gate};
use crate::project::{flow_path, Env, Gates};
use crate::template::{as_text, var_names};

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct Http {
    #[serde(default = "default_method")]
    pub method: String,
    pub path: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub body: Option<Value>,
    /// `none`, an auth profile from the project's settings, or the secret that holds the API key for
    /// this step. Default: `API_KEY`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<String>,
}

fn default_method() -> String {
    "GET".into()
}

impl Http {
    /// Whether the request changes something: anything but a GET.
    pub fn is_write(&self) -> bool {
        self.method != "GET"
    }
}

/// A GitHub Actions workflow of the service repo that is started by hand (workflow_dispatch),
/// e.g. a database upgrade or a deploy.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Workflow {
    /// Its file under .github/workflows, e.g. `db-migrate.yml`.
    pub file: String,
    /// Its inputs. Values may use {{captures}}.
    #[serde(default)]
    pub inputs: BTreeMap<String, String>,
}

/// Where the release report goes.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Report {
    /// Secret that holds a Slack incoming webhook URL to post it to, e.g. `SLACK_WEBHOOK_URL`.
    /// Without one the report is only written, for someone to post.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slack: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct Expect {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// JSON path in the response → expected value.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub json: BTreeMap<String, Value>,
    /// First column of the first row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rows: Option<usize>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStep {
    name: Option<String>,
    http: Option<Http>,
    sql: Option<String>,
    approve: Option<String>,
    /// A shell command run in the service repo, e.g. `make all`.
    run: Option<String>,
    /// The `run` command only reads, e.g. `gh release view`: it is not a write and asks no approval.
    #[serde(default)]
    reads: bool,
    /// A GitHub Actions workflow to start and wait for.
    workflow: Option<Workflow>,
    /// Post the release report to Slack, once every step before it passed.
    report: Option<Report>,
    /// Only on these environments. Empty means every environment. On a `use` step it holds for
    /// every step of the used flow.
    #[serde(default)]
    envs: Vec<String>,
    #[serde(rename = "use")]
    use_: Option<String>,
    #[serde(default)]
    with: BTreeMap<String, Value>,
    /// Whether the step is in the plan at all, decided when the plan compiles: true or false once
    /// params are filled in, e.g. `if: "{{migration}}"`. On a `use` step it holds for the whole flow.
    #[serde(rename = "if")]
    if_: Option<Value>,
    #[serde(default)]
    expect: Expect,
    #[serde(default)]
    captures: BTreeMap<String, String>,
    /// Like captures, but the values are secrets for the rest of the run: redacted everywhere and
    /// usable as `auth`, e.g. `{API_KEY: token_value}` from a key the run creates.
    #[serde(default)]
    secrets: BTreeMap<String, String>,
    /// Only in `finally`: when the cleanup step runs.
    when: Option<When>,
    /// Only in `finally`: captures that mean there is nothing to undo.
    #[serde(default)]
    unless: Vec<String>,
}

/// What makes a `finally` step run.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct Cleanup {
    pub when: When,
    /// Skipped once any of these is captured, e.g. the approved order that can no longer be canceled.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unless: Vec<String>,
}

/// When a `finally` step runs, once its flow has started.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum When {
    #[default]
    Always,
    /// Only when a step of its flow failed or was rejected.
    Failed,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFlow {
    name: String,
    #[serde(default)]
    params: Vec<String>,
    #[serde(default)]
    include: Vec<String>,
    /// When this flow fails the whole run stops: later flows make no sense without it.
    #[serde(default)]
    required: bool,
    /// Only on these environments, every step and every flow it pulls in. Empty means every one.
    #[serde(default)]
    envs: Vec<String>,
    /// The column of the board it shows in, e.g. `Deploy` or `PR checks`. Default: the column of
    /// the section before it.
    stage: Option<String>,
    /// Runs only from its own stage's ▶, never with run all, e.g. publishing a release that is
    /// deployed days later. Only a section, a flow used right under the one being run, can be.
    #[serde(default)]
    separate: bool,
    /// Its line in the release report, e.g. `Deployed API + worker, DB at {{schema_version}}`.
    /// Empty leaves it out of the report. Default: its name.
    summary: Option<String>,
    #[serde(default)]
    steps: Vec<RawStep>,
    /// Cleanup: runs after the flow's steps once any of them ran, even when the flow failed or the
    /// run stopped. A step that needs a capture nobody made is skipped: there is nothing to undo.
    #[serde(default)]
    finally: Vec<RawStep>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Kind {
    Http(Http),
    Sql {
        query: String,
    },
    Approve(Gate),
    Run {
        command: String,
        /// It only reads, so it is not a write.
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        reads: bool,
    },
    Workflow(Workflow),
    Report(Report),
}

impl Kind {
    /// What a step that changes the environment does, e.g. `POST /api/orders/`. None for reads.
    pub fn write_label(&self) -> Option<String> {
        match self {
            Kind::Http(h) if h.is_write() => Some(format!("{} {}", h.method, h.path)),
            Kind::Run { command, reads: false } => Some(format!("run `{command}`")),
            Kind::Workflow(w) => Some(format!("workflow {}", w.file)),
            Kind::Report(Report { slack: Some(_) }) => Some("post the release report to Slack".into()),
            _ => None,
        }
    }

    fn default_name(&self) -> String {
        match self {
            Kind::Http(h) => format!("{} {}", h.method, h.path),
            Kind::Sql { .. } => "sql".into(),
            Kind::Approve(_) => "approve".into(),
            Kind::Run { command, .. } => command.clone(),
            Kind::Workflow(w) => format!("workflow {}", w.file),
            Kind::Report(Report { slack: Some(_) }) => "post the release report to Slack".into(),
            Kind::Report(Report { slack: None }) => "release report".into(),
        }
    }
}

/// A `{{name}}` a step uses that an earlier step captures.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Need {
    pub name: String,
    /// The step that captures it.
    pub step: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct Step {
    pub name: String,
    /// Index into the flow's blocks: the flow file this step came from.
    pub block: usize,
    #[serde(flatten)]
    pub kind: Kind,
    pub expect: Expect,
    pub captures: BTreeMap<String, String>,
    /// Secret name → path: captured as secrets for the rest of the run.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub secrets: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub envs: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub needs: Vec<Need>,
    /// Set on a flow's `finally` steps.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finally: Option<Cleanup>,
}

impl Step {
    pub fn new(name: impl Into<String>, block: usize, kind: Kind) -> Self {
        Step {
            name: name.into(),
            block,
            kind,
            expect: Expect::default(),
            captures: BTreeMap::new(),
            secrets: BTreeMap::new(),
            envs: vec![],
            needs: vec![],
            finally: None,
        }
    }

    pub fn gate(&self) -> Option<&Gate> {
        match &self.kind {
            Kind::Approve(gate) => Some(gate),
            _ => None,
        }
    }

    pub fn is_write(&self) -> bool {
        self.kind.write_label().is_some()
    }
}

/// One flow file as it was pulled into the flow being run.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Block {
    pub path: String,
    /// The flow's name, plus its `with` values when it was used with some.
    pub title: String,
    pub parent: Option<usize>,
    pub required: bool,
    /// Its line in the release report; empty leaves it out.
    pub summary: String,
    /// The column of the board it shows in; empty for the column of the section before it.
    pub stage: String,
    /// Run only on its own, never with run all.
    pub separate: bool,
}

/// Every block of a flow. Block 0 is the flow being run.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(transparent)]
pub struct Blocks(Vec<Block>);

pub const ROOT: usize = 0;

impl Blocks {
    pub fn get(&self, block: usize) -> &Block {
        &self.0[block]
    }

    /// The block itself, then its parent, up to the root.
    pub fn lineage(&self, block: usize) -> impl Iterator<Item = usize> + '_ {
        std::iter::successors(Some(block), |b| self.0[*b].parent)
    }

    /// The section a block belongs to: the block right under the root, or the root itself.
    pub fn section(&self, block: usize) -> usize {
        self.lineage(block).find(|b| self.0[*b].parent == Some(ROOT)).unwrap_or(ROOT)
    }

    /// Whether block is ancestor or inside it.
    pub fn within(&self, block: usize, ancestor: usize) -> bool {
        self.lineage(block).any(|b| b == ancestor)
    }

    /// Whether a failure in block stops the whole run.
    pub fn required(&self, block: usize) -> bool {
        self.lineage(block).any(|b| self.0[b].required)
    }

    /// Whether block's section runs only on its own.
    pub fn separate(&self, block: usize) -> bool {
        self.0[self.section(block)].separate
    }

    /// The section block whose flow is at path.
    pub fn section_at(&self, path: &str) -> Option<usize> {
        (0..self.0.len()).find(|b| self.0[*b].parent == Some(ROOT) && self.0[*b].path == path)
    }

    /// The path of every flow pulled in, the flow being run first.
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(|b| b.path.as_str())
    }

    fn has(&self, path: &str) -> bool {
        self.0.iter().any(|b| b.path == path)
    }

    fn push(&mut self, block: Block) -> usize {
        self.0.push(block);
        self.0.len() - 1
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Flow {
    pub path: String,
    pub name: String,
    pub blocks: Blocks,
    pub steps: Vec<Step>,
}

impl Flow {
    /// The flow at path (`common/health`) with includes and `use` steps expanded, and for an env,
    /// only the steps that run there, with the gates its `gates` policy asks for.
    pub fn load(sources: &dyn Sources, path: &str, env: Option<&Env>) -> Result<Self, String> {
        let mut expander = Expander { sources, stack: vec![], blocks: Blocks::default(), steps: vec![] };
        expander.expand(path, &BTreeMap::new(), None, &[])?;
        let Expander { blocks, mut steps, .. } = expander;
        if let Some(env) = env {
            steps.retain(|s| s.envs.is_empty() || s.envs.contains(&env.name));
        }
        let mut steps = add_gates(steps, &blocks, env.map_or(Gates::None, Env::gates));
        link_needs(&mut steps);
        let name = blocks.get(ROOT).title.clone();
        Ok(Flow { path: flow_path(path), name, blocks, steps })
    }

    /// The gates that ask before step index runs.
    pub fn gates_covering(&self, index: usize) -> impl Iterator<Item = usize> + '_ {
        self.steps.iter().enumerate().filter(move |(_, s)| s.gate().is_some_and(|g| g.covers.contains(&index))).map(|(i, _)| i)
    }

    pub fn section_of(&self, index: usize) -> usize {
        self.blocks.section(self.steps[index].block)
    }
}

/// Where flow sources come from: a project's files, or plan versions in the database.
pub trait Sources {
    /// The YAML source of the flow at path, e.g. `common/health`.
    fn source(&self, path: &str) -> Result<String, String>;
}

/// Reads flow sources depth first, in order, into blocks and steps.
struct Expander<'a> {
    sources: &'a dyn Sources,
    /// The flows being expanded, outermost first, to catch a flow that includes itself.
    stack: Vec<String>,
    blocks: Blocks,
    steps: Vec<Step>,
}

impl Expander<'_> {
    /// Expand the flow at path under block parent. envs are the environments the flows around it
    /// allow; its own and its steps' `envs` narrow them.
    fn expand(&mut self, path: &str, with: &BTreeMap<String, Value>, parent: Option<usize>, envs: &[String]) -> Result<(), String> {
        let path = flow_path(path);
        if self.stack.contains(&path) {
            return Err(format!("{path} includes itself: {} → {path}", self.stack.join(" → ")));
        }
        let raw = self.read(&path, with)?;
        let Some(envs) = narrow(envs, &raw.envs) else { return Ok(()) };
        let block = self.blocks.push(Block {
            path: path.clone(),
            title: title(&raw.name, with),
            parent,
            required: raw.required,
            summary: raw.summary.clone().unwrap_or_else(|| raw.name.clone()),
            stage: raw.stage.clone().unwrap_or_default(),
            separate: raw.separate,
        });
        self.stack.push(path.clone());
        for inc in raw.include.iter().map(|inc| flow_path(inc)) {
            // A release includes several PR flows that each include common/health: run it once.
            // One on the stack is still expanded, so that the cycle is reported.
            if self.stack.contains(&inc) || !self.blocks.has(&inc) {
                self.expand(&inc, &BTreeMap::new(), Some(block), &envs)?;
            }
        }
        for (i, s) in raw.steps.into_iter().enumerate() {
            self.step(s, block, &envs).map_err(|e| format!("{path} step {}: {e}", i + 1))?;
        }
        for (i, s) in raw.finally.into_iter().enumerate() {
            self.cleanup_step(s, block, &envs).map_err(|e| format!("{path} finally step {}: {e}", i + 1))?;
        }
        self.stack.pop();
        Ok(())
    }

    /// The flow's source, with its params filled in from `with` as text so a flow is a template.
    fn read(&self, path: &str, with: &BTreeMap<String, Value>) -> Result<RawFlow, String> {
        let text = self.sources.source(path)?;
        let raw: RawFlow = serde_yaml::from_str(&text).map_err(|e| format!("{path}: {e}"))?;
        // A flow opened on its own may leave params empty. It then fails at run time naming them.
        if let Some(missing) = raw.params.iter().find(|p| !self.stack.is_empty() && !with.contains_key(*p)) {
            return Err(format!("{path} needs `{missing}` in `with`"));
        }
        if with.is_empty() {
            return Ok(raw);
        }
        let filled = with.iter().fold(text, |t, (k, v)| t.replace(&format!("{{{{{k}}}}}"), &as_text(v)));
        serde_yaml::from_str(&filled).map_err(|e| format!("{path} with {with:?}: {e}"))
    }

    fn step(&mut self, s: RawStep, block: usize, envs: &[String]) -> Result<(), String> {
        if s.when.is_some() || !s.unless.is_empty() {
            return Err("`when` and `unless` only go on a `finally` step".into());
        }
        self.add(s, block, None, envs)
    }

    fn cleanup_step(&mut self, mut s: RawStep, block: usize, envs: &[String]) -> Result<(), String> {
        if s.use_.is_some() {
            return Err("a `finally` step cannot `use` a flow".into());
        }
        let cleanup = Cleanup { when: s.when.unwrap_or_default(), unless: std::mem::take(&mut s.unless) };
        self.add(s, block, Some(cleanup), envs)
    }

    fn add(&mut self, s: RawStep, block: usize, finally: Option<Cleanup>, envs: &[String]) -> Result<(), String> {
        let kinds = [
            s.http.is_some(),
            s.sql.is_some(),
            s.approve.is_some(),
            s.run.is_some(),
            s.workflow.is_some(),
            s.report.is_some(),
            s.use_.is_some(),
        ];
        if kinds.iter().filter(|k| **k).count() != 1 {
            return Err("needs exactly one of http, sql, approve, run, workflow, report or use".into());
        }
        if !kept(s.if_.as_ref())? {
            return Ok(());
        }
        if s.reads && s.run.is_none() {
            return Err("`reads` only goes on a `run` step".into());
        }
        let Some(envs) = narrow(envs, &s.envs) else { return Ok(()) };
        if let Some(used) = s.use_ {
            return self.expand(&used, &s.with, Some(block), &envs);
        }
        let kind = match (s.http, s.sql, s.approve, s.run, s.workflow, s.report) {
            (Some(h), ..) => Kind::Http(Http { method: h.method.to_uppercase(), ..h }),
            (_, Some(query), ..) => Kind::Sql { query },
            (_, _, Some(message), ..) => Kind::Approve(Gate::author(message)),
            (_, _, _, Some(command), ..) => Kind::Run { command, reads: s.reads },
            (_, _, _, _, Some(workflow), _) => Kind::Workflow(workflow),
            (.., Some(report)) => Kind::Report(report),
            _ => unreachable!("exactly one kind was checked above"),
        };
        let name = s.name.unwrap_or_else(|| kind.default_name());
        self.steps.push(Step { expect: s.expect, captures: s.captures, secrets: s.secrets, envs, finally, ..Step::new(name, block, kind) });
        Ok(())
    }
}

/// Whether a step with this `if:` is in the plan. Params have filled it in by now. One still
/// waiting for its param, in a flow opened on its own, is kept, so nothing is hidden.
fn kept(condition: Option<&Value>) -> Result<bool, String> {
    match condition {
        None | Some(Value::Bool(true)) => Ok(true),
        Some(Value::Bool(false)) => Ok(false),
        Some(Value::String(s)) if s == "true" || s.contains("{{") => Ok(true),
        Some(Value::String(s)) if s == "false" => Ok(false),
        Some(other) => Err(format!("`if` is {other}: it must be true or false once params are filled in")),
    }
}

/// The environments allowed by both outer and inner, where empty means every environment. None
/// when they share none: such a step or flow runs nowhere and is left out.
fn narrow(outer: &[String], inner: &[String]) -> Option<Vec<String>> {
    if outer.is_empty() || inner.is_empty() {
        return Some(if inner.is_empty() { outer } else { inner }.to_vec());
    }
    let both: Vec<String> = inner.iter().filter(|e| outer.contains(e)).cloned().collect();
    (!both.is_empty()).then_some(both)
}

/// `Orders in one currency (currency: eur)`: the flow's name and what it was used with.
fn title(name: &str, with: &BTreeMap<String, Value>) -> String {
    if with.is_empty() {
        return name.to_string();
    }
    let params: Vec<String> = with.iter().map(|(k, v)| format!("{k}: {}", as_text(v))).collect();
    format!("{name} ({})", params.join(", "))
}

/// Each step's needs: the `{{names}}` it uses that an earlier step captures, from the latest such step.
fn link_needs(steps: &mut [Step]) {
    for i in 0..steps.len() {
        let text = serde_json::to_string(&(&steps[i].kind, &steps[i].expect)).unwrap_or_default();
        let needs = var_names(&text)
            .into_iter()
            .filter_map(|name| {
                let step = (0..i).rev().find(|j| steps[*j].captures.contains_key(name))?;
                Some(Need { name: name.to_string(), step })
            })
            .collect();
        steps[i].needs = needs;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::tests::{project, PROJECT};

    fn paths(f: &Flow) -> Vec<&str> {
        f.steps.iter().map(|s| f.blocks.get(s.block).path.as_str()).collect()
    }

    #[test]
    fn names_steps_and_reads_auth() {
        let p = project(&[
            ("project.yaml", PROJECT),
            ("common/health.yaml", "name: Health\nsteps:\n  - http: {path: /}\n"),
            ("prs/2009.yaml", "name: PR 2009\nsteps:\n  - http: {method: POST, path: /p, auth: LIMITED_API_KEY}\n"),
        ]);
        let pr = Flow::load(&p, "prs/2009", None).unwrap();
        assert!(matches!(&pr.steps[0].kind, Kind::Http(h) if h.auth.as_deref() == Some("LIMITED_API_KEY")));
        let f = Flow::load(&p, "common/health", None).unwrap();
        assert_eq!(f.steps[0].name, "GET /");
    }

    #[test]
    fn envs_hold_for_everything_a_flow_pulls_in() {
        let p = project(&[
            ("project.yaml", PROJECT),
            ("common/reads.yaml", "name: Reads\nsteps:\n  - http: {path: /r}\n  - http: {path: /p}\n    envs: [prod]\n"),
            ("prs/1.yaml", "name: PR 1\nenvs: [local, prod]\nsteps:\n  - use: common/reads\n  - http: {path: /x}\n    envs: [local]\n"),
            ("prs/2.yaml", "name: PR 2\nsteps:\n  - use: common/reads\n    envs: [local]\n"),
        ]);
        let pr = Flow::load(&p, "prs/1", None).unwrap();
        let envs: Vec<_> = pr.steps.iter().map(|s| s.envs.join(",")).collect();
        assert_eq!(envs, ["local,prod", "prod", "local"]);
        let pr = Flow::load(&p, "prs/2", None).unwrap();
        assert_eq!(pr.steps.len(), 1, "a used step only for prod runs nowhere under local, so it is left out");
    }

    #[test]
    fn includes_come_first_and_cycles_fail() {
        let p = project(&[
            ("project.yaml", PROJECT),
            ("common/a.yaml", "name: A\nsteps:\n  - sql: select 1\n"),
            ("common/b.yaml", "name: B\ninclude: [common/a]\nsteps:\n  - approve: go\n"),
            ("common/loop.yaml", "name: L\ninclude: [common/loop]\n"),
        ]);
        let f = Flow::load(&p, "common/b", None).unwrap();
        assert_eq!(paths(&f), ["common/a", "common/b"]);
        assert!(Flow::load(&p, "common/loop", None).unwrap_err().contains("includes itself"));
        std::fs::write(p.dir.join("common/c.yaml"), "name: C\ninclude: [common/a, common/b]\n").unwrap();
        let f = Flow::load(&p, "common/c", None).unwrap();
        assert_eq!(f.steps.len(), 2, "common/a runs once");
    }

    #[test]
    fn if_leaves_steps_out_when_the_plan_compiles() {
        let deploy = "name: D\nparams: [tag]\nsteps:\n  - run: deploy {{tag}}\n  - run: migrate\n    if: \"{{migration}}\"\n  - use: common/check\n    if: \"{{migration}}\"\n";
        let p = project(&[
            ("project.yaml", PROJECT),
            ("common/deploy.yaml", deploy),
            ("common/check.yaml", "name: C\nsteps:\n  - sql: select 1\n"),
            ("releases/none.yaml", "name: N\nsteps:\n  - use: common/deploy\n    with: {tag: v1, migration: false}\n"),
            ("releases/some.yaml", "name: S\nsteps:\n  - use: common/deploy\n    with: {tag: v1, migration: true}\n"),
            ("releases/old.yaml", "name: O\nsteps:\n  - use: common/deploy\n    with: {tag: v1}\n"),
            ("releases/bad.yaml", "name: B\nsteps:\n  - run: x\n    if: maybe\n"),
        ]);
        let names = |path: &str| Flow::load(&p, path, None).unwrap().steps.iter().map(|s| s.name.clone()).collect::<Vec<_>>();
        assert_eq!(names("releases/none"), ["deploy v1"], "no migration: its steps are not in the plan");
        assert_eq!(names("releases/some"), ["deploy v1", "migrate", "sql"]);
        assert_eq!(names("releases/old").len(), 3, "a flag nothing set keeps its steps");
        assert_eq!(names("common/deploy").len(), 3, "opened on its own, nothing is hidden");
        assert!(Flow::load(&p, "releases/bad", None).unwrap_err().contains("must be true or false"));
    }

    #[test]
    fn use_with_fills_params_and_titles_the_block() {
        let p = project(&[
            ("project.yaml", PROJECT),
            (
                "common/customer.yaml",
                "name: Customer\nparams: [customer_id]\nsteps:\n  - http: {path: '/api/customers/{{customer_id}}'}\n    captures: {name: data.name}\n",
            ),
            ("releases/r.yaml", "name: R\nsteps:\n  - use: common/customer\n    with: {customer_id: p_1}\n  - use: common/customer\n"),
        ]);
        let err = Flow::load(&p, "releases/r", None).unwrap_err();
        assert!(err.contains("needs `customer_id`"), "{err}");
        std::fs::write(p.dir.join("releases/r.yaml"), "name: R\nsteps:\n  - use: common/customer.yaml\n    with: {customer_id: p_1}\n")
            .unwrap();
        let f = Flow::load(&p, "releases/r", None).unwrap();
        assert_eq!(
            f.steps[0].kind,
            Kind::Http(Http {
                method: "GET".into(),
                path: "/api/customers/p_1".into(),
                headers: Default::default(),
                body: None,
                auth: None
            })
        );
        assert_eq!(paths(&f), ["common/customer"]);
        assert_eq!(f.blocks.get(f.steps[0].block).title, "Customer (customer_id: p_1)");
    }

    #[test]
    fn sections_are_the_blocks_under_the_root() {
        let p = project(&[
            ("project.yaml", PROJECT),
            ("common/inner.yaml", "name: I\nrequired: true\nsteps:\n  - sql: select 1\n"),
            ("prs/1.yaml", "name: P\nsteps:\n  - use: common/inner\n  - sql: select 2\n"),
            ("releases/r.yaml", "name: R\nsteps:\n  - sql: select 0\n  - use: prs/1\n"),
        ]);
        let f = Flow::load(&p, "releases/r", None).unwrap();
        let sections: Vec<&str> = (0..f.steps.len()).map(|i| f.blocks.get(f.section_of(i)).path.as_str()).collect();
        assert_eq!(sections, ["releases/r", "prs/1", "prs/1"]);
        assert!(f.blocks.required(f.steps[1].block) && !f.blocks.required(f.steps[2].block));
        assert!(f.blocks.within(f.steps[1].block, f.steps[2].block));
    }

    #[test]
    fn steps_need_earlier_captures() {
        let p = project(&[
            ("project.yaml", PROJECT),
            ("common/x.yaml", "name: X\nsteps:\n  - http: {method: POST, path: /p}\n    captures: {id: data.id}\n  - http: {path: '/p/{{id}}/{{customer}}'}\n  - sql: select 1\n    expect: {value: '{{id}}'}\n"),
        ]);
        let f = Flow::load(&p, "common/x", None).unwrap();
        assert!(f.steps[0].needs.is_empty());
        assert_eq!(f.steps[1].needs, [Need { name: "id".into(), step: 0 }], "customer is a var, not a capture");
        assert_eq!(f.steps[2].needs, [Need { name: "id".into(), step: 0 }]);
    }

    #[test]
    fn finally_steps_come_after_their_flow() {
        let p = project(&[
            ("project.yaml", PROJECT),
            ("common/pay.yaml", "name: Pay\nsteps:\n  - http: {method: POST, path: /p}\n    captures: {id: data.id}\nfinally:\n  - http: {method: DELETE, path: '/p/{{id}}'}\n    when: failed\n    unless: [approved]\n"),
            ("prs/1.yaml", "name: One\nsteps:\n  - use: common/pay\n  - sql: select 1\nfinally:\n  - sql: select 2\n"),
        ]);
        let f = Flow::load(&p, "prs/1", None).unwrap();
        let names: Vec<(&str, Option<When>)> = f.steps.iter().map(|s| (s.name.as_str(), s.finally.as_ref().map(|c| c.when))).collect();
        assert_eq!(names, [("POST /p", None), ("DELETE /p/{{id}}", Some(When::Failed)), ("sql", None), ("sql", Some(When::Always))]);
        assert_eq!(f.steps[1].finally.as_ref().unwrap().unless, ["approved"]);
        assert_eq!(f.steps[1].needs, [Need { name: "id".into(), step: 0 }]);

        std::fs::write(p.dir.join("prs/2.yaml"), "name: Two\nsteps:\n  - sql: select 1\n    when: failed\n").unwrap();
        assert!(Flow::load(&p, "prs/2", None).unwrap_err().contains("only go on a `finally` step"));
        std::fs::write(p.dir.join("prs/3.yaml"), "name: Three\nfinally:\n  - use: common/pay\n").unwrap();
        assert!(Flow::load(&p, "prs/3", None).unwrap_err().contains("cannot `use`"));
    }

    #[test]
    fn step_needs_one_kind() {
        let p = project(&[("project.yaml", PROJECT), ("common/x.yaml", "name: X\nsteps:\n  - sql: select 1\n    approve: hi\n")]);
        assert!(Flow::load(&p, "common/x", None).unwrap_err().contains("exactly one"));
    }
}
