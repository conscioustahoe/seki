// Projects in the database: a service repo seki works on, with its environments and the guide for
// whoever drafts its plans.

use std::path::PathBuf;

use redb::WriteTransaction;
use serde::{Deserialize, Serialize};

use crate::db::{self, Tx, PROJECTS};
use crate::project::Project;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ProjectRecord {
    /// Its name, environments and API key header, as project.yaml had them.
    pub settings: Project,
    /// The repo on GitHub, e.g. `owner/name`, when its origin remote says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// Where it is checked out. `run` steps and `gh` run there.
    pub checkout: PathBuf,
    /// How to draft its plans, for whoever writes them. Was the repo's seki/CLAUDE.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guide: Option<String>,
}

impl ProjectRecord {
    pub fn name(&self) -> &str {
        &self.settings.name
    }
}

pub fn save(tx: &WriteTransaction, record: &ProjectRecord) -> Result<(), String> {
    db::check_name("project name", record.name())?;
    record.settings.check()?;
    db::put(tx, PROJECTS, record.name(), record)
}

/// Save a new project. One with its name already there is left as it is.
pub fn create(tx: &WriteTransaction, record: &ProjectRecord) -> Result<(), String> {
    if db::get::<ProjectRecord>(tx, PROJECTS, record.name())?.is_some() {
        return Err(format!("project `{}` already exists", record.name()));
    }
    save(tx, record)
}

pub fn load(tx: &(impl Tx + ?Sized), name: &str) -> Result<ProjectRecord, String> {
    db::get(tx, PROJECTS, name)?
        .ok_or(format!("no project `{name}`: start one with `seki new <repo>`, or bring one in with `seki import <repo>`"))
}

pub fn list(tx: &(impl Tx + ?Sized)) -> Result<Vec<ProjectRecord>, String> {
    Ok(db::scan(tx, PROJECTS, "")?.into_iter().map(|(_, record)| record).collect())
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::db::tests::db;
    use crate::db::Db;
    use crate::project::tests::PROJECT;

    /// A database holding one project, `shop`, from the test project.yaml.
    pub fn with_project() -> Db {
        let db = db();
        let settings: Project = serde_yaml::from_str(PROJECT).unwrap();
        db.write(|tx| save(tx, &ProjectRecord { settings, repo: None, checkout: "/tmp/shop".into(), guide: None })).unwrap();
        db
    }

    #[test]
    fn saves_and_loads() {
        let db = with_project();
        let record = db.read(|tx| load(tx, "shop")).unwrap();
        assert_eq!(record.settings.environments.len(), 2);
        assert_eq!(db.read(list).unwrap().len(), 1);
        assert!(db.read(|tx| load(tx, "nope")).unwrap_err().contains("seki import"));
    }
}
