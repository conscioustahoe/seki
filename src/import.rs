// Bringing a service repo's seki/ folder into the database, and writing one back out. Import reads
// the folder and never changes it, and importing again only adds what changed. Export writes the
// same folder layout, so the old file-based seki can read it again.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::db::Db;
use crate::plans;
use crate::project::Project;
use crate::projects::{self, ProjectRecord};
use crate::runs::{self, RunRecord};

/// What an import did.
#[derive(Debug, Default)]
pub struct Imported {
    pub project: String,
    pub repo: Option<String>,
    pub plans: usize,
    /// Plans with a new version: new ones, changed ones, and those that use a changed one.
    pub new_versions: Vec<String>,
    /// Flows that did not compile, with why. They are left out.
    pub skipped: Vec<(String, String)>,
}

/// What importing run files did.
#[derive(Debug, Default)]
pub struct ImportedRuns {
    pub runs: usize,
    /// Run files that could not be read, with why.
    pub bad: Vec<String>,
}

const AUTHOR: &str = "import";

/// A repo checkout as seki would start a project for it: where it is, the name its folder
/// suggests, and its repo on GitHub when its origin remote says.
#[derive(Debug, serde::Serialize)]
pub struct Checkout {
    pub checkout: PathBuf,
    pub name: String,
    pub repo: Option<String>,
}

pub fn inspect(repo: &Path) -> Result<Checkout, String> {
    let checkout = repo.canonicalize().map_err(|e| format!("{}: {e}", repo.display()))?;
    if !checkout.is_dir() {
        return Err(format!("{} is not a folder", checkout.display()));
    }
    let name = checkout.file_name().map(|n| n.to_string_lossy().to_string()).ok_or(format!("{}: no folder name", checkout.display()))?;
    Ok(Checkout { repo: github_repo(&checkout), name, checkout })
}

/// Start an empty project for the repo checked out at repo, named name, else after its folder:
/// no plans, and settings with only its name.
pub fn new_project(db: &Db, repo: &Path, name: Option<&str>) -> Result<ProjectRecord, String> {
    let found = inspect(repo)?;
    let name = name.map(str::trim).filter(|n| !n.is_empty()).unwrap_or(&found.name);
    let record = ProjectRecord { settings: Project::named(name), repo: found.repo, checkout: found.checkout, guide: None };
    db.write(|tx| projects::create(tx, &record))?;
    Ok(record)
}

pub fn import(db: &Db, repo: &Path) -> Result<Imported, String> {
    let settings = Project::load(repo)?;
    let checkout = repo.canonicalize().map_err(|e| format!("{}: {e}", repo.display()))?;
    let guide = std::fs::read_to_string(settings.dir.join("CLAUDE.md")).ok();
    let record = ProjectRecord { settings: settings.clone(), repo: github_repo(&checkout), checkout, guide };
    let mut imported = Imported { project: record.name().to_string(), repo: record.repo.clone(), ..Default::default() };

    let flows: Vec<(String, String)> = settings
        .flow_paths()
        .into_iter()
        .map(|path| {
            std::fs::read_to_string(settings.flow_file(&path)).map(|source| (path.clone(), source)).map_err(|e| format!("{path}: {e}"))
        })
        .collect::<Result<_, _>>()?;

    db.write(|tx| {
        projects::save(tx, &record)?;
        // A flow can only compile once the flows it uses are in, so go round until no more get in.
        let mut left = flows;
        loop {
            let before = left.len();
            let mut failed = Vec::new();
            for (path, source) in left {
                match plans::save(tx, &record, &path, &source, AUTHOR) {
                    Ok((version, changed)) => {
                        imported.plans += 1;
                        if changed {
                            imported.new_versions.push(version.path);
                        }
                    }
                    Err(e) => failed.push((path, source, e)),
                }
            }
            if failed.is_empty() || failed.len() == before {
                imported.skipped = failed.into_iter().map(|(path, _, e)| (path, e)).collect();
                break;
            }
            left = failed.into_iter().map(|(path, source, _)| (path, source)).collect();
        }
        let dependents = plans::refresh_dependents(tx, &record, AUTHOR)?;
        imported.new_versions.extend(dependents.into_iter().map(|v| v.path));
        Ok(())
    })?;
    imported.new_versions.sort();
    imported.new_versions.dedup();
    Ok(imported)
}

/// Where the file-based seki kept a project's runs: `$XDG_STATE_HOME/seki/<project>/runs`, or
/// `~/.local/state/seki/<project>/runs`.
pub fn run_files_dir(project: &str) -> PathBuf {
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state"));
    state.join("seki").join(project.replace('/', "_")).join("runs")
}

/// Bring the run files in dir into the database. A run imported before is replaced by its file.
/// No folder means no runs.
pub fn import_runs(db: &Db, project: &str, dir: &Path) -> Result<ImportedRuns, String> {
    let mut imported = ImportedRuns::default();
    let files: Vec<PathBuf> = match std::fs::read_dir(dir) {
        Ok(entries) => entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "json")).collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
        Err(e) => return Err(format!("{}: {e}", dir.display())),
    };
    db.write(|tx| {
        for file in files {
            match read_run(project, &file) {
                Ok(run) => {
                    runs::save(tx, &run)?;
                    imported.runs += 1;
                }
                Err(e) => imported.bad.push(format!("{}: {e}", file.display())),
            }
        }
        Ok(())
    })?;
    Ok(imported)
}

fn read_run(project: &str, file: &Path) -> Result<RunRecord, String> {
    let text = std::fs::read_to_string(file).map_err(|e| e.to_string())?;
    RunRecord::from_saved(project, serde_json::from_str(&text).map_err(|e| e.to_string())?)
}

