// Running a flow: one step at a time, streaming each status change and saving the run as JSON.

use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::mpsc;

use crate::check::{all_passed, check, Checked};
use crate::exec::Executor;
use crate::flow::{Flow, Kind, Step};
use crate::gate::{Decision, Gate, Scope};
use crate::progress::{Progress, Skip};
use crate::report;
use crate::secrets::redact;
use crate::store::RunEntry;
use crate::template::{fill_known, Vars};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Pending,
    Running,
    Waiting,
    Pass,
    Fail,
    Skipped,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepResult {
    pub status: Status,
    pub output: Value,
    /// One line per expectation, each starting with ✓ or ✕.
    pub checks: Vec<String>,
    pub error: Option<String>,
    /// Why a skipped step did not run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip: Option<Skip>,
}

impl StepResult {
    pub fn new(status: Status) -> Self {
        StepResult { status, output: Value::Null, checks: vec![], error: None, skip: None }
    }

    fn skipped(skip: Skip) -> Self {
        StepResult { skip: Some(skip), ..StepResult::new(Status::Skipped) }
    }

    fn failed(error: String) -> Self {
        StepResult { error: Some(error), ..StepResult::new(Status::Fail) }
    }

    /// Whether the step ran: passed or failed, not skipped or never reached.
    pub fn ran(&self) -> bool {
        matches!(self.status, Status::Pass | Status::Fail)
    }

