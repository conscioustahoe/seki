// Runs in the database, newest first per plan and environment. For now a run is kept as it was
// saved; the journal of events comes with durable runs.

use redb::WriteTransaction;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::db::{self, Tx, RUNS, RUNS_BY_PLAN};

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct RunRecord {
    pub id: String,
    pub project: String,
    pub path: String,
    pub env: String,
    pub started_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<u64>,
    pub status: String,
    /// The run as seki saved it: the flow as it ran, each step's result, what was captured.
    pub saved: Value,
}

impl RunRecord {
    /// A run as a run file holds it, for the plan it ran.
    pub fn from_saved(project: &str, saved: Value) -> Result<Self, String> {
        let text = |field: &str| saved[field].as_str().map(str::to_string).ok_or(format!("run has no `{field}`"));
        Ok(RunRecord {
            id: text("id")?,
            project: project.to_string(),
            path: saved["flow"]["path"].as_str().ok_or("run has no `flow.path`")?.to_string(),
            env: text("env")?,
            started_at: saved["started_at"].as_u64().ok_or("run has no `started_at`")?,
            finished_at: saved["finished_at"].as_u64(),
            status: text("status")?,
            saved,
        })
    }
}

pub fn save(tx: &WriteTransaction, run: &RunRecord) -> Result<(), String> {
    db::check_name("run id", &run.id)?;
    db::put(tx, RUNS, &run.id, run)?;
    db::put(tx, RUNS_BY_PLAN, &index_key(run), &())
}

/// (project, path, env, started, id): started is zero-padded so keys sort by time.
fn index_key(run: &RunRecord) -> String {
    db::key(&[&run.project, &run.path, &run.env, &format!("{:020}", run.started_at), &run.id])
}

pub fn get(tx: &(impl Tx + ?Sized), id: &str) -> Result<Option<RunRecord>, String> {
    db::get(tx, RUNS, id)
}

/// The runs of a plan on an environment, newest first.
pub fn of_plan(tx: &(impl Tx + ?Sized), project: &str, path: &str, env: &str) -> Result<Vec<RunRecord>, String> {
    let keys = tx.scan_raw(RUNS_BY_PLAN, &db::prefix(&[project, path, env]))?;
    let mut runs = Vec::new();
    for (k, _) in keys.iter().rev() {
        runs.extend(get(tx, db::last_part(k))?);
    }
    Ok(runs)
}

/// Every run of a project, newest first.
pub fn of_project(tx: &(impl Tx + ?Sized), project: &str) -> Result<Vec<RunRecord>, String> {
    let keys = tx.scan_raw(RUNS_BY_PLAN, &db::prefix(&[project]))?;
    let mut runs = Vec::new();
    for (k, _) in &keys {
        runs.extend(get(tx, db::last_part(k))?);
    }
    runs.sort_by(|a, b| b.started_at.cmp(&a.started_at).then_with(|| b.id.cmp(&a.id)));
    Ok(runs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::tests::db;
    use serde_json::json;

    fn saved(id: &str, started_at: u64) -> Value {
        json!({ "id": id, "flow": { "path": "releases/r" }, "env": "local", "started_at": started_at, "status": "pass" })
    }

    #[test]
    fn lists_a_plans_runs_newest_first() {
        let db = db();
        db.write(|tx| {
            for (id, at) in [("a", 9), ("b", 100), ("c", 10)] {
                save(tx, &RunRecord::from_saved("shop", saved(id, at))?)?;
            }
            Ok(())
        })
        .unwrap();
        let ids: Vec<String> = db.read(|tx| of_plan(tx, "shop", "releases/r", "local")).unwrap().into_iter().map(|r| r.id).collect();
        assert_eq!(ids, ["b", "c", "a"]);
        assert!(db.read(|tx| of_plan(tx, "shop", "releases/r", "prod")).unwrap().is_empty());
        assert!(RunRecord::from_saved("shop", json!({"id": "x"})).is_err());
    }
}
