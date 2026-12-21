// The project: <repo>/seki/project.yaml, its environments and where its flow files live.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::auth::{self, HttpSettings, Profile};

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Env {
    /// What it is called, e.g. `local`, `staging` or `prod`.
    pub name: String,
    /// Where its API answers; http step paths go after it.
    pub base_url: String,
    /// Runs here stop to ask before writing, and only a person can approve them.
    #[serde(default)]
    pub protected: bool,
    /// Where runs stop to ask before writing. Default: before every write when protected, else never.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gates: Option<Gates>,
    /// Values flows use as {{name}} on this environment. Not secrets.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    vars: BTreeMap<String, String>,
    /// The secrets runs here need, by name. Their values are set on each machine, never here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<Secret>,
    /// What was set up on this environment to test with, e.g. accounts and keys. Listed in the UI
    /// so anyone can find and reuse them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resources: Vec<Resource>,
    /// This machine's command that runs psql here, reading SQL on stdin. From machine settings,
    /// since it is one person's setup, not the team's.
    #[serde(skip)]
    pub database: Option<String>,
}

/// A secret an environment needs: its name and what it is for. Each machine sets its value.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Secret {
    /// As steps name it, e.g. `API_KEY` in `${API_KEY}`.
    pub name: String,
    /// What it is, for whoever sets it, e.g. "the staging kubeconfig's path".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    /// Pasted each time a run starts instead, e.g. a session token that expires. Kept in memory
    /// for that run only.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ask: bool,
}

/// Something that exists on an environment for seki's flows, e.g. the account its keys belong to.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Resource {
    /// Any word; the UI groups resources by it, e.g. `account` or `key`.
    pub kind: String,
    /// What people call it, e.g. the account's display name.
    pub name: String,
    /// Its id on the environment.
    pub id: String,
    /// Flows read the id as this {{var}}, e.g. `test_account_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub var: Option<String>,
    /// It was there before seki, e.g. on prod: flows use it and must not change it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub existing: bool,
    /// The secrets that hold its credentials, by name: each one of the environment's secrets.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<String>,
    /// Anything else worth knowing about it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// How often a run on an environment stops to ask before it writes.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Gates {
    /// Never. `approve:` steps written in flows still ask.
    None,
    /// Once, before the run, for every write in it.
    Plan,
    /// Before each section (a PR, a common flow) that writes.
    Section,
    /// Before every write.
    Step,
}

impl Env {
    pub fn gates(&self) -> Gates {
        self.gates.unwrap_or(if self.protected { Gates::Step } else { Gates::None })
    }

    /// Every {{var}} flows can use here: `vars`, plus each resource that names one.
    pub fn vars(&self) -> BTreeMap<String, String> {
        let from_resources = self.resources.iter().filter_map(|r| Some((r.var.clone()?, r.id.clone())));
        self.vars.clone().into_iter().chain(from_resources).collect()
    }

    /// The names of the secrets pasted when a run starts.
    pub fn asked(&self) -> Vec<String> {
        self.secrets.iter().filter(|s| s.ask).map(|s| s.name.clone()).collect()
    }

