// This machine's own setup of each project's environments: the command it runs to reach each
// database. One person's setup, never shared with the team. Secret values are kept apart, in
// secrets.rs.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::project::Project;

/// Where seki keeps this machine's setup: ~/.config/seki.
pub fn config_dir() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config/seki")
}

/// Every project's environments as this machine has them set up.
#[derive(Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct Machine {
    #[serde(default)]
    projects: BTreeMap<String, BTreeMap<String, MachineEnv>>,
}

/// One environment of one project, on this machine.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct MachineEnv {
    /// A command that runs psql for the environment and reads SQL on stdin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database: Option<String>,
}

impl Machine {
    fn path() -> PathBuf {
        config_dir().join("machine.yaml")
    }

    /// This machine's setup. None yet means nothing set up.
    pub fn load() -> Result<Self, String> {
        let path = Self::path();
        match std::fs::read_to_string(&path) {
            Ok(text) => serde_yaml::from_str(&text).map_err(|e| format!("{}: {e}", path.display())),
            Err(_) => Ok(Machine::default()),
        }
    }

    pub fn save(&self) -> Result<(), String> {
        let path = Self::path();
        std::fs::create_dir_all(config_dir()).map_err(|e| format!("{}: {e}", config_dir().display()))?;
        let text = serde_yaml::to_string(self).map_err(|e| e.to_string())?;
        std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))
    }

    pub fn env(&self, project: &str, env: &str) -> MachineEnv {
        self.projects.get(project).and_then(|envs| envs.get(env)).cloned().unwrap_or_default()
    }

    /// Set, or with None clear, the database command of env.
    pub fn set_database(&mut self, project: &str, env: &str, command: Option<String>) {
        let envs = self.projects.entry(project.to_string()).or_default();
        envs.entry(env.to_string()).or_default().database = command.filter(|c| !c.trim().is_empty());
        envs.retain(|_, e| *e != MachineEnv::default());
        self.projects.retain(|_, envs| !envs.is_empty());
    }

    /// The project's environments with what this machine set up for each.
    pub fn apply(&self, project: &mut Project) {
        for env in &mut project.environments {
            env.database = self.env(&project.name, &env.name).database;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn databases_are_set_per_project_and_environment() {
        let mut machine = Machine::default();
        machine.set_database("shop", "dev", Some("psql-dev".into()));
        let mut project: Project = serde_yaml::from_str(crate::project::tests::PROJECT).unwrap();
        machine.set_database("shop", "local", Some("psql".into()));
        machine.apply(&mut project);
        assert_eq!(project.env("local").unwrap().database.as_deref(), Some("psql"));
        assert_eq!(project.env("prod").unwrap().database, None);
        machine.set_database("shop", "local", Some(" ".into()));
        machine.set_database("shop", "dev", None);
        assert_eq!(machine, Machine::default(), "clearing every command leaves nothing behind");
    }
}