/// `owner/name` from the checkout's origin remote, when it is on GitHub.
fn github_repo(checkout: &Path) -> Option<String> {
    let out = Command::new("git").arg("-C").arg(checkout).args(["remote", "get-url", "origin"]).output().ok()?;
    parse_github(String::from_utf8_lossy(&out.stdout).trim())
}

fn parse_github(url: &str) -> Option<String> {
    let rest = url.strip_prefix("git@github.com:").or_else(|| url.strip_prefix("https://github.com/"))?;
    let repo = rest.trim_end_matches('/').trim_end_matches(".git");
    (repo.split('/').count() == 2).then(|| repo.to_string())
}

/// Write a project as a seki/ folder into dir: project.yaml, its guide as CLAUDE.md, and every
/// plan's head as <path>.yaml. dir must not exist yet, so nothing is overwritten.
pub fn export(db: &Db, project: &str, dir: &Path) -> Result<Vec<PathBuf>, String> {
    if dir.exists() {
        return Err(format!("{} already exists: export writes a new folder", dir.display()));
    }
    let (record, sources) = db.read(|tx| {
        let record = projects::load(tx, project)?;
        let sources = plans::heads(tx, project)?
            .into_iter()
            .map(|(path, head)| Ok((path, plans::version(tx, &head.version)?.source)))
            .collect::<Result<Vec<_>, String>>()?;
        Ok((record, sources))
    })?;
    let mut files = vec![(dir.join("project.yaml"), serde_yaml::to_string(&record.settings).map_err(|e| e.to_string())?)];
    files.extend(record.guide.map(|guide| (dir.join("CLAUDE.md"), guide)));
    files.extend(sources.into_iter().map(|(path, source)| (dir.join(format!("{path}.yaml")), source)));
    for (file, text) in &files {
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        std::fs::write(file, text).map_err(|e| format!("{}: {e}", file.display()))?;
    }
    Ok(files.into_iter().map(|(file, _)| file).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::tests::db;
    use crate::project::tests::{project, PROJECT};

    #[test]
    fn starts_an_empty_project_named_after_its_folder() {
        let repo = std::env::temp_dir().join(format!("seki-new-{}", uuid::Uuid::new_v4())).join("shop");
        std::fs::create_dir_all(&repo).unwrap();
        let db = db();
        let record = new_project(&db, &repo, None).unwrap();
        assert_eq!(record.name(), "shop");
        assert!(record.settings.environments.is_empty());
        assert!(db.read(|tx| plans::heads(tx, "shop")).unwrap().is_empty());
        assert!(new_project(&db, &repo, None).unwrap_err().contains("already exists"));
        assert_eq!(new_project(&db, &repo, Some("store")).unwrap().name(), "store");
    }

    #[test]
    fn parses_github_remotes() {
        assert_eq!(parse_github("git@github.com:owner/svc.git").as_deref(), Some("owner/svc"));
        assert_eq!(parse_github("https://github.com/owner/svc").as_deref(), Some("owner/svc"));
        assert_eq!(parse_github("https://gitlab.com/owner/svc"), None);
    }

    #[test]
    fn imports_in_any_order_and_exports_the_same_flows() {
        // releases/ sorts before common/, so the release only gets in on the second round.
        let p = project(&[
            ("project.yaml", PROJECT),
            ("CLAUDE.md", "draft carefully"),
            ("common/health.yaml", "name: Health\nsteps:\n  - http: {path: /}\n"),
            ("releases/r.yaml", "name: R\nsteps:\n  - use: common/health\n"),
            ("prs/1.yaml", "name: Broken\nsteps:\n  - use: common/missing\n"),
        ]);
        let repo = p.dir.parent().unwrap();
        let db = db();
        let first = import(&db, repo).unwrap();
        assert_eq!((first.plans, first.new_versions.len()), (2, 2));
        assert_eq!(first.skipped.len(), 1);
        assert!(first.skipped[0].1.contains("common/missing"), "{:?}", first.skipped);
        let again = import(&db, repo).unwrap();
        assert!(again.new_versions.is_empty(), "nothing changed: {:?}", again.new_versions);

        let repo_out = std::env::temp_dir().join(format!("seki-export-{}", uuid::Uuid::new_v4()));
        let out = repo_out.join("seki");
        let files = export(&db, "shop", &out).unwrap();
        assert_eq!(files.len(), 4, "{files:?}");
        assert_eq!(std::fs::read_to_string(out.join("releases/r.yaml")).unwrap(), "name: R\nsteps:\n  - use: common/health\n");
        assert_eq!(std::fs::read_to_string(out.join("CLAUDE.md")).unwrap(), "draft carefully");
        let back = Project::load(&repo_out).unwrap();
        assert_eq!(back.flow_paths(), ["releases/r", "common/health"], "the file-based seki reads the export");
        assert!(export(&db, "shop", &out).unwrap_err().contains("already exists"));
    }

    #[test]
    fn imports_run_files() {
        let dir = std::env::temp_dir().join(format!("seki-runs-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let run = r#"{"id": "r1", "flow": {"path": "releases/r"}, "env": "local", "started_at": 5, "status": "pass"}"#;
        std::fs::write(dir.join("r1-releases_r-local.json"), run).unwrap();
        std::fs::write(dir.join("bad-x-local.json"), "{").unwrap();
        let db = db();
        assert_eq!(import_runs(&db, "shop", &dir.join("none")).unwrap().runs, 0);
        let imported = import_runs(&db, "shop", &dir).unwrap();
        assert_eq!((imported.runs, imported.bad.len()), (1, 1));
        assert_eq!(db.read(|tx| runs::of_plan(tx, "shop", "releases/r", "local")).unwrap()[0].id, "r1");
    }
}