    /// A var set twice would make one of them silently win, and a resource's secret that is not
    /// declared would never be asked for or shown as missing.
    fn check(&self) -> Result<(), String> {
        if self.name.trim().is_empty() {
            return Err("an environment has no name".into());
        }
        if !self.base_url.starts_with("http://") && !self.base_url.starts_with("https://") {
            return Err(format!("{}: base_url `{}` is not an http(s) URL", self.name, self.base_url));
        }
        let declared = |name: &String| self.secrets.iter().any(|s| s.name == *name);
        if let Some(name) = self.resources.iter().flat_map(|r| &r.secrets).find(|n| !declared(n)) {
            return Err(format!("{}: resource secret `{name}` is not in its secrets", self.name));
        }
        let mut seen: Vec<&str> = self.vars.keys().map(String::as_str).collect();
        for var in self.resources.iter().filter_map(|r| r.var.as_deref()) {
            if seen.contains(&var) {
                return Err(format!("{}: var `{var}` is set twice", self.name));
            }
            seen.push(var);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Project {
    /// The project's name in seki.
    pub name: String,
    /// Where plans run, e.g. local, staging and prod.
    #[serde(default)]
    pub environments: Vec<Env>,
    /// Header that carries a key secret (`API_KEY` unless a step names another) on http steps.
    #[serde(default = "auth::default_api_key_header")]
    pub api_key_header: String,
    /// Header that carries each write's idempotency key.
    #[serde(default = "auth::default_idempotency_header")]
    pub idempotency_header: String,
    /// Ways to sign in that steps name in `auth:`, e.g. `user` for a dashboard login.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub auth: BTreeMap<String, Profile>,
    /// How `+ release` drafts a release.
    #[serde(default, skip_serializing_if = "ReleaseSettings::is_empty")]
    pub release: ReleaseSettings,
    /// Display names of resource kinds, in the order the UI shows them, e.g. `{key: API keys}`.
    /// Kinds not listed come after, under their own name.
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub resource_kinds: serde_json::Map<String, Value>,
    /// The environment where a PR plan must pass, at the PR's head, before seki offers to merge
    /// the pull request. Unset: PR plans have no merge stage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_env: Option<String>,
    /// The environment a release plan opens on in the UI, e.g. `prod`. Unset: it opens on the
    /// environment picked last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_env: Option<String>,
    #[serde(skip)]
    pub dir: PathBuf,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReleaseSettings {
    /// Release params that are true when any PR in the release has one of these labels, false
    /// otherwise, e.g. `migration: [needs-migration]`. Steps use them in `if:`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub flags: BTreeMap<String, Vec<String>>,
    /// The drafted release's steps, in order. The step `prs` stands for one `use` per PR in the
    /// release, and any other plain path for a `use` of it. `{{tag}}` and each flag are filled in.
    /// Default: just the PRs.
    #[serde(default = "just_prs", skip_serializing_if = "is_just_prs")]
    pub steps: Vec<Value>,
    /// The drafted release's `finally` steps.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub finally: Vec<Value>,
    /// Fields a drafted PR plan starts with, e.g. `{stage: PR checks, include: [common/smoke]}`.
    /// Seki adds its name and a step that asks before going on.
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub pr: serde_json::Map<String, Value>,
}

impl Default for ReleaseSettings {
    fn default() -> Self {
        ReleaseSettings { flags: BTreeMap::new(), steps: just_prs(), finally: vec![], pr: serde_json::Map::new() }
    }
}

/// Where a release template puts the PRs.
pub const PRS: &str = "prs";

fn just_prs() -> Vec<Value> {
    vec![Value::String(PRS.into())]
}

fn is_just_prs(steps: &[Value]) -> bool {
    steps == just_prs()
}

impl ReleaseSettings {
    fn is_empty(&self) -> bool {
        *self == ReleaseSettings::default()
    }

    /// Each flag, given the labels of every PR in the release.
    pub fn flags_for(&self, pr_labels: &[Vec<String>]) -> BTreeMap<String, bool> {
        let has = |label: &String| pr_labels.iter().flatten().any(|l| l == label);
        self.flags.iter().map(|(flag, labels)| (flag.clone(), labels.iter().any(has))).collect()
    }
}

impl Project {
    /// A project with only a name: no environments yet, every other setting at its default.
    pub fn named(name: &str) -> Self {
        Project {
            name: name.to_string(),
            environments: vec![],
            api_key_header: auth::default_api_key_header(),
            idempotency_header: auth::default_idempotency_header(),
            auth: BTreeMap::new(),
            release: ReleaseSettings::default(),
            resource_kinds: serde_json::Map::new(),
            merge_env: None,
            release_env: None,
            dir: PathBuf::new(),
        }
    }

    pub fn load(repo: &Path) -> Result<Self, String> {
        let dir = repo.join("seki");
        let mut project: Project = read_yaml(&dir.join("project.yaml"))?;
        project.check()?;
        project.dir = dir;
        Ok(project)
    }

    /// Every environment's settings make sense.
    pub fn check(&self) -> Result<(), String> {
        if let Some((kind, _)) = self.resource_kinds.iter().find(|(_, name)| !name.is_string()) {
            return Err(format!("resource_kinds: the name of `{kind}` is not text"));
        }
        let names: Vec<&str> = self.environments.iter().map(|e| e.name.as_str()).collect();
        if let Some(name) = names.iter().enumerate().find(|(i, n)| names[..*i].contains(n)).map(|(_, n)| n) {
            return Err(format!("two environments are called `{name}`"));
        }
        for (setting, env) in [("merge_env", &self.merge_env), ("release_env", &self.release_env)] {
            if let Some(name) = env.as_deref().filter(|n| !names.contains(n)) {
                return Err(format!("{setting}: no environment `{name}`"));
            }
        }
        self.environments.iter().try_for_each(Env::check)
    }

    /// What http steps send.
    pub fn http_settings(&self) -> HttpSettings {
        HttpSettings {
            api_key_header: self.api_key_header.clone(),
            idempotency_header: self.idempotency_header.clone(),
            profiles: self.auth.clone(),
        }
    }

    pub fn env(&self, name: &str) -> Result<&Env, String> {
        self.environments.iter().find(|e| e.name == name).ok_or(format!("no environment `{name}`"))
    }

    /// Every flow under releases/, prs/ and common/ as a path like `prs/2009`. Newest first.
    pub fn flow_paths(&self) -> Vec<String> {
        let mut paths = Vec::new();
        for kind in ["releases", "prs", "common"] {
            let Ok(entries) = std::fs::read_dir(self.dir.join(kind)) else { continue };
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if let Some(stem) = name.strip_suffix(".yaml") {
                    paths.push(format!("{kind}/{stem}"));
                }
            }
        }
        paths.sort_by(|a, b| b.cmp(a));
        paths
    }

    /// The file behind a flow path. `prs/2009` and `prs/2009.yaml` name the same flow.
    pub fn flow_file(&self, path: &str) -> PathBuf {
        self.dir.join(format!("{}.yaml", flow_path(path)))
    }
}

impl crate::flow::Sources for Project {
    fn source(&self, path: &str) -> Result<String, String> {
        let file = self.flow_file(path);
        std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))
    }
}

/// A flow path without its `.yaml`.
pub fn flow_path(path: &str) -> String {
    path.trim_end_matches(".yaml").to_string()
}

pub fn read_yaml<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_yaml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub const PROJECT: &str = "name: shop\nenvironments:\n  - {name: local, base_url: 'http://localhost:8000'}\n  - {name: prod, base_url: 'https://api.example.com', protected: true}\n";

