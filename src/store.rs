// Saved runs: every run is written to the database as it goes, so every copy of seki on this
// machine sees the same history. A saved run can be listed, shown again and resumed.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::db::Db;
use crate::flow::Flow;
use crate::run::{Status, StepResult};
use crate::runs::{self, RunRecord};
use crate::secrets::{redact, Secrets};
use crate::template::Vars;

/// A project's runs in the database.
pub struct RunStore {
    db: Arc<Db>,
    project: String,
}

impl RunStore {
    pub fn new(db: Arc<Db>, project: &str) -> Self {
        RunStore { db, project: project.to_string() }
    }

    /// Where a new run is saved.
    pub fn create(&self, id: &str) -> RunEntry {
        RunEntry { db: self.db.clone(), project: self.project.clone(), id: id.to_string() }
    }

    /// The saved run id of this project.
    pub fn find(&self, id: &str) -> Result<RunEntry, String> {
        match self.db.read(|tx| runs::get(tx, id))? {
            Some(run) if run.project == self.project => Ok(self.create(id)),
            _ => Err(format!("no run {id} in {}", self.project)),
        }
    }

    /// Every saved run of the project, newest first.
    pub fn list(&self) -> Result<Vec<RunSummary>, String> {
        let records = self.db.read(|tx| runs::of_project(tx, &self.project))?;
        Ok(records
            .into_iter()
            .filter_map(|r| serde_json::from_value::<SavedRun>(r.saved).ok())
            .map(|saved| RunSummary::from(&saved))
            .collect())
    }
}

/// One run in the database.
pub struct RunEntry {
    db: Arc<Db>,
    project: String,
    pub id: String,
}

impl RunEntry {
    /// Write run with every secret value redacted. A failure is logged: the run goes on.
    pub fn save(&self, run: &impl Serialize, secrets: &Secrets) {
        let saved = serde_json::to_string(run)
            .map_err(|e| e.to_string())
            .and_then(|text| serde_json::from_str(&redact(&text, secrets)).map_err(|e| e.to_string()))
            .and_then(|value| RunRecord::from_saved(&self.project, value))
            .and_then(|record| self.db.write(|tx| runs::save(tx, &record)));
        if let Err(e) = saved {
            tracing::warn!("could not save run {}: {e}", self.id);
        }
    }

    /// The run as it was saved, all of it.
    pub fn read(&self) -> Result<Value, String> {
        let record = self.db.read(|tx| runs::get(tx, &self.id))?.ok_or(format!("no run {}", self.id))?;
        Ok(record.saved)
    }

    pub fn load(&self) -> Result<SavedRun, String> {
        serde_json::from_value(self.read()?).map_err(|e| format!("run {}: {e}", self.id))
    }

    /// Where the run is kept, for people.
    pub fn location(&self) -> String {
        format!("{} run {}", self.db.path.display(), self.id)
    }
}

/// What listing and resuming need from a saved run.
#[derive(Debug, Deserialize)]
pub struct SavedRun {
    pub id: String,
    pub env: String,
    pub started_at: u64,
    #[serde(default)]
    pub finished_at: Option<u64>,
    #[serde(default)]
    pub only: Option<usize>,
    #[serde(default)]
    pub section: Option<String>,
    pub status: Status,
    flow: SavedFlow,
    pub results: Vec<StepResult>,
    pub captured: Vars,
}

#[derive(Debug, Deserialize)]
struct SavedFlow {
    path: String,
    steps: Vec<SavedStep>,
}

#[derive(Debug, Deserialize)]
struct SavedStep {
    name: String,
}

impl SavedRun {
    /// Whether this run can go on with flow on env: same flow, same environment, same steps.
    pub fn check_resumable(&self, flow: &Flow, env: &str) -> Result<(), String> {
        if self.flow.path != flow.path || self.env != env {
            return Err(format!("run {} is {} on {}, not {} on {env}", self.id, self.flow.path, self.env, flow.path));
        }
        let same = self.flow.steps.len() == flow.steps.len() && self.flow.steps.iter().zip(&flow.steps).all(|(a, b)| a.name == b.name);
        if !same || self.results.len() != flow.steps.len() {
            return Err(format!("{} changed since run {}: start a new run", flow.path, self.id));
        }
        Ok(())
    }