    /// Whether resuming a run does this step again: it did not pass, and nobody chose to skip it.
    fn needs_rerun(&self) -> bool {
        self.status != Status::Pass && !matches!(self.skip, Some(Skip::Gate { .. }))
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Run {
    pub id: String,
    pub flow: Flow,
    pub env: String,
    pub started_at: u64,
    /// When the run last came to an end. A resumed run is unfinished again until it ends.
    pub finished_at: Option<u64>,
    /// The one step this run did, when it was run on its own.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub only: Option<usize>,
    pub status: Status,
    pub results: Vec<StepResult>,
    pub captured: Vars,
    /// The commit the service repo's checkout was at when the run ended: what it tested.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// The section this run did, when it ran one on its own: its flow's path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub section: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    Started { run: Run },
    Step { index: usize, result: StepResult, captured: Vars },
    Done { status: Status, finished_at: u64, file: String },
}

pub type Approvals = mpsc::UnboundedReceiver<(usize, Decision)>;

pub struct Runner {
    pub run: Run,
    pub exec: Executor,
    pub file: RunEntry,
    pub events: mpsc::Sender<Event>,
    pub approvals: Approvals,
    /// The steps this run does. The rest keep the result they have.
    pub selected: Vec<bool>,
    pub progress: Progress,
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Which steps a run does.
pub enum Selection<'a> {
    /// Every step but those of sections that run on their own.
    All,
    /// One section that runs on its own: the block's steps.
    Section(usize),
    /// One step, with what earlier runs captured.
    Only(usize),
    /// Every step of an earlier run that did not pass, except those someone skipped at a gate.
    /// Steps that capture secrets run again too, since secrets are never saved, and so do the
    /// cleanup steps that need what a redone step captures.
    Resume(&'a [StepResult]),
}

impl Selection<'_> {
    /// For each step, whether this run does it. A step is done with the gates that cover it.
    pub fn steps(&self, flow: &Flow) -> Vec<bool> {
        let chosen: Vec<usize> = match self {
            Selection::All => return flow.steps.iter().map(|s| !flow.blocks.separate(s.block)).collect(),
            Selection::Section(block) => (0..flow.steps.len()).filter(|i| flow.section_of(*i) == *block).collect(),
            Selection::Only(index) => vec![*index],
            Selection::Resume(results) => redone(flow, results),
        };
        let mut selected = vec![false; flow.steps.len()];
        for &i in &chosen {
            selected[i] = true;
            for gate in flow.gates_covering(i) {
                selected[gate] = true;
            }
        }
        selected
    }
}

/// The steps resuming does again.
fn redone(flow: &Flow, results: &[StepResult]) -> Vec<usize> {
    let mut redo = vec![false; flow.steps.len()];
    for (i, step) in flow.steps.iter().enumerate() {
        let undoes_redone = step.finally.is_some() && step.needs.iter().any(|n| redo[n.step]);
        redo[i] = results[i].needs_rerun() || !step.secrets.is_empty() || undoes_redone;
    }
    (0..flow.steps.len()).filter(|i| redo[*i]).collect()
}

impl Runner {
    pub async fn execute(mut self) {
        for index in 0..self.run.flow.steps.len() {
            if !self.selected[index] {
                continue;
            }
            let result = match self.why_not(index) {
                Some(skip) => StepResult::skipped(skip),
                None => self.step(index).await,
            };
            self.update(index, result).await;
        }
        let failed = self.run.results.iter().any(|r| r.status == Status::Fail);
        self.run.status = if failed { Status::Fail } else { Status::Pass };
        let finished_at = now();
        self.run.finished_at = Some(finished_at);
        self.run.commit = crate::git::head(&self.exec.repo).await;
        self.save();
        let file = self.file.location();
        let _ = self.events.send(Event::Done { status: self.run.status, finished_at, file }).await;
    }

    /// Why step index must not run now, if it must not. A gate in front of one write follows that
    /// write, so that it does not ask for a write that cannot run.
    fn why_not(&self, index: usize) -> Option<Skip> {
        let flow = &self.run.flow;
        if let Some(Gate { scope: Scope::Write, covers, .. }) = flow.steps[index].gate() {
            if let [write] = covers[..] {
                return self.progress.blocked(flow, write, &self.run.captured);
            }
        }
        self.progress.blocked(flow, index, &self.run.captured).or_else(|| self.unapproved(index)).or_else(|| self.unsupported(index))
    }

    /// A step this environment cannot do: SQL where it has no database command.
    fn unsupported(&self, index: usize) -> Option<Skip> {
        match self.run.flow.steps[index].kind {
            Kind::Sql { .. } => self.exec.env.database.is_none().then_some(Skip::NoDatabase),
            Kind::Report(_) => self.run.results[..index].iter().any(|r| r.status == Status::Fail).then_some(Skip::RunFailed),
            _ => None,
        }
    }

    /// A gate of this run that covers step index and did not pass. Nothing runs past such a gate.
    fn unapproved(&self, index: usize) -> Option<Skip> {
        self.run
            .flow
            .gates_covering(index)
            .find(|g| self.selected[*g] && self.run.results[*g].status != Status::Pass)
            .map(|gate| Skip::Unapproved { gate })
    }

    async fn step(&mut self, index: usize) -> StepResult {
        self.update(index, StepResult::new(Status::Running)).await;
        let step = self.run.flow.steps[index].clone();
        let vars = &self.run.captured;
        let output = match &step.kind {
            Kind::Approve(gate) => return self.gate(index, gate).await,
            Kind::Http(h) => self.exec.http(h, vars, &self.idempotency_key(index)).await,
            Kind::Sql { query } => self.exec.sql(query, vars).await,
            Kind::Run { command, .. } => self.exec.command(command, vars).await,
            Kind::Workflow(w) => self.exec.workflow(w, vars).await,
            Kind::Report(r) => {
                let text = report::slack_text(&self.run, index);
                match &r.slack {
                    Some(webhook) => self.exec.slack(webhook, &text).await,
                    None => Ok(json!({ "output": text, "exit_code": 0 })),
                }
            }
        };
        let result = match output {
            Ok(output) => self.judge(&step, output),
            Err(e) => StepResult::failed(e),
        };
        self.progress.ran(&self.run.flow, index);
        if result.status == Status::Fail {
            self.progress.failed(&self.run.flow, index);
        }
        result
    }

    /// Sent with every write so that resuming a run never repeats one the server already took:
    /// the same run and step always send the same key.
    fn idempotency_key(&self, index: usize) -> String {
        format!("seki-{}-{index}", self.run.id)
    }

    /// A step's result from its output: its checks, and the values it captures for later steps.
    /// Values captured as secrets join the run's secrets, so they are redacted from here on, this
    /// step's output included.
    fn judge(&mut self, step: &Step, output: Value) -> StepResult {
        let Checked { lines: checks, captured, secrets } = check(step, &output, &self.run.captured);
        self.run.captured.extend(captured);
        self.exec.secrets.extend(secrets);
        let status = if all_passed(&checks) { Status::Pass } else { Status::Fail };
        StepResult { status, output, checks, ..StepResult::new(status) }
    }

    /// Wait at a gate for a decision. Its message shows the values captured so far.
    async fn gate(&mut self, index: usize, gate: &Gate) -> StepResult {
        let message = fill_known(&gate.message, &self.run.captured);
        self.update(index, StepResult { output: json!({ "message": message }), ..StepResult::new(Status::Waiting) }).await;
        let Some(decision) = self.decision(index).await else {
            return StepResult::failed("run closed before a decision".into());
        };
        let output = json!({ "message": message, "decision": decision, "decided_at": now() });
        match decision {
            Decision::Approve => StepResult { output, ..StepResult::new(Status::Pass) },
            Decision::Skip => {
                self.progress.skip(index, &gate.covers);
                StepResult { output, ..StepResult::skipped(Skip::Gate { gate: index }) }
            }
            Decision::Reject => {
                self.progress.rejected(&self.run.flow, index);
                StepResult { output, ..StepResult::failed("rejected".into()) }
            }
        }
    }

    async fn decision(&mut self, index: usize) -> Option<Decision> {
        while let Some((i, decision)) = self.approvals.recv().await {
            if i == index {
                return Some(decision);
            }
        }
        None
    }

    /// Store, save and stream a step's new result. Secret values never leave this function.
    async fn update(&mut self, index: usize, result: StepResult) {
        let secrets = &self.exec.secrets;
        let text = redact(&serde_json::to_string(&result).unwrap_or_default(), secrets);
        let result: StepResult = serde_json::from_str(&text).unwrap_or(result);
        self.run.results[index] = result.clone();
        self.save();
        let captured = self.run.captured.iter().map(|(k, v)| (k.clone(), redact(v, secrets))).collect();
        let _ = self.events.send(Event::Step { index, result, captured }).await;
    }

    fn save(&self) {
        self.file.save(&self.run, &self.exec.secrets);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::tests::project;
    use std::path::PathBuf;

    #[test]
    fn one_step_runs_with_the_gates_that_cover_it() {
        let p = project(&[
            ("project.yaml", "name: b\nenvironments:\n  - {name: prod, base_url: 'http://x', protected: true, gates: plan}\n"),
            ("common/x.yaml", "name: X\nsteps:\n  - http: {path: /a}\n  - http: {method: POST, path: /b}\n"),
        ]);
        let f = Flow::load(&p, "common/x", Some(p.env("prod").unwrap())).unwrap();
        assert_eq!(Selection::All.steps(&f), [true, true, true]);
        assert_eq!(Selection::Only(2).steps(&f), [true, false, true], "the plan gate covers the write");
        assert_eq!(Selection::Only(1).steps(&f), [false, true, false]);
    }

    #[test]
    fn run_all_leaves_out_sections_that_run_on_their_own() {
        let p = project(&[
            ("project.yaml", "name: b\nenvironments:\n  - {name: prod, base_url: 'http://x', protected: true, gates: plan}\n"),
            ("common/publish.yaml", "name: Publish\nseparate: true\nsteps:\n  - run: publish\n"),
            ("common/deploy.yaml", "name: Deploy\nsteps:\n  - run: deploy\n"),
            ("releases/r.yaml", "name: R\nsteps:\n  - use: common/publish\n  - use: common/deploy\n"),
        ]);
        let f = Flow::load(&p, "releases/r", Some(p.env("prod").unwrap())).unwrap();
        let names: Vec<&str> = f.steps.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["approve plan", "approve section", "publish", "deploy"]);
        assert_eq!(f.steps[0].gate().unwrap().covers, [3], "the plan gate is for run all's writes only");
        assert_eq!(Selection::All.steps(&f), [true, false, false, true]);
        let publish = f.blocks.section_at("common/publish").unwrap();
        assert_eq!(Selection::Section(publish).steps(&f), [false, true, true, false]);
    }

    fn runner(flow: Flow, selected: Vec<bool>) -> Runner {
        let env: crate::project::Env = serde_yaml::from_str("{name: prod, base_url: 'http://x'}").unwrap();
        let run = Run {
            id: "r".into(),
            results: vec![StepResult::new(Status::Pending); flow.steps.len()],
            flow,
            env: "prod".into(),
            started_at: 0,
            finished_at: None,
            only: None,
            status: Status::Running,
            captured: Vars::new(),
            commit: None,
            section: None,
        };
        let file = crate::store::RunStore::new(std::sync::Arc::new(crate::db::tests::db()), "shop").create("test-run");
        let (events, _) = mpsc::channel(1);
        let (_, approvals) = mpsc::unbounded_channel();
        let exec = Executor::new(env, Default::default(), Default::default(), PathBuf::new());
        Runner { run, exec, file, events, approvals, selected, progress: Progress::default() }
    }

    #[test]
    fn nothing_runs_past_a_gate_that_did_not_pass() {
        let p = project(&[
            ("project.yaml", "name: b\nenvironments:\n  - {name: prod, base_url: 'http://x', protected: true}\n"),
            ("common/x.yaml", "name: X\nsteps:\n  - http: {method: POST, path: /p}\n    captures: {id: data.id}\nfinally:\n  - http: {method: DELETE, path: '/p/{{id}}'}\n"),
        ]);
        let f = Flow::load(&p, "common/x", Some(p.env("prod").unwrap())).unwrap();
        let names: Vec<&str> = f.steps.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["approve write", "POST /p", "approve write", "DELETE /p/{{id}}"]);
        let mut r = runner(f, vec![true; 4]);
        assert_eq!(r.why_not(1), Some(Skip::Unapproved { gate: 0 }), "its gate has not passed");
        r.run.results[0] = StepResult::new(Status::Pass);
        assert_eq!(r.why_not(1), None);
        assert_eq!(r.why_not(2), Some(Skip::FlowNotStarted), "the cleanup gate follows its write");
        r.progress.ran(&r.run.flow, 1);
        r.run.captured.insert("id".into(), "po_1".into());
        assert_eq!(r.why_not(2), None, "now there is a order to clean up, so the gate asks");
        assert_eq!(r.why_not(3), Some(Skip::Unapproved { gate: 2 }));
    }

    #[test]
    fn resuming_makes_a_new_secret_and_cleans_it_up_again() {
        let p = project(&[
            ("project.yaml", "name: b\nenvironments:\n  - {name: dev, base_url: 'http://x'}\n"),
            (
                "common/x.yaml",
                "name: X\nsteps:\n  - http: {method: POST, path: /k}\n    captures: {key_id: token_id}\n    secrets: {API_KEY: token_value}\n  - http: {path: /a}\nfinally:\n  - http: {method: DELETE, path: '/k/{{key_id}}'}\n",
            ),
        ]);
        let f = Flow::load(&p, "common/x", Some(p.env("dev").unwrap())).unwrap();
        let pass = StepResult::new(Status::Pass);
        let results = [pass.clone(), StepResult::failed("500".into()), pass];
        assert_eq!(Selection::Resume(&results).steps(&f), [true, true, true], "a new key, the failed read, and its revoke");
    }

    #[test]
    fn a_captured_secret_is_used_and_redacted() {
        let p = project(&[
            ("project.yaml", "name: b\nenvironments:\n  - {name: prod, base_url: 'http://x'}\n"),
            ("common/x.yaml", "name: X\nsteps:\n  - http: {method: POST, path: /api/api-tokens}\n    secrets: {API_KEY: token_value}\n"),
        ]);
        let f = Flow::load(&p, "common/x", Some(p.env("prod").unwrap())).unwrap();
        let step = f.steps[0].clone();
        let mut r = runner(f, vec![true]);
        let output = json!({ "status": 200, "body": { "token_value": "live_abc_secret" } });
        let result = r.judge(&step, output);
        assert_eq!(result.status, Status::Pass);
        assert_eq!(r.exec.secrets["API_KEY"], "live_abc_secret", "later steps send it as their key");
        let text = redact(&serde_json::to_string(&result).unwrap(), &r.exec.secrets);
        assert!(!text.contains("live_abc_secret") && text.contains("${API_KEY}"));
    }

    #[test]
    fn sql_is_skipped_where_there_is_no_database() {
        let p = project(&[
            ("project.yaml", "name: b\nenvironments:\n  - {name: prod, base_url: 'http://x'}\n"),
            ("common/x.yaml", "name: X\nsteps:\n  - sql: select 1\n  - http: {path: /a}\n"),
        ]);
        let f = Flow::load(&p, "common/x", Some(p.env("prod").unwrap())).unwrap();
        let mut r = runner(f, vec![true; 2]);
        assert_eq!(r.why_not(0), Some(Skip::NoDatabase));
        assert_eq!(r.why_not(1), None);
        r.exec.env.database = Some("psql".into());
        assert_eq!(r.why_not(0), None);
    }

    #[test]
    fn resuming_redoes_what_did_not_pass_unless_skipped_at_a_gate() {
        let p = project(&[
            ("project.yaml", "name: b\nenvironments:\n  - {name: prod, base_url: 'http://x', protected: true, gates: plan}\n"),
            (
                "common/x.yaml",
                "name: X\nsteps:\n  - http: {path: /a}\n  - http: {method: POST, path: /b}\n  - approve: more?\n  - http: {path: /c}\n",
            ),
        ]);
        let f = Flow::load(&p, "common/x", Some(p.env("prod").unwrap())).unwrap();
        let pass = StepResult::new(Status::Pass);
        let skipped_at_gate = StepResult::skipped(Skip::Gate { gate: 3 });
        let results = [pass.clone(), pass.clone(), StepResult::failed("500".into()), skipped_at_gate.clone(), skipped_at_gate];
        assert_eq!(
            Selection::Resume(&results).steps(&f),
            [true, false, true, false, false],
            "the failed write runs again behind its plan gate"
        );
        let results = [pass.clone(), pass.clone(), pass.clone(), StepResult::new(Status::Skipped), StepResult::new(Status::Pending)];
        assert_eq!(Selection::Resume(&results).steps(&f), [false, false, false, true, true], "the read runs again behind its approve");
    }
}