    /// A project in a temp dir holding these files under seki/.
    #[test]
    fn release_flags_come_from_pr_labels() {
        let settings = ReleaseSettings {
            flags: BTreeMap::from([("migration".to_string(), vec!["expand".to_string(), "contract".to_string()])]),
            ..ReleaseSettings::default()
        };
        let labels = |l: &[&[&str]]| l.iter().map(|pr| pr.iter().map(|x| x.to_string()).collect()).collect::<Vec<Vec<String>>>();
        assert!(settings.flags_for(&labels(&[&["bug"], &["contract"]]))["migration"]);
        assert!(!settings.flags_for(&labels(&[&["bug"], &[]]))["migration"]);
        assert!(!settings.flags_for(&[])["migration"], "no PRs, no migration");
    }

    pub fn project(files: &[(&str, &str)]) -> Project {
        let repo = std::env::temp_dir().join(format!("seki-test-{}", uuid::Uuid::new_v4()));
        for (path, text) in files {
            let file = repo.join("seki").join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        }
        Project::load(&repo).unwrap()
    }

    #[test]
    fn resources_name_vars() {
        let env = |yaml: &str| serde_yaml::from_str::<Env>(yaml).unwrap();
        let dev = env("{name: dev, base_url: 'http://x', vars: {a: '1'}, secrets: [{name: API_KEY}], resources: [{kind: customer, name: P, id: p_1, var: customer_id, secrets: [API_KEY]}, {kind: account, name: A, id: a_1}]}");
        assert_eq!(dev.vars(), BTreeMap::from([("a".into(), "1".into()), ("customer_id".into(), "p_1".into())]));
        dev.check().unwrap();
        let twice =
            env("{name: dev, base_url: 'http://x', vars: {customer_id: '1'}, resources: [{kind: customer, name: P, id: p_1, var: customer_id}]}");
        assert!(twice.check().unwrap_err().contains("set twice"));
        assert!(env("{name: dev, base_url: ''}").check().unwrap_err().contains("not an http(s) URL"));
        let undeclared = env("{name: dev, base_url: 'http://x', resources: [{kind: key, name: K, id: k, secrets: [API_KEY]}]}");
        assert!(undeclared.check().unwrap_err().contains("not in its secrets"));
        assert!(serde_yaml::from_str::<Env>("{name: d, base_url: x, resources: [{kind: dog, name: P, id: p}]}").is_ok(), "any kind");
    }

    #[test]
    fn loads_project_and_lists_flows() {
        let p = project(&[
            ("project.yaml", PROJECT),
            ("common/health.yaml", "name: Health\nsteps: []\n"),
            ("releases/2.15.yaml", "name: 2.15\nsteps: []\n"),
            ("prs/2009.yaml", "name: PR 2009\nsteps: []\n"),
        ]);
        assert!(p.env("prod").unwrap().protected);
        assert!(!p.env("local").unwrap().protected);
        assert!(p.env("staging").is_err());
        assert_eq!(p.env("prod").unwrap().gates(), Gates::Step);
        assert_eq!(p.env("local").unwrap().gates(), Gates::None);
        assert_eq!(p.api_key_header, "X-API-Key");
        assert_eq!(p.flow_paths(), vec!["releases/2.15", "prs/2009", "common/health"]);
        assert_eq!(p.flow_file("prs/2009.yaml"), p.dir.join("prs/2009.yaml"));
    }
}