    fn count(&self, status: Status) -> usize {
        self.results.iter().filter(|r| r.status == status).count()
    }
}

/// One line of the run history.
#[derive(Debug, Serialize, PartialEq)]
pub struct RunSummary {
    pub id: String,
    pub flow: String,
    pub env: String,
    pub started_at: u64,
    pub finished_at: Option<u64>,
    /// The one step the run did, when it was run on its own.
    pub only: Option<usize>,
    /// The section the run did, when it ran one on its own.
    pub section: Option<String>,
    pub status: Status,
    pub passed: usize,
    pub failed: usize,
    pub skipped: usize,
    /// Whether this seki is running it now. A run left running that is not live was cut off.
    pub live: bool,
}

impl From<&SavedRun> for RunSummary {
    fn from(run: &SavedRun) -> Self {
        RunSummary {
            id: run.id.clone(),
            flow: run.flow.path.clone(),
            env: run.env.clone(),
            started_at: run.started_at,
            finished_at: run.finished_at,
            only: run.only,
            section: run.section.clone(),
            status: run.status,
            passed: run.count(Status::Pass),
            failed: run.count(Status::Fail),
            skipped: run.count(Status::Skipped),
            live: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::tests::db;
    use crate::project::tests::{project, PROJECT};
    use crate::run::Status;
    use serde_json::json;

    fn store() -> RunStore {
        RunStore::new(Arc::new(db()), "shop")
    }

    #[test]
    fn saves_finds_and_checks_a_run() {
        let p = project(&[("project.yaml", PROJECT), ("common/x.yaml", "name: X\nsteps:\n  - http: {path: /a}\n")]);
        let flow = Flow::load(&p, "common/x", None).unwrap();
        let store = store();
        let run = json!({"id": "17-ab", "env": "local", "started_at": 1, "status": "pass", "flow": flow, "results": [StepResult::new(Status::Pass)], "captured": {"k": "secret-value"}});
        store.create("17-ab").save(&run, &Secrets::from([("KEY".into(), "secret-value".into())]));

        let saved = store.find("17-ab").unwrap().load().unwrap();
        assert_eq!(saved.captured["k"], "${KEY}", "secrets never reach the database");
        saved.check_resumable(&flow, "local").unwrap();
        assert!(saved.check_resumable(&flow, "prod").is_err());
        std::fs::write(p.dir.join("common/x.yaml"), "name: X\nsteps:\n  - http: {path: /b}\n").unwrap();
        let changed = Flow::load(&p, "common/x", None).unwrap();
        assert!(saved.check_resumable(&changed, "local").unwrap_err().contains("changed"));
        assert!(store.find("99").is_err());
        assert!(RunStore::new(store.db.clone(), "other").find("17-ab").is_err(), "another project's runs are not found");
    }

    #[test]
    fn lists_runs_newest_first() {
        let p = project(&[("project.yaml", PROJECT), ("common/x.yaml", "name: X\nsteps:\n  - http: {path: /a}\n  - http: {path: /b}\n")]);
        let flow = Flow::load(&p, "common/x", None).unwrap();
        let store = store();
        let (pass, fail) = (StepResult::new(Status::Pass), StepResult::new(Status::Fail));
        let older = json!({"id": "1-a", "env": "local", "started_at": 1, "finished_at": 2, "status": "pass", "flow": flow, "results": [pass, pass], "captured": {}});
        let newer = json!({"id": "3-b", "env": "local", "started_at": 3, "status": "running", "flow": flow, "results": [pass, fail], "captured": {}});
        store.create("1-a").save(&older, &Secrets::new());
        store.create("3-b").save(&newer, &Secrets::new());

        let runs = store.list().unwrap();
        assert_eq!(runs.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["3-b", "1-a"]);
        assert_eq!((runs[0].status, runs[0].passed, runs[0].failed, runs[0].finished_at), (Status::Running, 1, 1, None));
        assert_eq!((runs[1].flow.as_str(), runs[1].finished_at), ("common/x", Some(2)));
    }
}
