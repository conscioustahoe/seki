// Plans in the database. A plan's source is kept as immutable versions, each named by a hash of its
// source and of the versions of every flow it pulls in. A plan's head names its latest version.
// Putting a source compiles it first, for every environment, and stores nothing if that fails.
// Changing a flow that others use gives each of them a new version too, so a version never changes
// under a review or a run.

use std::collections::BTreeMap;

use redb::WriteTransaction;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::db::{self, Tx, PLANS, VERSIONS};
use crate::flow::{Flow, Sources};
use crate::project::flow_path;
use crate::projects::{self, ProjectRecord};
use crate::run::now;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Head {
    pub version: String,
    pub updated_at: u64,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct Version {
    pub id: String,
    pub project: String,
    pub path: String,
    /// The YAML as it was put.
    pub source: String,
    /// The version it replaced as head.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// Every flow it pulls in → the version it was compiled with.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub uses: BTreeMap<String, String>,
    pub author: String,
    pub created_at: u64,
}

/// What putting a source did.
#[derive(Debug)]
pub struct Put {
    pub version: Version,
    /// False when the source and what it uses were already the head.
    pub changed: bool,
    /// Plans that use it and got a new version because of it.
    pub dependents: Vec<Version>,
}

/// Compile source as the plan at path, store it as a new version and make it the head.
pub fn put(tx: &WriteTransaction, project: &str, path: &str, source: &str, author: &str) -> Result<Put, String> {
    let record = projects::load(tx, project)?;
    let (version, changed) = save(tx, &record, path, source, author)?;
    let dependents = refresh_dependents(tx, &record, author)?;
    Ok(Put { version, changed, dependents })
}

/// Store source as a version of the plan at path unless it is already the head. Whether it was new.
pub fn save(tx: &WriteTransaction, record: &ProjectRecord, path: &str, source: &str, author: &str) -> Result<(Version, bool), String> {
    let path = flow_path(path);
    check_path(&path)?;
    let uses = compile(tx, record, &path, source)?;
    let id = version_id(record.name(), &path, source, &uses);
    let head = head(tx, record.name(), &path)?;
    if head.as_ref().is_some_and(|h| h.version == id) {
        return Ok((version(tx, &id)?, false));
    }
    let version = Version {
        id: id.clone(),
        project: record.name().to_string(),
        path: path.clone(),
        source: source.to_string(),
        parent: head.map(|h| h.version),
        uses,
        author: author.to_string(),
        created_at: now(),
    };
    db::put(tx, VERSIONS, &id, &version)?;
    db::put(tx, PLANS, &db::key(&[record.name(), &path]), &Head { version: id, updated_at: version.created_at })?;
    Ok((version, true))
}

/// Give a new version to every plan whose head was compiled with a flow that has changed since,
/// until none is left. A plan that no longer compiles fails the whole write.
pub fn refresh_dependents(tx: &WriteTransaction, record: &ProjectRecord, author: &str) -> Result<Vec<Version>, String> {
    let mut refreshed = Vec::new();
    loop {
        let mut changed = false;
        for (path, head) in heads(tx, record.name())? {
            let current = version(tx, &head.version)?;
            if !is_stale(tx, record.name(), &current)? {
                continue;
            }
            let (new, was_new) = save(tx, record, &path, &current.source, author)
                .map_err(|e| format!("{path} uses a flow that changed, and no longer compiles: {e}"))?;
            if was_new {
                refreshed.push(new);
                changed = true;
            }
        }
        if !changed {
            return Ok(refreshed);
        }
    }
}

/// Whether a flow this version uses has another head now.
fn is_stale(tx: &(impl Tx + ?Sized), project: &str, v: &Version) -> Result<bool, String> {
    for (path, id) in &v.uses {
        if head(tx, project, path)?.map(|h| h.version).as_ref() != Some(id) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Load source as the plan at path, with everything else at its head, on its own and on every
/// environment. The flows it pulls in, at their head versions.
/// Every plan of a project still compiles, e.g. after its settings changed. Each failure, by path.
pub fn check_heads(tx: &WriteTransaction, record: &ProjectRecord) -> Result<(), String> {
    let mut errors = Vec::new();
    for (path, h) in heads(tx, record.name())? {
        if let Err(e) = compile(tx, record, &path, &version(tx, &h.version)?.source) {
            errors.push(format!("{path}: {e}"));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n"))
    }
}

fn compile(tx: &dyn Tx, record: &ProjectRecord, path: &str, source: &str) -> Result<BTreeMap<String, String>, String> {
    let sources = Heads { tx, project: record.name(), draft: Some((path, source)) };
    // Each problem once: the same one on every environment is reported without one.
    let mut seen: Vec<String> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let whole = Flow::load(&sources, path, None).map_err(|e| {
        seen.push(e.clone());
        errors.push(e);
    });
    for env in &record.settings.environments {
        if let Err(e) = Flow::load(&sources, path, Some(env)) {
            if !seen.contains(&e) {
                errors.push(format!("on {}: {e}", env.name));
                seen.push(e);
            }
        }
    }
    let flow = match whole {
        Ok(flow) if errors.is_empty() => flow,
        _ => return Err(errors.join("\n")),
    };
    let mut uses = BTreeMap::new();
    for used in flow.blocks.paths().filter(|p| *p != path) {
        let head = head(tx, record.name(), used)?.ok_or(format!("{path} uses `{used}`, which has no version"))?;
        uses.insert(used.to_string(), head.version);
    }
    Ok(uses)
}

/// Flow sources from the heads of a project's plans, with one draft that is not stored yet.
pub struct Heads<'a> {
    tx: &'a dyn Tx,
    project: &'a str,
    draft: Option<(&'a str, &'a str)>,
}

impl<'a> Heads<'a> {
    pub fn new(tx: &'a dyn Tx, project: &'a str) -> Self {
        Heads { tx, project, draft: None }
    }
}

impl Sources for Heads<'_> {
    fn source(&self, path: &str) -> Result<String, String> {
        let path = flow_path(path);
        if let Some((_, source)) = self.draft.filter(|(draft, _)| *draft == path) {
            return Ok(source.to_string());
        }
        let head = head(self.tx, self.project, &path)?.ok_or(format!("no plan `{path}` in {}", self.project))?;
        Ok(version(self.tx, &head.version)?.source)
    }
}

/// 16 hex digits of the SHA-256 of what makes a version: its project, path, source and what it uses.
fn version_id(project: &str, path: &str, source: &str, uses: &BTreeMap<String, String>) -> String {
    let canonical = serde_json::to_vec(&(project, path, source, uses)).unwrap_or_default();
    Sha256::digest(&canonical).iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// A plan path is `<kind>/<name>`, e.g. `releases/v0.0.216`: no leading slash, no `..`.
fn check_path(path: &str) -> Result<(), String> {
    let parts: Vec<&str> = path.split('/').collect();
    let ok = parts.len() == 2 && parts.iter().all(|p| !p.is_empty() && *p != "." && *p != "..");
    if !ok {
        return Err(format!("`{path}` is not a plan path like `releases/v0.0.216`"));
    }
    db::check_name("plan path", path)
}

pub fn head(tx: &(impl Tx + ?Sized), project: &str, path: &str) -> Result<Option<Head>, String> {
    db::get(tx, PLANS, &db::key(&[project, &flow_path(path)]))
}

/// Every plan of a project with its head, by path.
pub fn heads(tx: &(impl Tx + ?Sized), project: &str) -> Result<Vec<(String, Head)>, String> {
    let found: Vec<(String, Head)> = db::scan(tx, PLANS, &db::prefix(&[project]))?;
    Ok(found.into_iter().map(|(k, head)| (db::last_part(&k).to_string(), head)).collect())
}

pub fn version(tx: &(impl Tx + ?Sized), id: &str) -> Result<Version, String> {
    db::get(tx, VERSIONS, id)?.ok_or(format!("no version `{id}`"))
}

/// The plan's versions from its head back to its first, following each one's parent.
pub fn history(tx: &(impl Tx + ?Sized), project: &str, path: &str) -> Result<Vec<Version>, String> {
    let mut versions = Vec::new();
    let mut next = head(tx, project, path)?.map(|h| h.version);
    while let Some(id) = next {
        let v = version(tx, &id)?;
        next = v.parent.clone();
        versions.push(v);
    }
    Ok(versions)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projects::tests::with_project;

    const HEALTH: &str = "name: Health\nsteps:\n  - http: {path: /}\n";
    const RELEASE: &str = "name: R\nsteps:\n  - use: common/health\n";

    fn put_ok(db: &crate::db::Db, path: &str, source: &str) -> Put {
        db.write(|tx| put(tx, "shop", path, source, "test")).unwrap()
    }

    #[test]
    fn a_release_records_the_versions_it_uses() {
        let db = with_project();
        let health = put_ok(&db, "common/health", HEALTH).version;
        let release = put_ok(&db, "releases/r", RELEASE).version;
        assert_eq!(release.uses, BTreeMap::from([("common/health".to_string(), health.id.clone())]));
        assert_eq!(db.read(|tx| head(tx, "shop", "releases/r")).unwrap().unwrap().version, release.id);
    }

    #[test]
    fn the_same_source_is_not_a_new_version() {
        let db = with_project();
        put_ok(&db, "common/health", HEALTH);
        let again = put_ok(&db, "common/health", HEALTH);
        assert!(!again.changed);
        assert_eq!(db.read(|tx| history(tx, "shop", "common/health")).unwrap().len(), 1);
    }

    #[test]
    fn changing_a_check_versions_the_plans_that_use_it() {
        let db = with_project();
        put_ok(&db, "common/health", HEALTH);
        let first = put_ok(&db, "releases/r", RELEASE).version;
        let put = put_ok(&db, "common/health", "name: Health\nsteps:\n  - http: {path: /health}\n");
        assert_eq!(put.dependents.len(), 1);
        let second = &put.dependents[0];
        assert_eq!((second.path.as_str(), second.parent.as_deref()), ("releases/r", Some(first.id.as_str())));
        assert_ne!(second.id, first.id);
        assert_eq!(db.read(|tx| version(tx, &first.id)).unwrap(), first, "old versions never change");
    }

    #[test]
    fn a_plan_that_does_not_compile_is_not_stored() {
        let db = with_project();
        let err = db.write(|tx| put(tx, "shop", "releases/r", RELEASE, "test")).unwrap_err();
        assert!(err.contains("no plan `common/health`"), "{err}");
        assert!(db.read(|tx| head(tx, "shop", "releases/r")).unwrap().is_none());
        assert!(db.write(|tx| put(tx, "shop", "../x", HEALTH, "test")).unwrap_err().contains("not a plan path"));
    }

    #[test]
    fn a_change_that_breaks_a_dependent_is_refused() {
        let db = with_project();
        put_ok(&db, "common/health", HEALTH);
        put_ok(&db, "releases/r", RELEASE);
        let broken = "name: Health\nparams: [x]\nsteps:\n  - http: {path: '/{{x}}'}\n";
        let err = db.write(|tx| put(tx, "shop", "common/health", broken, "test")).unwrap_err();
        assert!(err.contains("releases/r uses a flow that changed"), "{err}");
        assert_eq!(db.read(|tx| history(tx, "shop", "common/health")).unwrap().len(), 1, "nothing was stored");
    }
}
